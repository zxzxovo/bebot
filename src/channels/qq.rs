use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use base64::Engine;
use chrono::{DateTime, Utc};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::channels::{
    ConnectionHandle, ConversationDispatcher, EnqueueError, InstanceGuard, detail_field,
    download_image_bytes, is_http_url, non_empty_trimmed, push_detail, record_delivery,
    strip_local_media_markdown, write_channel_state,
};
use crate::core::Brain;
use crate::core::channel::{
    ChannelAdapter, DeliveryOutcome, InboundMessage, OutboundMention, OutboundMessage,
    OutboundPart, split_mentions,
};
use crate::core::media::{MAX_ATTACHMENTS_PER_MESSAGE, MAX_IMAGE_BYTES};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::types::{ChannelKind, ConversationDetailFieldDto, MessageQuoteDto};

const MAX_RECENT_SENT_IDS: usize = 256;
const PURE_MENTION_PLACEHOLDER: &str = "[@提及]";

#[cfg(not(test))]
const PENDING_GROUP_INFO_TTL: Duration = Duration::from_secs(60);
#[cfg(test)]
const PENDING_GROUP_INFO_TTL: Duration = Duration::from_millis(60);

#[cfg(not(test))]
const SEND_RPC_TIMEOUT_MS: u64 = 8000;
#[cfg(test)]
const SEND_RPC_TIMEOUT_MS: u64 = 150;

fn media_http_client() -> &'static reqwest::Client {
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .timeout(Duration::from_secs(25))
            .build()
            .expect("failed to build QQ media HTTP client")
    })
}

#[derive(Default)]
struct QqRuntimeState {
    tx: Option<mpsc::UnboundedSender<String>>,
    connection_seq: u64,
    current_instance: Option<u64>,
    cancel: Option<CancellationToken>,
    self_id: Option<String>,
    group_names: HashMap<String, String>,
    recent_sent_ids: VecDeque<String>,
    pending_group_info: HashMap<String, Instant>,
    pending_rpc: HashMap<String, oneshot::Sender<Value>>,
}

impl QqRuntimeState {
    fn clear_connection(&mut self) {
        if let Some(cancel) = self.cancel.take() { cancel.cancel(); }
        self.tx = None;
        self.current_instance = None;
        self.self_id = None;
        self.recent_sent_ids.clear();
        self.pending_rpc.clear();
        self.pending_group_info.clear();
        self.group_names.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum RpcError {
    NotSent(String),
    Unresolved(String),
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self { Self::NotSent(m) | Self::Unresolved(m) => f.write_str(m) }
    }
}

/// Shared handle for the currently active OneBot 11 (NapCat) WebSocket session.
#[derive(Clone, Default)]
pub struct QqHub {
    state: Arc<Mutex<QqRuntimeState>>,
    instance: Option<u64>,
}

struct SocketLease {
    hub: QqHub,
    cancel: CancellationToken,
}

impl SocketLease {
    fn close(&self, session: &OneBotSession, note: &str) {
        self.hub.detach_sender(|| {
            write_channel_state(&session.guard, &session.db, &session.account_id, "disconnected", None, Some(note));
        });
    }
}

impl Drop for SocketLease {
    fn drop(&mut self) { self.hub.detach_sender(|| {}); }
}

struct PendingRpc {
    hub: QqHub,
    echo: String,
}

impl Drop for PendingRpc {
    fn drop(&mut self) {
        if let Ok(mut state) = self.hub.state.lock() && state.current_instance == self.hub.instance {
            state.pending_rpc.remove(&self.echo);
        }
    }
}

impl QqHub {
    pub fn new() -> Self { Self::default() }

    fn scoped(&self, instance: u64) -> Self {
        Self { state: self.state.clone(), instance: Some(instance) }
    }

    fn connection_state(&self) -> Option<std::sync::MutexGuard<'_, QqRuntimeState>> {
        let state = self.state.lock().ok()?;
        let stale = (self.instance.is_some() && self.instance != state.current_instance)
            || state.cancel.as_ref().is_some_and(CancellationToken::is_cancelled);
        (!stale).then_some(state)
    }

    fn attach_socket(
        &self,
        tx: mpsc::UnboundedSender<String>,
        owner: &InstanceGuard,
        cancel: &CancellationToken,
    ) -> Option<SocketLease> {
        let cancel = cancel.child_token();
        let mut state = self.state.lock().ok()?;
        owner.while_current(|| {
            if cancel.is_cancelled() { return None; }
            state.clear_connection();
            state.connection_seq += 1;
            let instance = state.connection_seq;
            state.tx = Some(tx);
            state.cancel = Some(cancel.clone());
            state.current_instance = Some(instance);
            Some(SocketLease { hub: self.scoped(instance), cancel })
        })?
    }

    fn detach_sender(&self, before_clear: impl FnOnce()) {
        if let Ok(mut state) = self.state.lock()
            && self.instance.is_some()
            && state.current_instance == self.instance
        {
            before_clear();
            state.clear_connection();
        }
    }

    pub fn reset_connection(&self) {
        if let Ok(mut guard) = self.state.lock() { guard.clear_connection(); }
    }

    fn write_idle_state(&self, guard: &InstanceGuard, db: &Db, account_id: &str, note: &str) {
        if let Ok(state) = self.state.lock() && state.current_instance.is_none() {
            write_channel_state(guard, db, account_id, "disconnected", None, Some(note));
        }
    }

    fn active_connection(&self) -> Option<Self> {
        Some(self.scoped(self.connection_state()?.current_instance?))
    }

    pub fn is_connected(&self) -> bool {
        self.connection_state().is_some_and(|g| g.tx.is_some())
    }

    fn cache_group_name(&self, group_id: &str, name: String) {
        if !name.trim().is_empty() && let Some(mut g) = self.connection_state() {
            g.group_names.insert(group_id.into(), name);
        }
    }

    fn cached_group_name(&self, group_id: &str) -> Option<String> {
        self.connection_state()?.group_names.get(group_id).cloned()
    }

    fn record_sent_message_id(&self, msg_id: String) {
        if !msg_id.is_empty() && let Some(mut g) = self.connection_state() {
            if g.recent_sent_ids.len() >= MAX_RECENT_SENT_IDS { g.recent_sent_ids.pop_front(); }
            g.recent_sent_ids.push_back(msg_id);
        }
    }

    fn is_recent_bot_message(&self, msg_id: &str) -> bool {
        self.connection_state().is_some_and(|g| g.recent_sent_ids.iter().any(|id| id == msg_id))
    }

    fn send_action(&self, action: &str, params: Value, echo: Option<String>) -> AppResult<()> {
        let state = self.connection_state();
        let tx = state.as_ref().and_then(|g| g.tx.as_ref())
            .ok_or_else(|| AppError::BadRequest("QQ（OneBot 11）当前未连接".into()))?;
        let mut payload = json!({"action": action, "params": params});
        if let Some(e) = echo { payload["echo"] = Value::String(e); }
        tx.send(payload.to_string()).map_err(|_| AppError::Upstream("QQ WebSocket 发送通道已关闭".into()))
    }

    fn request_login_info(&self) {
        let _ = self.send_action("get_login_info", json!({}), Some("bebot:login_info".into()));
    }

    fn request_group_info(&self, group_id: &str) {
        let Ok(gid) = group_id.parse::<i64>() else { return };
        let echo = format!("bebot:group_info:{group_id}");
        if let Some(mut g) = self.connection_state() {
            g.pending_group_info.retain(|_, t| t.elapsed() < PENDING_GROUP_INFO_TTL);
            if g.pending_group_info.contains_key(&echo) { return; }
            g.pending_group_info.insert(echo.clone(), Instant::now());
        }
        let _ = self.send_action("get_group_info", json!({"group_id": gid}), Some(echo));
    }

    fn finish_group_info_request(&self, echo: &str) {
        if let Some(mut g) = self.connection_state() { g.pending_group_info.remove(echo); }
    }

    fn resolve_rpc(&self, echo: &str, payload: Value) -> bool {
        self.connection_state()
            .and_then(|mut s| s.pending_rpc.remove(echo))
            .is_some_and(|tx| tx.send(payload).is_ok())
    }

