use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use axum::extract::ws::{Message as AxumWsMessage, WebSocket};
use base64::Engine;
use chrono::{DateTime, Utc};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as TungMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::channels::{
    ConnectionHandle, ConversationDispatcher, EnqueueError, InstanceGuard, record_delivery,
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

/// Content kept when a QQ message carries no text and no readable image (e.g. a bare `@bot`),
/// so the reply policy still sees a message it can answer.
const PURE_MENTION_PLACEHOLDER: &str = "[@提及]";

/// How long an unanswered `get_group_info` request blocks another one for the same group.
#[cfg(not(test))]
const PENDING_GROUP_INFO_TTL: Duration = Duration::from_secs(60);
#[cfg(test)]
const PENDING_GROUP_INFO_TTL: Duration = Duration::from_millis(60);

/// Timeout for a OneBot send action.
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

async fn download_qq_image(url: &str) -> Option<(Vec<u8>, Option<String>)> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return None;
    }
    let resp = media_http_client().get(trimmed).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    if resp
        .content_length()
        .is_some_and(|len| len as usize > MAX_IMAGE_BYTES)
    {
        return None;
    }
    let mime = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(ToString::to_string);
    let bytes = resp.bytes().await.ok()?.to_vec();
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    Some((bytes, mime))
}

#[derive(Default)]
struct QqRuntimeState {
    tx: Option<mpsc::UnboundedSender<String>>,
    /// Generation of the connection that owns `tx`; guards against a dying connection clearing a
    /// newer one's sender and pending requests.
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
    /// Drop the sender and the state learned from that socket.
    fn clear_connection(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
        self.tx = None;
        self.current_instance = None;
        self.self_id = None;
        self.recent_sent_ids.clear();
        // Dropping the senders fails every outstanding RPC.
        self.pending_rpc.clear();
        self.pending_group_info.clear();
        // Group names are re-fetched per connection so a config change cannot reuse stale names.
        self.group_names.clear();
    }
}

/// Why a OneBot action did not produce a response, and whether the action may have been delivered.
#[derive(Debug, Clone, PartialEq, Eq)]
enum RpcError {
    /// The action never left this process (no connection, or the send channel is closed).
    NotSent(String),
    /// The action was sent but no result came back: it may or may not have been delivered.
    Unresolved(String),
}

impl std::fmt::Display for RpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotSent(msg) | Self::Unresolved(msg) => f.write_str(msg),
        }
    }
}

/// Shared handle for the currently active OneBot 11 (NapCat) WebSocket session
/// (works identically for both forward WS client and reverse WS server).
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
            write_channel_state(
                &session.guard,
                &session.db,
                &session.account_id,
                "disconnected",
                None,
                Some(note),
            );
        });
    }
}

impl Drop for SocketLease {
    fn drop(&mut self) {
        self.hub.detach_sender(|| {});
    }
}

struct PendingRpc {
    hub: QqHub,
    echo: String,
}

impl Drop for PendingRpc {
    fn drop(&mut self) {
        if let Ok(mut state) = self.hub.state.lock()
            && state.current_instance == self.hub.instance
        {
            state.pending_rpc.remove(&self.echo);
        }
    }
}

impl QqHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn scoped(&self, instance: u64) -> Self {
        Self {
            state: self.state.clone(),
            instance: Some(instance),
        }
    }

    fn connection_state(&self) -> Option<std::sync::MutexGuard<'_, QqRuntimeState>> {
        let state = self.state.lock().ok()?;
        if (self.instance.is_some() && self.instance != state.current_instance)
            || state
                .cancel
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        {
            return None;
        }
        Some(state)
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
            if cancel.is_cancelled() {
                return None;
            }
            state.clear_connection();
            state.connection_seq += 1;
            let instance = state.connection_seq;
            state.tx = Some(tx);
            state.cancel = Some(cancel.clone());
            state.current_instance = Some(instance);
            Some(SocketLease {
                hub: self.scoped(instance),
                cancel,
            })
        })?
    }

    /// Detach a connection's sender, but only while it is still the current connection: a dying
    /// connection must never clear the sender and pending RPCs of the one that replaced it.
    fn detach_sender(&self, before_clear: impl FnOnce()) {
        if let Ok(mut state) = self.state.lock()
            && self.instance.is_some()
            && state.current_instance == self.instance
        {
            before_clear();
            state.clear_connection();
        }
    }

    /// Drop the current connection state regardless of which connection owns it (used when the
    /// account's configuration is replaced or the account is stopped).
    pub fn reset_connection(&self) {
        if let Ok(mut guard) = self.state.lock() {
            guard.clear_connection();
        }
    }

    fn write_idle_state(&self, guard: &InstanceGuard, db: &Db, account_id: &str, note: &str) {
        if let Ok(state) = self.state.lock()
            && state.current_instance.is_none()
        {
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
        if name.trim().is_empty() {
            return;
        }
        if let Some(mut guard) = self.connection_state() {
            guard.group_names.insert(group_id.to_string(), name);
        }
    }

    fn cached_group_name(&self, group_id: &str) -> Option<String> {
        self.connection_state()
            .and_then(|g| g.group_names.get(group_id).cloned())
    }

    fn record_sent_message_id(&self, msg_id: String) {
        if msg_id.is_empty() {
            return;
        }
        if let Some(mut guard) = self.connection_state() {
            if guard.recent_sent_ids.len() >= MAX_RECENT_SENT_IDS {
                guard.recent_sent_ids.pop_front();
            }
            guard.recent_sent_ids.push_back(msg_id);
        }
    }

    fn is_recent_bot_message(&self, msg_id: &str) -> bool {
        self.connection_state()
            .is_some_and(|g| g.recent_sent_ids.iter().any(|id| id == msg_id))
    }

    fn send_action(&self, action: &str, params: Value, echo: Option<String>) -> AppResult<()> {
        let state = self.connection_state();
        let tx = state
            .as_ref()
            .and_then(|g| g.tx.as_ref())
            .ok_or_else(|| AppError::BadRequest("QQ（OneBot 11）当前未连接".to_string()))?;

        let mut payload = json!({
            "action": action,
            "params": params,
        });
        if let Some(e) = echo {
            payload["echo"] = Value::String(e);
        }
        tx.send(payload.to_string())
            .map_err(|_| AppError::Upstream("QQ WebSocket 发送通道已关闭".to_string()))
    }

    fn request_login_info(&self) {
        let _ = self.send_action(
            "get_login_info",
            json!({}),
            Some("bebot:login_info".to_string()),
        );
    }

    fn request_group_info(&self, group_id: &str) {
        let Ok(gid) = group_id.parse::<i64>() else {
            return;
        };
        let echo = format!("bebot:group_info:{group_id}");
        if let Some(mut guard) = self.connection_state() {
            // Entries only live until the response arrives or this short TTL runs out, so a
            // OneBot that never answers cannot make the map grow without bound.
            guard
                .pending_group_info
                .retain(|_, asked_at| asked_at.elapsed() < PENDING_GROUP_INFO_TTL);
            if guard.pending_group_info.contains_key(&echo) {
                return;
            }
            guard
                .pending_group_info
                .insert(echo.clone(), Instant::now());
        }
        let _ = self.send_action("get_group_info", json!({ "group_id": gid }), Some(echo));
    }

    /// Forget an answered `get_group_info` request.
    fn finish_group_info_request(&self, echo: &str) {
        if let Some(mut guard) = self.connection_state() {
            guard.pending_group_info.remove(echo);
        }
    }

    fn resolve_rpc(&self, echo: &str, payload: Value) -> bool {
        let Some(mut state) = self.connection_state() else {
            return false;
        };
        state
            .pending_rpc
            .remove(echo)
            .is_some_and(|tx| tx.send(payload).is_ok())
    }

    async fn call_action(
        &self,
        action: &str,
        params: Value,
        timeout_ms: u64,
    ) -> Result<Value, RpcError> {
        let echo = format!("bebot:rpc:{}", Uuid::new_v4().simple());
        let (tx, rx) = oneshot::channel::<Value>();
        let _pending = {
            let disconnected = || RpcError::NotSent("QQ（OneBot 11）当前未连接".to_string());
            let mut state = self.connection_state().ok_or_else(disconnected)?;
            let instance = state.current_instance.ok_or_else(disconnected)?;
            let sender = state.tx.as_ref().ok_or_else(disconnected)?;
            sender
                .send(json!({"action": action, "params": params, "echo": echo}).to_string())
                .map_err(|_| RpcError::NotSent("QQ WebSocket 发送通道已关闭".to_string()))?;
            state.pending_rpc.insert(echo.clone(), tx);
            PendingRpc {
                hub: self.scoped(instance),
                echo,
            }
        };
        match tokio::time::timeout(Duration::from_millis(timeout_ms), rx).await {
            Ok(Ok(val)) => Ok(val),
            // The connection dropped while the action was in flight: the platform may have run it.
            Ok(Err(_)) => Err(RpcError::Unresolved(
                "QQ 渠道响应通道已关闭，无法确认消息是否送达".to_string(),
            )),
            Err(_) => Err(RpcError::Unresolved(
                "等待 QQ OneBot 响应超时，消息可能已送达".to_string(),
            )),
        }
    }

    pub async fn fetch_chat_detail(
        &self,
        external_chat_id: &str,
    ) -> (Vec<ConversationDetailFieldDto>, Option<String>) {
        let mut fields = Vec::new();
        if let Some(group_str) = external_chat_id.strip_prefix("group:") {
            fields.push(ConversationDetailFieldDto {
                label: "会话类型".to_string(),
                value: "QQ 群聊".to_string(),
            });
            fields.push(ConversationDetailFieldDto {
                label: "群号".to_string(),
                value: group_str.to_string(),
            });
            let Ok(gid) = group_str.parse::<i64>() else {
                return (fields, Some("无法解析 QQ 群号".to_string()));
            };
            let Some(connection) = self.active_connection() else {
                return (
                    fields,
                    Some("未能实时拉取群信息：QQ（OneBot 11）当前未连接".to_string()),
                );
            };
            match connection
                .call_action(
                    "get_group_info",
                    json!({ "group_id": gid, "no_cache": false }),
                    3000,
                )
                .await
            {
                Ok(val) => {
                    if let Some(data) = val.get("data") {
                        if let Some(name) = data
                            .get("group_name")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            connection.cache_group_name(group_str, name.to_string());
                        }
                        let member_count = data.get("member_count").and_then(|v| v.as_i64());
                        let max_member_count =
                            data.get("max_member_count").and_then(|v| v.as_i64());
                        match (member_count, max_member_count) {
                            (Some(cur), Some(max)) if max > 0 => {
                                fields.push(ConversationDetailFieldDto {
                                    label: "群成员数".to_string(),
                                    value: format!("{cur} / {max}"),
                                });
                            }
                            (Some(cur), _) if cur > 0 => {
                                fields.push(ConversationDetailFieldDto {
                                    label: "群成员数".to_string(),
                                    value: format!("{cur} 人"),
                                });
                            }
                            _ => {}
                        }
                        if let Some(memo) = data
                            .get("group_memo")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            fields.push(ConversationDetailFieldDto {
                                label: "群简介 / 备注".to_string(),
                                value: memo.to_string(),
                            });
                        }
                        if let Some(level) = data
                            .get("group_level")
                            .and_then(|v| v.as_i64())
                            .filter(|&l| l > 0)
                        {
                            fields.push(ConversationDetailFieldDto {
                                label: "群等级".to_string(),
                                value: format!("Lv.{level}"),
                            });
                        }
                    }
                    (fields, None)
                }
                Err(err) => (fields, Some(format!("未能实时拉取群信息：{err}"))),
            }
        } else if let Some(user_str) = external_chat_id.strip_prefix("private:") {
            fields.push(ConversationDetailFieldDto {
                label: "会话类型".to_string(),
                value: "QQ 私聊".to_string(),
            });
            fields.push(ConversationDetailFieldDto {
                label: "QQ 号".to_string(),
                value: user_str.to_string(),
            });
            let Ok(uid) = user_str.parse::<i64>() else {
                return (fields, Some("无法解析 QQ 号".to_string()));
            };
            match self
                .call_action(
                    "get_stranger_info",
                    json!({ "user_id": uid, "no_cache": false }),
                    3000,
                )
                .await
            {
                Ok(val) => {
                    if let Some(data) = val.get("data") {
                        if let Some(qid) = data
                            .get("qid")
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            fields.push(ConversationDetailFieldDto {
                                label: "QID".to_string(),
                                value: qid.to_string(),
                            });
                        }
                        if let Some(sex) = data.get("sex").and_then(|v| v.as_str()) {
                            let label = match sex {
                                "male" => Some("男"),
                                "female" => Some("女"),
                                _ => None,
                            };
                            if let Some(s) = label {
                                fields.push(ConversationDetailFieldDto {
                                    label: "性别".to_string(),
                                    value: s.to_string(),
                                });
                            }
                        }
                        if let Some(age) =
                            data.get("age").and_then(|v| v.as_i64()).filter(|&a| a > 0)
                        {
                            fields.push(ConversationDetailFieldDto {
                                label: "年龄".to_string(),
                                value: format!("{age} 岁"),
                            });
                        }
                        if let Some(level) = data
                            .get("level")
                            .and_then(|v| v.as_i64())
                            .filter(|&l| l > 0)
                        {
                            fields.push(ConversationDetailFieldDto {
                                label: "QQ 等级".to_string(),
                                value: format!("Lv.{level}"),
                            });
                        }
                        if let Some(sign) = data
                            .get("sign")
                            .or_else(|| data.get("longNick"))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            fields.push(ConversationDetailFieldDto {
                                label: "个性签名".to_string(),
                                value: sign.to_string(),
                            });
                        }
                    }
                    (fields, None)
                }
                Err(err) => (fields, Some(format!("未能实时拉取对方信息：{err}"))),
            }
        } else {
            fields.push(ConversationDetailFieldDto {
                label: "会话标识".to_string(),
                value: external_chat_id.to_string(),
            });
            (fields, None)
        }
    }
}

