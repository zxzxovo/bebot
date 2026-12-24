mod api;
mod auth;
mod channels;
mod core;
mod db;
mod error;
mod llm;
mod log_store;
mod tools;
mod transfer;
mod transfer_media;
mod types;
mod updater;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use tokio_util::sync::CancellationToken;

use tracing_subscriber::EnvFilter;
use tracing_subscriber::layer::SubscriberExt;

use crate::api::AppState;
use crate::channels::ChannelManager;
use crate::core::Brain;
use crate::core::media::MediaStore;
use crate::core::routine;
use crate::db::Db;
use crate::llm::HttpLlmGateway;
use crate::log_store::{LogStore, RingLogLayer};

fn print_cli_help() {
    println!(
        "\
BeBot

用法:
  bebot
      启动控制面板和聊天服务

  bebot reset-admin-password <新密码>
      在服务器上重置管理员密码，不需要当前密码。
      重置后所有已登录会话都会失效。
      数据库路径可用 BEBOT_DB_PATH 指定，默认 data/bebot.db。

  bebot --help
      显示此帮助"
    );
}

fn reset_admin_password_from_cli(password: &str) {
    let db_path = std::env::var("BEBOT_DB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/bebot.db"));
    let db = Db::open(&db_path).expect("failed to initialize SQLite database");
    match auth::reset_admin_password(&db, password) {
        Ok(()) => {
            println!("管理员密码已重置，所有已登录会话已失效。");
            println!("数据库: {}", db_path.display());
        }
        Err(err) => {
            eprintln!("重置管理员密码失败: {err}");
            std::process::exit(1);
        }
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    match args.next().as_deref() {
        Some("--help") | Some("-h") | Some("help") => {
            print_cli_help();
            return;
        }
        Some("reset-admin-password") => {
            let Some(password) = args.next() else {
                eprintln!("用法: bebot reset-admin-password <新密码>");
                std::process::exit(2);
            };
            if args.next().is_some() {
                eprintln!("新密码只能是一个参数。如果包含空格，请用引号包起来。");
                std::process::exit(2);
            }
            reset_admin_password_from_cli(&password);
            return;
        }
        Some(unknown) => {
            eprintln!("未知命令: {unknown}");
            print_cli_help();
            std::process::exit(2);
        }
        None => {}
    }

    if let Err(err) = tokio::runtime::Runtime::new()
        .expect("failed to start tokio runtime")
        .block_on(run_server())
    {
        eprintln!("{}", log_store::redact_secrets(&err.to_string()));
        std::process::exit(1);
    }
}

async fn run_server() -> Result<(), Box<dyn std::error::Error>> {
    let db_path = std::env::var("BEBOT_DB_PATH")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("data/bebot.db"));
    let data_dir = db_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("data"));
    let media_dir = data_dir.join("media");
    let log_store = LogStore::new();

    let subscriber = tracing_subscriber::registry()
        .with(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("info,be_bot=debug")),
        )
        .with(
            RingLogLayer::new(log_store.clone())
                .with_outputs(std::io::stdout(), data_dir.join("logs")),
        );
    // Do not bridge dependency `log` records; WebSocket crates log raw handshakes and frames.
    tracing::subscriber::set_global_default(subscriber).expect("failed to initialize logging");

    updater::cleanup_old_binary();

    let port: u16 = std::env::var("BEBOT_PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(3000);

    let host = std::env::var("BEBOT_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());

    // Bind before a destructive operation: starting a second copy on an occupied
    // port must not consume the operator's pending restore request.
    let addr: SocketAddr = format!("{host}:{port}").parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let db = Db::open(&db_path).expect("failed to initialize SQLite database");
    // Consume a confirmed import before any external I/O, scheduled work or media indexing.
    transfer::on_startup(&db, &db_path, &media_dir)?;
    let unconfirmed_deliveries = db.reconcile_pending_external_deliveries()?;
    if unconfirmed_deliveries > 0 {
        tracing::warn!(
            unconfirmed_deliveries,
            "recovered unconfirmed external deliveries without resending"
        );
    }
    auth::seed_admin_password_from_env(&db).expect("failed to seed admin password");

    let llm = Arc::new(HttpLlmGateway::new(db.clone()));
    let http_client = llm.http_client().clone();
    let media = MediaStore::open(media_dir.clone(), db.clone());
    let tool_registry = tools::build_default_registry(db.clone(), llm.clone(), media.clone());
    let brain = Brain::new(db.clone(), llm, tool_registry, media);
    let channels = ChannelManager::new(db.clone(), brain.clone());
    brain.media().spawn_orphan_cleanup();

    // Start all enabled external channel accounts (Telegram & QQ OneBot 11)
    channels.reload_all().await;

    // Start background periodic memory digest scheduler (strictly async)
    brain.digest().spawn_timer_loop();

    // Start proactive routine scheduler
    routine::spawn_scheduler(db.clone(), brain.clone(), channels.clone());

    let state = AppState {
        db,
        db_path: db_path.clone(),
        brain,
        channels,
        media_dir,
        log_store,
        http_client,
    };

    let shutdown = CancellationToken::new();
    let restart_requested = Arc::new(AtomicBool::new(false));
    updater::register_shutdown_hook(shutdown.clone(), restart_requested.clone());

    let app = api::build_router(state);
    let addr = listener.local_addr()?;

    tracing::info!(
        url = %format!("http://{addr}"),
        db = %db_path.display(),
        "BeBot server listening"
    );

    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
        .expect("server exited unexpectedly");

    updater::finish_restart_if_requested(&restart_requested);
    Ok(())
}