    async fn call_action(&self, action: &str, params: Value, timeout_ms: u64) -> Result<Value, RpcError> {
        let echo = format!("bebot:rpc:{}", Uuid::new_v4().simple());
        let (tx, rx) = oneshot::channel::<Value>();
        let _pending = {
            let disc = || RpcError::NotSent("QQ（OneBot 11）当前未连接".into());
            let mut state = self.connection_state().ok_or_else(disc)?;
            let instance = state.current_instance.ok_or_else(disc)?;
            state.tx.as_ref().ok_or_else(disc)?
                .send(json!({"action": action, "params": params, "echo": echo}).to_string())
                .map_err(|_| RpcError::NotSent("QQ WebSocket 发送通道已关闭".into()))?;
            state.pending_rpc.insert(echo.clone(), tx);
            PendingRpc { hub: self.scoped(instance), echo }
        };
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(_)) => Err(RpcError::Unresolved("QQ 渠道响应通道已关闭，无法确认消息是否送达".into())),
            Err(_) => Err(RpcError::Unresolved("等待 QQ OneBot 响应超时，消息可能已送达".into())),
        }
    }

    pub async fn fetch_chat_detail(&self, external_chat_id: &str) -> (Vec<ConversationDetailFieldDto>, Option<String>) {
        if let Some(group_str) = external_chat_id.strip_prefix("group:") {
            let mut fields = vec![detail_field("会话类型", "QQ 群聊"), detail_field("群号", group_str)];
            let Ok(gid) = group_str.parse::<i64>() else {
                return (fields, Some("无法解析 QQ 群号".into()));
            };
            let Some(conn) = self.active_connection() else {
                return (fields, Some("未能实时拉取群信息：QQ（OneBot 11）当前未连接".into()));
            };
            match conn.call_action("get_group_info", json!({"group_id": gid, "no_cache": false}), 3000).await {
                Ok(val) => {
                    if let Some(d) = val.get("data") {
                        if let Some(name) = non_empty_trimmed(d.get("group_name").and_then(Value::as_str)) {
                            conn.cache_group_name(group_str, name.into());
                        }
                        match (d.get("member_count").and_then(Value::as_i64), d.get("max_member_count").and_then(Value::as_i64)) {
                            (Some(cur), Some(max)) if max > 0 => fields.push(detail_field("群成员数", format!("{cur} / {max}"))),
                            (Some(cur), _) if cur > 0 => fields.push(detail_field("群成员数", format!("{cur} 人"))),
                            _ => {}
                        }
                        push_detail(&mut fields, "群简介 / 备注", d.get("group_memo").and_then(Value::as_str));
                        if let Some(lv) = d.get("group_level").and_then(Value::as_i64).filter(|&l| l > 0) {
                            fields.push(detail_field("群等级", format!("Lv.{lv}")));
                        }
                    }
                    (fields, None)
                }
                Err(err) => (fields, Some(format!("未能实时拉取群信息：{err}"))),
            }
        } else if let Some(user_str) = external_chat_id.strip_prefix("private:") {
            let mut fields = vec![detail_field("会话类型", "QQ 私聊"), detail_field("QQ 号", user_str)];
            let Ok(uid) = user_str.parse::<i64>() else {
                return (fields, Some("无法解析 QQ 号".into()));
            };
            match self.call_action("get_stranger_info", json!({"user_id": uid, "no_cache": false}), 3000).await {
                Ok(val) => {
                    if let Some(d) = val.get("data") {
                        push_detail(&mut fields, "QID", d.get("qid").and_then(Value::as_str));
                        if let Some(s) = d.get("sex").and_then(Value::as_str).and_then(|s| match s { "male" => Some("男"), "female" => Some("女"), _ => None }) {
                            fields.push(detail_field("性别", s));
                        }
                        if let Some(age) = d.get("age").and_then(Value::as_i64).filter(|&a| a > 0) {
                            fields.push(detail_field("年龄", format!("{age} 岁")));
                        }
                        if let Some(lv) = d.get("level").and_then(Value::as_i64).filter(|&l| l > 0) {
                            fields.push(detail_field("QQ 等级", format!("Lv.{lv}")));
                        }
                        push_detail(&mut fields, "个性签名", d.get("sign").or_else(|| d.get("longNick")).and_then(Value::as_str));
                    }
                    (fields, None)
                }
                Err(err) => (fields, Some(format!("未能实时拉取对方信息：{err}"))),
            }
        } else {
            (vec![detail_field("会话标识", external_chat_id)], None)
        }
    }

    async fn deliver(&self, msg: OutboundMessage) -> DeliveryOutcome {
        let cleaned = strip_local_media_markdown(&msg.content);
        let trimmed = cleaned.trim();
        let mut segments = build_qq_text_segments(trimmed, &msg.mentions, msg.reply_to_message_id.as_deref());
        let (mut failures, mut readable_media) = (Vec::new(), 0usize);
        for (i, path) in msg.media_paths.iter().enumerate() {
            match tokio::fs::read(path).await {
                Ok(bytes) => {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                    segments.push(json!({"type": "image", "data": {"file": format!("base64://{encoded}")}}));
                    readable_media += 1;
                }
                Err(err) => failures.push(format!("图片 {} 无法读取本地文件（{path}）：{err}", i + 1)),
            }
        }
        if trimmed.is_empty() && readable_media == 0 {
            return DeliveryOutcome::failed(if failures.is_empty() { "消息没有可发送的文本或图片".to_owned() } else { failures.join("；") });
        }

        let (action, params) = if let Some(s) = msg.external_chat_id.strip_prefix("group:") {
            let Ok(id) = s.parse::<i64>() else { return DeliveryOutcome::failed(format!("无效的 QQ 群号：{s}")) };
            ("send_group_msg", json!({"group_id": id, "message": segments}))
        } else if let Some(s) = msg.external_chat_id.strip_prefix("private:") {
            let Ok(id) = s.parse::<i64>() else { return DeliveryOutcome::failed(format!("无效的 QQ 号：{s}")) };
            ("send_private_msg", json!({"user_id": id, "message": segments}))
        } else {
            return DeliveryOutcome::failed(format!("无法识别的 QQ 会话标识：{}", msg.external_chat_id));
        };

        let with_failures = |detail: String| if failures.is_empty() { detail } else { format!("{detail}；{}", failures.join("；")) };
        let Some(conn) = self.active_connection() else {
            return DeliveryOutcome::failed(with_failures("QQ（OneBot 11）当前未连接".into()));
        };
        let response = match conn.call_action(action, params, SEND_RPC_TIMEOUT_MS).await {
            Ok(resp) => resp,
            Err(RpcError::NotSent(d)) => return DeliveryOutcome::failed(with_failures(d)),
            Err(RpcError::Unresolved(d)) => return DeliveryOutcome::unknown(with_failures(d)),
        };

        if response.get("status").and_then(Value::as_str) == Some("failed") {
            let detail = response.get("wording").or_else(|| response.get("message")).and_then(Value::as_str).unwrap_or("未知错误");
            return DeliveryOutcome::failed(with_failures(format!("QQ 消息发送失败：{detail}")));
        }
        let message_id = value_to_id(response.pointer("/data/message_id"));
        if let Some(id) = &message_id { conn.record_sent_message_id(id.clone()); }
        if failures.is_empty() {
            DeliveryOutcome::sent(message_id)
        } else {
            DeliveryOutcome::partial(message_id, format!("消息已送达，但{}", failures.join("；")))
        }
    }
}

#[async_trait]
impl ChannelAdapter for QqHub {
    async fn send(&self, msg: OutboundMessage) -> DeliveryOutcome { self.deliver(msg).await }
}

fn build_qq_text_segments(content: &str, mentions: &[OutboundMention], reply_to_message_id: Option<&str>) -> Vec<Value> {
    let mut segments = Vec::new();
    if let Some(reply_id) = non_empty_trimmed(reply_to_message_id) {
        segments.push(json!({"type": "reply", "data": {"id": reply_id}}));
    }
    for part in split_mentions(content, mentions) {
        match part {
            OutboundPart::Text(text) if !text.is_empty() => segments.push(json!({"type": "text", "data": {"text": text}})),
            OutboundPart::Mention(m) => {
                let handle = m.handle.trim();
                if !handle.is_empty() && handle.chars().all(|c| c.is_ascii_digit()) {
                    segments.push(json!({"type": "at", "data": {"qq": handle}}));
                } else {
                    segments.push(json!({"type": "text", "data": {"text": format!("@{}", m.name)}}));
                }
            }
            OutboundPart::Text(_) => {}
        }
    }
    segments
}

struct InboundEvent {
    external_chat_id: String,
    chat_title: String,
    is_group: bool,
    external_message_id: Option<String>,
    sender_id: String,
    sender_name: String,
    frame: Value,
    self_id: String,
}

