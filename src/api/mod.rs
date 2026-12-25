mod auth;
mod chat;
mod connections;
mod memory;
mod soul;
mod system;
mod transfer;

use std::path::PathBuf;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::{StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use rust_embed::RustEmbed;
use tower_http::trace::TraceLayer;

use crate::auth::FromRefDb;
use crate::channels::ChannelManager;
use crate::core::Brain;
use crate::db::Db;
use crate::log_store::LogStore;

#[derive(RustEmbed)]
#[folder = "web/dist"]
struct WebAssets;

#[derive(Clone)]
pub struct AppState {
    pub db: Db,
    pub db_path: PathBuf,
    pub brain: Brain,
    pub channels: ChannelManager,
    pub media_dir: PathBuf,
    pub log_store: LogStore,
    pub http_client: reqwest::Client,
}

impl FromRefDb<AppState> for Db {
    fn from_ref_db(state: &AppState) -> Db {
        state.db.clone()
    }
}

pub fn build_router(state: AppState) -> Router {
    let api_routes = Router::new()
        // Auth
        .route("/auth/me", get(auth::me))
        .route("/auth/setup", post(auth::setup))
        .route("/auth/login", post(auth::login))
        .route("/auth/logout", post(auth::logout))
        // Connections: Providers & Roles
        .route(
            "/providers",
            get(connections::list_providers).post(connections::create_provider),
        )
        .route(
            "/providers/fetch-models",
            post(connections::fetch_provider_models),
        )
        .route(
            "/providers/match-model",
            post(connections::match_model_metadata),
        )
        .route(
            "/providers/refresh-models-dev",
            post(connections::refresh_models_dev_preset),
        )
        .route(
            "/providers/{id}",
            put(connections::update_provider).delete(connections::delete_provider),
        )
        .route("/providers/{id}/test", post(connections::test_provider))
        .route(
            "/model-roles",
            get(connections::list_model_roles).put(connections::update_model_role),
        )
        // Connections: Channels (multi-account)
        .route(
            "/channels",
            get(connections::list_channels).post(connections::create_channel),
        )
        .route(
            "/channels/{id}",
            put(connections::update_channel).delete(connections::delete_channel),
        )
        .route("/channels/qq/ws", get(connections::qq_reverse_ws))
        .route(
            "/channels/qq/ws/{account_id}",
            get(connections::qq_reverse_ws_for_account),
        )
        // Chat
        .route(
            "/conversations",
            get(chat::list_conversations).post(chat::create_conversation),
        )
        .route("/conversations/delete", post(chat::delete_conversations))
        .route(
            "/conversations/{id}/detail",
            get(chat::get_conversation_detail),
        )
        .route(
            "/conversations/{id}/messages",
            get(chat::list_messages).post(chat::send_message_stream),
        )
        .route("/conversations/{id}/live", get(chat::stream_live_events))
        // Memory & People
        .route(
            "/memory/people",
            get(memory::list_people).post(memory::create_person),
        )
        .route(
            "/memory/people/{id}",
            put(memory::update_person).delete(memory::delete_person),
        )
        .route(
            "/memory/people/{id}/identities",
            post(memory::link_identity),
        )
        .route("/memory/people/{id}/merge", post(memory::merge_people))
        .route(
            "/memory/people/{id}/memories",
            get(memory::list_person_memories).post(memory::create_person_memory),
        )
        .route(
            "/memory/people/{id}/memories/{memory_id}",
            put(memory::update_person_memory).delete(memory::delete_person_memory),
        )
        .route(
            "/memory/people/{id}/identities/{identity_id}",
            delete(memory::unlink_identity),
        )
        .route(
            "/memory/lore",
            get(memory::list_lore).post(memory::create_lore),
        )
        .route(
            "/memory/lore/{id}",
            put(memory::update_lore).delete(memory::delete_lore),
        )
        .route(
            "/memory/episodes",
            get(memory::list_episodes).post(memory::create_episode),
        )
        .route(
            "/memory/episodes/{id}",
            put(memory::update_episode).delete(memory::delete_episode),
        )
        // Soul, Chat Policies, Tools & Routines
        .route("/soul", get(soul::get_soul).put(soul::update_soul))
        .route("/chat-policies", get(soul::get_chat_policies))
        .route(
            "/chat-policies/access",
            put(soul::update_chat_access_config),
        )
        .route(
            "/chat-policies/access/entries",
            post(soul::add_chat_access_entry),
        )
        .route(
            "/chat-policies/access/entries/{id}",
            delete(soul::remove_chat_access_entry),
        )
        .route("/chat-policies/item", put(soul::update_chat_policy))
        .route(
            "/memory-digest",
            get(soul::get_memory_digest_config).put(soul::update_memory_digest_config),
        )
        .route("/memory-digest/run", post(soul::trigger_memory_digest_now))
        .route(
            "/memory-digest/backfill",
            post(soul::backfill_memory_digest),
        )
        .route("/tools", get(soul::list_tools))
        .route("/tools/{name}", put(soul::update_tool))
        .route(
            "/routines",
            get(soul::list_routines).post(soul::create_routine),
        )
        .route(
            "/routines/{id}",
            put(soul::update_routine).delete(soul::delete_routine),
        )
        .route("/routines/{id}/toggle", post(soul::toggle_routine))
        .route("/routines/{id}/run", post(soul::run_routine_now))
        // Media: uploads (chat image attachments) and generated/inbound media files
        .route(
            "/media/upload",
            post(chat::upload_image).layer(DefaultBodyLimit::max(16 * 1024 * 1024)),
        )
        .route("/media/{filename}", get(soul::get_media))
        // System (Phase 4 / M3)
        .route("/system/status", get(system::get_status))
        .route("/system/update/check", get(system::check_update))
        .route("/system/update/apply", post(system::apply_update))
        .merge(transfer::routes())
        .route("/system/password", post(system::change_password));

    Router::new()
        .nest("/api", api_routes)
        .fallback(serve_embedded_spa)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

async fn serve_embedded_spa(uri: Uri) -> Response {
    let path = uri.path().trim_start_matches('/');
    // Unknown `/api` paths must answer as an API, not as the SPA shell: the panel expects JSON
    // errors and a silent HTML page only surfaces as a parse failure.
    if path == "api" || path.starts_with("api/") {
        return (
            StatusCode::NOT_FOUND,
            [(header::CONTENT_TYPE, "application/json")],
            serde_json::json!({ "error": "接口不存在" }).to_string(),
        )
            .into_response();
    }

    let asset_path = if path.is_empty() { "index.html" } else { path };

    if let Some(content) = WebAssets::get(asset_path) {
        let mime = mime_guess::from_path(asset_path).first_or_octet_stream();
        return ([(header::CONTENT_TYPE, mime.as_ref())], content.data).into_response();
    }

    // SPA fallback to index.html
    if let Some(index) = WebAssets::get("index.html") {
        return (
            [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
            index.data,
        )
            .into_response();
    }

    (StatusCode::NOT_FOUND, "BeBot frontend bundle not found").into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Boots the same nest + fallback shape `build_router` uses, so the test covers both the
    /// `/api` root and deeper unknown paths arriving at the JSON 404.
    #[tokio::test]
    async fn unknown_api_paths_answer_with_json_404() {
        let app = Router::new()
            .nest(
                "/api",
                Router::new().route("/auth/me", get(|| async { "ok" })),
            )
            .fallback(serve_embedded_spa);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind test listener");
        let addr = listener.local_addr().expect("listener address");
        let server = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve router");
        });

        let client = reqwest::Client::new();
        for path in ["/api", "/api/nope", "/api/conversations/nope/messages"] {
            let response = client
                .get(format!("http://{addr}{path}"))
                .send()
                .await
                .expect("request");
            assert_eq!(response.status().as_u16(), 404, "status for {path}");
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_string();
            assert_eq!(content_type, "application/json", "content type for {path}");
            let payload: serde_json::Value = response.json().await.expect("json body");
            assert_eq!(payload["error"], "接口不存在", "body for {path}");
        }

        // A known API route and a non-API path keep their own answers.
        let known = client
            .get(format!("http://{addr}/api/auth/me"))
            .send()
            .await
            .expect("request");
        assert_eq!(known.status().as_u16(), 200);
        let spa = client
            .get(format!("http://{addr}/settings"))
            .send()
            .await
            .expect("request");
        let spa_type = spa
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert_ne!(spa_type, "application/json");

        server.abort();
    }
}
