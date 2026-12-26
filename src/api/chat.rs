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

fn sse_json(name: &'static str, value: &impl serde::Serialize) -> Option<Event> {
    serde_json::to_string(value).ok().map(|d| Event::default().event(name).data(d))
}

pub async fn list_conversations(_a: AuthSession, State(s): State<AppState>) -> AppResult<Json<Vec<ConversationDto>>> {
    Ok(Json(s.db.list_conversations()?.into_iter().map(|c| c.to_dto()).collect()))
}

pub async fn create_conversation(_a: AuthSession, State(s): State<AppState>, Json(req): Json<CreateConversationRequest>) -> AppResult<Json<ConversationDto>> {
    Ok(Json(s.db.create_web_conversation(req.title.as_deref())?.to_dto()))
}

pub async fn get_conversation_detail(
    _a: AuthSession,
    State(s): State<AppState>,
    Path(conversation_id): Path<String>,
) -> AppResult<Json<ConversationDetailDto>> {
    let (conv, created_at, message_count) = s.db.get_conversation_meta(&conversation_id)?
        .ok_or_else(|| AppError::NotFound("未找到该对话".to_string()))?;
    let channel_rec = match conv.channel_account_id.as_deref() {
        Some(acc_id) => s.db.get_channel(acc_id)?,
        None => s.db.get_channel_by_kind(conv.channel)?,
    };
    let (channel_name, channel_status) = match channel_rec {
        Some(ch) => (ch.name, ch.status),
        None => (conv.channel.as_str().to_string(), "disconnected".to_string()),
    };
    let related = s.db.find_related_memory_ids(std::slice::from_ref(&conv.id))?;
    let (channel_fields, channel_note) = s.channels.fetch_conversation_channel_detail(&conv).await;
    let dto = conv.to_dto();
    Ok(Json(ConversationDetailDto {
        id: dto.id, title: dto.title, channel: dto.channel, channel_name, channel_status,
        is_group: dto.is_group, external_id: conv.external_id, participants: dto.participants,
        message_count, created_at, updated_at: dto.updated_at,
        related_people_count: related.person_ids.len() as i32,
        related_lore_count: related.lore_ids.len() as i32,
        related_episodes_count: related.episode_ids.len() as i32,
        channel_fields, channel_note,
    }))
}

pub async fn delete_conversations(_a: AuthSession, State(s): State<AppState>, Json(req): Json<DeleteConversationsRequest>) -> AppResult<Json<DeleteConversationsResponse>> {
    Ok(Json(s.db.delete_conversations(&req.ids, req.delete_related_memory)?))
}

#[derive(serde::Deserialize)]
pub struct MessagePageQuery { before_id: Option<String>, limit: Option<usize> }

pub async fn list_messages(
    _a: AuthSession,
    State(s): State<AppState>,
    Path(conversation_id): Path<String>,
    Query(q): Query<MessagePageQuery>,
) -> AppResult<Json<Vec<ChatMessageDto>>> {
    if s.db.get_conversation(&conversation_id)?.is_none() {
        return Err(AppError::NotFound("未找到该对话".to_string()));
    }
    let limit = q.limit.unwrap_or(100).clamp(1, 100);
    let list = match q.before_id.as_deref() {
        Some(before_id) => s.db.list_messages_before(&conversation_id, before_id, limit),
        None => s.db.list_messages(&conversation_id, limit),
    }?;
    Ok(Json(list))
}

pub async fn stream_live_events(
    _a: AuthSession,
    State(s): State<AppState>,
    Path(conversation_id): Path<String>,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    if s.db.get_conversation(&conversation_id)?.is_none() {
        return Err(AppError::NotFound("未找到该对话".to_string()));
    }
    let live = s.brain.live().clone();
    let mut rx = live.subscribe();
    let initial = live.snapshot(&conversation_id);
    let event_stream = stream! {
        if let Some(ev) = initial.as_ref().and_then(|snap| sse_json("snapshot", snap)) { yield Ok(ev); }
        loop {
            match rx.recv().await {
                Ok(ev) => {
                    if ev.conversation_id() != conversation_id { continue; }
                    let rendered = match ev {
                        LiveReplyEvent::Snapshot(snap) => sse_json("snapshot", &snap),
                        LiveReplyEvent::Delta { run_id, delta, .. } => sse_json("delta", &serde_json::json!({ "runId": run_id, "delta": delta })),
                        LiveReplyEvent::Tool { run_id, tool, .. } => sse_json("tool", &serde_json::json!({ "runId": run_id, "tool": tool })),
                        LiveReplyEvent::Message { message, .. } => sse_json("message", &message),
                        LiveReplyEvent::Done { run_id, message, .. } => sse_json("done", &serde_json::json!({ "runId": run_id, "message": message })),
                        LiveReplyEvent::Error { run_id, error, .. } => sse_json("error", &serde_json::json!({ "runId": run_id, "error": error })),
                        LiveReplyEvent::Cleared { run_id, .. } => sse_json("cleared", &serde_json::json!({ "runId": run_id })),
                    };
                    if let Some(ev) = rendered { yield Ok(ev); }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                    if let Some(ev) = live.snapshot(&conversation_id).as_ref().and_then(|snap| sse_json("snapshot", snap)) {
                        yield Ok(ev);
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
            }
        }
    };
    Ok(Sse::new(event_stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(20))))
}

pub async fn upload_image(_a: AuthSession, State(s): State<AppState>, Json(req): Json<UploadImageRequest>) -> AppResult<Json<AttachmentDto>> {
    let encoded = req.data_base64.split_once("base64,").map(|(_, p)| p).unwrap_or(req.data_base64.as_str()).trim();
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)
        .map_err(|_| AppError::BadRequest("图片数据解析失败".to_string()))?;
    Ok(Json(s.brain.media().save_image(&bytes, Some(&req.mime_type), Some(&req.filename))?))
}