#[derive(Clone)]
struct OneBotSession {
    account_id: String,
    hub: QqHub,
    db: Db,
    brain: Brain,
    guard: InstanceGuard,
}

impl OneBotSession {
    fn new(account_id: impl Into<String>, hub: QqHub, db: Db, brain: Brain, guard: InstanceGuard) -> Self {
        Self { account_id: account_id.into(), hub, db, brain, guard }
    }

    fn report_connected(&self) {
        if self.hub.connection_state().is_some() {
            write_channel_state(&self.guard, &self.db, &self.account_id, "connected", None, None);
        }
    }

    fn on_frame(&self, dispatcher: &ConversationDispatcher, raw: &str) {
        let received_at = Utc::now();
        let Some(event) = self.dispatch_frame(raw) else { return };
        let (session, conv) = (self.clone(), event.external_chat_id.clone());
        if dispatcher.try_enqueue(&conv, move |cancel| async move {
            session.process_message(event, &cancel, received_at).await;
        }) == Err(EnqueueError::Full) {
            tracing::warn!(account_id = %self.account_id, "QQ chat queue full; dropped inbound message");
        }
    }

    fn dispatch_frame(&self, raw: &str) -> Option<InboundEvent> {
        if !self.hub.is_connected() { return None; }
        let val: Value = serde_json::from_str(raw).ok()?;

        if let Some(echo) = val.get("echo").and_then(Value::as_str).map(str::to_owned) {
            if echo.starts_with("bebot:rpc:") {
                self.hub.resolve_rpc(&echo, val);
                return None;
            }
            if echo == "bebot:login_info" {
                if let Some(data) = val.get("data") && let Some(uid) = value_to_id(data.get("user_id")) {
                    let nick = data.get("nickname").and_then(Value::as_str).unwrap_or("QQ Bot");
                    let mut state = self.hub.connection_state()?;
                    state.self_id = Some(uid.clone());
                    let label = format!("QQ {uid} ({nick})");
                    write_channel_state(&self.guard, &self.db, &self.account_id, "connected", Some(&label), None);
                    tracing::info!(account_id = %self.account_id, "QQ OneBot login info resolved");
                }
                return None;
            }
            if let Some(group_id) = echo.strip_prefix("bebot:group_info:") {
                self.hub.finish_group_info_request(&echo);
                if let Some(name) = non_empty_trimmed(val.pointer("/data/group_name").and_then(Value::as_str)) {
                    self.hub.cache_group_name(group_id, name.into());
                }
                return None;
            }
        }

        let self_id = {
            let mut state = self.hub.connection_state()?;
            if state.self_id.is_none() { state.self_id = value_to_id(val.get("self_id")); }
            state.self_id.clone().unwrap_or_default()
        };
        if val.get("post_type").and_then(Value::as_str) != Some("message") { return None; }
        let msg_type = val.get("message_type").and_then(Value::as_str).unwrap_or_default();
        let is_group = msg_type == "group";
        if !is_group && msg_type != "private" { return None; }

        let sender_id = value_to_id(val.get("user_id"))?;
        if !self_id.is_empty() && sender_id == self_id { return None; }
        let external_message_id = value_to_id(val.get("message_id"));
        let sender_name = non_empty_trimmed(val.pointer("/sender/card").and_then(Value::as_str))
            .or_else(|| non_empty_trimmed(val.pointer("/sender/nickname").and_then(Value::as_str)))
            .map(str::to_owned)
            .unwrap_or_else(|| format!("QQ {sender_id}"));

        let (external_chat_id, chat_title) = if is_group {
            let group_id = value_to_id(val.get("group_id"))?;
            let title = non_empty_trimmed(val.get("group_name").and_then(Value::as_str))
                .map(str::to_owned)
                .or_else(|| self.hub.cached_group_name(&group_id))
                .unwrap_or_else(|| { self.hub.request_group_info(&group_id); format!("QQ 群 {group_id}") });
            (format!("group:{group_id}"), title)
        } else {
            (format!("private:{sender_id}"), sender_name.clone())
        };

        Some(InboundEvent {
            external_chat_id, chat_title, is_group, external_message_id,
            sender_id, sender_name, frame: val, self_id,
        })
    }

    fn resolve_message(&self, event: &InboundEvent) -> Option<(ParsedOneBotMessage, Option<MessageQuoteDto>)> {
        let parsed = parse_onebot_message(&event.frame, &event.self_id, |rid| self.is_bot_message_id(&event.external_chat_id, rid));
        if parsed.text().is_empty() && parsed.image_urls.is_empty() && !parsed.mentioned_or_replied {
            return None;
        }
        let reply_to = parsed.reply_to_id.as_deref().and_then(|rid| {
            self.db.find_message_by_external_id(ChannelKind::Qq, Some(&self.account_id), &event.external_chat_id, rid)
                .ok().flatten().map(|r| r.quote_snapshot())
        });
        Some((parsed, reply_to))
    }

    fn is_bot_message_id(&self, external_chat_id: &str, message_id: &str) -> bool {
        self.hub.is_recent_bot_message(message_id)
            || self.db.find_message_by_external_id(ChannelKind::Qq, Some(&self.account_id), external_chat_id, message_id)
                .ok().flatten().is_some_and(|r| r.is_assistant())
    }

    fn mention_display_name(&self, qq: &str) -> Option<String> {
        self.db.find_person_by_identity(ChannelKind::Qq, qq).ok().flatten().map(|p| p.name)
    }

    async fn process_message(&self, event: InboundEvent, cancel: &CancellationToken, received_at: DateTime<Utc>) {
        if cancel.is_cancelled() || !self.hub.is_connected() { return; }
        let Some((parsed, reply_to)) = self.resolve_message(&event) else { return };
        let mut attachments = Vec::new();
        for url in parsed.image_urls.iter().take(MAX_ATTACHMENTS_PER_MESSAGE) {
            let downloaded = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                res = download_image_bytes(media_http_client(), url, MAX_IMAGE_BYTES) => res,
            };
            match downloaded {
                Some((bytes, mime)) => match self.brain.media().save_image(&bytes, mime.as_deref(), None) {
                    Ok(att) => attachments.push(att),
                    Err(err) => tracing::warn!(error = %err, "qq image rejected while saving"),
                },
                None => tracing::warn!(account_id = %self.account_id, "qq image download failed"),
            }
        }
        let mut content = parsed.text_resolving(|qq| self.mention_display_name(qq));
        if content.trim().is_empty() && attachments.is_empty() {
            content = if parsed.image_urls.is_empty() { PURE_MENTION_PLACEHOLDER } else { "[图片]" }.into();
        }
        let inbound = InboundMessage {
            received_at, channel: ChannelKind::Qq, channel_account_id: Some(self.account_id.clone()),
            external_chat_id: event.external_chat_id.clone(), chat_title: event.chat_title,
            is_group: event.is_group, external_message_id: event.external_message_id.clone(),
            sender_name: event.sender_name, sender_handle: Some(event.sender_id),
            content, attachments, mentioned_or_replied: parsed.mentioned_or_replied, reply_to,
        };
        if !self.hub.is_connected() { return; }
        let reply = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            reply = self.brain.handle_inbound(inbound) => reply,
        };
        match reply {
            Ok(Some(reply)) => {
                let outbound = OutboundMessage {
                    external_chat_id: event.external_chat_id,
                    reply_to_message_id: reply.reply_to_original.then_some(event.external_message_id).flatten(),
                    content: reply.content, media_paths: reply.media_paths, mentions: reply.mentions,
                };
                let outcome = self.hub.send(outbound).await;
                record_delivery(&self.db, &reply.message_id, &self.account_id, "QQ", &outcome);
            }
            Ok(None) => {}
            Err(_) => tracing::error!(account_id = %self.account_id, "failed to process QQ inbound message"),
        }
    }
}

enum WsFrame { Text(String), Close, Other }

