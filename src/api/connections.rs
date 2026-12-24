use axum::Json;
use axum::extract::{Path, Query, State, WebSocketUpgrade};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::api::AppState;
use crate::auth::AuthSession;
use crate::channels::qq;
use crate::error::{AppError, AppResult};
use crate::llm::models_dev;
use crate::types::{
    ChannelDto, CreateChannelRequest, FetchProviderModelsRequest, FetchProviderModelsResponse,
    MatchModelRequest, ModelConfigDto, ModelRoleDto, ProviderDto, ProviderTestResponse,
    UpdateChannelRequest, UpdateModelRoleRequest, UpsertProviderRequest,
};

pub async fn list_providers(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<ProviderDto>>> {
    let list = state
        .db
        .list_providers()?
        .into_iter()
        .map(|p| p.to_dto())
        .collect();
    Ok(Json(list))
}

pub async fn create_provider(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpsertProviderRequest>,
) -> AppResult<Json<ProviderDto>> {
    validate_provider_req(&req, true)?;
    let api_key = req.api_key.as_deref().unwrap_or_default().trim();
    let created = state.db.create_provider(
        req.name.trim(),
        req.protocol,
        req.base_url.trim(),
        api_key,
        &req.model_configs,
    )?;
    Ok(Json(created.to_dto()))
}

pub async fn update_provider(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpsertProviderRequest>,
) -> AppResult<Json<ProviderDto>> {
    validate_provider_req(&req, false)?;
    let updated = state.db.update_provider(
        &id,
        req.name.trim(),
        req.protocol,
        req.base_url.trim(),
        req.api_key.as_deref(),
        &req.model_configs,
    )?;
    Ok(Json(updated.to_dto()))
}

pub async fn fetch_provider_models(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<FetchProviderModelsRequest>,
) -> AppResult<Json<FetchProviderModelsResponse>> {
    let base_url = req.base_url.trim();
    if base_url.is_empty() {
        return Err(AppError::BadRequest("请先填写 Base URL".to_string()));
    }

    let api_key = match req
        .api_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(k) => k.to_string(),
        None => {
            if let Some(pid) = req.provider_id.as_deref().filter(|s| !s.is_empty()) {
                state
                    .db
                    .get_provider(pid)?
                    .map(|p| p.api_key)
                    .unwrap_or_default()
            } else {
                String::new()
            }
        }
    };

    let res = models_dev::fetch_and_match_models(
        &state.http_client,
        &state.db,
        req.protocol,
        base_url,
        &api_key,
    )
    .await?;
    Ok(Json(res))
}

pub async fn match_model_metadata(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<MatchModelRequest>,
) -> AppResult<Json<ModelConfigDto>> {
    let dto = models_dev::match_single_model(&state.http_client, &state.db, &req.model_id).await;
    Ok(Json(dto))
}

