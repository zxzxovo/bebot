use std::convert::Infallible;
use std::future::Future;
use std::time::Duration;

use async_stream::stream;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use base64::Engine;
use futures_util::{Stream, StreamExt};

use crate::api::AppState;
use crate::auth::AuthSession;
use crate::core::BrainStreamEvent;
use crate::core::channel::{DeliveryOutcome, OutboundMention, OutboundMessage};
use crate::core::live::LiveReplyEvent;
use crate::core::media::MAX_ATTACHMENTS_PER_MESSAGE;
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::types::{
    AttachmentDto, ChannelKind, ChatMessageDto, ConversationDetailDto, ConversationDto,
    CreateConversationRequest, DeleteConversationsRequest, DeleteConversationsResponse,
    DeliveryStatus, MessageQuoteDto, SendMessageRequest, StreamDeltaEvent, StreamErrorEvent,
    UploadImageRequest, quote_snippet,
};

pub async fn list_conversations(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<Vec<ConversationDto>>> {
    let list = state
        .db
        .list_conversations()?
        .into_iter()
        .map(|c| c.to_dto())
        .collect();
    Ok(Json(list))
}

pub async fn create_conversation(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<CreateConversationRequest>,
) -> AppResult<Json<ConversationDto>> {
    let conv = state.db.create_web_conversation(req.title.as_deref())?;
    Ok(Json(conv.to_dto()))
}

pub async fn get_conversation_detail(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> AppResult<Json<ConversationDetailDto>> {
    let (conv, created_at, message_count) = state
        .db
        .get_conversation_meta(&conversation_id)?
        .ok_or_else(|| AppError::NotFound("未找到该对话".to_string()))?;

    // A conversation that names its account reports that account only; falling back to another
    // account of the same kind would label the conversation with a channel it never used.
    let channel_rec = match conv.channel_account_id.as_deref() {
        Some(acc_id) => state.db.get_channel(acc_id)?,
        None => state.db.get_channel_by_kind(conv.channel)?,
    };
    let (channel_name, channel_status) = match channel_rec {
        Some(ch) => (ch.name, ch.status),
        None => (
            conv.channel.as_str().to_string(),
            "disconnected".to_string(),
        ),
    };

    let related = state
        .db
        .find_related_memory_ids(std::slice::from_ref(&conv.id))?;
    let (channel_fields, channel_note) = state
        .channels
        .fetch_conversation_channel_detail(&conv)
        .await;

    let dto = conv.to_dto();
    Ok(Json(ConversationDetailDto {
        id: dto.id,
        title: dto.title,
        channel: dto.channel,
        channel_name,
        channel_status,
        is_group: dto.is_group,
        external_id: conv.external_id,
        participants: dto.participants,
        message_count,
        created_at,
        updated_at: dto.updated_at,
        related_people_count: related.person_ids.len() as i32,
        related_lore_count: related.lore_ids.len() as i32,
        related_episodes_count: related.episode_ids.len() as i32,
        channel_fields,
        channel_note,
    }))
}

pub async fn delete_conversations(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<DeleteConversationsRequest>,
) -> AppResult<Json<DeleteConversationsResponse>> {
    let res = state
        .db
        .delete_conversations(&req.ids, req.delete_related_memory)?;
    Ok(Json(res))
}

#[derive(serde::Deserialize)]
pub struct MessagePageQuery {
    before_id: Option<String>,
    limit: Option<usize>,
}

pub async fn list_messages(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Query(query): Query<MessagePageQuery>,
) -> AppResult<Json<Vec<ChatMessageDto>>> {
    if state.db.get_conversation(&conversation_id)?.is_none() {
        return Err(AppError::NotFound("未找到该对话".to_string()));
    }
    let limit = query.limit.unwrap_or(100).clamp(1, 100);
    let list = match query.before_id.as_deref() {
        Some(before_id) => state.db.list_messages_before(&conversation_id, before_id, limit),
        None => state.db.list_messages(&conversation_id, limit),
    }?;
    Ok(Json(list))
}

/// Subscribe to real-time inbound messages and live bot thinking/streaming reply events for one
/// conversation (used by the panel when viewing QQ / Telegram chats).
pub async fn stream_live_events(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    if state.db.get_conversation(&conversation_id)?.is_none() {
        return Err(AppError::NotFound("未找到该对话".to_string()));
    }

    let live = state.brain.live().clone();
    // Subscribe before reading the snapshot so no event between them can be missed.
    let mut rx = live.subscribe();
    let initial_snapshot = live.snapshot(&conversation_id);

    let event_stream = stream! {
        if let Some(snapshot) = initial_snapshot
            && let Ok(data) = serde_json::to_string(&snapshot)
        {
            yield Ok(Event::default().event("snapshot").data(data));
        }

        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if ev.conversation_id() != conversation_id {
                        continue;
                    }
                    let rendered = match ev {
                        LiveReplyEvent::Snapshot(s) => serde_json::to_string(&s)
                            .ok()
                            .map(|d| ("snapshot", d)),
                        LiveReplyEvent::Delta { run_id, delta, .. } => serde_json::to_string(
                            &serde_json::json!({ "runId": run_id, "delta": delta }),
                        )
                        .ok()
                        .map(|d| ("delta", d)),
                        LiveReplyEvent::Tool { run_id, tool, .. } => serde_json::to_string(
                            &serde_json::json!({ "runId": run_id, "tool": tool }),
                        )
                        .ok()
                        .map(|d| ("tool", d)),
                        LiveReplyEvent::Message { message, .. } => serde_json::to_string(&message)
                            .ok()
                            .map(|d| ("message", d)),
                        LiveReplyEvent::Done {
                            run_id, message, ..
                        } => serde_json::to_string(
                            &serde_json::json!({ "runId": run_id, "message": message }),
                        )
                        .ok()
                        .map(|d| ("done", d)),
                        LiveReplyEvent::Error { run_id, error, .. } => serde_json::to_string(
                            &serde_json::json!({ "runId": run_id, "error": error }),
                        )
                        .ok()
                        .map(|d| ("error", d)),
                        LiveReplyEvent::Cleared { run_id, .. } => serde_json::to_string(
                            &serde_json::json!({ "runId": run_id }),
                        )
                        .ok()
                        .map(|d| ("cleared", d)),
                    };
                    if let Some((name, data)) = rendered {
                        yield Ok(Event::default().event(name).data(data));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if let Some(snapshot) = live.snapshot(&conversation_id)
                        && let Ok(data) = serde_json::to_string(&snapshot)
                    {
                        yield Ok(Event::default().event("snapshot").data(data));
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };

    Ok(Sse::new(event_stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

pub async fn upload_image(
    _auth: AuthSession,
    State(state): State<AppState>,
    Json(req): Json<UploadImageRequest>,
) -> AppResult<Json<AttachmentDto>> {
    let encoded = req
        .data_base64
        .split_once("base64,")
        .map(|(_, payload)| payload)
        .unwrap_or(req.data_base64.as_str())
        .trim();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .map_err(|_| AppError::BadRequest("图片数据解析失败".to_string()))?;
    let attachment =
        state
            .brain
            .media()
            .save_image(&bytes, Some(&req.mime_type), Some(&req.filename))?;
    Ok(Json(attachment))
}

pub async fn send_message_stream(
    _auth: AuthSession,
    State(state): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(req): Json<SendMessageRequest>,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let channels = state.channels.clone();
    send_message_stream_with(
        state,
        conversation_id,
        req,
        move |channel, account, outbound| async move {
            channels
                .send_external(channel, account.as_deref(), outbound)
                .await
        },
    )
}

fn resolve_outbound_mentions(
    db: &Db,
    conversation_id: &str,
    channel: ChannelKind,
    content: &str,
    requested: Vec<crate::types::MessageMentionDto>,
) -> AppResult<Vec<OutboundMention>> {
    if channel == ChannelKind::Web {
        return Ok(Vec::new());
    }
    let participants = db.list_conversation_sender_identities(conversation_id)?;
    Ok(requested
        .into_iter()
        .filter(|mention| {
            !mention.name.trim().is_empty()
                && !mention.handle.trim().is_empty()
                && content.contains(&format!("@{}", mention.name))
                && participants
                    .iter()
                    .any(|(name, handle)| name == &mention.name && handle == &mention.handle)
        })
        .map(|mention| OutboundMention {
            name: mention.name,
            handle: mention.handle,
        })
        .collect())
}

fn send_message_stream_with<F>(
    state: AppState,
    conversation_id: String,
    req: SendMessageRequest,
    send: impl FnOnce(ChannelKind, Option<String>, OutboundMessage) -> F,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>>
where
    F: Future<Output = DeliveryOutcome> + Send + 'static,
{
    let content = req.content.trim().to_string();
    if req.attachments.len() > MAX_ATTACHMENTS_PER_MESSAGE {
        return Err(AppError::BadRequest(format!(
            "一条消息最多附带 {MAX_ATTACHMENTS_PER_MESSAGE} 张图片"
        )));
    }
    let mut attachments = Vec::with_capacity(req.attachments.len());
    for candidate in &req.attachments {
        attachments.push(state.brain.media().validate(candidate)?);
    }
    if content.is_empty() && attachments.is_empty() {
        return Err(AppError::BadRequest("消息内容不能为空".to_string()));
    }

    let conv = state
        .db
        .get_conversation(&conversation_id)?
        .ok_or_else(|| AppError::NotFound("未找到该对话".to_string()))?;

    // Resolve the quoted message (local snapshot for history/UI + its platform message id).
    let (reply_quote, reply_external_id) = match req
        .reply_to_message_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(target_id) => {
            let record = state
                .db
                .get_message_record(&conversation_id, target_id)?
                .ok_or_else(|| AppError::BadRequest("引用的消息不存在或已被删除".to_string()))?;
            (
                Some(MessageQuoteDto {
                    message_id: record.id,
                    sender_name: record.sender_name,
                    snippet: quote_snippet(&record.content, !record.attachments.is_empty()),
                }),
                record.external_id,
            )
        }
        None => (None, None),
    };

    // `@名字` tokens that match a conversation participant with a platform handle become
    // native mentions (QQ at segment / Telegram mention) when sending to a platform chat.
    let mentions = resolve_outbound_mentions(
        &state.db,
        &conversation_id,
        conv.channel,
        &content,
        req.mentions,
    )?;

    let AppState { db, brain, .. } = state;
    let conv_id = conversation_id;
    let external = (conv.channel != ChannelKind::Web).then(|| {
        let chat_id = conv
            .external_id
            .filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "该平台对话缺少外部会话 ID，无法发送消息。".to_string())?;

        let bot_name = db
            .get_soul_config()
            .map(|s| s.bot_name)
            .unwrap_or_else(|_| "BeBot".to_string());
        let bot_msg = brain
            .media()
            .with_validated_attachments(&content, &attachments, |attachments| {
                db.append_message_with_attachments(
                    &conv_id,
                    None,
                    "assistant",
                    &bot_name,
                    None,
                    &content,
                    attachments,
                    reply_quote.as_ref(),
                )
            })
            .map_err(|err| err.to_string())?;
        let media_paths = bot_msg
            .attachments
            .iter()
            .filter_map(|att| brain.media().path_for(att))
            .map(|path| path.to_string_lossy().to_string())
            .collect();
        let outbound = OutboundMessage {
            external_chat_id: chat_id,
            reply_to_message_id: reply_external_id,
            content: content.clone(),
            media_paths,
            mentions,
        };
        Ok(spawn_external_send(
            db,
            bot_msg,
            send(conv.channel, conv.channel_account_id, outbound),
        ))
    });

    let sse_stream = stream! {
        if let Some(external) = external {
            let event = match external {
                Ok(task) => observe_external_send(task).await,
                Err(error) => external_error_event(error),
            };
            yield Ok(event);
            return;
        }

        // Built-in Web conversation: user chats with BeBot (BeBot replies via LLM).
        let mut events =
            brain.run_web_turn(conv_id, "你".to_string(), content, attachments, reply_quote);

        while let Some(ev) = events.next().await {
            match ev {
                BrainStreamEvent::UserMessage(user_msg) => {
                    if let Ok(json) = serde_json::to_string(&user_msg) {
                        yield Ok(Event::default().event("user_message").data(json));
                    }
                }
                BrainStreamEvent::ToolStatus(tool_ev) => {
                    if let Ok(json) = serde_json::to_string(&tool_ev) {
                        yield Ok(Event::default().event("tool_call").data(json));
                    }
                }
                BrainStreamEvent::Delta(text) => {
                    if let Ok(json) = serde_json::to_string(&StreamDeltaEvent { text }) {
                        yield Ok(Event::default().event("delta").data(json));
                    }
                }
                BrainStreamEvent::Done { message } => {
                    if let Ok(json) = serde_json::to_string(&message) {
                        yield Ok(Event::default().event("done").data(json));
                    }
                }
                BrainStreamEvent::Error(error) => {
                    let payload = serde_json::to_string(&StreamErrorEvent { error })
                        .unwrap_or_else(|_| "{\"error\":\"发送失败\"}".to_string());
                    yield Ok(Event::default().event("error").data(payload));
                    return;
                }
            }
        }
    };

    Ok(Sse::new(sse_stream).keep_alive(
        KeepAlive::new()
            .interval(Duration::from_secs(15))
            .text("ping"),
    ))
}

// Dropping the SSE observer drops the JoinHandle, not the running send.
fn spawn_external_send(
    db: Db,
    mut message: ChatMessageDto,
    send: impl Future<Output = DeliveryOutcome> + Send + 'static,
) -> tokio::task::JoinHandle<Result<(DeliveryOutcome, ChatMessageDto), String>> {
    tokio::spawn(async move {
        let outcome = send.await;
        db.set_message_delivery_status(
            &message.id,
            outcome.status,
            outcome.platform_message_id.as_deref(),
            outcome.detail.as_deref(),
        )
        .map_err(|err| {
            tracing::error!(message_id = %message.id, error = %err, "failed to save external delivery outcome");
            format!("送达结果保存失败：{err}")
        })?;
        message.delivery_status = Some(outcome.status);
        Ok((outcome, message))
    })
}

async fn observe_external_send(
    task: tokio::task::JoinHandle<Result<(DeliveryOutcome, ChatMessageDto), String>>,
) -> Event {
    let error = match task.await {
        Ok(Ok((outcome, message))) => {
            let (event, data) = external_send_event(&outcome, &message);
            return Event::default().event(event).data(data);
        }
        Ok(Err(error)) => error,
        Err(err) => format!("送达结果未能确认：{err}"),
    };
    external_error_event(error)
}

fn external_error_event(error: String) -> Event {
    let data = serde_json::to_string(&StreamErrorEvent { error })
        .unwrap_or_else(|_| "{\"error\":\"发送失败\"}".to_string());
    Event::default().event("error").data(data)
}

/// Terminal SSE event for one finished external send. A `Failed` delivery is reported as
/// `error` with the reason and never as `done`; `Sent` / `Partial` / `Unknown` are reported as
/// `done` carrying the message DTO, whose `deliveryStatus` says which of the three it was.
fn external_send_event(
    outcome: &DeliveryOutcome,
    message: &ChatMessageDto,
) -> (&'static str, String) {
    if outcome.status == DeliveryStatus::Failed {
        let payload = serde_json::to_string(&StreamErrorEvent {
            error: outcome.error_text(),
        })
        .unwrap_or_else(|_| "{\"error\":\"平台发送失败\"}".to_string());
        return ("error", payload);
    }
    let payload = serde_json::to_string(message)
        .unwrap_or_else(|_| "{\"error\":\"保存消息失败\"}".to_string());
    ("done", payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reply_message(delivery_status: Option<DeliveryStatus>) -> ChatMessageDto {
        ChatMessageDto {
            id: "msg-1".to_string(),
            conversation_id: "conv-1".to_string(),
            sender_role: "assistant".to_string(),
            sender_name: "BeBot".to_string(),
            content: "早上好".to_string(),
            sent_at: "刚刚".to_string(),
            memory_refs: Vec::new(),
            tool_calls: Vec::new(),
            attachments: Vec::new(),
            reply_to: None,
            sender_handle: None,
            delivery_status,
        }
    }

    #[tokio::test]
    async fn deleting_conversation_preserves_media_referenced_by_a_backup() {
        use std::time::SystemTime;

        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(None).unwrap();
        let llm = std::sync::Arc::new(crate::llm::HttpLlmGateway::new(db.clone()));
        let media_dir =
            std::env::temp_dir().join(format!("bebot-api-media-{}", uuid::Uuid::new_v4()));
        let media = crate::core::media::MediaStore::open(media_dir.clone(), db.clone());
        let brain = crate::core::Brain::new(
            db.clone(),
            llm.clone(),
            crate::core::tool::ToolRegistry::new(),
            media.clone(),
        );
        let state = AppState {
            db: db.clone(),
            db_path: std::path::PathBuf::new(),
            channels: crate::channels::ChannelManager::new(db.clone(), brain.clone()),
            brain,
            media_dir,
            log_store: crate::log_store::LogStore::new(),
            http_client: llm.http_client().clone(),
        };
        let Json(image) = upload_image(
            AuthSession,
            State(state.clone()),
            Json(UploadImageRequest {
                filename: "test.png".to_string(),
                mime_type: "image/png".to_string(),
                data_base64: "YWJj".to_string(),
            }),
        )
        .await
        .unwrap();
        let path = media.path_for(&image).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3601))
            .unwrap();
        media
            .with_validated_attachments("", std::slice::from_ref(&image), |attachments| {
                db.append_message_with_attachments(
                    &conv.id, None, "user", "Test", None, "", attachments, None,
                )
            })
            .unwrap();
        let backup_path = media.dir().join("snapshot.db");
        db.backup_to_path(&backup_path).unwrap();

        let Json(result) = delete_conversations(
            AuthSession,
            State(state),
            Json(DeleteConversationsRequest {
                ids: vec![conv.id.clone()],
                delete_related_memory: false,
            }),
        )
        .await
        .unwrap();
        assert_eq!(result.deleted_conversations, 1);
        assert_eq!(media.cleanup_orphans(SystemTime::now()).unwrap(), 0);
        assert_eq!(std::fs::read(path).unwrap(), b"abc");
        let restored = Db::open(&backup_path).unwrap();
        let saved = restored.list_messages(&conv.id, 10).unwrap().pop().unwrap();
        assert_eq!(saved.attachments, [image]);
        let dir = media.dir().to_owned();
        drop((media, restored));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn external_send_persists_after_browser_drops_sse() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(
                ChannelKind::Telegram,
                "synthetic-chat",
                "测试",
                false,
                "小明",
            )
            .unwrap();
        let llm = std::sync::Arc::new(crate::llm::HttpLlmGateway::new(db.clone()));
        let brain = crate::core::Brain::new(
            db.clone(),
            llm.clone(),
            crate::core::tool::ToolRegistry::new(),
            crate::core::media::MediaStore::new(std::path::PathBuf::new()),
        );
        let state = AppState {
            db: db.clone(),
            db_path: std::path::PathBuf::new(),
            channels: crate::channels::ChannelManager::new(db.clone(), brain.clone()),
            brain,
            media_dir: std::path::PathBuf::new(),
            log_store: crate::log_store::LogStore::new(),
            http_client: llm.http_client().clone(),
        };
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let response = send_message_stream_with(
            state,
            conv.id.clone(),
            SendMessageRequest {
                content: "测试外发".to_string(),
                attachments: Vec::new(),
                reply_to_message_id: None,
                mentions: Vec::new(),
            },
            |channel, account, message| async move {
                let _ = started_tx.send((channel, account, message));
                release_rx.await.unwrap();
                DeliveryOutcome::sent(Some("synthetic-receipt".to_string()))
            },
        )
        .unwrap();
        let (channel, account, outbound) = tokio::time::timeout(Duration::from_secs(5), started_rx)
            .await
            .expect("delivery must start without polling the SSE response")
            .unwrap();
        assert_eq!(channel, ChannelKind::Telegram);
        assert!(account.is_none());
        assert_eq!(outbound.external_chat_id, "synthetic-chat");
        assert_eq!(outbound.content, "测试外发");
        let pending = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].delivery_status, Some(DeliveryStatus::Pending));
        use axum::response::IntoResponse;
        use futures_util::FutureExt;

        let mut body = response.into_response().into_body().into_data_stream();
        assert!(body.next().now_or_never().is_none());
        drop(body);
        release_tx.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let messages = db.list_messages(&conv.id, 10).unwrap();
                assert_eq!(messages.len(), 1);
                assert_eq!(messages[0].id, pending[0].id);
                if messages[0].delivery_status == Some(DeliveryStatus::Sent) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("delivery must be persisted after the SSE response is dropped");
        let stored = db
            .get_message_record(&conv.id, &pending[0].id)
            .unwrap()
            .unwrap();
        assert_eq!(stored.external_id.as_deref(), Some("synthetic-receipt"));
    }

    #[test]
    fn failed_external_send_is_reported_as_error_only() {
        let message = reply_message(Some(DeliveryStatus::Failed));
        let outcome = DeliveryOutcome::failed("Telegram 拒绝：消息过长");

        let (event, data) = external_send_event(&outcome, &message);

        assert_eq!(event, "error");
        let payload: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(payload["error"], "Telegram 拒绝：消息过长");
        assert!(payload.get("deliveryStatus").is_none());
        assert!(payload.get("content").is_none());
    }

    #[test]
    fn sent_partial_and_unknown_sends_are_reported_as_done_with_their_status() {
        let cases = [
            (DeliveryOutcome::sent(Some("tg-9".to_string())), "sent"),
            (
                DeliveryOutcome::partial(Some("tg-9".to_string()), "图片发送失败，文本已送达"),
                "partial",
            ),
            (DeliveryOutcome::unknown("发送超时"), "unknown"),
        ];

        for (outcome, expected_status) in cases {
            let message = reply_message(Some(outcome.status));

            let (event, data) = external_send_event(&outcome, &message);

            assert_eq!(event, "done");
            let payload: serde_json::Value = serde_json::from_str(&data).unwrap();
            assert_eq!(payload["deliveryStatus"], expected_status);
            assert_eq!(payload["id"], "msg-1");
            assert!(payload.get("error").is_none());
        }
    }

    #[test]
    fn outbound_mention_uses_the_selected_handle_and_rejects_stale_candidates() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(ChannelKind::Qq, "group:1", "同名群", true, "阿明")
            .unwrap();
        db.append_message_with_handle(&conv.id, None, "user", "阿明", Some("111"), "发言一")
            .unwrap();
        db.append_message_with_handle(&conv.id, None, "user", "阿明", Some("222"), "发言二")
            .unwrap();
        let selected = crate::types::MessageMentionDto {
            name: "阿明".to_string(),
            handle: "111".to_string(),
        };
        let stale = crate::types::MessageMentionDto {
            name: "阿明".to_string(),
            handle: "999".to_string(),
        };

        let mentions = resolve_outbound_mentions(
            &db,
            &conv.id,
            ChannelKind::Qq,
            "@阿明 请看这个",
            vec![selected, stale],
        )
        .unwrap();

        assert_eq!(
            mentions,
            vec![OutboundMention {
                name: "阿明".to_string(),
                handle: "111".to_string()
            }]
        );
    }

    #[test]
    fn quote_snippet_matches_the_persisted_snapshot_rules() {
        assert_eq!(quote_snippet("周末去爬山吗", false), "周末去爬山吗");
        assert_eq!(quote_snippet("", true), "[图片]");
        assert_eq!(quote_snippet("   ", false), "");
        let long = "啊".repeat(70);
        assert_eq!(quote_snippet(&long, false), format!("{}…", "啊".repeat(60)));
    }
}