pub async fn send_message_stream(
    _a: AuthSession,
    State(s): State<AppState>,
    Path(conversation_id): Path<String>,
    Json(req): Json<SendMessageRequest>,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let channels = s.channels.clone();
    send_message_stream_with(s, conversation_id, req, move |ch, acc, out| async move {
        channels.send_external(ch, acc.as_deref(), out).await
    })
}

fn resolve_outbound_mentions(
    db: &Db,
    conversation_id: &str,
    channel: ChannelKind,
    content: &str,
    requested: Vec<crate::types::MessageMentionDto>,
) -> AppResult<Vec<OutboundMention>> {
    if channel == ChannelKind::Web { return Ok(Vec::new()); }
    let participants = db.list_conversation_sender_identities(conversation_id)?;
    Ok(requested.into_iter().filter(|m| {
        !m.name.trim().is_empty()
            && !m.handle.trim().is_empty()
            && content.contains(&format!("@{}", m.name))
            && participants.iter().any(|(n, h)| n == &m.name && h == &m.handle)
    }).map(|m| OutboundMention { name: m.name, handle: m.handle }).collect())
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
        return Err(AppError::BadRequest(format!("一条消息最多附带 {MAX_ATTACHMENTS_PER_MESSAGE} 张图片")));
    }
    let attachments: Vec<_> = req.attachments.iter().map(|c| state.brain.media().validate(c)).collect::<AppResult<_>>()?;
    if content.is_empty() && attachments.is_empty() {
        return Err(AppError::BadRequest("消息内容不能为空".to_string()));
    }
    let conv = state.db.get_conversation(&conversation_id)?.ok_or_else(|| AppError::NotFound("未找到该对话".to_string()))?;
    let (reply_quote, reply_external_id) = match req.reply_to_message_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(target_id) => {
            let rec = state.db.get_message_record(&conversation_id, target_id)?
                .ok_or_else(|| AppError::BadRequest("引用的消息不存在或已被删除".to_string()))?;
            (Some(MessageQuoteDto {
                message_id: rec.id,
                sender_name: rec.sender_name,
                snippet: quote_snippet(&rec.content, !rec.attachments.is_empty()),
            }), rec.external_id)
        }
        None => (None, None),
    };
    let mentions = resolve_outbound_mentions(&state.db, &conversation_id, conv.channel, &content, req.mentions)?;
    let AppState { db, brain, .. } = state;
    let conv_id = conversation_id;
    let external = (conv.channel != ChannelKind::Web).then(|| {
        let chat_id = conv.external_id.filter(|s| !s.trim().is_empty())
            .ok_or_else(|| "该平台对话缺少外部会话 ID，无法发送消息。".to_string())?;
        let bot_name = db.get_soul_config().map(|s| s.bot_name).unwrap_or_else(|_| "BeBot".to_string());
        let bot_msg = brain.media().with_validated_attachments(&content, &attachments, |atts| {
            db.append_message_with_attachments(&conv_id, None, "assistant", &bot_name, None, &content, atts, reply_quote.as_ref())
        }).map_err(|e| e.to_string())?;
        let media_paths = bot_msg.attachments.iter()
            .filter_map(|att| brain.media().path_for(att))
            .map(|p| p.to_string_lossy().to_string())
            .collect();
        let outbound = OutboundMessage {
            external_chat_id: chat_id, reply_to_message_id: reply_external_id,
            content: content.clone(), media_paths, mentions,
        };
        Ok(spawn_external_send(db, bot_msg, send(conv.channel, conv.channel_account_id, outbound)))
    });

    let sse_stream = stream! {
        if let Some(external) = external {
            yield Ok(match external {
                Ok(task) => observe_external_send(task).await,
                Err(error) => external_error_event(error),
            });
            return;
        }
        let mut events = brain.run_web_turn(conv_id, "你".to_string(), content, attachments, reply_quote);
        while let Some(ev) = events.next().await {
            match ev {
                BrainStreamEvent::UserMessage(m) => { if let Some(e) = sse_json("user_message", &m) { yield Ok(e); } }
                BrainStreamEvent::ToolStatus(t) => { if let Some(e) = sse_json("tool_call", &t) { yield Ok(e); } }
                BrainStreamEvent::Delta(text) => { if let Some(e) = sse_json("delta", &StreamDeltaEvent { text }) { yield Ok(e); } }
                BrainStreamEvent::Done { message } => { if let Some(e) = sse_json("done", &message) { yield Ok(e); } }
                BrainStreamEvent::Error(error) => { yield Ok(external_error_event(error)); return; }
            }
        }
    };
    Ok(Sse::new(sse_stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)).text("ping")))
}

