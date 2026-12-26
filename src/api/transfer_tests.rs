//! Real loopback HTTP, isolated files, no external services or credentials.
use super::*;
use crate::db::Db;
use crate::types::RestorePreviewDto;
use reqwest::{Client, RequestBuilder};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use uuid::Uuid;

struct Instance {
    db: Db,
    url: String,
    client: Client,
    server: tokio::task::JoinHandle<()>,
}

impl Instance {
    async fn start(dir: &Path, password: &str) -> Self {
        let (db_path, media_dir) = (dir.join("data.db"), dir.join("media"));
        let db = Db::open(&db_path).unwrap();
        transfer::on_startup(&db, &db_path, &media_dir).unwrap();
        if auth::needs_setup(&db).unwrap() { auth::setup_admin_password(&db, password).unwrap(); }
        assert!(auth::check_admin_password(&db, password).unwrap());
        let state = crate::api::test_state(db.clone(), db_path, media_dir, false, true);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/api", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, crate::api::build_router(state)).await.unwrap(); });
        let cookie = auth::issue_session_cookie(&db).unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::COOKIE, format!("{}={}", cookie.name(), cookie.value()).parse().unwrap());
        let client = Client::builder().no_proxy().default_headers(headers).pool_max_idle_per_host(0).build().unwrap();
        Self { db, url, client, server }
    }

    fn post(&self, action: &str) -> RequestBuilder {
        self.client.post(format!("{}/system/restore/{action}", self.url)).header("X-BeBot-Restore", "1")
    }
    async fn upload(&self, data: Vec<u8>) -> reqwest::Response {
        self.post("preview").header(header::CONTENT_TYPE, "application/octet-stream").body(data).send().await.unwrap()
    }
    async fn schedule(&self, id: &str, password: &str) -> reqwest::Response {
        self.post("confirm").json(&json!({"id": id, "currentPassword": password})).send().await.unwrap()
    }
    async fn stop(self) {
        drop(self.client);
        self.server.abort();
        let _ = self.server.await;
        tokio::task::yield_now().await;
    }
}

fn fixture() -> Scratch {
    let path = PathBuf::from("target").join(format!("restore-{}", Uuid::new_v4().simple()));
    fs::create_dir_all(&path).unwrap();
    Scratch(path)
}