#[async_trait]
impl ChannelAdapter for QqHub {
    async fn send(&self, msg: OutboundMessage) -> DeliveryOutcome {
        self.deliver(msg).await
    }
}

impl QqHub {
    /// Send the message and report what was actually confirmed.
    ///
    /// Media that cannot be read locally is skipped but named in the result: the readable parts
    /// still go out, and a message made only of unreadable media is reported as failed instead of
    /// reaching OneBot with an empty segment list.
    async fn deliver(&self, msg: OutboundMessage) -> DeliveryOutcome {
        let cleaned_text = strip_local_media_markdown(&msg.content);
        let trimmed = cleaned_text.trim();
        let mut segments =
            build_qq_text_segments(trimmed, &msg.mentions, msg.reply_to_message_id.as_deref());

        let mut failures: Vec<String> = Vec::new();
        let mut readable_media = 0usize;
        for (index, path) in msg.media_paths.iter().enumerate() {
            match tokio::fs::read(path).await {
                Ok(bytes) => {
                    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                    segments.push(json!({
                        "type": "image",
                        "data": { "file": format!("base64://{encoded}") }
                    }));
                    readable_media += 1;
                }
                Err(err) => failures.push(format!(
                    "图片 {} 无法读取本地文件（{path}）：{err}",
                    index + 1
                )),
            }
        }

        let has_text = !trimmed.is_empty();
        if !has_text && readable_media == 0 {
            return if failures.is_empty() {
                DeliveryOutcome::failed("消息没有可发送的文本或图片")
            } else {
                DeliveryOutcome::failed(failures.join("；"))
            };
        }

        let (action, params) = if let Some(group_str) = msg.external_chat_id.strip_prefix("group:")
        {
            match group_str.parse::<i64>() {
                Ok(group_id) => (
                    "send_group_msg",
                    json!({ "group_id": group_id, "message": segments }),
                ),
                Err(_) => {
                    return DeliveryOutcome::failed(format!("无效的 QQ 群号：{group_str}"));
                }
            }
        } else if let Some(user_str) = msg.external_chat_id.strip_prefix("private:") {
            match user_str.parse::<i64>() {
                Ok(user_id) => (
                    "send_private_msg",
                    json!({ "user_id": user_id, "message": segments }),
                ),
                Err(_) => {
                    return DeliveryOutcome::failed(format!("无效的 QQ 号：{user_str}"));
                }
            }
        } else {
            return DeliveryOutcome::failed(format!(
                "无法识别的 QQ 会话标识：{}",
                msg.external_chat_id
            ));
        };

        let with_failures = |detail: String| -> String {
            if failures.is_empty() {
                detail
            } else {
                format!("{detail}；{}", failures.join("；"))
            }
        };

        let Some(connection) = self.active_connection() else {
            return DeliveryOutcome::failed(with_failures("QQ（OneBot 11）当前未连接".to_string()));
        };
        let response = match connection
            .call_action(action, params, SEND_RPC_TIMEOUT_MS)
            .await
        {
            Ok(response) => response,
            Err(RpcError::NotSent(detail)) => {
                return DeliveryOutcome::failed(with_failures(detail));
            }
            Err(RpcError::Unresolved(detail)) => {
                return DeliveryOutcome::unknown(with_failures(detail));
            }
        };

        if response.get("status").and_then(|v| v.as_str()) == Some("failed") {
            let detail = response
                .get("wording")
                .or_else(|| response.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("未知错误");
            return DeliveryOutcome::failed(with_failures(format!("QQ 消息发送失败：{detail}")));
        }
        let message_id = value_to_id(response.pointer("/data/message_id"));
        if let Some(id) = &message_id {
            connection.record_sent_message_id(id.clone());
        }
        if failures.is_empty() {
            DeliveryOutcome::sent(message_id)
        } else {
            DeliveryOutcome::partial(message_id, format!("消息已送达，但{}", failures.join("；")))
        }
    }
}

/// Build OneBot 11 message segments for text that may contain `@名字` mentions and a reply quote.
fn build_qq_text_segments(
    content: &str,
    mentions: &[OutboundMention],
    reply_to_message_id: Option<&str>,
) -> Vec<Value> {
    let mut segments: Vec<Value> = Vec::new();
    if let Some(reply_id) = reply_to_message_id.map(str::trim).filter(|s| !s.is_empty()) {
        segments.push(json!({
            "type": "reply",
            "data": { "id": reply_id }
        }));
    }
    for part in split_mentions(content, mentions) {
        match part {
            OutboundPart::Text(text) => {
                if !text.is_empty() {
                    segments.push(json!({
                        "type": "text",
                        "data": { "text": text }
                    }));
                }
            }
            OutboundPart::Mention(m) => {
                let handle = m.handle.trim();
                if !handle.is_empty() && handle.chars().all(|c| c.is_ascii_digit()) {
                    segments.push(json!({
                        "type": "at",
                        "data": { "qq": handle }
                    }));
                } else {
                    segments.push(json!({
                        "type": "text",
                        "data": { "text": format!("@{}", m.name) }
                    }));
                }
            }
        }
    }
    segments
}

/// One inbound frame routed to its conversation, before resolving any quoted message.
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

/// Everything one OneBot connection needs to turn a frame into work.
#[derive(Clone)]
struct OneBotSession {
    account_id: String,
    hub: QqHub,
    db: Db,
    brain: Brain,
    guard: InstanceGuard,
}

impl OneBotSession {
    fn new(
        account_id: impl Into<String>,
        hub: QqHub,
        db: Db,
        brain: Brain,
        guard: InstanceGuard,
    ) -> Self {
        Self {
            account_id: account_id.into(),
            hub,
            db,
            brain,
            guard,
        }
    }