#[allow(clippy::too_many_arguments)]
async fn pump_ws_session<S, R, M, E>(
    account_id: String,
    hub: &QqHub,
    db: Db,
    brain: Brain,
    guard: InstanceGuard,
    cancel: &CancellationToken,
    mut sink: S,
    mut stream: R,
    to_msg: impl Fn(String) -> M + Send + 'static,
    from_msg: impl Fn(M) -> WsFrame,
    kind_label: &str,
    close_note: &str,
) -> bool
where
    S: Sink<M> + Unpin + Send + 'static,
    R: Stream<Item = Result<M, E>> + Unpin,
    M: Send + 'static,
    E: std::fmt::Display,
{
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let Some(socket) = hub.attach_socket(tx, &guard, cancel) else { return false };
    let session = OneBotSession::new(account_id.clone(), socket.hub.clone(), db, brain, guard);
    let dispatcher = ConversationDispatcher::new(&socket.cancel);
    session.report_connected();
    socket.hub.request_login_info();

    let write_cancel = socket.cancel.clone();
    let writer = tokio::spawn(async move {
        loop {
            tokio::select! {
                biased;
                _ = write_cancel.cancelled() => break,
                msg = rx.recv() => {
                    let Some(text) = msg else { break };
                    if sink.send(to_msg(text)).await.is_err() { break; }
                }
            }
        }
    });

    loop {
        let next = tokio::select! {
            biased;
            _ = socket.cancel.cancelled() => break,
            item = stream.next() => item,
        };
        match next {
            Some(Ok(msg)) => match from_msg(msg) {
                WsFrame::Text(text) => session.on_frame(&dispatcher, &text),
                WsFrame::Close => {
                    tracing::info!(account_id = %account_id, "{kind_label} closed by peer");
                    break;
                }
                WsFrame::Other => {}
            },
            Some(Err(err)) => {
                tracing::warn!(account_id = %account_id, error = %err, "{kind_label} read error");
                break;
            }
            None => break,
        }
    }

    writer.abort();
    socket.close(&session, close_note);
    true
}

/// Forward OneBot 11 WebSocket loop with automatic exponential backoff reconnect.
#[allow(clippy::too_many_arguments)]
pub async fn run_forward_ws_loop(
    account_id: String,
    hub: QqHub,
    db: Db,
    brain: Brain,
    ws_url: String,
    access_token: String,
    cancel: CancellationToken,
    guard: InstanceGuard,
) {
    let mut backoff_secs = 3u64;
    loop {
        if cancel.is_cancelled() { break; }
        let Ok(req) = build_ws_request(&ws_url, &access_token) else {
            tracing::warn!(account_id = %account_id, "invalid OneBot WebSocket URL or access token");
            hub.write_idle_state(&guard, &db, &account_id, "OneBot WebSocket 地址无效，请检查 ws:// 或 wss:// 格式。");
            return;
        };
        let connected = tokio::select! {
            _ = cancel.cancelled() => break,
            res = connect_async(req) => res,
        };
        match connected {
            Ok((ws_stream, _)) => {
                backoff_secs = 3;
                tracing::info!(account_id = %account_id, "QQ OneBot 11 forward WebSocket connected");
                let (sink, stream) = ws_stream.split();
                let attached = pump_ws_session(
                    account_id.clone(), &hub, db.clone(), brain.clone(), guard.clone(), &cancel,
                    sink, stream,
                    |t| TungMessage::Text(t.into()),
                    |m| match m { TungMessage::Text(t) => WsFrame::Text(t.as_str().to_owned()), TungMessage::Close(_) => WsFrame::Close, _ => WsFrame::Other },
                    "QQ OneBot 11 WebSocket",
                    "与 NapCat 连接中断，正在后台自动重连…",
                ).await;
                if !attached { break; }
            }
            Err(err) => {
                let error = match &err {
                    tokio_tungstenite::tungstenite::Error::Url(_) => "invalid connection URL".into(),
                    _ => err.to_string(),
                };
                tracing::warn!(account_id = %account_id, %error, "QQ OneBot 11 connect failed, will retry");
                hub.write_idle_state(&guard, &db, &account_id, "暂未连上 NapCat 正向 WS，正在重试…");
            }
        }
        tokio::select! {
            _ = cancel.cancelled() => break,
            _ = tokio::time::sleep(Duration::from_secs(backoff_secs)) => {}
        }
        backoff_secs = (backoff_secs * 2).min(15);
    }
    tracing::info!(account_id = %account_id, "QQ OneBot 11 forward WebSocket loop stopped");
}

/// Handle an inbound Reverse OneBot 11 WebSocket connection from NapCat.
pub async fn handle_reverse_ws(
    account_id: String,
    socket: WebSocket,
    hub: QqHub,
    db: Db,
    brain: Brain,
    handle: ConnectionHandle,
) {
    tracing::info!(account_id = %account_id, "QQ OneBot 11 reverse WebSocket client connected");
    let (sink, stream) = socket.split();
    pump_ws_session(
        account_id, &hub, db, brain, handle.guard(), &handle.cancel_token(),
        sink, stream,
        |t| AxumWsMessage::Text(t.into()),
        |m| match m { AxumWsMessage::Text(t) => WsFrame::Text(t.as_str().to_owned()), AxumWsMessage::Close(_) => WsFrame::Close, _ => WsFrame::Other },
        "QQ OneBot 11 reverse WebSocket",
        "反向 WebSocket 已断开，等待 NapCat 重连。",
    ).await;
}