pub async fn refresh_models_dev_preset(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<serde_json::Value>> {
    let count = models_dev::refresh_local_preset(&state.http_client, &state.db).await?;
    Ok(Json(serde_json::json!({
        "ok": true,
        "count": count,
        "message": format!("已更新本地 models.dev 预设，共收录 {count} 条模型规格")
    })))
}

pub async fn delete_provider(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    state.db.delete_provider(&id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn test_provider(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<ProviderTestResponse>> {
    let provider = state
        .db
        .get_provider(&id)?
        .ok_or_else(|| AppError::NotFound("未找到该模型提供商".to_string()))?;

    match state.brain.llm().test_provider(&provider).await {
        Ok(msg) => {
            state.db.set_provider_status(&id, "connected")?;
            Ok(Json(ProviderTestResponse {
                ok: true,
                message: msg,
            }))
        }
        Err(err) => {
            state.db.set_provider_status(&id, "unverified")?;
            Ok(Json(ProviderTestResponse {
                ok: false,
                message: err.to_string(),
            }))
        }
    }
}

pub async fn list_model_roles(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<ModelRoleDto>>> {
    Ok(Json(state.db.list_model_roles()?))
}

pub async fn update_model_role(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UpdateModelRoleRequest>,
) -> AppResult<Json<Vec<ModelRoleDto>>> {
    let updated = state.db.update_model_role_with_policy(
        req.role,
        req.provider_id.as_deref(),
        req.model.as_deref(),
        req.policy.as_ref(),
    )?;
    Ok(Json(updated))
}

pub async fn list_channels(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<ChannelDto>>> {
    let list = state
        .db
        .list_channels()?
        .into_iter()
        .map(|c| c.to_dto())
        .collect();
    Ok(Json(list))
}

pub async fn create_channel(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<CreateChannelRequest>,
) -> AppResult<Json<ChannelDto>> {
    let created = state.channels.create_channel(&req).await?;
    Ok(Json(created.to_dto()))
}

pub async fn update_channel(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(req): Json<UpdateChannelRequest>,
) -> AppResult<Json<ChannelDto>> {
    let updated = state.channels.update_channel(&id, &req).await?;
    Ok(Json(updated.to_dto()))
}

pub async fn delete_channel(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    state.channels.delete_channel(&id).await?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

#[derive(Deserialize)]
pub struct ReverseWsQuery {
    pub access_token: Option<String>,
}

/// Reverse OneBot 11 WebSocket endpoint for NapCat (`GET /api/channels/qq/ws`).
pub async fn qq_reverse_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(query): Query<ReverseWsQuery>,
) -> Response {
    handle_qq_reverse_ws_upgrade(ws, state, None, headers, query).await
}

/// Account-scoped Reverse OneBot 11 WebSocket endpoint (`GET /api/channels/qq/ws/{account_id}`).
pub async fn qq_reverse_ws_for_account(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    Path(account_id): Path<String>,
    headers: HeaderMap,
    Query(query): Query<ReverseWsQuery>,
) -> Response {
    handle_qq_reverse_ws_upgrade(ws, state, Some(account_id), headers, query).await
}

async fn handle_qq_reverse_ws_upgrade(
    ws: WebSocketUpgrade,
    state: AppState,
    account_id: Option<String>,
    headers: HeaderMap,
    query: ReverseWsQuery,
) -> Response {
    let mut authorization = headers.get_all(axum::http::header::AUTHORIZATION).iter();
    let provided = match authorization.next() {
        None => query.access_token.as_deref(),
        Some(value) if authorization.next().is_none() => match value.to_str() {
            Ok(header) => Some(header.strip_prefix("Bearer ").unwrap_or(header)),
            Err(_) => return qq_reverse_ws_unauthorized(),
        },
        Some(_) => return qq_reverse_ws_unauthorized(),
    };
    let Some((resolved_id, hub, connection)) = state
        .channels
        .authorize_qq_reverse_connection(account_id.as_deref(), provided)
        .await
    else {
        return qq_reverse_ws_unauthorized();
    };
    let db = state.db.clone();
    let brain = state.brain.clone();
    ws.on_upgrade(move |socket| {
        qq::handle_reverse_ws(resolved_id, socket, hub, db, brain, connection)
    })
}

fn qq_reverse_ws_unauthorized() -> Response {
    (
        StatusCode::UNAUTHORIZED,
        "QQ 渠道账号未启用、Access Token 校验失败或匹配了多个账号",
    )
        .into_response()
}

fn validate_provider_req(req: &UpsertProviderRequest, _is_create: bool) -> AppResult<()> {
    if req.name.trim().is_empty() {
        return Err(AppError::BadRequest("请填写提供商名称".to_string()));
    }
    if req.base_url.trim().is_empty() {
        return Err(AppError::BadRequest("请填写 Base URL".to_string()));
    }
    if req.model_configs.is_empty() {
        return Err(AppError::BadRequest("请至少配置一个可用模型".to_string()));
    }
    crate::db::validate_model_configs(&req.model_configs)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::{ChannelManager, tests::test_db_and_brain};
    use crate::core::channel::OutboundMessage;
    use crate::types::{ChannelKind, DeliveryStatus};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::{Value, json};
    use tokio_tungstenite::{
        connect_async,
        tungstenite::{Error, Message, client::IntoClientRequest},
    };

    #[tokio::test]
    async fn qq_reverse_ws_routes_exact_credentials_and_rejects_ambiguity() {
        let (db, brain) = test_db_and_brain();
        let channels = ChannelManager::new(db.clone(), brain.clone());
        let a = db
            .create_channel(ChannelKind::Qq, "A", true, "", None, None)
            .unwrap();
        let b = db
            .create_channel(ChannelKind::Qq, "B", true, "", Some("token-b"), None)
            .unwrap();
        let state = AppState {
            db,
            db_path: Default::default(),
            brain,
            channels: channels.clone(),
            media_dir: Default::default(),
            log_store: crate::log_store::LogStore::new(),
            http_client: reqwest::Client::new(),
        };
        let app = axum::Router::new()
            .route("/ws", axum::routing::get(qq_reverse_ws))
            .route("/ws/{id}", axum::routing::get(qq_reverse_ws_for_account))
            .with_state(state);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/ws", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let rejected = |url: String| async move {
                assert!(
                    matches!(connect_async(&url).await, Err(Error::Http(r)) if r.status() == 401)
                );
            };
            rejected(format!("{url}?access_token=unknown")).await;
            rejected(format!("{url}?access_token=token-b%20")).await;
            rejected(format!("{url}/{}", b.id)).await;
            rejected(format!("{url}/missing?access_token=token-b")).await;

            let mut request = url.as_str().into_client_request().unwrap();
            request
                .headers_mut()
                .insert("Authorization", "Bearer token-b".parse().unwrap());
            let (mut socket_b, _) = connect_async(request).await.unwrap();
            let login: Value =
                serde_json::from_str(socket_b.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert_eq!(login["action"], "get_login_info");
            let msg = || OutboundMessage {
                external_chat_id: "group:56".into(),
                reply_to_message_id: None,
                content: "sent through B".into(),
                media_paths: Vec::new(),
                mentions: Vec::new(),
            };
            assert_eq!(
                channels
                    .send_external(ChannelKind::Qq, Some(&a.id), msg())
                    .await
                    .status,
                DeliveryStatus::Failed
            );
            let send_b = async {
                channels
                    .send_external(ChannelKind::Qq, Some(&b.id), msg())
                    .await
            };
            let receipt_b = async {
                let send: Value = serde_json::from_str(
                    socket_b.next().await.unwrap().unwrap().to_text().unwrap(),
                )
                .unwrap();
                assert_eq!(send["action"], "send_group_msg");
                assert_eq!(send["params"]["group_id"], 56);
                assert_eq!(
                    send["params"]["message"][0]["data"]["text"],
                    "sent through B"
                );
                socket_b
                    .send(Message::Text(
                        json!({"echo": send["echo"], "status": "ok", "data": {"message_id": 71}})
                            .to_string()
                            .into(),
                    ))
                    .await
                    .unwrap();
            };
            let (delivery, ()) = tokio::join!(send_b, receipt_b);
            assert_eq!(delivery.status, DeliveryStatus::Sent);
            assert_eq!(delivery.platform_message_id.as_deref(), Some("71"));

            let (mut socket_a, _) = connect_async(&url).await.unwrap();
            let login: Value =
                serde_json::from_str(socket_a.next().await.unwrap().unwrap().to_text().unwrap())
                    .unwrap();
            assert_eq!(login["action"], "get_login_info");
            let edit = |value| serde_json::from_value(value).unwrap();
            channels
                .update_channel(&a.id, &edit(json!({"secondaryValue": "token-b"})))
                .await
                .unwrap();
            rejected(format!("{url}?access_token=token-b")).await;
            assert!(
                connect_async(format!("{url}/{}?access_token=token-b", a.id))
                    .await
                    .is_ok()
            );
            channels
                .update_channel(&a.id, &edit(json!({"secondaryValue": ""})))
                .await
                .unwrap();
            channels
                .update_channel(&b.id, &edit(json!({"secondaryValue": ""})))
                .await
                .unwrap();
            rejected(url.clone()).await;
            assert!(connect_async(format!("{url}/{}", b.id)).await.is_ok());
        })
        .await
        .unwrap();
        server.abort();
    }
}