    fn report_connected(&self) {
        if let Some(_state) = self.hub.connection_state() {
            write_channel_state(
                &self.guard,
                &self.db,
                &self.account_id,
                "connected",
                None,
                None,
            );
        }
    }

    /// Handle one WebSocket frame. Receipts (RPC responses, login and group info) are resolved
    /// here and now; message events are queued on the conversation dispatcher.
    fn on_frame(&self, dispatcher: &ConversationDispatcher, raw: &str) {
        let received_at = Utc::now();
        let Some(event) = self.dispatch_frame(raw) else {
            return;
        };
        let session = self.clone();
        let conversation = event.external_chat_id.clone();
        let result = dispatcher.try_enqueue(&conversation, move |cancel| async move {
            session.process_message(event, &cancel, received_at).await;
        });
        if result == Err(EnqueueError::Full) {
            tracing::warn!(account_id = %self.account_id, "QQ chat queue full; dropped inbound message");
        }
    }

    /// Resolve receipts synchronously and return a message event when the frame carries one.
    fn dispatch_frame(&self, raw: &str) -> Option<InboundEvent> {
        if !self.hub.is_connected() {
            return None;
        }
        let val: Value = serde_json::from_str(raw).ok()?;

        // 1. Action responses and other receipts (identified by `echo`) always come first.
        if let Some(echo) = val
            .get("echo")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
        {
            if echo.starts_with("bebot:rpc:") {
                self.hub.resolve_rpc(&echo, val);
                return None;
            }
            if echo == "bebot:login_info" {
                if let Some(data) = val.get("data") {
                    let uid = value_to_id(data.get("user_id"));
                    let nick = data
                        .get("nickname")
                        .and_then(|v| v.as_str())
                        .unwrap_or("QQ Bot");
                    if let Some(id_str) = uid {
                        let mut state = self.hub.connection_state()?;
                        state.self_id = Some(id_str.clone());
                        let label = format!("QQ {id_str} ({nick})");
                        write_channel_state(
                            &self.guard,
                            &self.db,
                            &self.account_id,
                            "connected",
                            Some(&label),
                            None,
                        );
                        tracing::info!(
                            account_id = %self.account_id,
                            "QQ OneBot login info resolved"
                        );
                    }
                }
                return None;
            }

            if let Some(group_id) = echo.strip_prefix("bebot:group_info:") {
                self.hub.finish_group_info_request(&echo);
                if let Some(name) = val
                    .pointer("/data/group_name")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    self.hub.cache_group_name(group_id, name.trim().to_string());
                }
                return None;
            }
        }

        let self_id = {
            let mut state = self.hub.connection_state()?;
            if state.self_id.is_none() {
                state.self_id = value_to_id(val.get("self_id"));
            }
            state.self_id.clone().unwrap_or_default()
        };

        // 2. Only handle OneBot 11 message events
        if val.get("post_type").and_then(|v| v.as_str()) != Some("message") {
            return None;
        }

        let message_type = val
            .get("message_type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        let is_group = message_type == "group";
        if !is_group && message_type != "private" {
            return None;
        }

        let sender_id = value_to_id(val.get("user_id"))?;
        if !self_id.is_empty() && sender_id == self_id {
            return None;
        }

        let external_message_id = value_to_id(val.get("message_id"));

        let sender_name = val
            .pointer("/sender/card")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                val.pointer("/sender/nickname")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("QQ {sender_id}"));

        let (external_chat_id, chat_title) = if is_group {
            let group_id = value_to_id(val.get("group_id"))?;
            let title = val
                .get("group_name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .or_else(|| self.hub.cached_group_name(&group_id))
                .unwrap_or_else(|| {
                    self.hub.request_group_info(&group_id);
                    format!("QQ 群 {group_id}")
                });
            (format!("group:{group_id}"), title)
        } else {
            (format!("private:{sender_id}"), sender_name.clone())
        };

        Some(InboundEvent {
            external_chat_id,
            chat_title,
            is_group,
            external_message_id,
            sender_id,
            sender_name,
            frame: val,
            self_id,
        })
    }

    fn resolve_message(
        &self,
        event: &InboundEvent,
    ) -> Option<(ParsedOneBotMessage, Option<MessageQuoteDto>)> {
        let parsed = parse_onebot_message(&event.frame, &event.self_id, |reply_id| {
            self.is_bot_message_id(&event.external_chat_id, reply_id)
        });
        if parsed.text().is_empty() && parsed.image_urls.is_empty() && !parsed.mentioned_or_replied
        {
            return None;
        }

        // The ordered worker reaches this after the preceding message has finished writing.
        let reply_to = parsed.reply_to_id.as_deref().and_then(|rid| {
            self.db
                .find_message_by_external_id(
                    ChannelKind::Qq,
                    Some(self.account_id.as_str()),
                    &event.external_chat_id,
                    rid,
                )
                .ok()
                .flatten()
                .map(|record| record.quote_snapshot())
        });
        Some((parsed, reply_to))
    }

    /// Whether a platform message id belongs to this bot's own message.
    ///
    /// The in-memory cache of recently sent ids is lost on restart, so a reply to an older bot
    /// message is recognised from the stored conversation history instead.
    fn is_bot_message_id(&self, external_chat_id: &str, message_id: &str) -> bool {
        self.hub.is_recent_bot_message(message_id)
            || self
                .db
                .find_message_by_external_id(
                    ChannelKind::Qq,
                    Some(self.account_id.as_str()),
                    external_chat_id,
                    message_id,
                )
                .ok()
                .flatten()
                .is_some_and(|record| record.is_assistant())
    }

    /// Display name for an `at` target: the archived person's name when that QQ number already
    /// has an identity, otherwise `None` so the raw QQ number is kept.
    fn mention_display_name(&self, qq: &str) -> Option<String> {
        self.db
            .find_person_by_identity(ChannelKind::Qq, qq)
            .ok()
            .flatten()
            .map(|person| person.name)
    }

    /// Slow part of a message: image downloads, the brain call, and the reply send.
    async fn process_message(
        &self,
        event: InboundEvent,
        cancel: &CancellationToken,
        received_at: DateTime<Utc>,
    ) {
        if cancel.is_cancelled() || !self.hub.is_connected() {
            return;
        }
        let Some((parsed, reply_to)) = self.resolve_message(&event) else {
            return;
        };
        let mut attachments = Vec::new();
        for url in parsed.image_urls.iter().take(MAX_ATTACHMENTS_PER_MESSAGE) {
            let downloaded = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                downloaded = download_qq_image(url) => downloaded,
            };
            match downloaded {
                Some((bytes, mime)) => {
                    match self.brain.media().save_image(&bytes, mime.as_deref(), None) {
                        Ok(attachment) => attachments.push(attachment),
                        Err(err) => {
                            tracing::warn!(error = %err, "qq image rejected while saving");
                        }
                    }
                }
                None => {
                    tracing::warn!(account_id = %self.account_id, "qq image download failed");
                }
            }
        }
        let mut content = parsed.text_resolving(|qq| self.mention_display_name(qq));
        if content.trim().is_empty() && attachments.is_empty() {
            content = if parsed.image_urls.is_empty() {
                // A bare @mention has no text; keep a placeholder so the reply policy still sees
                // a message it can answer.
                PURE_MENTION_PLACEHOLDER.to_string()
            } else {
                "[图片]".to_string()
            };
        }

        let inbound = InboundMessage {
            received_at,
            channel: ChannelKind::Qq,
            channel_account_id: Some(self.account_id.clone()),
            external_chat_id: event.external_chat_id.clone(),
            chat_title: event.chat_title,
            is_group: event.is_group,
            external_message_id: event.external_message_id.clone(),
            sender_name: event.sender_name,
            sender_handle: Some(event.sender_id),
            content,
            attachments,
            mentioned_or_replied: parsed.mentioned_or_replied,
            reply_to,
        };