#[tokio::test]
async fn migrate_http_between_two_instances_with_media_and_rollback() {
    let dir = fixture();
    let (local, remote, server_pw) = (dir.0.join("local"), dir.0.join("server"), Uuid::new_v4().to_string());
    let source = Instance::start(&local, &Uuid::new_v4().to_string()).await;
    let target = Instance::start(&remote, &server_pw).await;
    let image = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x21\xf9\x04\x01\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x01\x44\0\x3b";
    fs::write(local.join("media/pic.gif"), image).unwrap();
    source.db.create_person("迁移样本", None, "朋友", "无真实聊天", &[]).unwrap();
    let conv = source.db.create_web_conversation(None).unwrap();
    let text = "测试消息 ![本地图片](/api/media/pic.gif)";
    source.db.append_message(&conv.id, None, "user", "fixture", text).unwrap();
    let src_counts = source.db.collect_system_counts().unwrap();
    let resp = source.client.get(format!("{}/system/backup/full", source.url)).send().await.unwrap().error_for_status().unwrap();
    assert!(resp.headers()[header::CONTENT_DISPOSITION].to_str().unwrap().contains(".bebot"));
    let preview: RestorePreviewDto = target.upload(resp.bytes().await.unwrap().to_vec()).await.error_for_status().unwrap().json().await.unwrap();
    assert!(preview.with_media);
    assert_eq!((preview.media_count, preview.missing_media_count, preview.people_count, preview.messages_count), (1, 0, src_counts.people, src_counts.messages));
    assert_eq!(target.schedule(&preview.id, "incorrect").await.status(), StatusCode::BAD_REQUEST);
    assert!(transfer::status(&target.db).unwrap().pending_id.is_none());
    assert!(target.schedule(&preview.id, &server_pw).await.status().is_success());
    assert_eq!(target.schedule(&preview.id, &server_pw).await.status(), StatusCode::CONFLICT);
    assert!(!remote.join("media/pic.gif").exists() && target.db.list_people().unwrap().is_empty());
    target.db.create_person("原库记录", None, "同事", "隔离", &[]).unwrap();
    let old_session = auth::issue_session_cookie(&target.db).unwrap();
    target.stop().await;
    {
        let path = remote.join("data.db");
        let db = Db::open(&path).unwrap();
        db.with_conn(|c| { c.execute_batch("CREATE TEMP TRIGGER fail_restore BEFORE INSERT ON main.settings WHEN new.key = 'last_restore_id' BEGIN SELECT RAISE(ABORT, 'fixture interruption'); END;")?; Ok(()) }).unwrap();
        for _ in 0..2 {
            transfer::on_startup(&db, &path, &remote.join("media")).unwrap();
            assert!(transfer::status(&db).unwrap().restore_error.is_some());
            assert_eq!(db.list_people().unwrap()[0].name, "原库记录");
            assert!(db.validate_session(old_session.value()).unwrap() && !remote.join("media/pic.gif").exists());
            assert!(!fs::read_dir(&remote).unwrap().any(|f| f.unwrap().file_name().to_string_lossy().starts_with("bebot-before-restore-")));
        }
    }
    let restored = Instance::start(&remote, &server_pw).await;
    let status = transfer::status(&restored.db).unwrap();
    assert!(status.pending_id.is_none() && status.restore_error.is_none() && !restored.db.validate_session(old_session.value()).unwrap());
    assert_eq!((restored.db.list_people().unwrap()[0].name.as_str(), restored.db.list_messages(&conv.id, 10).unwrap()[0].content.as_str()), ("迁移样本", text));
    let photo = restored.client.get(format!("{}/media/pic.gif", restored.url)).send().await.unwrap().error_for_status().unwrap().bytes().await.unwrap();
    assert_eq!(photo.as_ref(), image);
    let old = crate::db::restore::prepare(&remote.join(status.last_backup.unwrap())).unwrap();
    assert_eq!(old.list_people().unwrap()[0].name, "原库记录");
    assert!(transfer::status(&old).unwrap().pending_id.is_none());
    drop(old);
    restored.db.set_setting("after_restart", "preserve").unwrap();
    restored.stop().await;
    let again = Instance::start(&remote, &server_pw).await;
    assert_eq!(again.db.get_setting("after_restart").unwrap().as_deref(), Some("preserve"));
    again.stop().await;
    source.stop().await;
}

#[tokio::test]
async fn restore_plain_db_auth_cancel_and_reject_changed_upload() {
    let dir = fixture();
    let pw = Uuid::new_v4().to_string();
    let app = Instance::start(&dir.0, &pw).await;
    let anon = Client::builder().no_proxy().build().unwrap();
    let path = format!("{}/system/restore/preview", app.url);
    assert_eq!(anon.post(&path).send().await.unwrap().status(), StatusCode::UNAUTHORIZED);
    assert_eq!(app.client.post(&path).send().await.unwrap().status(), StatusCode::BAD_REQUEST);
    assert_eq!(app.upload(vec![1, 2, 3]).await.status(), StatusCode::BAD_REQUEST);
    let plain = app.client.get(format!("{}/system/backup", app.url)).send().await.unwrap().error_for_status().unwrap().bytes().await.unwrap();
    let preview: RestorePreviewDto = app.upload(plain.to_vec()).await.error_for_status().unwrap().json().await.unwrap();
    assert!(!preview.with_media);
    assert!(app.schedule(&preview.id, &pw).await.status().is_success());
    assert!(app.post("cancel").json(&json!({"id":preview.id})).send().await.unwrap().status().is_success());
    assert!(transfer::status(&app.db).unwrap().pending_id.is_none());
    let next: RestorePreviewDto = app.upload(plain.to_vec()).await.error_for_status().unwrap().json().await.unwrap();
    assert!(app.schedule(&next.id, &pw).await.status().is_success());
    app.db.set_setting("new_data", "do_not_replace").unwrap();
    app.stop().await;
    let staged = dir.0.join(".data.db.bebot-restore").join(&next.id).join("upload.db");
    Db::open_in_memory().unwrap().backup_to_path(&staged).unwrap();
    let after = Instance::start(&dir.0, &pw).await;
    let status = transfer::status(&after.db).unwrap();
    assert!(status.restore_error.is_some() && status.last_backup.is_none());
    assert_eq!(after.db.get_setting("new_data").unwrap().as_deref(), Some("do_not_replace"));
    assert!(after.post("cancel").json(&json!({"id":next.id})).send().await.unwrap().status().is_success());
    assert!(!staged.exists());
    after.stop().await;
}