fn spawn_external_send(
    db: Db,
    mut message: ChatMessageDto,
    send: impl Future<Output = DeliveryOutcome> + Send + 'static,
) -> tokio::task::JoinHandle<Result<(DeliveryOutcome, ChatMessageDto), String>> {
    tokio::spawn(async move {
        let outcome = send.await;
        db.set_message_delivery_status(&message.id, outcome.status, outcome.platform_message_id.as_deref(), outcome.detail.as_deref())
            .map_err(|err| {
                tracing::error!(message_id = %message.id, error = %err, "failed to save external delivery outcome");
                format!("送达结果保存失败：{err}")
            })?;
        message.delivery_status = Some(outcome.status);
        Ok((outcome, message))
    })
}

async fn observe_external_send(task: tokio::task::JoinHandle<Result<(DeliveryOutcome, ChatMessageDto), String>>) -> Event {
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
    let data = serde_json::to_string(&StreamErrorEvent { error }).unwrap_or_else(|_| "{\"error\":\"发送失败\"}".to_string());
    Event::default().event("error").data(data)
}

fn external_send_event(outcome: &DeliveryOutcome, message: &ChatMessageDto) -> (&'static str, String) {
    if outcome.status == DeliveryStatus::Failed {
        let payload = serde_json::to_string(&StreamErrorEvent { error: outcome.error_text() })
            .unwrap_or_else(|_| "{\"error\":\"平台发送失败\"}".to_string());
        return ("error", payload);
    }
    let payload = serde_json::to_string(message).unwrap_or_else(|_| "{\"error\":\"保存消息失败\"}".to_string());
    ("done", payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn reply_message(delivery_status: Option<DeliveryStatus>) -> ChatMessageDto {
        ChatMessageDto {
            id: "msg-1".into(), conversation_id: "conv-1".into(), sender_role: "assistant".into(),
            sender_name: "BeBot".into(), content: "早上好".into(), sent_at: "刚刚".into(),
            memory_refs: Vec::new(), tool_calls: Vec::new(), attachments: Vec::new(),
            reply_to: None, sender_handle: None, delivery_status,
        }
    }

    #[tokio::test]
    async fn deleting_conversation_preserves_media_referenced_by_a_backup() {
        use std::time::SystemTime;
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(None).unwrap();
        let media_dir = std::env::temp_dir().join(format!("bebot-api-media-{}", uuid::Uuid::new_v4()));
        let state = crate::api::test_state(db.clone(), PathBuf::new(), media_dir, false, true);
        let media = state.brain.media().clone();
        let Json(image) = upload_image(
            AuthSession, State(state.clone()),
            Json(UploadImageRequest { filename: "test.png".into(), mime_type: "image/png".into(), data_base64: "YWJj".into() }),
        ).await.unwrap();
        let path = media.path_for(&image).unwrap();
        std::fs::OpenOptions::new().write(true).open(&path).unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3601)).unwrap();
        media.with_validated_attachments("", std::slice::from_ref(&image), |atts| {
            db.append_message_with_attachments(&conv.id, None, "user", "Test", None, "", atts, None)
        }).unwrap();
        let backup_path = media.dir().join("snapshot.db");
        db.backup_to_path(&backup_path).unwrap();

        let Json(result) = delete_conversations(
            AuthSession, State(state),
            Json(DeleteConversationsRequest { ids: vec![conv.id.clone()], delete_related_memory: false }),
        ).await.unwrap();
        assert_eq!(result.deleted_conversations, 1);
        assert_eq!(media.cleanup_orphans(SystemTime::now()).unwrap(), 0);
        assert_eq!(std::fs::read(path).unwrap(), b"abc");
        let restored = Db::open(&backup_path).unwrap();
        assert_eq!(restored.list_messages(&conv.id, 10).unwrap().pop().unwrap().attachments, [image]);
        let dir = media.dir().to_owned();
        drop((media, restored));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[tokio::test]
    async fn external_send_persists_after_browser_drops_sse() {
        use axum::response::IntoResponse;
        use futures_util::FutureExt;

        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Telegram, "synthetic-chat", "测试", false, "小明").unwrap();
        let state = crate::api::test_state(db.clone(), PathBuf::new(), PathBuf::new(), false, false);
        let (started_tx, started_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        let response = send_message_stream_with(
            state, conv.id.clone(),
            SendMessageRequest { content: "测试外发".into(), attachments: Vec::new(), reply_to_message_id: None, mentions: Vec::new() },
            |ch, acc, msg| async move {
                let _ = started_tx.send((ch, acc, msg));
                release_rx.await.unwrap();
                DeliveryOutcome::sent(Some("synthetic-receipt".into()))
            },
        ).unwrap();
        let (ch, acc, out) = tokio::time::timeout(Duration::from_secs(5), started_rx).await
            .expect("delivery must start without polling the SSE response").unwrap();
        assert_eq!((ch, acc.as_deref(), out.external_chat_id.as_str(), out.content.as_str()), (ChannelKind::Telegram, None, "synthetic-chat", "测试外发"));
        let pending = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!((pending.len(), pending[0].delivery_status), (1, Some(DeliveryStatus::Pending)));

        let mut body = response.into_response().into_body().into_data_stream();
        assert!(body.next().now_or_never().is_none());
        drop(body);
        release_tx.send(()).unwrap();

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let msgs = db.list_messages(&conv.id, 10).unwrap();
                assert_eq!((msgs.len(), msgs[0].id.as_str()), (1, pending[0].id.as_str()));
                if msgs[0].delivery_status == Some(DeliveryStatus::Sent) { break; }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("delivery must be persisted after the SSE response is dropped");
        assert_eq!(db.get_message_record(&conv.id, &pending[0].id).unwrap().unwrap().external_id.as_deref(), Some("synthetic-receipt"));
    }

    #[test]
    fn failed_external_send_is_reported_as_error_only() {
        let (event, data) = external_send_event(&DeliveryOutcome::failed("Telegram 拒绝：消息过长"), &reply_message(Some(DeliveryStatus::Failed)));
        assert_eq!(event, "error");
        let p: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(p["error"], "Telegram 拒绝：消息过长");
        assert!(p.get("deliveryStatus").is_none() && p.get("content").is_none());
    }

    #[test]
    fn sent_partial_and_unknown_sends_are_reported_as_done_with_their_status() {
        for (outcome, expected) in [
            (DeliveryOutcome::sent(Some("tg-9".into())), "sent"),
            (DeliveryOutcome::partial(Some("tg-9".into()), "图片发送失败，文本已送达"), "partial"),
            (DeliveryOutcome::unknown("发送超时"), "unknown"),
        ] {
            let (event, data) = external_send_event(&outcome, &reply_message(Some(outcome.status)));
            assert_eq!(event, "done");
            let p: serde_json::Value = serde_json::from_str(&data).unwrap();
            assert_eq!((&p["deliveryStatus"], &p["id"], p.get("error").is_none()), (&serde_json::json!(expected), &serde_json::json!("msg-1"), true));
        }
    }

    #[test]
    fn outbound_mention_uses_the_selected_handle_and_rejects_stale_candidates() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Qq, "group:1", "同名群", true, "阿明").unwrap();
        db.append_message_with_handle(&conv.id, None, "user", "阿明", Some("111"), "发言一").unwrap();
        db.append_message_with_handle(&conv.id, None, "user", "阿明", Some("222"), "发言二").unwrap();
        let mk = |h: &str| crate::types::MessageMentionDto { name: "阿明".into(), handle: h.into() };
        let mentions = resolve_outbound_mentions(&db, &conv.id, ChannelKind::Qq, "@阿明 请看这个", vec![mk("111"), mk("999")]).unwrap();
        assert_eq!(mentions, vec![OutboundMention { name: "阿明".into(), handle: "111".into() }]);
    }

    #[test]
    fn quote_snippet_matches_the_persisted_snapshot_rules() {
        assert_eq!(quote_snippet("周末去爬山吗", false), "周末去爬山吗");
        assert_eq!(quote_snippet("", true), "[图片]");
        assert_eq!(quote_snippet("   ", false), "");
        assert_eq!(quote_snippet(&"啊".repeat(70), false), format!("{}…", "啊".repeat(60)));
    }
}