        if !self.hub.is_connected() {
            return;
        }
        let reply = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            reply = self.brain.handle_inbound(inbound) => reply,
        };
        match reply {
            Ok(Some(reply)) => {
                let reply_msg_id = reply.message_id.clone();
                // Text-only replies keep quoting in groups as before; image-carrying replies
                // follow the image tool's "reply to original message" setting.
                let quote_original = if reply.media_paths.is_empty() {
                    event.is_group
                } else {
                    reply.reply_to_original
                };
                let outbound = OutboundMessage {
                    external_chat_id: event.external_chat_id,
                    reply_to_message_id: if quote_original {
                        event.external_message_id
                    } else {
                        None
                    },
                    content: reply.content,
                    media_paths: reply.media_paths,
                    mentions: Vec::new(),
                };
                let outcome = self.hub.send(outbound).await;
                record_delivery(&self.db, &reply_msg_id, &self.account_id, "QQ", &outcome);
            }
            Ok(None) => {}
            Err(_) => {
                tracing::error!(account_id = %self.account_id, "failed to process QQ inbound message");
            }
        }
    }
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
        if cancel.is_cancelled() {
            break;
        }

        let req = match build_ws_request(&ws_url, &access_token) {
            Ok(r) => r,
            Err(_) => {
                tracing::warn!(account_id = %account_id, "invalid OneBot WebSocket URL or access token");
                // A malformed address needs a configuration change: do not retry.
                hub.write_idle_state(
                    &guard,
                    &db,
                    &account_id,
                    "OneBot WebSocket 地址无效，请检查 ws:// 或 wss:// 格式。",
                );
                return;
            }
        };

        let connected = tokio::select! {
            _ = cancel.cancelled() => break,
            res = connect_async(req) => res,
        };

        match connected {
            Ok((ws_stream, _)) => {
                backoff_secs = 3;
                tracing::info!(account_id = %account_id, "QQ OneBot 11 forward WebSocket connected");
                let (mut sink, mut stream) = ws_stream.split();
                let (tx, mut rx) = mpsc::unbounded_channel::<String>();
                let Some(socket) = hub.attach_socket(tx, &guard, &cancel) else {
                    break;
                };
                let session = OneBotSession::new(
                    account_id.clone(),
                    socket.hub.clone(),
                    db.clone(),
                    brain.clone(),
                    guard.clone(),
                );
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
                                let Some(text) = msg else { break; };
                                if sink.send(TungMessage::Text(text.into())).await.is_err() {
                                    break;
                                }
                            }
                        }
                    }
                });

                loop {
                    let next_item = tokio::select! {
                        biased;
                        _ = socket.cancel.cancelled() => break,
                        item = stream.next() => item,
                    };
                    match next_item {
                        Some(Ok(TungMessage::Text(text))) => {
                            session.on_frame(&dispatcher, text.as_str())
                        }
                        Some(Ok(TungMessage::Close(_))) | None => {
                            tracing::info!(account_id = %account_id, "QQ OneBot 11 WebSocket closed by peer");
                            break;
                        }
                        Some(Err(err)) => {
                            tracing::warn!(account_id = %account_id, error = %err, "QQ OneBot 11 WebSocket read error");
                            break;
                        }
                        _ => {}
                    }
                }

                writer.abort();
                socket.close(&session, "与 NapCat 连接中断，正在后台自动重连…");
            }
            Err(err) => {
                let error = match &err {
                    tokio_tungstenite::tungstenite::Error::Url(_) => {
                        "invalid connection URL".into()
                    }
                    _ => err.to_string(),
                };
                tracing::warn!(account_id = %account_id, %error, "QQ OneBot 11 connect failed, will retry");
                hub.write_idle_state(
                    &guard,
                    &db,
                    &account_id,
                    "暂未连上 NapCat 正向 WS，正在重试…",
                );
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
///
/// The connection owns a cancel token from `ChannelManager::authorize_qq_reverse_connection`:
/// stopping or replacing the account closes the socket and ends this task.
pub async fn handle_reverse_ws(
    account_id: String,
    socket: WebSocket,
    hub: QqHub,
    db: Db,
    brain: Brain,
    handle: ConnectionHandle,
) {
    let cancel = handle.cancel_token();
    let guard = handle.guard();

    tracing::info!(account_id = %account_id, "QQ OneBot 11 reverse WebSocket client connected");
    let (mut sink, mut stream) = socket.split();
    let (tx, mut rx) = mpsc::unbounded_channel::<String>();
    let Some(socket) = hub.attach_socket(tx, &guard, &cancel) else {
        return;
    };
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
                    let Some(text) = msg else { break; };
                    if sink.send(AxumWsMessage::Text(text.into())).await.is_err() {
                        break;
                    }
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
            Some(Ok(AxumWsMessage::Text(text))) => session.on_frame(&dispatcher, text.as_str()),
            Some(Ok(AxumWsMessage::Close(_))) => {
                tracing::info!(account_id = %account_id, "QQ OneBot 11 reverse WebSocket closed by peer");
                break;
            }
            Some(Ok(_)) => {}
            Some(Err(err)) => {
                tracing::warn!(account_id = %account_id, error = %err, "QQ OneBot 11 reverse WebSocket read error");
                break;
            }
            None => break,
        }
    }

    writer.abort();
    socket.close(&session, "反向 WebSocket 已断开，等待 NapCat 重连。");
}

fn build_ws_request(
    ws_url: &str,
    access_token: &str,
) -> Result<tokio_tungstenite::tungstenite::http::Request<()>, String> {
    let mut req = ws_url
        .trim()
        .into_client_request()
        .map_err(|e| e.to_string())?;
    let tok = access_token.trim();
    if !tok.is_empty() {
        let header_val = format!("Bearer {tok}")
            .parse()
            .map_err(|_| "无效的 Access Token 字符".to_string())?;
        req.headers_mut().insert("Authorization", header_val);
    }
    Ok(req)
}

/// One ordered piece of an inbound OneBot 11 message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessagePart {
    Text(String),
    /// A structured `at` target: the QQ number of the mentioned member. Kept apart from plain
    /// text so a display name is resolved from the member's identity instead of rewriting
    /// digits that happen to appear in ordinary message text.
    At(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedOneBotMessage {
    /// Segments in the order they arrived.
    pub parts: Vec<MessagePart>,
    pub mentioned_or_replied: bool,
    pub image_urls: Vec<String>,
    /// Platform id of the quoted message when the payload has a `reply` segment.
    pub reply_to_id: Option<String>,
}

impl ParsedOneBotMessage {
    /// Chat text with every `at` target resolved through `at_name`'s answer.
    ///
    /// A target with no stored identity keeps its raw QQ number, so the model still sees who was
    /// addressed without inventing a name.
    pub fn text_resolving(&self, at_name: impl Fn(&str) -> Option<String>) -> String {
        let mut out = String::new();
        for (index, part) in self.parts.iter().enumerate() {
            match part {
                MessagePart::Text(text) => out.push_str(text),
                MessagePart::At(qq) => {
                    out.push('@');
                    out.push_str(&at_name(qq).unwrap_or_else(|| qq.clone()));
                    // The next text segment usually carries its own leading space; adding one
                    // here too would double it.
                    let next_has_space = self.parts.get(index + 1).is_some_and(|next| match next {
                        MessagePart::Text(text) => text.starts_with(char::is_whitespace),
                        MessagePart::At(_) => false,
                    });
                    if !next_has_space {
                        out.push(' ');
                    }
                }
            }
        }
        normalize_whitespace(&out)
    }

    /// Chat text with `at` targets left as raw QQ numbers.
    pub fn text(&self) -> String {
        self.text_resolving(|_| None)
    }
}

/// Parse OneBot 11 message payload (supports both array segments and CQ-code raw strings).
pub fn parse_onebot_message(
    event: &Value,
    self_id: &str,
    is_bot_message: impl Fn(&str) -> bool,
) -> ParsedOneBotMessage {
    let mut mentioned_or_replied = false;
    let mut parts: Vec<MessagePart> = Vec::new();
    let mut image_urls: Vec<String> = Vec::new();
    let mut reply_to_id: Option<String> = None;

    if let Some(arr) = event.get("message").and_then(|v| v.as_array()) {
        for seg in arr {
            let seg_type = seg.get("type").and_then(|v| v.as_str()).unwrap_or_default();
            let data = seg.get("data");
            match seg_type {
                "text" => {
                    if let Some(t) = data.and_then(|d| d.get("text")).and_then(|v| v.as_str()) {
                        parts.push(MessagePart::Text(t.to_string()));
                    }
                }
                "at" => {
                    let target = value_to_id(data.and_then(|d| d.get("qq"))).unwrap_or_default();
                    if !self_id.is_empty() && target == self_id {
                        mentioned_or_replied = true;
                    } else if target != "all" && !target.is_empty() {
                        parts.push(MessagePart::At(target));
                    }
                }
                "reply" => {
                    if let Some(rid) = value_to_id(data.and_then(|d| d.get("id"))) {
                        if is_bot_message(&rid) {
                            mentioned_or_replied = true;
                        }
                        if reply_to_id.is_none() {
                            reply_to_id = Some(rid);
                        }
                    }
                }
                "image" => {
                    let url = ["url", "file"].iter().find_map(|key| {
                        data.and_then(|d| d.get(*key))
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| s.starts_with("http://") || s.starts_with("https://"))
                    });
                    match url {
                        Some(url) => image_urls.push(url.to_string()),
                        None => parts.push(MessagePart::Text("[图片]".to_string())),
                    }
                }
                _ => {}
            }
        }
        return ParsedOneBotMessage {
            parts,
            mentioned_or_replied,
            image_urls,
            reply_to_id,
        };
    }

    // Fallback: CQ-code string format (`message` or `raw_message`)
    let raw = event
        .get("message")
        .and_then(|v| v.as_str())
        .or_else(|| event.get("raw_message").and_then(|v| v.as_str()))
        .unwrap_or_default();

    let mut out = String::with_capacity(raw.len());
    let mut cursor = raw;
    while let Some(start) = cursor.find("[CQ:") {
        out.push_str(&cursor[..start]);
        let rest = &cursor[start..];
        let Some(end) = rest.find(']') else {
            out.push_str(rest);
            cursor = "";
            break;
        };
        let tag = &rest[4..end];
        let mut iter = tag.split(',');
        let cq_type = iter.next().unwrap_or_default();
        let params: HashMap<&str, &str> = iter.filter_map(|kv| kv.split_once('=')).collect();
        match cq_type {
            "at" => {
                let target = params.get("qq").copied().unwrap_or_default();
                if !self_id.is_empty() && target == self_id {
                    mentioned_or_replied = true;
                } else if target != "all" && !target.is_empty() {
                    if !out.is_empty() {
                        parts.push(MessagePart::Text(std::mem::take(&mut out)));
                    }
                    parts.push(MessagePart::At(target.to_string()));
                }
            }
            "reply" => {
                if let Some(&rid) = params.get("id") {
                    let rid = rid.trim();
                    if !rid.is_empty() {
                        if is_bot_message(rid) {
                            mentioned_or_replied = true;
                        }
                        if reply_to_id.is_none() {
                            reply_to_id = Some(rid.to_string());
                        }
                    }
                }
            }
            "image" => {
                let url = ["url", "file"]
                    .iter()
                    .find_map(|key| params.get(*key))
                    .map(|s| s.trim())
                    .filter(|s| s.starts_with("http://") || s.starts_with("https://"));
                match url {
                    Some(url) => image_urls.push(url.to_string()),
                    None => out.push_str("[图片]"),
                }
            }
            _ => {}
        }
        cursor = &rest[end + 1..];
    }
    out.push_str(cursor);
    if !out.is_empty() {
        parts.push(MessagePart::Text(out));
    }

    ParsedOneBotMessage {
        parts,
        mentioned_or_replied,
        image_urls,
        reply_to_id,
    }
}

