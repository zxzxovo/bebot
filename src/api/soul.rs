use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::AppState;
use crate::auth::AuthSession;
use crate::core::routine::{RoutineTrigger, execute_and_deliver_routine};
use crate::core::tool::{list_tool_settings, update_tool_setting};
use crate::error::{AppError, AppResult};
use crate::types::{
    AddChatAccessEntryRequest, BackfillMemoryDigestRequest, BackfillMemoryDigestResponse,
    ChatMessageDto, ChatPolicyDto, ChatPolicyOverviewDto, MemoryDigestConfigDto, RoutineDto,
    SoulConfigDto, ToolSettingDto, TriggerMemoryDigestResponse, UpdateChatAccessConfigRequest,
    UpdateChatPolicyRequest, UpdateSoulConfigRequest, UpdateToolSettingRequest,
    UpsertRoutineRequest,
};

// ── Soul Config ──────────────────────────────────────────────────────────────

pub async fn get_soul(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<SoulConfigDto>> {
    Ok(Json(state.db.get_soul_config()?))
}

pub async fn update_soul(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpdateSoulConfigRequest>,
) -> AppResult<Json<SoulConfigDto>> {
    Ok(Json(state.db.update_soul_config(&req)?))
}

// ── Chat Policies & Access Control ───────────────────────────────────────────

pub async fn get_chat_policies(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<ChatPolicyOverviewDto>> {
    Ok(Json(state.db.get_chat_policy_overview()?))
}

pub async fn update_chat_access_config(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpdateChatAccessConfigRequest>,
) -> AppResult<Json<ChatPolicyOverviewDto>> {
    Ok(Json(state.db.update_chat_access_config(&req)?))
}

pub async fn add_chat_access_entry(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<AddChatAccessEntryRequest>,
) -> AppResult<Json<ChatPolicyOverviewDto>> {
    Ok(Json(state.db.add_chat_access_entry(&req)?))
}

pub async fn remove_chat_access_entry(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<ChatPolicyOverviewDto>> {
    Ok(Json(state.db.remove_chat_access_entry(&id)?))
}

pub async fn update_chat_policy(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpdateChatPolicyRequest>,
) -> AppResult<Json<ChatPolicyDto>> {
    Ok(Json(state.db.update_chat_policy(&req)?))
}

// ── Memory Digest Schedule ───────────────────────────────────────────────────

pub async fn get_memory_digest_config(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<MemoryDigestConfigDto>> {
    Ok(Json(state.db.get_memory_digest_config()?))
}

pub async fn update_memory_digest_config(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<MemoryDigestConfigDto>,
) -> AppResult<Json<MemoryDigestConfigDto>> {
    Ok(Json(state.db.update_memory_digest_config(&req)?))
}

pub async fn trigger_memory_digest_now(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<TriggerMemoryDigestResponse>> {
    Ok(Json(state.brain.digest().trigger_manual_all()?))
}

pub async fn backfill_memory_digest(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<BackfillMemoryDigestRequest>,
) -> AppResult<Json<BackfillMemoryDigestResponse>> {
    let response = state
        .brain
        .digest()
        .backfill_range(&req.conversation_id, &req.from, req.to.as_deref())
        .await?;
    Ok(Json(response))
}

// ── Tool Settings ────────────────────────────────────────────────────────────

pub async fn list_tools(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<ToolSettingDto>>> {
    Ok(Json(list_tool_settings(&state.db, state.brain.tools())?))
}

pub async fn update_tool(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(name): Path<String>,
    payload: Result<Json<UpdateToolSettingRequest>, JsonRejection>,
) -> AppResult<Json<Vec<ToolSettingDto>>> {
    let Json(req) = payload.map_err(|_| AppError::BadRequest("工具配置格式无效".into()))?;
    Ok(Json(update_tool_setting(
        &state.db,
        state.brain.tools(),
        &name,
        &req,
    )?))
}

// ── Routines ─────────────────────────────────────────────────────────────────

pub async fn list_routines(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<RoutineDto>>> {
    let list = state
        .db
        .list_routines()?
        .into_iter()
        .map(|r| r.to_dto())
        .collect();
    Ok(Json(list))
}

pub async fn create_routine(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpsertRoutineRequest>,
) -> AppResult<Json<RoutineDto>> {
    let created = state.db.create_routine(&req)?;
    Ok(Json(created.to_dto()))
}

pub async fn update_routine(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertRoutineRequest>,
) -> AppResult<Json<RoutineDto>> {
    let updated = state.db.update_routine(&id, &req)?;
    Ok(Json(updated.to_dto()))
}

#[derive(Deserialize)]
pub struct ToggleRoutineRequest {
    pub enabled: bool,
}

pub async fn toggle_routine(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<ToggleRoutineRequest>,
) -> AppResult<Json<RoutineDto>> {
    let updated = state.db.toggle_routine(&id, req.enabled)?;
    Ok(Json(updated.to_dto()))
}

pub async fn delete_routine(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<Value>> {
    state.db.delete_routine(&id)?;
    Ok(Json(json!({ "ok": true })))
}

/// "立即试跑": a manual trial run. It really generates and sends to the target conversation,
/// but it consumes no plan period — a one-shot routine still fires at its original time, and
/// `enabled`, `next_run_at`, `last_run_at`, `last_status` and `last_error` stay untouched.
/// The returned message carries the real delivery result for an external conversation.
pub async fn run_routine_now(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<ChatMessageDto>> {
    let routine = state
        .db
        .get_routine(&id)?
        .ok_or_else(|| AppError::NotFound("未找到该定时任务".to_string()))?;
    let msg = execute_and_deliver_routine(
        &state.db,
        &state.brain,
        &state.channels,
        &routine,
        RoutineTrigger::Manual,
    )
    .await?;
    Ok(Json(msg))
}

// ── Generated Media Serving ──────────────────────────────────────────────────

pub async fn get_media(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(filename): Path<String>,
) -> AppResult<Response> {
    if filename.is_empty()
        || filename.contains("..")
        || filename.contains('/')
        || filename.contains('\\')
    {
        return Err(AppError::BadRequest("无效的文件名".to_string()));
    }
    let path = state.media_dir.join(&filename);
    let bytes = tokio::fs::read(&path)
        .await
        .map_err(|_| AppError::NotFound("未找到该媒体文件".to_string()))?;
    let mime = mime_guess::from_path(&path).first_or_octet_stream();
    Ok((
        [
            (header::CONTENT_TYPE, mime.as_ref().to_string()),
            (header::CACHE_CONTROL, "private, max-age=86400".to_string()),
        ],
        bytes,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    use crate::channels::ChannelManager;
    use crate::core::Brain;
    use crate::core::media::MediaStore;
    use crate::db::Db;

    fn state_with_tools() -> AppState {
        let db = Db::open_in_memory().unwrap();
        let llm = std::sync::Arc::new(crate::llm::HttpLlmGateway::new(db.clone()));
        let media_dir = std::env::temp_dir().join(format!(
            "bebot-api-tools-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let media = MediaStore::new(media_dir);
        let registry = crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        let brain = Brain::new(db.clone(), llm.clone(), registry, media);
        AppState {
            db: db.clone(),
            db_path: PathBuf::new(),
            channels: ChannelManager::new(db.clone(), brain.clone()),
            brain,
            media_dir: PathBuf::new(),
            log_store: crate::log_store::LogStore::new(),
            http_client: llm.http_client().clone(),
        }
    }

    #[tokio::test]
    async fn search_settings_hide_secrets_and_only_clear_on_null() {
        let state = state_with_tools();
        let update = |body: &str| {
            update_tool(
                AuthSession,
                State(state.clone()),
                Path("web_search".into()),
                Json::from_bytes(body.as_bytes()),
            )
        };
        let configured = update(r#"{"config":{"provider":"tavily","tavily_api_key":"fixture-tavily","brave_api_key":"fixture-brave","proxy_url":"http://fixture-user:fixture-pass@127.0.0.1:1","endpoint":"http://127.0.0.1:2"}}"#).await.unwrap();
        let switched = update(r#"{"config":{"provider":"brave","tavily_api_key":"  "}}"#)
            .await
            .unwrap();
        let cleared = update(r#"{"config":{"tavily_api_key":null}}"#)
            .await
            .unwrap();
        let listed = list_tools(AuthSession, State(state.clone())).await.unwrap();
        for (Json(rows), tavily_set) in [
            (configured, true),
            (switched, true),
            (cleared, false),
            (listed, false),
        ] {
            let json = serde_json::to_string(&rows).unwrap();
            assert!(!json.contains("fixture-"));
            let row = rows.iter().find(|row| row.name == "web_search").unwrap();
            for (key, is_set) in [
                ("tavily_api_key", tavily_set),
                ("brave_api_key", true),
                ("proxy_url", true),
            ] {
                let field = row.config.iter().find(|f| f.key == key).unwrap();
                assert_eq!(field.is_set, is_set);
                assert!(field.value.is_empty() && field.default_value.is_empty());
            }
        }
        let stored = state.db.get_tool_config("web_search").unwrap();
        assert_eq!(stored["provider"], "brave");
        assert_eq!(stored["tavily_api_key"], "");
        assert_eq!(stored["brave_api_key"], "fixture-brave");
        assert_eq!(
            stored["proxy_url"],
            "http://fixture-user:fixture-pass@127.0.0.1:1"
        );
        assert_eq!(stored["endpoint"], "http://127.0.0.1:2");

        for body in [
            r#"{"config":{"endpoint":"https://fixture-user:fixture-pass@localhost/search"}}"#,
            r#"{"config":{"endpoint":"https://localhost/search?api_key=fixture-brave"}}"#,
            r#"{"config":{"provider":"fixture-brave"}}"#,
            r#"{"config":{"fixture-brave":"invalid"}}"#,
            r#"{"enabled":"fixture-brave"}"#,
            r#"{"enabled":false,"config":{"default_max_results":"7","proxy_url":"http://fixture-user:fixture-pass@localhost/path"}}"#,
        ] {
            let err = update(body).await.unwrap_err();
            assert!(matches!(err, AppError::BadRequest(_)));
            assert!(!err.to_string().contains("fixture-"));
        }
        let specs = state.brain.tools().enabled_specs(&state.db);
        let search = specs.iter().find(|s| s.name == "web_search").unwrap();
        assert!(
            !search.description.contains("fixture-")
                && !search.parameters.to_string().contains("fixture-")
        );
        assert_eq!(state.db.get_tool_config("web_search").unwrap(), stored);
        let Json(rows) = list_tools(AuthSession, State(state.clone())).await.unwrap();
        assert!(rows.iter().find(|row| row.name == "web_search").unwrap().enabled);
    }

    #[tokio::test]
    async fn search_availability_tracks_required_fields_without_changing_the_switch() {
        let state = state_with_tools();
        let update = |body: &'static str| {
            update_tool(
                AuthSession,
                State(state.clone()),
                Path("web_search".into()),
                Json::from_bytes(body.as_bytes()),
            )
        };
        for (body, enabled, available, hint) in [
            (r#"{"enabled":false,"config":{"provider":"tavily"}}"#, false, false, Some("请先配置 Tavily API 密钥")),
            (r#"{"enabled":true,"config":{"tavily_api_key":"fixture-tavily"}}"#, true, true, None),
            (r#"{"config":{"tavily_api_key":" "}}"#, true, true, None),
            (r#"{"config":{"tavily_api_key":null}}"#, true, false, Some("请先配置 Tavily API 密钥")),
            (r#"{"config":{"provider":"searxng"}}"#, true, false, Some("请先配置 SearXNG 地址")),
            (r#"{"config":{"endpoint":"https://search.example.test"}}"#, true, true, None),
            (r#"{"config":{"endpoint":""}}"#, true, false, Some("请先配置 SearXNG 地址")),
        ] {
            let Json(rows) = update(body).await.unwrap();
            let row = rows.iter().find(|row| row.name == "web_search").unwrap();
            assert_eq!((row.enabled, row.available, row.hint.as_deref()), (enabled, available, hint));
            assert!(!serde_json::to_string(row).unwrap().contains("fixture-tavily"));
            let specs = state.brain.tools().enabled_specs(&state.db);
            assert_eq!(specs.iter().any(|spec| spec.name == "web_search"), enabled && available);
        }
    }

    #[tokio::test]
    async fn tool_endpoints_expose_and_update_declared_config() {
        let state = state_with_tools();

        let Json(rows) = list_tools(AuthSession, State(state.clone())).await.unwrap();
        let image = rows.iter().find(|r| r.name == "generate_image").unwrap();
        let keys: Vec<&str> = image.config.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["default_size", "reply_to_original"]);
        assert_eq!(
            image
                .config
                .iter()
                .map(|f| f.value.as_str())
                .collect::<Vec<_>>(),
            ["1024x1024", "true"]
        );
        // Tools without declared defaults carry an empty config list.
        let memory = rows.iter().find(|r| r.name == "memory_ops").unwrap();
        assert!(memory.config.is_empty());
        let search = rows.iter().find(|r| r.name == "web_search").unwrap();
        assert_eq!(search.config.len(), 6);
        assert_eq!(search.config.iter().find(|f| f.key == "default_max_results").unwrap().value, "5");
        let provider = search.config.iter().find(|f| f.key == "provider").unwrap();
        assert_eq!(provider.value, "free");
        assert_eq!(provider.options.iter().map(|o| o.value.as_str()).collect::<Vec<_>>(), ["free", "tavily", "brave", "searxng"]);

        let Json(rows) = update_tool(
            AuthSession,
            State(state.clone()),
            Path("generate_image".to_string()),
            Json::from_bytes(br#"{"config":{"default_size":"1792x1024"}}"#),
        )
        .await
        .unwrap();
        let size = rows
            .iter()
            .find(|r| r.name == "generate_image")
            .unwrap()
            .config
            .iter()
            .find(|f| f.key == "default_size")
            .unwrap()
            .clone();
        assert_eq!(size.value, "1792x1024");

        // Toggling a switch still works and leaves stored config alone.
        let Json(rows) = update_tool(
            AuthSession,
            State(state.clone()),
            Path("web_search".to_string()),
            Json::from_bytes(br#"{"enabled":false}"#),
        )
        .await
        .unwrap();
        assert!(!rows.iter().find(|r| r.name == "web_search").unwrap().enabled);

        let err = update_tool(
            AuthSession,
            State(state.clone()),
            Path("generate_image".to_string()),
            Json::from_bytes(br#"{"config":{"retries":"9"}}"#),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));

        // The model-facing spec carries the configured default and skips disabled tools.
        let specs = state.brain.tools().enabled_specs(&state.db);
        let image_spec = specs.iter().find(|s| s.name == "generate_image").unwrap();
        assert!(image_spec.description.contains("1792x1024"));
        assert!(image_spec.parameters["properties"].get("retries").is_none());
        assert!(image_spec.description.contains("以用户的要求为准"));
        assert!(!specs.iter().any(|s| s.name == "web_search"));
    }
}