fn build_ws_request(ws_url: &str, access_token: &str) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, String> {
    let mut req = ws_url.trim().into_client_request().map_err(|e| e.to_string())?;
    let tok = access_token.trim();
    if !tok.is_empty() {
        let header_val = format!("Bearer {tok}").parse().map_err(|_| "无效的 Access Token 字符".to_string())?;
        req.headers_mut().insert("Authorization", header_val);
    }
    Ok(req)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessagePart {
    Text(String),
    At(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOneBotMessage {
    pub parts: Vec<MessagePart>,
    pub mentioned_or_replied: bool,
    pub image_urls: Vec<String>,
    pub reply_to_id: Option<String>,
}

impl ParsedOneBotMessage {
    pub fn text_resolving(&self, at_name: impl Fn(&str) -> Option<String>) -> String {
        let mut out = String::new();
        for (i, part) in self.parts.iter().enumerate() {
            match part {
                MessagePart::Text(text) => out.push_str(text),
                MessagePart::At(qq) => {
                    out.push('@');
                    out.push_str(&at_name(qq).unwrap_or_else(|| qq.clone()));
                    let next_has_space = matches!(self.parts.get(i + 1), Some(MessagePart::Text(t)) if t.starts_with(char::is_whitespace));
                    if !next_has_space { out.push(' '); }
                }
            }
        }
        normalize_whitespace(&out)
    }

    pub fn text(&self) -> String { self.text_resolving(|_| None) }
}

/// Parse OneBot 11 message payload (supports both array segments and CQ-code raw strings).
pub fn parse_onebot_message(
    event: &Value,
    self_id: &str,
    is_bot_message: impl Fn(&str) -> bool,
) -> ParsedOneBotMessage {
    let mut parsed = ParsedOneBotMessage {
        parts: Vec::new(), mentioned_or_replied: false, image_urls: Vec::new(), reply_to_id: None,
    };
    let handle_at = |target: &str, pending_text: Option<&mut String>, parts: &mut Vec<MessagePart>, mentioned: &mut bool| {
        if !self_id.is_empty() && target == self_id {
            *mentioned = true;
        } else if target != "all" && !target.is_empty() {
            if let Some(buf) = pending_text && !buf.is_empty() {
                parts.push(MessagePart::Text(std::mem::take(buf)));
            }
            parts.push(MessagePart::At(target.to_owned()));
        }
    };
    let handle_reply = |rid: &str, reply_to_id: &mut Option<String>, mentioned: &mut bool| {
        let rid = rid.trim();
        if !rid.is_empty() {
            if is_bot_message(rid) { *mentioned = true; }
            if reply_to_id.is_none() { *reply_to_id = Some(rid.to_owned()); }
        }
    };

    if let Some(arr) = event.get("message").and_then(Value::as_array) {
        for seg in arr {
            let data = seg.get("data");
            match seg.get("type").and_then(Value::as_str).unwrap_or_default() {
                "text" => if let Some(t) = data.and_then(|d| d.get("text")).and_then(Value::as_str) {
                    parsed.parts.push(MessagePart::Text(t.to_owned()));
                },
                "at" => {
                    let target = value_to_id(data.and_then(|d| d.get("qq"))).unwrap_or_default();
                    handle_at(&target, None, &mut parsed.parts, &mut parsed.mentioned_or_replied);
                }
                "reply" => if let Some(rid) = value_to_id(data.and_then(|d| d.get("id"))) {
                    handle_reply(&rid, &mut parsed.reply_to_id, &mut parsed.mentioned_or_replied);
                },
                "image" => match ["url", "file"].iter().find_map(|k| non_empty_trimmed(data.and_then(|d| d.get(*k)).and_then(Value::as_str)).filter(|s| is_http_url(s))) {
                    Some(url) => parsed.image_urls.push(url.to_owned()),
                    None => parsed.parts.push(MessagePart::Text("[图片]".into())),
                },
                _ => {}
            }
        }
        return parsed;
    }

    let raw = event.get("message").and_then(Value::as_str)
        .or_else(|| event.get("raw_message").and_then(Value::as_str))
        .unwrap_or_default();
    let (mut out, mut cursor) = (String::with_capacity(raw.len()), raw);
    while let Some(start) = cursor.find("[CQ:") {
        out.push_str(&cursor[..start]);
        let rest = &cursor[start..];
        let Some(end) = rest.find(']') else { out.push_str(rest); cursor = ""; break };
        let mut iter = rest[4..end].split(',');
        let cq_type = iter.next().unwrap_or_default();
        let params: HashMap<&str, &str> = iter.filter_map(|kv| kv.split_once('=')).collect();
        match cq_type {
            "at" => handle_at(params.get("qq").copied().unwrap_or_default(), Some(&mut out), &mut parsed.parts, &mut parsed.mentioned_or_replied),
            "reply" => if let Some(&rid) = params.get("id") {
                handle_reply(rid, &mut parsed.reply_to_id, &mut parsed.mentioned_or_replied);
            },
            "image" => match ["url", "file"].iter().find_map(|k| params.get(*k).map(|s| s.trim()).filter(|s| is_http_url(s))) {
                Some(url) => parsed.image_urls.push(url.to_owned()),
                None => out.push_str("[图片]"),
            },
            _ => {}
        }
        cursor = &rest[end + 1..];
    }
    out.push_str(cursor);
    if !out.is_empty() { parsed.parts.push(MessagePart::Text(out)); }
    parsed
}

fn value_to_id(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => non_empty_trimmed(Some(s)).map(str::to_owned),
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn normalize_whitespace(s: &str) -> String {
    s.replace('\r', "").lines().map(str::trim).filter(|l| !l.is_empty()).collect::<Vec<_>>().join("\n")
}

pub fn resolve_reverse_ws_account(db: &Db, account_id: Option<&str>, provided_token: Option<&str>) -> Option<String> {
    fn configured_token(ch: &crate::db::ChannelRecord) -> Option<&str> {
        non_empty_trimmed(ch.secondary_value.as_deref())
    }
    if let Some(id) = account_id {
        let ch = db.get_channel(id).ok().flatten()?;
        let expected = configured_token(&ch);
        return (ch.kind == ChannelKind::Qq && ch.enabled && (expected.is_none() || expected == provided_token)).then_some(ch.id);
    }
    let mut matching = db.list_channels_by_kind(ChannelKind::Qq).ok()?.into_iter()
        .filter(|ch| ch.enabled && configured_token(ch) == provided_token);
    let id = matching.next()?.id;
    matching.next().is_none().then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::tests::{
        set_smart_test_policy, test_db_and_brain, test_db_and_brain_with_gate, test_outbound,
        test_temp_media, wait_until,
    };
    use crate::core::policy::{ChatReplyDecision, ChatReplyInput, evaluate_chat_reply};
    use crate::types::{ChatReplyMode, DeliveryStatus, UpdateChatPolicyRequest};
    use chrono::NaiveTime;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::AsyncWriteExt;

    fn message_frame(message: Value, is_group: bool) -> Value {
        let mut frame = json!({
            "post_type": "message", "message_type": if is_group { "group" } else { "private" },
            "user_id": 1001, "message_id": 501, "self_id": 10086,
            "sender": {"card": "阿强", "nickname": "阿强"}, "message": message,
        });
        if is_group { frame["group_id"] = json!(555); }
        frame
    }

    fn fake_socket(hub: &QqHub, tx: mpsc::UnboundedSender<String>) -> SocketLease {
        hub.attach_socket(tx, &InstanceGuard::new(), &CancellationToken::new()).unwrap()
    }

    fn session_with(db: &Db, brain: &Brain, hub: &QqHub) -> OneBotSession {
        OneBotSession::new("acct-1", hub.active_connection().expect("test connection"), db.clone(), brain.clone(), InstanceGuard::new())
    }

    fn connected_hub(respond: impl Fn(&Value) -> Value + Send + 'static) -> (QqHub, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
        let hub = QqHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let socket = fake_socket(&hub, tx);
        let seen = Arc::new(AtomicUsize::new(0));
        let (counter, responder_hub) = (seen.clone(), hub.active_connection().unwrap());
        let handle = tokio::spawn(async move {
            let _socket = socket;
            while let Some(raw) = rx.recv().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let Ok(val) = serde_json::from_str::<Value>(&raw) else { continue };
                let echo = val.get("echo").and_then(Value::as_str).unwrap_or_default().to_owned();
                let mut reply = respond(&val);
                reply["echo"] = Value::String(echo.clone());
                responder_hub.resolve_rpc(&echo, reply);
            }
        });
        (hub, seen, handle)
    }

    async fn fake_rpc_echo(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
        let raw = tokio::time::timeout(Duration::from_secs(2), rx.recv()).await.unwrap().unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()["echo"].as_str().unwrap().into()
    }

    fn start_fake_rpc(hub: &QqHub) -> tokio::task::JoinHandle<Result<Value, RpcError>> {
        let hub = hub.clone();
        tokio::spawn(async move { hub.call_action("get_login_info", json!({}), 5_000).await })
    }

    fn channel_state(db: &Db, id: &str) -> String {
        db.get_channel(id).unwrap().map(|ch| ch.status).unwrap_or_default()
    }

    #[test]
    fn parses_onebot_array_segments_and_mention() {
        let ev = json!({"message": [{"type": "at", "data": {"qq": "10086"}}, {"type": "text", "data": {"text": " 帮我查一下今天深圳天气 "}}]});
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        assert!(parsed.mentioned_or_replied);
        assert_eq!(parsed.text(), "帮我查一下今天深圳天气");
    }

    #[test]
    fn at_all_does_not_count_as_direct_bot_mention() {
        let ev = json!({"message": [{"type": "at", "data": {"qq": "all"}}, {"type": "text", "data": {"text": "明天上午 10 点开会"}}]});
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        assert!(!parsed.mentioned_or_replied);
        assert_eq!(parsed.text(), "明天上午 10 点开会");
    }

    #[test]
    fn parses_cq_code_reply_to_bot_message() {
        let ev = json!({"message": "[CQ:reply,id=998877] 刚才那个链接打不开呀"});
        let parsed = parse_onebot_message(&ev, "10086", |id| id == "998877");
        assert!(parsed.mentioned_or_replied);
        assert_eq!(parsed.text(), "刚才那个链接打不开呀");
        assert!(!parse_onebot_message(&ev, "10086", |_| false).mentioned_or_replied);
    }

    #[test]
    fn parses_image_segments_with_urls_and_cq_fallback() {
        let ev = json!({"message": [{"type": "image", "data": {"url": "https://multimedia.nt.qq.com.cn/a.jpg", "file": "abc.jpg"}}, {"type": "text", "data": {"text": " 看看这个 "}}]});
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        assert_eq!(parsed.image_urls, vec!["https://multimedia.nt.qq.com.cn/a.jpg"]);
        assert_eq!(parsed.text(), "看看这个");

        let parsed_cq = parse_onebot_message(&json!({"message": "[CQ:image,file=abc.jpg,url=https://example.com/x.png]"}), "10086", |_| false);
        assert_eq!(parsed_cq.image_urls, vec!["https://example.com/x.png"]);
        assert!(parsed_cq.text().is_empty());

        let fallback = parse_onebot_message(&json!({"message": [{"type": "image", "data": {"file": "abc.jpg"}}]}), "10086", |_| false);
        assert!(fallback.image_urls.is_empty());
        assert_eq!(fallback.text(), "[图片]");
    }

    #[test]
    fn builds_qq_segments_with_reply_and_at_mentions() {
        let mentions = vec![
            OutboundMention { name: "阿强".into(), handle: "10001".into() },
            OutboundMention { name: "小美".into(), handle: "10002".into() },
        ];
        assert_eq!(build_qq_text_segments("@阿强 今晚打桌游吗", &mentions, Some("9001")), vec![
            json!({"type": "reply", "data": {"id": "9001"}}),
            json!({"type": "at", "data": {"qq": "10001"}}),
            json!({"type": "text", "data": {"text": " 今晚打桌游吗"}}),
        ]);
        assert_eq!(build_qq_text_segments("你好 @小美 @阿强", &mentions, None), vec![
            json!({"type": "text", "data": {"text": "你好 "}}),
            json!({"type": "at", "data": {"qq": "10002"}}),
            json!({"type": "text", "data": {"text": " "}}),
            json!({"type": "at", "data": {"qq": "10001"}}),
        ]);
        assert_eq!(build_qq_text_segments("@路人 看 @阿强", &mentions, None), vec![
            json!({"type": "text", "data": {"text": "@路人 看 "}}),
            json!({"type": "at", "data": {"qq": "10001"}}),
        ]);
    }

    #[test]
    fn multi_group_qq_isolation_and_cross_platform_identity() {
        let db = Db::open_in_memory().unwrap();
        let g1 = db.upsert_external_conversation(ChannelKind::Qq, "group:111111", "开发吐槽群", true, "阿强").unwrap();
        let g2 = db.upsert_external_conversation(ChannelKind::Qq, "group:222222", "周末桌游群", true, "阿强").unwrap();
        let set_mode = |ext: &str, mode| db.update_chat_policy(&UpdateChatPolicyRequest {
            channel: ChannelKind::Qq, external_id: ext.into(), is_group: true,
            reply_mode: mode, cooldown_seconds: 60, daily_proactive_limit: 20,
            quiet_hours_start: None, quiet_hours_end: None, trigger_keywords: None,
            context_history_limit: None, reply_length: None, custom_instruction: None,
            allow_tools: None, allow_image_gen: None, allow_routine_tools: None,
            enable_memory_digest: None, allow_cross_chat_memory: None,
        }).unwrap();
        let (p1, p2) = (set_mode("group:111111", ChatReplyMode::Smart), set_mode("group:222222", ChatReplyMode::Muted));

        let person = db.create_person("阿强", Some("强哥"), "好朋友", "喜欢桌游和 Rust", &["桌游".into()]).unwrap();
        db.link_person_identity(&person.id, ChannelKind::Qq, "556677", "阿强").unwrap();
        db.link_person_identity(&person.id, ChannelKind::Telegram, "@aqiang", "Aqiang").unwrap();
        assert_eq!(
            db.find_person_by_identity(ChannelKind::Qq, "556677").unwrap().unwrap().id,
            db.find_person_by_identity(ChannelKind::Telegram, "@aqiang").unwrap().unwrap().id,
        );

        let (soul, noon) = (db.get_soul_config().unwrap(), NaiveTime::from_hms_opt(12, 30, 0).unwrap());
        let d1 = evaluate_chat_reply(&ChatReplyInput {
            is_group: true, mentioned_or_replied: false, content: "测试服又回炉重造了",
            bot_name: &soul.bot_name, policy: Some(&p1), soul: &soul,
            group_lore_phrases: &["回炉重造".into()], seconds_since_last_reply: Some(300),
            arrival_after_delivery: None, assistant_replies_today: 1, current_local_time: noon,
        });
        assert!(matches!(d1, ChatReplyDecision::SmartCandidate(_)));

        let d2 = evaluate_chat_reply(&ChatReplyInput {
            is_group: true, mentioned_or_replied: true, content: "@BeBot 今晚打狼人杀吗",
            bot_name: &soul.bot_name, policy: Some(&p2), soul: &soul,
            group_lore_phrases: &[], seconds_since_last_reply: None,
            arrival_after_delivery: None, assistant_replies_today: 0, current_local_time: noon,
        });
        assert!(matches!(d2, ChatReplyDecision::Skip(_)));

        let qq_ids: HashSet<String> = db.get_chat_policy_overview().unwrap().policies.into_iter()
            .filter(|p| p.channel == ChannelKind::Qq).filter_map(|p| p.conversation_id).collect();
        assert!(qq_ids.contains(&g1.id) && qq_ids.contains(&g2.id));
    }

    #[test]
    fn reply_segment_id_is_parsed_from_segments_and_cq_codes() {
        let parsed = parse_onebot_message(&json!({"message": [{"type": "reply", "data": {"id": "900"}}, {"type": "text", "data": {"text": " 刚才那个"}}]}), "10086", |_| false);
        assert_eq!(parsed.reply_to_id.as_deref(), Some("900"));
        assert_eq!(parsed.text(), "刚才那个");
        assert!(!parsed.mentioned_or_replied);
        assert_eq!(parse_onebot_message(&json!({"message": "[CQ:reply,id=901] 继续"}), "10086", |_| false).reply_to_id.as_deref(), Some("901"));
        assert_eq!(parse_onebot_message(&json!({"message": [{"type": "text", "data": {"text": "你好"}}]}), "10086", |_| false).reply_to_id, None);
    }

    #[test]
    fn a_bare_mention_parses_to_empty_text_but_still_counts() {
        for message in [json!([{"type": "at", "data": {"qq": "10086"}}]), json!("[CQ:at,qq=10086]")] {
            let parsed = parse_onebot_message(&json!({"message": message}), "10086", |_| false);
            assert!(parsed.mentioned_or_replied && parsed.text().is_empty() && parsed.image_urls.is_empty());
        }
    }

    #[test]
    fn at_segments_stay_structured_and_plain_digits_are_never_rewritten() {
        let ev = json!({"message": [{"type": "at", "data": {"qq": "10002"}}, {"type": "text", "data": {"text": "你看到 10002 了吗"}}]});
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        assert_eq!(parsed.text(), "@10002 你看到 10002 了吗");
        assert_eq!(parsed.text_resolving(|qq| (qq == "10002").then(|| "小美".into())), "@小美 你看到 10002 了吗");
    }

    #[test]
    fn cq_at_codes_are_structured_too() {
        let parsed = parse_onebot_message(&json!({"message": "[CQ:at,qq=10002] 找 10002 有事"}), "10086", |_| false);
        assert_eq!(parsed.text_resolving(|qq| (qq == "10002").then(|| "小美".into())), "@小美 找 10002 有事");
    }

    #[tokio::test]
    async fn at_mention_is_stored_with_the_archived_person_name() {
        let (db, brain) = test_db_and_brain();
        let person = db.create_person("小美", None, "朋友", "", &[]).unwrap();
        db.link_person_identity(&person.id, ChannelKind::Qq, "10002", "小美").unwrap();
        let (hub, (tx, _rx)) = (QqHub::new(), mpsc::unbounded_channel());
        let socket = fake_socket(&hub, tx);
        let (session, dispatcher) = (session_with(&db, &brain, &hub), ConversationDispatcher::new(&socket.cancel));
        let frame = message_frame(json!([{"type": "at", "data": {"qq": "10002"}}, {"type": "text", "data": {"text": " 你看到 10002 了吗"}}]), true);
        session.on_frame(&dispatcher, &frame.to_string());
        let stored = wait_until("群消息应写入会话", || db.find_message_by_external_id(ChannelKind::Qq, Some("acct-1"), "group:555", "501").unwrap()).await;
        assert_eq!(stored.content, "@小美 你看到 10002 了吗");
        assert!(!stored.is_assistant());
    }

    #[tokio::test]
    async fn a_bare_mention_reaches_the_conversation_with_a_placeholder() {
        let (db, brain) = test_db_and_brain();
        let (hub, (tx, _rx)) = (QqHub::new(), mpsc::unbounded_channel());
        let socket = fake_socket(&hub, tx);
        let (session, dispatcher) = (session_with(&db, &brain, &hub), ConversationDispatcher::new(&socket.cancel));
        session.on_frame(&dispatcher, &message_frame(json!([{"type": "at", "data": {"qq": "10086"}}]), true).to_string());
        let stored = wait_until("仅提及机器人的消息也必须进入会话", || db.find_message_by_external_id(ChannelKind::Qq, Some("acct-1"), "group:555", "501").unwrap()).await;
        assert_eq!(stored.content, PURE_MENTION_PLACEHOLDER);
        assert!(!stored.is_assistant());
    }

    #[tokio::test]
    async fn a_queued_reply_quotes_the_preceding_message_after_it_is_stored() {
        let (db, brain) = test_db_and_brain();
        let (hub, (tx, _rx)) = (QqHub::new(), mpsc::unbounded_channel());
        let socket = fake_socket(&hub, tx);
        let (session, dispatcher) = (session_with(&db, &brain, &hub), ConversationDispatcher::new(&socket.cancel));
        let (release, blocked) = oneshot::channel();
        dispatcher.try_enqueue("group:555", |_| async move { blocked.await.unwrap(); }).unwrap();

        let mut first = message_frame(json!("  上次说的   那个方案  "), true);
        first["message_id"] = json!(900);
        let reply = message_frame(json!("[CQ:reply,id=900] 那个方案怎么样了"), true);
        let mut missing = message_frame(json!("[CQ:reply,id=404404] 这是啥"), true);
        missing["message_id"] = json!(502);
        for frame in [first, reply, missing] { session.on_frame(&dispatcher, &frame.to_string()); }
        assert!(!db.list_conversations().unwrap().iter().any(|c| c.channel == ChannelKind::Qq));
        release.send(()).unwrap();

        let (done, finished) = oneshot::channel();
        dispatcher.try_enqueue("group:555", |_| async move { done.send(()).unwrap(); }).unwrap();
        tokio::time::timeout(Duration::from_secs(2), finished).await.unwrap().unwrap();

        let conv = db.list_conversations().unwrap().into_iter().find(|c| c.channel == ChannelKind::Qq).unwrap();
        let messages = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(messages.len(), 3);
        let quote = messages[1].reply_to.as_ref().expect("preceding message was stored");
        assert_eq!(quote.message_id, messages[0].id);
        assert_eq!(quote.sender_name, messages[0].sender_name);
        assert_eq!(quote.snippet, "上次说的 那个方案");
        assert!(messages[2].reply_to.is_none());
    }

    #[tokio::test]
    async fn smart_queued_message_cannot_bypass_cooldown_before_send_receipt() {
        for model_mode in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let (db, brain) = test_db_and_brain_with_gate(model_mode.then(|| calls.clone()));
            set_smart_test_policy(&db, ChannelKind::Qq, "group:555");
            let (hub, (tx, mut rx)) = (QqHub::new(), mpsc::unbounded_channel());
            let socket = fake_socket(&hub, tx);
            let (session, dispatcher) = (session_with(&db, &brain, &hub), ConversationDispatcher::new(&socket.cancel));
            let inbound = |id, text| {
                let mut frame = message_frame(json!(text), true);
                frame["message_id"] = json!(id);
                frame["group_name"] = json!("Test group");
                session.on_frame(&dispatcher, &frame.to_string());
            };
            let receipt = |req: &Value, id| {
                assert_eq!(req["action"], "send_group_msg");
                session.on_frame(&dispatcher, &json!({"echo": req["echo"], "status": "ok", "data": {"message_id": id}}).to_string());
            };

            tokio::time::timeout(Duration::from_secs(3), async {
                inbound(501, "[CQ:at,qq=10086] 先说说私聊");
                let first: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                inbound(502, "那如果换成群聊呢");
                let (done, finished) = oneshot::channel();
                dispatcher.try_enqueue("group:555", |_| async move { done.send(()).unwrap() }).unwrap();
                receipt(&first, 701);
                tokio::select! {
                    result = finished => result.unwrap(),
                    sent = rx.recv() => panic!("pre-receipt message caused an extra send: {sent:?}"),
                }
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                let queued = db.find_message_by_external_id(ChannelKind::Qq, Some("acct-1"), "group:555", "502").unwrap()
                    .expect("the queued message must still be stored");
                assert!(!queued.is_assistant());

                tokio::time::sleep(Duration::from_millis(1)).await;
                inbound(503, "那如果换成群聊呢");
                let follow_up: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                receipt(&follow_up, 703);
                assert_eq!(calls.load(Ordering::SeqCst), usize::from(model_mode));
            }).await.expect("mention and post-receipt follow-up should both reach the fake socket");
        }
    }

    #[test]
    fn reply_to_bot_falls_back_to_the_database_when_the_cache_misses() {
        let (db, brain) = test_db_and_brain();
        let conv = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some("acct-1"), "group:555", "测试群", true, "阿强").unwrap();
        db.append_message_with_attachments(&conv.id, Some("700"), "assistant", "BeBot", None, "我说过的话", &[], None).unwrap();
        db.append_message_with_attachments(&conv.id, Some("701"), "user", "小明", Some("1002"), "别人说的话", &[], None).unwrap();
        let (hub, (tx, _rx)) = (QqHub::new(), mpsc::unbounded_channel());
        let _socket = fake_socket(&hub, tx);
        let session = session_with(&db, &brain, &hub);
        assert!(!hub.is_recent_bot_message("700"));
        assert!(session.is_bot_message_id("group:555", "700"));
        assert!(!session.is_bot_message_id("group:555", "701"));
        assert!(!session.is_bot_message_id("group:555", "999999"));

        let frame = message_frame(json!([{"type": "reply", "data": {"id": "700"}}, {"type": "text", "data": {"text": "你当时怎么说的"}}]), true);
        let event = session.dispatch_frame(&frame.to_string()).unwrap();
        assert!(session.resolve_message(&event).unwrap().0.mentioned_or_replied);
    }

    #[tokio::test]
    async fn a_successful_send_is_sent_with_the_onebot_message_id() {
        let (hub, seen, responder) = connected_hub(|_| json!({"status": "ok", "data": {"message_id": 42}}));
        let outcome = hub.send(test_outbound("group:123", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("42"));
        assert!(hub.is_recent_bot_message("42"));
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        responder.abort();
    }

    #[tokio::test]
    async fn a_successful_send_without_an_id_is_still_sent() {
        let (hub, _, responder) = connected_hub(|_| json!({"status": "ok", "data": {}}));
        let outcome = hub.send(test_outbound("group:123", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id, None);
        responder.abort();
    }

    #[tokio::test]
    async fn a_failed_onebot_status_is_failed_with_its_wording() {
        let (hub, _, responder) = connected_hub(|_| json!({"status": "failed", "wording": "群不存在"}));
        let outcome = hub.send(test_outbound("group:123", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert!(outcome.detail.unwrap_or_default().contains("群不存在"));
        responder.abort();
    }

    #[tokio::test]
    async fn a_disconnected_hub_fails_without_trying() {
        let outcome = QqHub::new().send(test_outbound("group:123", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert_eq!(outcome.detail.as_deref(), Some("QQ（OneBot 11）当前未连接"));
    }

    #[tokio::test]
    async fn a_send_that_never_gets_a_response_is_unknown() {
        let (hub, (tx, _rx)) = (QqHub::new(), mpsc::unbounded_channel());
        let _socket = fake_socket(&hub, tx);
        let outcome = hub.send(test_outbound("group:123", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Unknown);
        assert!(outcome.detail.unwrap_or_default().contains("超时"));
    }

    #[tokio::test]
    async fn text_sent_with_an_unreadable_image_is_partial() {
        let (hub, seen, responder) = connected_hub(|_| json!({"status": "ok", "data": {"message_id": 9}}));
        let outcome = hub.send(test_outbound("group:123", "看这张图", vec!["/definitely/not/here.png".into()])).await;
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("9"));
        assert!(outcome.detail.unwrap_or_default().contains("无法读取"));
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        responder.abort();
    }

    #[tokio::test]
    async fn only_unreadable_media_is_failed_without_calling_onebot() {
        let (hub, seen, responder) = connected_hub(|_| json!({"status": "ok", "data": {"message_id": 9}}));
        let outcome = hub.send(test_outbound("group:123", "", vec!["/definitely/not/here.png".into()])).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert!(outcome.detail.unwrap_or_default().contains("无法读取"));
        assert_eq!(seen.load(Ordering::SeqCst), 0, "不得发送空的消息段");
        responder.abort();
    }

    #[tokio::test]
    async fn a_readable_image_is_sent_as_a_base64_segment() {
        let (hub, _, responder) = connected_hub(|action| {
            let segments = action.pointer("/params/message").cloned().unwrap_or(Value::Null);
            json!({"status": "ok", "data": {"message_id": 11}, "seen": segments})
        });
        let outcome = hub.send(test_outbound("group:123", "图来了", vec![test_temp_media("qq", "photo.png")])).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("11"));
        responder.abort();
    }

    #[tokio::test]
    async fn qq_replacement_rejects_a_late_attach_and_ignores_old_socket_cleanup_and_receipts() {
        let (db, brain) = test_db_and_brain();
        let manager = crate::channels::ChannelManager::new(db.clone(), brain.clone());
        let (hub, old) = manager.register_qq_reverse_connection("acct-1").await;
        let (tx, mut old_rx) = mpsc::unbounded_channel();
        let old_socket = hub.attach_socket(tx, &old.guard(), &old.cancel_token()).unwrap();
        let (old_session, old_disp) = (session_with(&db, &brain, &hub), ConversationDispatcher::new(&old_socket.cancel));
        let old_rpc = start_fake_rpc(&hub);
        fake_rpc_echo(&mut old_rx).await;

        let (_, new) = manager.register_qq_reverse_connection("acct-1").await;
        let (tx, mut new_rx) = mpsc::unbounded_channel();
        let new_socket = hub.attach_socket(tx, &new.guard(), &new.cancel_token()).unwrap();
        let (new_session, new_disp) = (session_with(&db, &brain, &hub), ConversationDispatcher::new(&new_socket.cancel));
        assert!(matches!(tokio::time::timeout(Duration::from_secs(1), old_rpc).await.unwrap().unwrap(), Err(RpcError::Unresolved(_))));
        let (late_tx, mut late_rx) = mpsc::unbounded_channel();
        assert!(hub.attach_socket(late_tx, &old.guard(), &old.cancel_token()).is_none());
        assert!(late_rx.recv().await.is_none());

        let new_rpc = start_fake_rpc(&hub);
        let echo = fake_rpc_echo(&mut new_rx).await;
        old_session.on_frame(&old_disp, &json!({"echo": echo, "data": {"marker": "old"}}).to_string());
        drop(old_socket);
        new_session.on_frame(&new_disp, &json!({"echo": echo, "data": {"marker": "new"}}).to_string());
        assert_eq!(new_rpc.await.unwrap().unwrap()["data"]["marker"], "new");

        let pending = start_fake_rpc(&hub);
        fake_rpc_echo(&mut new_rx).await;
        drop(new_socket);
        assert!(matches!(tokio::time::timeout(Duration::from_secs(1), pending).await.unwrap().unwrap(), Err(RpcError::Unresolved(_))));
        assert!(!hub.is_connected());
    }

    #[tokio::test]
    async fn cancelling_one_rpc_does_not_touch_other_requests_on_the_same_socket() {
        let (hub, (tx, mut rx)) = (QqHub::new(), mpsc::unbounded_channel());
        let _socket = fake_socket(&hub, tx);
        let conn = hub.active_connection().unwrap();
        let cancelled = start_fake_rpc(&hub);
        let cancelled_echo = fake_rpc_echo(&mut rx).await;
        let pending = start_fake_rpc(&hub);
        let pending_echo = fake_rpc_echo(&mut rx).await;

        cancelled.abort();
        assert!(cancelled.await.unwrap_err().is_cancelled());
        assert!(!hub.state.lock().unwrap().pending_rpc.contains_key(&cancelled_echo));
        assert!(conn.resolve_rpc(&pending_echo, json!({"status": "ok"})));
        assert_eq!(pending.await.unwrap().unwrap()["status"], "ok");
    }

    #[test]
    fn group_info_requests_do_not_accumulate() {
        let (hub, (tx, mut rx)) = (QqHub::new(), mpsc::unbounded_channel());
        let _socket = fake_socket(&hub, tx);
        hub.request_group_info("555");
        assert!(rx.try_recv().is_ok(), "第一次请求发送");
        hub.request_group_info("555");
        assert!(rx.try_recv().is_err(), "等待响应期间不重复请求");
        hub.finish_group_info_request("bebot:group_info:555");
        hub.request_group_info("555");
        assert!(rx.try_recv().is_ok(), "响应之后可以再次请求");
        std::thread::sleep(PENDING_GROUP_INFO_TTL + Duration::from_millis(20));
        hub.request_group_info("555");
        assert!(rx.try_recv().is_ok(), "TTL 过期后重新请求");
        hub.reset_connection();
        let state = hub.state.lock().unwrap();
        assert!(state.pending_group_info.is_empty() && state.group_names.is_empty());
    }

    #[tokio::test]
    async fn full_chat_queue_keeps_ws_rpc_and_control_responsive() {
        async fn next_action(ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>) -> Value {
            let frame = tokio::time::timeout(Duration::from_secs(2), ws.next()).await.unwrap().unwrap().unwrap();
            serde_json::from_str(frame.to_text().unwrap()).unwrap()
        }

        let (db, brain) = test_db_and_brain();
        let account = db.create_channel(ChannelKind::Qq, "Test QQ", true, "", None, None).unwrap();
        let (hub, cancel) = (QqHub::new(), CancellationToken::new());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let worker = tokio::spawn(run_forward_ws_loop(
            account.id.clone(), hub.clone(), db.clone(), brain,
            format!("ws://{}", listener.local_addr().unwrap()), String::new(), cancel.clone(), InstanceGuard::new(),
        ));
        let (tcp, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept()).await.unwrap().unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let login = next_action(&mut ws).await;
        assert_eq!(login["action"], "get_login_info");

        let images = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/slow.png", images.local_addr().unwrap());
        let first = message_frame(json!([{"type": "image", "data": {"url": url}}]), true);
        ws.send(TungMessage::Text(first.to_string().into())).await.unwrap();
        let group = next_action(&mut ws).await;
        assert_eq!(group["action"], "get_group_info");
        let (mut stalled, _) = tokio::time::timeout(Duration::from_secs(2), images.accept()).await.unwrap().unwrap();

        for id in 502..=517 {
            let mut frame = message_frame(json!("hello"), true);
            frame["group_name"] = json!("Test group");
            frame["message_id"] = json!(id);
            ws.send(TungMessage::Text(frame.to_string().into())).await.unwrap();
        }
        let send = tokio::spawn({
            let hub = hub.clone();
            async move { hub.call_action("send_group_msg", json!({"group_id": 555}), 2000).await }
        });
        let sent = next_action(&mut ws).await;
        assert_eq!(sent["action"], "send_group_msg");
        for resp in [
            json!({"echo": login["echo"], "data": {"user_id": 10086, "nickname": "Test Bot"}}),
            json!({"echo": group["echo"], "data": {"group_name": "Control response"}}),
            json!({"echo": sent["echo"], "status": "ok", "data": {"message_id": 7}}),
        ] {
            ws.send(TungMessage::Text(resp.to_string().into())).await.unwrap();
        }
        assert_eq!(send.await.unwrap().unwrap()["data"]["message_id"], 7);
        assert_eq!(db.get_channel(&account.id).unwrap().unwrap().account_label, "QQ 10086 (Test Bot)");
        assert_eq!(hub.cached_group_name("555").as_deref(), Some("Control response"));

        stalled.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        drop(stalled);
        let stored = |id| db.find_message_by_external_id(ChannelKind::Qq, Some(&account.id), "group:555", id).unwrap().is_some();
        wait_until("516", || stored("516").then_some(())).await;
        let mut sentinel = message_frame(json!("after overload"), true);
        sentinel["message_id"] = json!(518);
        ws.send(TungMessage::Text(sentinel.to_string().into())).await.unwrap();
        wait_until("518", || stored("518").then_some(())).await;
        assert!(!stored("517"));

        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), worker).await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn cancelling_a_reverse_ws_connection_closes_the_socket() {
        let (db, brain) = test_db_and_brain();
        let created = db.create_channel(ChannelKind::Qq, "测试 QQ", true, "", None, None).unwrap();
        let (hub, handle) = (QqHub::new(), ConnectionHandle::new());
        let (id, h, d, b, ch_handle) = (created.id.clone(), hub.clone(), db.clone(), brain.clone(), handle.clone());
        let app = axum::Router::new().route("/ws", axum::routing::get(move |ws: axum::extract::ws::WebSocketUpgrade| {
            let (id, h, d, b, ch_handle) = (id.clone(), h.clone(), d.clone(), b.clone(), ch_handle.clone());
            async move { ws.on_upgrade(move |socket| handle_reverse_ws(id, socket, h, d, b, ch_handle)) }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move { let _ = axum::serve(listener, app).await; });

        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws")).await.unwrap();
        wait_until("connected", || (handle.guard().is_current() && channel_state(&db, &created.id) == "connected").then_some(())).await;
        assert!(hub.is_connected());

        handle.cancel_token().cancel();
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            while let Some(Ok(msg)) = client.next().await {
                if matches!(msg, TungMessage::Close(_)) { break; }
            }
        }).await;
        assert!(closed.is_ok(), "取消后必须关闭反向 WebSocket");

        wait_until("disconnected", || (channel_state(&db, &created.id) == "disconnected" && !hub.is_connected()).then_some(())).await;
        assert!(!hub.is_connected(), "断开后不得留下发送端");
        server.abort();
    }
}