fn value_to_id(v: Option<&Value>) -> Option<String> {
    match v? {
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() {
                None
            } else {
                Some(trimmed.to_string())
            }
        }
        Value::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn normalize_whitespace(s: &str) -> String {
    s.replace('\r', "")
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The dedicated path verifies its named account. The generic path requires exactly one
/// enabled account with the supplied credential (or exactly one without a configured token).
pub fn resolve_reverse_ws_account(
    db: &Db,
    account_id: Option<&str>,
    provided_token: Option<&str>,
) -> Option<String> {
    fn configured_token(ch: &crate::db::ChannelRecord) -> Option<&str> {
        ch.secondary_value
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    if let Some(id) = account_id {
        let ch = db.get_channel(id).ok().flatten()?;
        let expected = configured_token(&ch);
        return (ch.kind == ChannelKind::Qq
            && ch.enabled
            && (expected.is_none() || expected == provided_token))
            .then_some(ch.id);
    }

    let mut matching = db
        .list_channels_by_kind(ChannelKind::Qq)
        .ok()?
        .into_iter()
        .filter(|ch| ch.enabled && configured_token(ch) == provided_token);
    let id = matching.next()?.id;
    matching.next().is_none().then_some(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::policy::{ChatReplyInput, evaluate_chat_reply};
    use crate::types::{ChatPolicyDto, ChatReplyMode, SoulConfigDto, UpdateChatPolicyRequest};
    use chrono::NaiveTime;
    use std::collections::HashSet;

    #[test]
    fn parses_onebot_array_segments_and_mention() {
        let ev = json!({
            "message": [
                { "type": "at", "data": { "qq": "10086" } },
                { "type": "text", "data": { "text": " 帮我查一下今天深圳天气 " } }
            ]
        });
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        assert!(parsed.mentioned_or_replied);
        assert_eq!(parsed.text(), "帮我查一下今天深圳天气");
    }

    #[test]
    fn at_all_does_not_count_as_direct_bot_mention() {
        let ev = json!({
            "message": [
                { "type": "at", "data": { "qq": "all" } },
                { "type": "text", "data": { "text": "明天上午 10 点开会" } }
            ]
        });
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        assert!(!parsed.mentioned_or_replied);
        assert_eq!(parsed.text(), "明天上午 10 点开会");
    }

    #[test]
    fn parses_cq_code_reply_to_bot_message() {
        let ev = json!({
            "message": "[CQ:reply,id=998877] 刚才那个链接打不开呀"
        });
        let parsed = parse_onebot_message(&ev, "10086", |id| id == "998877");
        assert!(parsed.mentioned_or_replied);
        assert_eq!(parsed.text(), "刚才那个链接打不开呀");

        let other = parse_onebot_message(&ev, "10086", |_| false);
        assert!(!other.mentioned_or_replied);
    }

    #[test]
    fn parses_image_segments_with_urls_and_cq_fallback() {
        let ev = json!({
            "message": [
                { "type": "image", "data": { "url": "https://multimedia.nt.qq.com.cn/a.jpg", "file": "abc.jpg" } },
                { "type": "text", "data": { "text": " 看看这个 " } }
            ]
        });
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        assert_eq!(
            parsed.image_urls,
            vec!["https://multimedia.nt.qq.com.cn/a.jpg"]
        );
        assert_eq!(parsed.text(), "看看这个");

        let cq = json!({ "message": "[CQ:image,file=abc.jpg,url=https://example.com/x.png]" });
        let parsed_cq = parse_onebot_message(&cq, "10086", |_| false);
        assert_eq!(parsed_cq.image_urls, vec!["https://example.com/x.png"]);
        assert!(parsed_cq.text().is_empty());

        let no_url = json!({ "message": [{ "type": "image", "data": { "file": "abc.jpg" } }] });
        let fallback = parse_onebot_message(&no_url, "10086", |_| false);
        assert!(fallback.image_urls.is_empty());
        assert_eq!(fallback.text(), "[图片]");
    }

    #[test]
    fn builds_qq_segments_with_reply_and_at_mentions() {
        let mentions = vec![
            OutboundMention {
                name: "阿强".to_string(),
                handle: "10001".to_string(),
            },
            OutboundMention {
                name: "小美".to_string(),
                handle: "10002".to_string(),
            },
        ];
        let segments = build_qq_text_segments("@阿强 今晚打桌游吗", &mentions, Some("9001"));
        assert_eq!(
            segments,
            vec![
                json!({ "type": "reply", "data": { "id": "9001" } }),
                json!({ "type": "at", "data": { "qq": "10001" } }),
                json!({ "type": "text", "data": { "text": " 今晚打桌游吗" } }),
            ]
        );

        let multi = build_qq_text_segments("你好 @小美 @阿强", &mentions, None);
        assert_eq!(
            multi,
            vec![
                json!({ "type": "text", "data": { "text": "你好 " } }),
                json!({ "type": "at", "data": { "qq": "10002" } }),
                json!({ "type": "text", "data": { "text": " " } }),
                json!({ "type": "at", "data": { "qq": "10001" } }),
            ]
        );

        // Unknown @name stays plain text, non-numeric handles degrade to text
        let plain = build_qq_text_segments("@路人 看 @阿强", &mentions, None);
        assert_eq!(
            plain,
            vec![
                json!({ "type": "text", "data": { "text": "@路人 看 " } }),
                json!({ "type": "at", "data": { "qq": "10001" } }),
            ]
        );
    }

    #[test]
    fn multi_group_qq_isolation_and_cross_platform_identity() {
        let db = Db::open_in_memory().unwrap();
        // Create two independent QQ groups
        let g1 = db
            .upsert_external_conversation(
                ChannelKind::Qq,
                "group:111111",
                "开发吐槽群",
                true,
                "阿强",
            )
            .unwrap();
        let g2 = db
            .upsert_external_conversation(
                ChannelKind::Qq,
                "group:222222",
                "周末桌游群",
                true,
                "阿强",
            )
            .unwrap();

        // Group 1 is smart mode, Group 2 is muted
        let p1 = db
            .update_chat_policy(&UpdateChatPolicyRequest {
                channel: ChannelKind::Qq,
                external_id: "group:111111".to_string(),
                is_group: true,
                reply_mode: ChatReplyMode::Smart,
                cooldown_seconds: 60,
                daily_proactive_limit: 20,
                quiet_hours_start: None,
                quiet_hours_end: None,
                trigger_keywords: None,
                context_history_limit: None,
                reply_length: None,
                custom_instruction: None,
                allow_tools: None,
                allow_image_gen: None,
                allow_routine_tools: None,
                enable_memory_digest: None,
                allow_cross_chat_memory: None,
            })
            .unwrap();
        let p2 = db
            .update_chat_policy(&UpdateChatPolicyRequest {
                channel: ChannelKind::Qq,
                external_id: "group:222222".to_string(),
                is_group: true,
                reply_mode: ChatReplyMode::Muted,
                cooldown_seconds: 60,
                daily_proactive_limit: 20,
                quiet_hours_start: None,
                quiet_hours_end: None,
                trigger_keywords: None,
                context_history_limit: None,
                reply_length: None,
                custom_instruction: None,
                allow_tools: None,
                allow_image_gen: None,
                allow_routine_tools: None,
                enable_memory_digest: None,
                allow_cross_chat_memory: None,
            })
            .unwrap();

        // Bind QQ + Telegram identities to the same Person
        let person = db
            .create_person(
                "阿强",
                Some("强哥"),
                "好朋友",
                "喜欢桌游和 Rust",
                &["桌游".to_string()],
            )
            .unwrap();
        db.link_person_identity(&person.id, ChannelKind::Qq, "556677", "阿强")
            .unwrap();
        db.link_person_identity(&person.id, ChannelKind::Telegram, "@aqiang", "Aqiang")
            .unwrap();

        assert_eq!(
            db.find_person_by_identity(ChannelKind::Qq, "556677")
                .unwrap()
                .unwrap()
                .id,
            db.find_person_by_identity(ChannelKind::Telegram, "@aqiang")
                .unwrap()
                .unwrap()
                .id
        );

        let soul: SoulConfigDto = db.get_soul_config().unwrap();
        let noon = NaiveTime::from_hms_opt(12, 30, 0).unwrap();

        // Group 1 chimes in on group lore; Group 2 stays completely silent even if mentioned
        let d1 = evaluate_chat_reply(&ChatReplyInput {
            is_group: true,
            mentioned_or_replied: false,
            content: "测试服又回炉重造了",
            bot_name: &soul.bot_name,
            policy: Some(&p1),
            soul: &soul,
            group_lore_phrases: &["回炉重造".to_string()],
            seconds_since_last_reply: Some(300),
            arrival_after_delivery: None,
            assistant_replies_today: 1,
            current_local_time: noon,
        });
        assert!(matches!(
            d1,
            crate::core::policy::ChatReplyDecision::SmartCandidate(_)
        ));

        let d2 = evaluate_chat_reply(&ChatReplyInput {
            is_group: true,
            mentioned_or_replied: true,
            content: "@BeBot 今晚打狼人杀吗",
            bot_name: &soul.bot_name,
            policy: Some(&p2),
            soul: &soul,
            group_lore_phrases: &[],
            seconds_since_last_reply: None,
            arrival_after_delivery: None,
            assistant_replies_today: 0,
            current_local_time: noon,
        });
        assert!(matches!(
            d2,
            crate::core::policy::ChatReplyDecision::Skip(_)
        ));

        // Ensure ChatPolicyDto listing returns both QQ groups independently
        let overview = db.get_chat_policy_overview().unwrap();
        let all_policies: Vec<ChatPolicyDto> = overview.policies;
        let qq_ids: HashSet<String> = all_policies
            .into_iter()
            .filter(|p| p.channel == ChannelKind::Qq)
            .filter_map(|p| p.conversation_id)
            .collect();
        assert!(qq_ids.contains(&g1.id));
        assert!(qq_ids.contains(&g2.id));
    }

    // ── quote + mention parsing ──────────────────────────────────────────────

    use crate::channels::ConnectionHandle;
    use crate::channels::tests::test_db_and_brain;
    use std::sync::atomic::Ordering;
    use tokio::io::AsyncWriteExt;

    fn message_frame(message: Value, is_group: bool) -> Value {
        let mut frame = json!({
            "post_type": "message",
            "message_type": if is_group { "group" } else { "private" },
            "user_id": 1001,
            "message_id": 501,
            "self_id": 10086,
            "sender": { "card": "阿强", "nickname": "阿强" },
            "message": message,
        });
        if is_group {
            frame["group_id"] = json!(555);
        }
        frame
    }

    fn fake_socket(hub: &QqHub, tx: mpsc::UnboundedSender<String>) -> SocketLease {
        hub.attach_socket(tx, &InstanceGuard::new(), &CancellationToken::new())
            .unwrap()
    }

    fn session_with(db: &Db, brain: &Brain, hub: &QqHub) -> OneBotSession {
        OneBotSession::new(
            "acct-1",
            hub.active_connection().expect("test connection"),
            db.clone(),
            brain.clone(),
            InstanceGuard::new(),
        )
    }

    #[test]
    fn reply_segment_id_is_parsed_from_segments_and_cq_codes() {
        let segments = json!({
            "message": [
                { "type": "reply", "data": { "id": "900" } },
                { "type": "text", "data": { "text": " 刚才那个" } }
            ]
        });
        let parsed = parse_onebot_message(&segments, "10086", |_| false);
        assert_eq!(parsed.reply_to_id.as_deref(), Some("900"));
        assert_eq!(parsed.text(), "刚才那个");
        assert!(!parsed.mentioned_or_replied);

        let cq = json!({ "message": "[CQ:reply,id=901] 继续" });
        let parsed_cq = parse_onebot_message(&cq, "10086", |_| false);
        assert_eq!(parsed_cq.reply_to_id.as_deref(), Some("901"));

        // No reply segment means no quote id.
        let plain = json!({ "message": [{ "type": "text", "data": { "text": "你好" } }] });
        assert_eq!(
            parse_onebot_message(&plain, "10086", |_| false).reply_to_id,
            None
        );
    }

    #[test]
    fn a_bare_mention_parses_to_empty_text_but_still_counts() {
        for message in [
            json!([{ "type": "at", "data": { "qq": "10086" } }]),
            json!("[CQ:at,qq=10086]"),
        ] {
            let frame = json!({ "message": message });
            let parsed = parse_onebot_message(&frame, "10086", |_| false);
            assert!(parsed.mentioned_or_replied);
            assert!(parsed.text().is_empty());
            assert!(parsed.image_urls.is_empty());
        }
    }

    #[test]
    fn at_segments_stay_structured_and_plain_digits_are_never_rewritten() {
        let ev = json!({
            "message": [
                { "type": "at", "data": { "qq": "10002" } },
                { "type": "text", "data": { "text": "你看到 10002 了吗" } }
            ]
        });
        let parsed = parse_onebot_message(&ev, "10086", |_| false);

        // No stored identity yet: the target keeps its raw QQ number.
        assert_eq!(parsed.text(), "@10002 你看到 10002 了吗");

        // With a stored identity only the `at` target becomes the name; the same digits in the
        // message body are ordinary text and stay as typed.
        let named = parsed.text_resolving(|qq| (qq == "10002").then(|| "小美".to_string()));
        assert_eq!(named, "@小美 你看到 10002 了吗");
    }

    #[test]
    fn cq_at_codes_are_structured_too() {
        let ev = json!({ "message": "[CQ:at,qq=10002] 找 10002 有事" });
        let parsed = parse_onebot_message(&ev, "10086", |_| false);
        let named = parsed.text_resolving(|qq| (qq == "10002").then(|| "小美".to_string()));
        assert_eq!(named, "@小美 找 10002 有事");
    }

    #[tokio::test]
    async fn at_mention_is_stored_with_the_archived_person_name() {
        let (db, brain) = test_db_and_brain();
        let person = db.create_person("小美", None, "朋友", "", &[]).unwrap();
        db.link_person_identity(&person.id, ChannelKind::Qq, "10002", "小美")
            .unwrap();
        let hub = QqHub::new();
        let (tx, _rx) = mpsc::unbounded_channel::<String>();
        let _socket = fake_socket(&hub, tx);
        let session = session_with(&db, &brain, &hub);
        let dispatcher = ConversationDispatcher::new(&_socket.cancel);

        let frame = message_frame(
            json!([
                { "type": "at", "data": { "qq": "10002" } },
                { "type": "text", "data": { "text": " 你看到 10002 了吗" } }
            ]),
            true,
        );
        session.on_frame(&dispatcher, &frame.to_string());

        let mut stored = None;
        for _ in 0..200 {
            stored = db
                .find_message_by_external_id(ChannelKind::Qq, Some("acct-1"), "group:555", "501")
                .unwrap();
            if stored.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let stored = stored.expect("群消息应写入会话");
        assert_eq!(stored.content, "@小美 你看到 10002 了吗");
        assert!(!stored.is_assistant());
    }

    #[tokio::test]
    async fn a_bare_mention_reaches_the_conversation_with_a_placeholder() {
        let (db, brain) = test_db_and_brain();
        let hub = QqHub::new();
        let (tx, _rx) = mpsc::unbounded_channel::<String>();
        let _socket = fake_socket(&hub, tx);
        let session = session_with(&db, &brain, &hub);

        let dispatcher = ConversationDispatcher::new(&_socket.cancel);
        let frame = message_frame(json!([{ "type": "at", "data": { "qq": "10086" } }]), true);
        session.on_frame(&dispatcher, &frame.to_string());

        // The message worker stores the placeholder content; the refused LLM call afterwards only
        // logs, so the stored user message is the observable part.
        let mut stored = None;
        for _ in 0..200 {
            stored = db
                .find_message_by_external_id(ChannelKind::Qq, Some("acct-1"), "group:555", "501")
                .unwrap();
            if stored.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let stored = stored.expect("仅提及机器人的消息也必须进入会话");
        assert_eq!(stored.content, PURE_MENTION_PLACEHOLDER);
        assert!(!stored.is_assistant());
    }

    #[tokio::test]
    async fn a_queued_reply_quotes_the_preceding_message_after_it_is_stored() {
        let (db, brain) = test_db_and_brain();
        let hub = QqHub::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let _socket = fake_socket(&hub, tx);
        let session = session_with(&db, &brain, &hub);
        let dispatcher = ConversationDispatcher::new(&_socket.cancel);
        let (release, blocked) = oneshot::channel();
        dispatcher
            .try_enqueue("group:555", |_| async move {
                blocked.await.unwrap();
            })
            .unwrap();

        let mut first = message_frame(json!("  上次说的   那个方案  "), true);
        first["message_id"] = json!(900);
        let reply = message_frame(json!("[CQ:reply,id=900] 那个方案怎么样了"), true);
        let mut missing = message_frame(json!("[CQ:reply,id=404404] 这是啥"), true);
        missing["message_id"] = json!(502);
        for frame in [first, reply, missing] {
            session.on_frame(&dispatcher, &frame.to_string());
        }
        assert!(
            !db.list_conversations()
                .unwrap()
                .iter()
                .any(|conv| conv.channel == ChannelKind::Qq)
        );
        release.send(()).unwrap();

        let (done, finished) = oneshot::channel();
        dispatcher
            .try_enqueue("group:555", |_| async move {
                done.send(()).unwrap();
            })
            .unwrap();
        tokio::time::timeout(Duration::from_secs(2), finished)
            .await
            .unwrap()
            .unwrap();
        let conv = db
            .list_conversations()
            .unwrap()
            .into_iter()
            .find(|conv| conv.channel == ChannelKind::Qq)
            .unwrap();
        let messages = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(messages.len(), 3);
        let quote = messages[1]
            .reply_to
            .as_ref()
            .expect("preceding message was stored");
        assert_eq!(quote.message_id, messages[0].id);
        assert_eq!(quote.sender_name, messages[0].sender_name);
        assert_eq!(quote.snippet, "上次说的 那个方案");
        assert!(messages[2].reply_to.is_none());
    }

    #[tokio::test]
    async fn smart_queued_message_cannot_bypass_cooldown_before_send_receipt() {
        use crate::channels::tests::{set_smart_test_policy, test_db_and_brain_with_gate};
        use std::sync::atomic::AtomicUsize;

        for model_mode in [false, true] {
            let calls = Arc::new(AtomicUsize::new(0));
            let (db, brain) = test_db_and_brain_with_gate(model_mode.then(|| calls.clone()));
            set_smart_test_policy(&db, ChannelKind::Qq, "group:555");
            let hub = QqHub::new();
            let (tx, mut rx) = mpsc::unbounded_channel();
            let socket = fake_socket(&hub, tx);
            let session = session_with(&db, &brain, &hub);
            let dispatcher = ConversationDispatcher::new(&socket.cancel);
            let inbound = |id, text| {
                let mut frame = message_frame(json!(text), true);
                frame["message_id"] = json!(id);
                frame["group_name"] = json!("Test group");
                session.on_frame(&dispatcher, &frame.to_string());
            };
            let receipt = |request: &Value, id| {
                assert_eq!(request["action"], "send_group_msg");
                session.on_frame(
                    &dispatcher,
                    &json!({"echo": request["echo"], "status": "ok", "data": {"message_id": id}})
                        .to_string(),
                );
            };

            tokio::time::timeout(Duration::from_secs(3), async {
                inbound(501, "[CQ:at,qq=10086] 先说说私聊");
                let first: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                inbound(502, "那如果换成群聊呢");
                let (done, finished) = oneshot::channel();
                dispatcher
                    .try_enqueue("group:555", |_| async move { done.send(()).unwrap() })
                    .unwrap();
                receipt(&first, 701);
                tokio::select! {
                    result = finished => result.unwrap(),
                    sent = rx.recv() => panic!("pre-receipt message caused an extra send: {sent:?}"),
                }
                assert_eq!(calls.load(Ordering::SeqCst), 0);
                let queued = db
                    .find_message_by_external_id(ChannelKind::Qq, Some("acct-1"), "group:555", "502")
                    .unwrap()
                    .expect("the queued message must still be stored");
                assert!(!queued.is_assistant());

                // Ensure clock resolution cannot make this post-receipt message tie the receipt.
                tokio::time::sleep(Duration::from_millis(1)).await;
                inbound(503, "那如果换成群聊呢");
                let follow_up: Value = serde_json::from_str(&rx.recv().await.unwrap()).unwrap();
                receipt(&follow_up, 703);
                assert_eq!(calls.load(Ordering::SeqCst), usize::from(model_mode));
            })
            .await
            .expect("mention and post-receipt follow-up should both reach the fake socket");
        }
    }

    #[test]
    fn reply_to_bot_falls_back_to_the_database_when_the_cache_misses() {
        let (db, brain) = test_db_and_brain();
        let conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some("acct-1"),
                "group:555",
                "测试群",
                true,
                "阿强",
            )
            .unwrap();
        db.append_message_with_attachments(
            &conv.id,
            Some("700"),
            "assistant",
            "BeBot",
            None,
            "我说过的话",
            &[],
            None,
        )
        .unwrap();
        db.append_message_with_attachments(
            &conv.id,
            Some("701"),
            "user",
            "小明",
            Some("1002"),
            "别人说的话",
            &[],
            None,
        )
        .unwrap();

        let hub = QqHub::new();
        let (tx, _rx) = mpsc::unbounded_channel();
        let _socket = fake_socket(&hub, tx);
        let session = session_with(&db, &brain, &hub);
        // The in-memory cache of sent ids is empty (as after a restart).
        assert!(!hub.is_recent_bot_message("700"));
        assert!(session.is_bot_message_id("group:555", "700"));
        assert!(!session.is_bot_message_id("group:555", "701"));
        assert!(!session.is_bot_message_id("group:555", "999999"));

        // A reply to the bot's own message still triggers the mention/reply flag.
        let frame = message_frame(
            json!([
                { "type": "reply", "data": { "id": "700" } },
                { "type": "text", "data": { "text": "你当时怎么说的" } }
            ]),
            true,
        );
        let event = session.dispatch_frame(&frame.to_string()).unwrap();
        let (parsed, _) = session.resolve_message(&event).unwrap();
        assert!(parsed.mentioned_or_replied);
    }

    // ── delivery outcome classification ──────────────────────────────────────

    use crate::types::DeliveryStatus;

    fn outbound(chat_id: &str, content: &str, media: Vec<String>) -> OutboundMessage {
        OutboundMessage {
            external_chat_id: chat_id.to_string(),
            reply_to_message_id: None,
            content: content.to_string(),
            media_paths: media,
            mentions: Vec::new(),
        }
    }

    fn temp_media(name: &str) -> String {
        let path =
            std::env::temp_dir().join(format!("bebot-qq-{}-{name}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nfake").unwrap();
        path.to_string_lossy().to_string()
    }

    /// A hub with a live sender whose actions are answered by `respond`; returns the hub, the
    /// number of actions it saw, and the responder task.
    fn connected_hub(
        respond: impl Fn(&Value) -> Value + Send + 'static,
    ) -> (
        QqHub,
        Arc<std::sync::atomic::AtomicUsize>,
        tokio::task::JoinHandle<()>,
    ) {
        let hub = QqHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let socket = fake_socket(&hub, tx);
        let seen = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = seen.clone();
        let responder_hub = hub.active_connection().unwrap();
        let handle = tokio::spawn(async move {
            let _socket = socket;
            while let Some(raw) = rx.recv().await {
                counter.fetch_add(1, Ordering::SeqCst);
                let Ok(val) = serde_json::from_str::<Value>(&raw) else {
                    continue;
                };
                let echo = val
                    .get("echo")
                    .and_then(|v| v.as_str())
                    .unwrap_or_default()
                    .to_string();
                let mut reply = respond(&val);
                reply["echo"] = Value::String(echo.clone());
                responder_hub.resolve_rpc(&echo, reply);
            }
        });
        (hub, seen, handle)
    }

    #[tokio::test]
    async fn a_successful_send_is_sent_with_the_onebot_message_id() {
        let (hub, seen, responder) =
            connected_hub(|_| json!({"status": "ok", "data": {"message_id": 42}}));
        let outcome = hub.send(outbound("group:123", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("42"));
        assert!(hub.is_recent_bot_message("42"));
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        responder.abort();
    }

    #[tokio::test]
    async fn a_successful_send_without_an_id_is_still_sent() {
        let (hub, _, responder) = connected_hub(|_| json!({"status": "ok", "data": {}}));
        let outcome = hub.send(outbound("group:123", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id, None);
        responder.abort();
    }

    #[tokio::test]
    async fn a_failed_onebot_status_is_failed_with_its_wording() {
        let (hub, _, responder) =
            connected_hub(|_| json!({"status": "failed", "wording": "群不存在"}));
        let outcome = hub.send(outbound("group:123", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        let detail = outcome.detail.unwrap_or_default();
        assert!(detail.contains("群不存在"), "{detail}");
        responder.abort();
    }

    #[tokio::test]
    async fn a_disconnected_hub_fails_without_trying() {
        let hub = QqHub::new();
        let outcome = hub.send(outbound("group:123", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert_eq!(outcome.detail.as_deref(), Some("QQ（OneBot 11）当前未连接"));
    }

    #[tokio::test]
    async fn a_send_that_never_gets_a_response_is_unknown() {
        let hub = QqHub::new();
        let (tx, _rx) = mpsc::unbounded_channel::<String>();
        let _socket = fake_socket(&hub, tx);
        let outcome = hub.send(outbound("group:123", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Unknown);
        assert!(outcome.detail.unwrap_or_default().contains("超时"));
    }

    #[tokio::test]
    async fn text_sent_with_an_unreadable_image_is_partial() {
        let (hub, seen, responder) =
            connected_hub(|_| json!({"status": "ok", "data": {"message_id": 9}}));
        let outcome = hub
            .send(outbound(
                "group:123",
                "看这张图",
                vec!["/definitely/not/here.png".to_string()],
            ))
            .await;
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("9"));
        let detail = outcome.detail.unwrap_or_default();
        assert!(detail.contains("无法读取"), "{detail}");
        // The readable part still went out.
        assert_eq!(seen.load(Ordering::SeqCst), 1);
        responder.abort();
    }

    #[tokio::test]
    async fn only_unreadable_media_is_failed_without_calling_onebot() {
        let (hub, seen, responder) =
            connected_hub(|_| json!({"status": "ok", "data": {"message_id": 9}}));
        let outcome = hub
            .send(outbound(
                "group:123",
                "",
                vec!["/definitely/not/here.png".to_string()],
            ))
            .await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert!(outcome.detail.unwrap_or_default().contains("无法读取"));
        assert_eq!(seen.load(Ordering::SeqCst), 0, "不得发送空的消息段");
        responder.abort();
    }

    #[tokio::test]
    async fn a_readable_image_is_sent_as_a_base64_segment() {
        let (hub, _, responder) = connected_hub(|action| {
            let segments = action
                .pointer("/params/message")
                .cloned()
                .unwrap_or(Value::Null);
            json!({"status": "ok", "data": {"message_id": 11}, "seen": segments})
        });
        let media = temp_media("photo.png");
        let outcome = hub.send(outbound("group:123", "图来了", vec![media])).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("11"));
        responder.abort();
    }

    // ── connection lifecycle ─────────────────────────────────────────────────

    async fn fake_rpc_echo(rx: &mut mpsc::UnboundedReceiver<String>) -> String {
        let raw = tokio::time::timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        serde_json::from_str::<Value>(&raw).unwrap()["echo"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn start_fake_rpc(hub: &QqHub) -> tokio::task::JoinHandle<Result<Value, RpcError>> {
        let hub = hub.clone();
        tokio::spawn(async move { hub.call_action("get_login_info", json!({}), 5_000).await })
    }

    #[tokio::test]
    async fn qq_replacement_rejects_a_late_attach_and_ignores_old_socket_cleanup_and_receipts() {
        let (db, brain) = test_db_and_brain();
        let manager = crate::channels::ChannelManager::new(db.clone(), brain.clone());
        let (hub, old) = manager.register_qq_reverse_connection("acct-1").await;
        let (tx, mut old_rx) = mpsc::unbounded_channel();
        let old_socket = hub
            .attach_socket(tx, &old.guard(), &old.cancel_token())
            .unwrap();
        let old_session = session_with(&db, &brain, &hub);
        let old_dispatcher = ConversationDispatcher::new(&old_socket.cancel);
        let old_rpc = start_fake_rpc(&hub);
        fake_rpc_echo(&mut old_rx).await;

        let (_, new) = manager.register_qq_reverse_connection("acct-1").await;
        let (tx, mut new_rx) = mpsc::unbounded_channel();
        let new_socket = hub
            .attach_socket(tx, &new.guard(), &new.cancel_token())
            .unwrap();
        let new_session = session_with(&db, &brain, &hub);
        let new_dispatcher = ConversationDispatcher::new(&new_socket.cancel);
        let interrupted = tokio::time::timeout(Duration::from_secs(1), old_rpc)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(interrupted, Err(RpcError::Unresolved(_))));
        let (late_tx, mut late_rx) = mpsc::unbounded_channel();
        assert!(
            hub.attach_socket(late_tx, &old.guard(), &old.cancel_token())
                .is_none()
        );
        assert!(late_rx.recv().await.is_none());

        let new_rpc = start_fake_rpc(&hub);
        let echo = fake_rpc_echo(&mut new_rx).await;
        old_session.on_frame(
            &old_dispatcher,
            &json!({ "echo": echo, "data": { "marker": "old" } }).to_string(),
        );
        drop(old_socket);
        new_session.on_frame(
            &new_dispatcher,
            &json!({ "echo": echo, "data": { "marker": "new" } }).to_string(),
        );
        assert_eq!(new_rpc.await.unwrap().unwrap()["data"]["marker"], "new");

        let pending = start_fake_rpc(&hub);
        fake_rpc_echo(&mut new_rx).await;
        drop(new_socket);
        let interrupted = tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(interrupted, Err(RpcError::Unresolved(_))));
        assert!(!hub.is_connected());
    }

    #[tokio::test]
    async fn cancelling_one_rpc_does_not_touch_other_requests_on_the_same_socket() {
        let hub = QqHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let _socket = fake_socket(&hub, tx);
        let connection = hub.active_connection().unwrap();
        let cancelled = start_fake_rpc(&hub);
        let cancelled_echo = fake_rpc_echo(&mut rx).await;
        let pending = start_fake_rpc(&hub);
        let pending_echo = fake_rpc_echo(&mut rx).await;

        cancelled.abort();
        assert!(cancelled.await.unwrap_err().is_cancelled());
        assert!(
            !hub.state
                .lock()
                .unwrap()
                .pending_rpc
                .contains_key(&cancelled_echo)
        );
        assert!(connection.resolve_rpc(&pending_echo, json!({ "status": "ok" })));
        assert_eq!(pending.await.unwrap().unwrap()["status"], "ok");
    }

    #[test]
    fn group_info_requests_do_not_accumulate() {
        let hub = QqHub::new();
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let _socket = fake_socket(&hub, tx);

        hub.request_group_info("555");
        assert!(rx.try_recv().is_ok(), "第一次请求发送");
        hub.request_group_info("555");
        assert!(rx.try_recv().is_err(), "等待响应期间不重复请求");

        // The response frees the entry, so a later message asks again.
        hub.finish_group_info_request("bebot:group_info:555");
        hub.request_group_info("555");
        assert!(rx.try_recv().is_ok(), "响应之后可以再次请求");

        // An unanswered request expires instead of blocking the group forever.
        std::thread::sleep(PENDING_GROUP_INFO_TTL + Duration::from_millis(20));
        hub.request_group_info("555");
        assert!(rx.try_recv().is_ok(), "TTL 过期后重新请求");

        // A detach clears whatever is left.
        hub.reset_connection();
        assert!(hub.state.lock().unwrap().pending_group_info.is_empty());
        assert!(hub.state.lock().unwrap().group_names.is_empty());
    }

    #[tokio::test]
    async fn full_chat_queue_keeps_ws_rpc_and_control_responsive() {
        async fn next_action(
            ws: &mut tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
        ) -> Value {
            let frame = tokio::time::timeout(Duration::from_secs(2), ws.next())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            serde_json::from_str(frame.to_text().unwrap()).unwrap()
        }

        let (db, brain) = test_db_and_brain();
        let account = db
            .create_channel(ChannelKind::Qq, "Test QQ", true, "", None, None)
            .unwrap();
        let hub = QqHub::new();
        let cancel = CancellationToken::new();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let worker = tokio::spawn(run_forward_ws_loop(
            account.id.clone(),
            hub.clone(),
            db.clone(),
            brain,
            format!("ws://{}", listener.local_addr().unwrap()),
            String::new(),
            cancel.clone(),
            InstanceGuard::new(),
        ));
        let (tcp, _) = tokio::time::timeout(Duration::from_secs(2), listener.accept())
            .await
            .unwrap()
            .unwrap();
        let mut ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
        let login = next_action(&mut ws).await;
        assert_eq!(login["action"], "get_login_info");

        let images = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/slow.png", images.local_addr().unwrap());
        let first = message_frame(json!([{ "type": "image", "data": { "url": url } }]), true);
        ws.send(TungMessage::Text(first.to_string().into()))
            .await
            .unwrap();
        let group = next_action(&mut ws).await;
        assert_eq!(group["action"], "get_group_info");
        let (mut stalled, _) = tokio::time::timeout(Duration::from_secs(2), images.accept())
            .await
            .unwrap()
            .unwrap();

        // One running job plus 15 waiting fills the group. Message 517 must be dropped.
        for id in 502..=517 {
            let mut frame = message_frame(json!("hello"), true);
            frame["group_name"] = json!("Test group");
            frame["message_id"] = json!(id);
            ws.send(TungMessage::Text(frame.to_string().into()))
                .await
                .unwrap();
        }
        let send = tokio::spawn({
            let hub = hub.clone();
            async move {
                hub.call_action("send_group_msg", json!({"group_id": 555}), 2000)
                    .await
            }
        });
        let sent = next_action(&mut ws).await;
        assert_eq!(sent["action"], "send_group_msg");
        for response in [
            json!({"echo": login["echo"], "data": {"user_id": 10086, "nickname": "Test Bot"}}),
            json!({"echo": group["echo"], "data": {"group_name": "Control response"}}),
            json!({"echo": sent["echo"], "status": "ok", "data": {"message_id": 7}}),
        ] {
            ws.send(TungMessage::Text(response.to_string().into()))
                .await
                .unwrap();
        }
        assert_eq!(send.await.unwrap().unwrap()["data"]["message_id"], 7);
        assert_eq!(
            db.get_channel(&account.id).unwrap().unwrap().account_label,
            "QQ 10086 (Test Bot)"
        );
        assert_eq!(
            hub.cached_group_name("555").as_deref(),
            Some("Control response")
        );

        stalled
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        drop(stalled);
        let stored = |id| {
            db.find_message_by_external_id(ChannelKind::Qq, Some(&account.id), "group:555", id)
                .unwrap()
                .is_some()
        };
        let wait_for_message = |id| async move {
            tokio::time::timeout(Duration::from_secs(2), async {
                while !stored(id) {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
            })
            .await
            .unwrap();
        };
        wait_for_message("516").await;
        let mut sentinel = message_frame(json!("after overload"), true);
        sentinel["message_id"] = json!(518);
        ws.send(TungMessage::Text(sentinel.to_string().into()))
            .await
            .unwrap();
        wait_for_message("518").await;
        assert!(!stored("517"));

        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), worker)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test]
    async fn cancelling_a_reverse_ws_connection_closes_the_socket() {
        let (db, brain) = test_db_and_brain();
        let created = db
            .create_channel(ChannelKind::Qq, "测试 QQ", true, "", None, None)
            .unwrap();
        let hub = QqHub::new();
        let handle = ConnectionHandle::new();

        let account_id = created.id.clone();
        let app_hub = hub.clone();
        let app_db = db.clone();
        let app_brain = brain.clone();
        let app_handle = handle.clone();
        let app = axum::Router::new().route(
            "/ws",
            axum::routing::get(move |ws: axum::extract::ws::WebSocketUpgrade| {
                let account_id = account_id.clone();
                let hub = app_hub.clone();
                let db = app_db.clone();
                let brain = app_brain.clone();
                let handle = app_handle.clone();
                async move {
                    ws.on_upgrade(move |socket| {
                        handle_reverse_ws(account_id, socket, hub, db, brain, handle)
                    })
                }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let (mut client, _) = tokio_tungstenite::connect_async(format!("ws://{addr}/ws"))
            .await
            .unwrap();
        for _ in 0..200 {
            if handle.guard().is_current() && channel_state(&db, &created.id) == "connected" {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(channel_state(&db, &created.id), "connected");
        assert!(hub.is_connected());

        handle.cancel_token().cancel();
        let closed = tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                match client.next().await {
                    Some(Ok(TungMessage::Close(_))) | None | Some(Err(_)) => break,
                    _ => {}
                }
            }
        })
        .await;
        assert!(closed.is_ok(), "取消后必须关闭反向 WebSocket");

        for _ in 0..200 {
            if channel_state(&db, &created.id) == "disconnected" && !hub.is_connected() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(channel_state(&db, &created.id), "disconnected");
        assert!(!hub.is_connected(), "断开后不得留下发送端");
        server.abort();
    }

    fn channel_state(db: &Db, id: &str) -> String {
        db.get_channel(id)
            .unwrap()
            .map(|ch| ch.status)
            .unwrap_or_default()
    }
}
