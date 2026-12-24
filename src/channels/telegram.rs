use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use reqwest::Client;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::channels::{
    ConnectionHandle, ConversationDispatcher, InstanceGuard, record_delivery,
    strip_local_media_markdown, write_channel_state,
};
use crate::core::Brain;
use crate::core::channel::{
    ChannelAdapter, DeliveryOutcome, InboundMessage, OutboundMention, OutboundMessage,
    OutboundPart, split_mentions,
};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::types::{ChannelKind, ConversationDetailFieldDto, MessageQuoteDto, quote_snippet};

const DEFAULT_API_BASE: &str = "https://api.telegram.org";

/// Backoff between initial `getMe` attempts. Small in tests so a retry loop can be observed
/// without slowing the suite down.
#[cfg(not(test))]
const INIT_RETRY_BASE: Duration = Duration::from_secs(3);
#[cfg(test)]
const INIT_RETRY_BASE: Duration = Duration::from_millis(10);
#[cfg(not(test))]
const INIT_RETRY_MAX: Duration = Duration::from_secs(60);
#[cfg(test)]
const INIT_RETRY_MAX: Duration = Duration::from_millis(40);

/// Pause after a failed long-poll request.
#[cfg(not(test))]
const POLL_ERROR_BACKOFF: Duration = Duration::from_secs(3);
#[cfg(test)]
const POLL_ERROR_BACKOFF: Duration = Duration::from_millis(10);

/// Consecutive `getUpdates` failures that flip the channel to disconnected.
const MAX_CONSECUTIVE_POLL_FAILURES: u32 = 3;

#[derive(Clone)]
pub struct TelegramAdapter {
    token: String,
    client: Client,
    api_base: String,
}

impl TelegramAdapter {
    pub fn new(token: String, proxy_url: Option<&str>) -> AppResult<Self> {
        Self::build(token, proxy_url, DEFAULT_API_BASE, Duration::from_secs(40))
    }

    fn build(
        token: String,
        proxy_url: Option<&str>,
        api_base: &str,
        timeout: Duration,
    ) -> AppResult<Self> {
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(15).min(timeout))
            .timeout(timeout);
        if let Some(proxy_str) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
            let proxy = reqwest::Proxy::all(proxy_str)
                .map_err(|e| AppError::BadRequest(format!("Telegram 代理地址无效: {e}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder
            .build()
            .map_err(|e| AppError::Internal(format!("构建 Telegram 客户端失败: {e}")))?;
        Ok(Self {
            token,
            client,
            api_base: api_base.trim_end_matches('/').to_string(),
        })
    }

    /// Adapter pointed at a local mock server, for tests.
    #[cfg(test)]
    pub(crate) fn for_test(api_base: &str) -> Self {
        Self::build(
            "123456:TEST-TOKEN".to_string(),
            None,
            api_base,
            Duration::from_secs(5),
        )
        .expect("test adapter")
    }

    /// Adapter with the account's real runtime configuration, pointed at a local gateway.
    #[cfg(test)]
    pub(super) fn for_test_account(
        token: &str,
        proxy_url: Option<&str>,
        api_base: &str,
    ) -> AppResult<Self> {
        Self::build(
            token.to_owned(),
            proxy_url,
            api_base,
            Duration::from_secs(5),
        )
    }

    /// Adapter pointed at a local mock server with a short request timeout, for tests that need
    /// a real transport timeout.
    #[cfg(test)]
    pub(crate) fn for_test_with_timeout(api_base: &str, timeout: Duration) -> Self {
        Self::build("123456:TEST-TOKEN".to_string(), None, api_base, timeout).expect("test adapter")
    }

    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{}", self.api_base, self.token, method)
    }

    /// Verify the bot token. Failures are split into ones that need a configuration change and
    /// temporary ones the polling loop may retry.
    pub async fn get_me(&self) -> Result<TgUser, TelegramInitError> {
        let resp = self
            .client
            .get(self.url("getMe"))
            .send()
            .await
            .map_err(|err| TelegramInitError::Transient(format!("请求 getMe 失败：{err}")))?;
        let status = resp.status();
        if matches!(status.as_u16(), 401 | 403 | 404) {
            let body = resp.text().await.unwrap_or_default();
            return Err(TelegramInitError::Config(config_problem(
                status.as_u16(),
                &body,
            )));
        }
        if !status.is_success() {
            return Err(TelegramInitError::Transient(format!(
                "Telegram getMe HTTP {status}"
            )));
        }
        let parsed: TgResponse<TgUser> = resp.json().await.map_err(|err| {
            TelegramInitError::Transient(format!("Telegram getMe 响应无法解析：{err}"))
        })?;
        if !parsed.ok {
            let description = parsed
                .description
                .unwrap_or_else(|| "Telegram getMe 失败".to_string());
            return Err(describe_problem(&description));
        }
        parsed
            .result
            .ok_or_else(|| TelegramInitError::Transient("Telegram getMe 缺少结果".to_string()))
    }

    pub async fn get_chat_detail(
        &self,
        chat_id: &str,
    ) -> AppResult<Vec<ConversationDetailFieldDto>> {
        let resp: TgResponse<TgChatFullInfo> = self
            .client
            .get(self.url("getChat"))
            .query(&[("chat_id", chat_id)])
            .timeout(Duration::from_secs(6))
            .send()
            .await?
            .json()
            .await?;

        if !resp.ok {
            return Err(AppError::Upstream(
                resp.description
                    .unwrap_or_else(|| "Telegram getChat 失败".to_string()),
            ));
        }
        let info = resp
            .result
            .ok_or_else(|| AppError::Upstream("Telegram getChat 缺少结果".to_string()))?;

        let mut fields = Vec::new();
        fields.push(ConversationDetailFieldDto {
            label: "Chat ID".to_string(),
            value: info.id.to_string(),
        });

        let kind_label = match info.kind.as_str() {
            "private" => "私聊 (private)",
            "group" => "普通群组 (group)",
            "supergroup" => "超级群组 (supergroup)",
            "channel" => "频道 (channel)",
            other => other,
        };
        fields.push(ConversationDetailFieldDto {
            label: "会话类型".to_string(),
            value: kind_label.to_string(),
        });

        if let Some(username) = info
            .username
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(ConversationDetailFieldDto {
                label: "用户名".to_string(),
                value: format!("@{username}"),
            });
        }

        if matches!(info.kind.as_str(), "group" | "supergroup" | "channel")
            && let Ok(http_resp) = self
                .client
                .get(self.url("getChatMemberCount"))
                .query(&[("chat_id", chat_id)])
                .timeout(Duration::from_secs(4))
                .send()
                .await
            && let Ok(count_resp) = http_resp.json::<TgResponse<i64>>().await
            && count_resp.ok
            && let Some(count) = count_resp.result
        {
            fields.push(ConversationDetailFieldDto {
                label: "成员数".to_string(),
                value: format!("{count} 人"),
            });
        }

        if let Some(desc) = info
            .description
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(ConversationDetailFieldDto {
                label: "群简介".to_string(),
                value: desc.to_string(),
            });
        }

        if let Some(bio) = info.bio.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            fields.push(ConversationDetailFieldDto {
                label: "个人简介".to_string(),
                value: bio.to_string(),
            });
        }

        if let Some(delay) = info.slow_mode_delay.filter(|&d| d > 0) {
            fields.push(ConversationDetailFieldDto {
                label: "慢速模式".to_string(),
                value: format!("每 {delay} 秒 1 条"),
            });
        }

        if let Some(link) = info
            .invite_link
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            fields.push(ConversationDetailFieldDto {
                label: "邀请链接".to_string(),
                value: link.to_string(),
            });
        }

        Ok(fields)
    }

    pub async fn send_typing(&self, chat_id: &str) {
        let _ = self
            .client
            .post(self.url("sendChatAction"))
            .json(&json!({
                "chat_id": chat_id,
                "action": "typing"
            }))
            .send()
            .await;
    }

    async fn download_file(&self, file_id: &str) -> AppResult<DownloadedFile> {
        let resp: TgResponse<TgFile> = self
            .client
            .get(self.url("getFile"))
            .query(&[("file_id", file_id)])
            .timeout(Duration::from_secs(15))
            .send()
            .await?
            .json()
            .await?;
        if !resp.ok {
            return Err(AppError::Upstream(
                resp.description
                    .unwrap_or_else(|| "Telegram getFile 失败".to_string()),
            ));
        }
        let file_path = resp
            .result
            .and_then(|f| f.file_path)
            .filter(|p| !p.trim().is_empty())
            .ok_or_else(|| AppError::Upstream("Telegram getFile 缺少 file_path".to_string()))?;
        let url = format!("{}/file/bot{}/{}", self.api_base, self.token, file_path);
        let resp = self
            .client
            .get(&url)
            .timeout(Duration::from_secs(30))
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(AppError::Upstream(format!(
                "Telegram 下载文件失败: HTTP {}",
                resp.status()
            )));
        }
        let mime_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(ToString::to_string);
        let bytes = resp.bytes().await?.to_vec();
        let filename = file_path.rsplit('/').next().map(ToString::to_string);
        Ok(DownloadedFile {
            bytes,
            mime_type,
            filename,
        })
    }

    async fn get_updates(&self, offset: i64) -> AppResult<Vec<TgUpdate>> {
        let resp = self
            .client
            .get(self.url("getUpdates"))
            .query(&[
                ("timeout", "25"),
                ("offset", &offset.to_string()),
                ("allowed_updates", "[\"message\"]"),
            ])
            .send()
            .await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Upstream(format!(
                "Telegram getUpdates HTTP {status}: {}",
                clip_detail(&body)
            )));
        }
        let resp: TgResponse<Vec<TgUpdate>> = resp.json().await?;
        if !resp.ok {
            return Err(AppError::Upstream(
                resp.description
                    .unwrap_or_else(|| "Telegram getUpdates 失败".to_string()),
            ));
        }
        Ok(resp.result.unwrap_or_default())
    }
}

#[async_trait]
impl ChannelAdapter for TelegramAdapter {
    async fn send(&self, msg: OutboundMessage) -> DeliveryOutcome {
        self.deliver(msg, None).await
    }
}

/// What one part of an outbound message did.
enum PartResult {
    /// The platform accepted the part; the id is unknown when the response carried none.
    Confirmed(Option<String>),
    /// The platform rejected the part, or it could not be sent at all.
    Rejected(String),
    /// The part was attempted but the request failed in transport: delivery is unknown.
    Uncertain(String),
}

/// Running tally of the parts of one outbound message.
#[derive(Default)]
struct SendReport {
    confirmed: usize,
    first_message_id: Option<String>,
    failures: Vec<String>,
    uncertain: bool,
}

impl SendReport {
    fn record(&mut self, result: PartResult) {
        match result {
            PartResult::Confirmed(id) => {
                self.confirmed += 1;
                if self.first_message_id.is_none() {
                    self.first_message_id = id;
                }
            }
            PartResult::Rejected(detail) => self.failures.push(detail),
            PartResult::Uncertain(detail) => {
                self.uncertain = true;
                self.failures.push(detail);
            }
        }
    }

    fn finish(self) -> DeliveryOutcome {
        let failed_detail = self.failures.join("；");
        if self.confirmed > 0 {
            if self.failures.is_empty() {
                DeliveryOutcome::sent(self.first_message_id)
            } else {
                DeliveryOutcome::partial(
                    self.first_message_id,
                    format!(
                        "已确认送达 {} 部分，{} 部分失败：{failed_detail}",
                        self.confirmed,
                        self.failures.len()
                    ),
                )
            }
        } else if self.failures.is_empty() {
            DeliveryOutcome::failed("消息没有可发送的文本或图片")
        } else if self.uncertain {
            // Nothing was confirmed and at least one part died in transport, so the platform may
            // have received it: the caller must not resend automatically.
            DeliveryOutcome::unknown(failed_detail)
        } else {
            DeliveryOutcome::failed(failed_detail)
        }
    }
}

impl TelegramAdapter {
    /// Send every part of `msg` and report which parts the platform confirmed.
    pub(super) async fn deliver(
        &self,
        msg: OutboundMessage,
        owner: Option<(&InstanceGuard, &CancellationToken)>,
    ) -> DeliveryOutcome {
        let cleaned_text = strip_local_media_markdown(&msg.content);
        let trimmed = cleaned_text.trim();
        let mut report = SendReport::default();

        if !trimmed.is_empty() {
            let html_mode = split_mentions(trimmed, &msg.mentions).iter().any(|part| {
                matches!(
                    part,
                    OutboundPart::Mention(m) if is_numeric_tg_handle(&m.handle)
                )
            });
            let chunk_limit = if html_mode { 3500 } else { 4000 };
            let chunks = split_telegram_chunks(trimmed, chunk_limit);
            let chunk_total = chunks.len();
            for (index, raw_chunk) in chunks.into_iter().enumerate() {
                let (chunk, needs_html) = render_telegram_mentions(&raw_chunk, &msg.mentions);
                if chunk.trim().is_empty() {
                    continue;
                }
                let label = if chunk_total > 1 {
                    format!("文本分段 {}/{}", index + 1, chunk_total)
                } else {
                    "文本".to_string()
                };
                let mut body = json!({
                    "chat_id": msg.external_chat_id,
                    "text": chunk,
                });
                if needs_html {
                    body["parse_mode"] = json!("HTML");
                }
                if let Some(reply_id) = msg
                    .reply_to_message_id
                    .as_deref()
                    .and_then(|s| s.parse::<i64>().ok())
                {
                    body["reply_to_message_id"] = json!(reply_id);
                }
                let request = self.client.post(self.url("sendMessage")).json(&body);
                report.record(self.await_part(request, &label, owner).await);
            }
        }

        for (index, path) in msg.media_paths.iter().enumerate() {
            let label = format!("图片 {}", index + 1);
            let bytes = match tokio::fs::read(path).await {
                Ok(bytes) => bytes,
                Err(err) => {
                    report.record(PartResult::Rejected(format!(
                        "{label} 无法读取本地文件（{path}）：{err}"
                    )));
                    continue;
                }
            };
            let filename = std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("image.png")
                .to_string();
            let part = reqwest::multipart::Part::bytes(bytes).file_name(filename);
            let mut form = reqwest::multipart::Form::new()
                .text("chat_id", msg.external_chat_id.clone())
                .part("photo", part);
            if let Some(reply_id) = msg
                .reply_to_message_id
                .as_deref()
                .and_then(|s| s.parse::<i64>().ok())
            {
                form = form.text("reply_to_message_id", reply_id.to_string());
            }
            let request = self.client.post(self.url("sendPhoto")).multipart(form);
            report.record(self.await_part(request, &label, owner).await);
        }

        report.finish()
    }

    /// Perform one part's request and classify what happened.
    async fn await_part(
        &self,
        request: reqwest::RequestBuilder,
        label: &str,
        owner: Option<(&InstanceGuard, &CancellationToken)>,
    ) -> PartResult {
        let response = if let Some((guard, cancel)) = owner {
            let Some(response) = guard
                .start(async {
                    if cancel.is_cancelled() {
                        None
                    } else {
                        Some(request.send().await)
                    }
                })
                .await
                .flatten()
            else {
                return PartResult::Rejected(format!("{label} 未发送：Telegram 连接已停止"));
            };
            response
        } else {
            request.send().await
        };
        let resp = match response {
            Ok(resp) => resp,
            Err(err) => {
                return PartResult::Uncertain(format!("{label} 结果未知：请求未确认送达（{err}）"));
            }
        };
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            let detail = clip_detail(&body);
            let suffix = if detail.is_empty() {
                String::new()
            } else {
                format!(" {detail}")
            };
            return PartResult::Rejected(format!("{label} 被平台拒绝：HTTP {status}{suffix}"));
        }
        // A 2xx means the platform accepted the part; an unreadable body only costs us the id.
        match resp.json::<serde_json::Value>().await {
            Ok(val) => PartResult::Confirmed(extract_sent_message_id(&val)),
            Err(_) => PartResult::Confirmed(None),
        }
    }
}

/// Trim a platform response body to something that fits into a stored detail.
fn clip_detail(body: &str) -> String {
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 200 {
        collapsed
    } else {
        let mut out: String = collapsed.chars().take(200).collect();
        out.push('…');
        out
    }
}

/// Why the bot could not connect, and whether retrying the same configuration can help.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramInitError {
    /// Needs a configuration change (bad or missing token, bot blocked, proxy misconfigured).
    Config(String),
    /// Temporary failure: the same configuration may connect on a later attempt.
    Transient(String),
}

impl TelegramInitError {
    pub fn message(&self) -> &str {
        match self {
            Self::Config(msg) | Self::Transient(msg) => msg,
        }
    }

    pub fn needs_config_change(&self) -> bool {
        matches!(self, Self::Config(_))
    }
}

impl std::fmt::Display for TelegramInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for TelegramInitError {}

/// Message for a token/permission problem that no retry can fix.
fn config_problem(status: u16, body: &str) -> String {
    match status {
        401 => "Bot Token 无效或已失效，请在渠道配置中更新 Telegram Bot Token。".to_string(),
        403 => "Telegram 拒绝访问该 Bot（403），请检查 Bot 是否被停用或权限受限。".to_string(),
        404 => "Telegram 找不到该 Bot（404），请检查 Bot Token 是否完整。".to_string(),
        other => format!("Telegram 拒绝了配置（HTTP {other}）：{}", clip_detail(body)),
    }
}

/// Classify an `ok: false` description from Telegram: authorization wording means the
/// configuration is wrong, anything else is treated as temporary.
fn describe_problem(description: &str) -> TelegramInitError {
    let lower = description.to_lowercase();
    let needs_config = lower.contains("unauthorized")
        || lower.contains("forbidden")
        || lower.contains("not found")
        || lower.contains("invalid token");
    if needs_config {
        TelegramInitError::Config(format!(
            "Bot Token 无效或无权访问该 Bot：{}",
            clip_detail(description)
        ))
    } else {
        TelegramInitError::Transient(format!("Telegram 初始化失败：{}", clip_detail(description)))
    }
}

fn is_numeric_tg_handle(handle: &str) -> bool {
    let trimmed = handle.trim();
    !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit())
}

fn html_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn extract_sent_message_id(val: &serde_json::Value) -> Option<String> {
    val.pointer("/result/message_id")
        .and_then(|v| v.as_i64().map(|n| n.to_string()))
}

/// Render `@名字` tokens into Telegram-native mentions.
/// Username handles become `@username`; numeric handles (users without username) use an HTML
/// `tg://user?id=` link, which switches the message to HTML parse mode.
fn render_telegram_mentions(content: &str, mentions: &[OutboundMention]) -> (String, bool) {
    let parts = split_mentions(content, mentions);
    let has_numeric = parts.iter().any(|part| match part {
        OutboundPart::Mention(m) => is_numeric_tg_handle(&m.handle),
        OutboundPart::Text(_) => false,
    });
    let mut out = String::with_capacity(content.len());
    if !has_numeric {
        for (idx, part) in parts.iter().enumerate() {
            match part {
                OutboundPart::Text(text) => out.push_str(text),
                OutboundPart::Mention(m) => {
                    let username = m.handle.trim().trim_start_matches('@');
                    if !username.is_empty() {
                        out.push('@');
                        out.push_str(username);
                        if matches!(
                            parts.get(idx + 1),
                            Some(OutboundPart::Text(next))
                                if next
                                    .chars()
                                    .next()
                                    .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
                        ) {
                            out.push(' ');
                        }
                    } else {
                        out.push('@');
                        out.push_str(&m.name);
                    }
                }
            }
        }
        return (out, false);
    }
    for part in parts {
        match part {
            OutboundPart::Text(text) => out.push_str(&html_escape(&text)),
            OutboundPart::Mention(m) => {
                let handle = m.handle.trim();
                if is_numeric_tg_handle(handle) {
                    out.push_str(&format!(
                        "<a href=\"tg://user?id={}\">{}</a>",
                        handle,
                        html_escape(&format!("@{}", m.name))
                    ));
                } else {
                    let username = handle.trim_start_matches('@');
                    if !username.is_empty() {
                        out.push_str(&format!(
                            "<a href=\"https://t.me/{}\">@{}</a>",
                            html_escape(username),
                            html_escape(username)
                        ));
                    } else {
                        out.push_str(&html_escape(&format!("@{}", m.name)));
                    }
                }
            }
        }
    }
    (out, true)
}

/// Note written when the worker stops on purpose (disable, delete, or a replaced config).
const STOPPED_NOTE: &str = "Telegram 轮询已停止。";
/// Note written while the first `getMe` keeps failing but may still succeed.
const RETRYING_NOTE: &str = "连接 Telegram 失败，正在重试…";

/// Verify the token, retrying temporary failures until success, a configuration problem, or
/// cancellation.
async fn connect_with_retry(
    account_id: &str,
    adapter: &TelegramAdapter,
    db: &Db,
    cancel: &CancellationToken,
    guard: &InstanceGuard,
) -> Option<TgUser> {
    let mut backoff = INIT_RETRY_BASE;
    loop {
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => return None,
            result = guard.start(adapter.get_me()) => result?,
        };
        match result {
            Ok(user) => return Some(user),
            Err(err) if err.needs_config_change() => {
                tracing::error!(
                    account_id = %account_id,
                    "telegram bot cannot connect until its configuration is fixed"
                );
                write_channel_state(
                    guard,
                    db,
                    account_id,
                    "disconnected",
                    None,
                    Some(err.message()),
                );
                return None;
            }
            Err(err) => {
                tracing::warn!(
                    account_id = %account_id,
                    backoff_ms = backoff.as_millis() as u64,
                    "telegram bot failed to verify token, retrying"
                );
                write_channel_state(
                    guard,
                    db,
                    account_id,
                    "disconnected",
                    None,
                    Some(&format!("{RETRYING_NOTE}（{err}）")),
                );
                tokio::select! {
                    _ = cancel.cancelled() => return None,
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(INIT_RETRY_MAX);
            }
        }
    }
}

/// Same-credential runtime state: polling can be replaced without canceling accepted work.
/// `offset` also serializes pollers so the successor sees the final admission watermark.
pub(super) struct TelegramInbox {
    offset: Arc<tokio::sync::Mutex<i64>>,
    cancel: CancellationToken,
    dispatcher: ConversationDispatcher,
    config: Mutex<InboxConfig>,
}

struct InboxConfig {
    adapter: TelegramAdapter,
    allowed_groups: HashSet<String>,
    permissions: HashMap<(String, bool), Weak<ConnectionHandle>>,
}

impl TelegramInbox {
    pub(super) fn new(
        adapter: TelegramAdapter,
        allowed_groups: HashSet<String>,
        offset: Arc<tokio::sync::Mutex<i64>>,
    ) -> Self {
        let cancel = CancellationToken::new();
        Self {
            offset,
            dispatcher: ConversationDispatcher::new(&cancel),
            cancel,
            config: Mutex::new(InboxConfig {
                adapter,
                allowed_groups,
                permissions: HashMap::new(),
            }),
        }
    }

    pub(super) fn adapter(&self) -> TelegramAdapter {
        self.config.lock().unwrap().adapter.clone()
    }

    pub(super) fn has_groups(&self, groups: &HashSet<String>) -> bool {
        &self.config.lock().unwrap().allowed_groups == groups
    }

    pub(super) fn reconfigure(&self, adapter: TelegramAdapter, allowed_groups: HashSet<String>) {
        let mut config = self.config.lock().unwrap();
        config.permissions.retain(|(chat_id, is_group), weak| {
            let Some(permission) = weak.upgrade() else {
                return false;
            };
            if telegram_group_allowed(&allowed_groups, *is_group, chat_id) {
                true
            } else {
                permission.stop();
                false
            }
        });
        config.adapter = adapter;
        config.allowed_groups = allowed_groups;
    }

    pub(super) fn stop(&self) {
        let mut config = self.config.lock().unwrap();
        self.cancel.cancel();
        for permission in config
            .permissions
            .drain()
            .filter_map(|(_, weak)| weak.upgrade())
        {
            permission.stop();
        }
    }

    fn permission(&self, chat_id: &str, is_group: bool) -> Option<Arc<ConnectionHandle>> {
        let mut config = self.config.lock().unwrap();
        if self.cancel.is_cancelled()
            || !telegram_group_allowed(&config.allowed_groups, is_group, chat_id)
        {
            return None;
        }
        config
            .permissions
            .retain(|_, weak| weak.strong_count() != 0);
        let entry = config
            .permissions
            .entry((chat_id.to_owned(), is_group))
            .or_default();
        if let Some(permission) = entry.upgrade() {
            return Some(permission);
        }
        let permission = Arc::new(ConnectionHandle::new());
        *entry = Arc::downgrade(&permission);
        Some(permission)
    }
}

pub(super) async fn run_polling_loop(
    account_id: String,
    adapter: TelegramAdapter,
    db: Db,
    brain: Brain,
    inbox: Arc<TelegramInbox>,
    cancel: CancellationToken,
    guard: InstanceGuard,
) {
    let mut offset = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        offset = inbox.offset.lock() => offset,
    };
    let Some(me) = connect_with_retry(&account_id, &adapter, &db, &cancel, &guard).await else {
        if cancel.is_cancelled() {
            write_channel_state(
                &guard,
                &db,
                &account_id,
                "disconnected",
                None,
                Some(STOPPED_NOTE),
            );
        }
        return;
    };

    let bot_label = me
        .username
        .clone()
        .map(|u| format!("@{u}"))
        .unwrap_or_else(|| me.first_name.clone());
    let session = TelegramInbound {
        account_id: account_id.clone(),
        inbox: inbox.clone(),
        db: db.clone(),
        brain,
        bot_id: me.id,
        bot_username_lower: me.username.map(|u| format!("@{}", u.to_lowercase())),
    };
    write_channel_state(
        &guard,
        &db,
        &account_id,
        "connected",
        Some(&bot_label),
        None,
    );
    tracing::info!(account_id = %account_id, "telegram bot connected");

    let mut consecutive_failures: u32 = 0;

    'polling: loop {
        let capacity = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            result = inbox.dispatcher.wait_for_global_capacity() => result,
        };
        if capacity.is_err() {
            break;
        }
        let updates = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = guard.start(adapter.get_updates(*offset)) => match res {
                Some(result) => result,
                None => break,
            },
        };

        // One receipt time for the entire batch: enqueue can block before reaching its tail.
        let received_at = Utc::now();
        let mut updates = match updates {
            Ok(list) => {
                if consecutive_failures > 0 {
                    consecutive_failures = 0;
                    write_channel_state(
                        &guard,
                        &db,
                        &account_id,
                        "connected",
                        Some(&bot_label),
                        None,
                    );
                    tracing::info!(account_id = %account_id, "telegram polling recovered");
                }
                list
            }
            Err(err) => {
                consecutive_failures += 1;
                tracing::warn!(
                    account_id = %account_id,
                    consecutive_failures,
                    "telegram getUpdates error, retrying shortly"
                );
                if consecutive_failures >= MAX_CONSECUTIVE_POLL_FAILURES {
                    write_channel_state(
                        &guard,
                        &db,
                        &account_id,
                        "disconnected",
                        None,
                        Some(&format!(
                            "Telegram 轮询连续失败 {consecutive_failures} 次：{err}"
                        )),
                    );
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(POLL_ERROR_BACKOFF) => continue,
                }
            }
        };

        updates.sort_by_key(|update| update.update_id);
        for update in updates {
            if cancel.is_cancelled() || !guard.is_current() {
                break 'polling;
            }
            if update.update_id < *offset {
                continue;
            }
            if let Some(msg) = update.message {
                let chat_id = msg.chat.id.to_string();
                let is_group = matches!(msg.chat.kind.as_str(), "group" | "supergroup");
                if !msg.from.as_ref().is_some_and(|user| user.is_bot)
                    && (!msg.text_or_caption().is_empty() || msg.image_source().is_some())
                    && let Some(permission) = inbox.permission(&chat_id, is_group)
                {
                    let session = session.clone();
                    let job_chat_id = chat_id.clone();
                    let admitted = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break 'polling,
                        result = inbox.dispatcher.enqueue(&chat_id, move |_| {
                            session.process_message(msg, job_chat_id, is_group, permission, received_at)
                        }) => result,
                    };
                    if admitted.is_err() {
                        break 'polling;
                    }
                }
            }
            // Acknowledge only accepted or deliberately ignored updates. After replacement the
            // shared inbox still owns admitted work and this watermark skips it on redelivery.
            // A crash can still lose acknowledged work (or cause an unacknowledged replay).
            *offset = update.update_id + 1;
        }
    }

    write_channel_state(
        &guard,
        &db,
        &account_id,
        "disconnected",
        None,
        Some(STOPPED_NOTE),
    );
    tracing::info!(account_id = %account_id, "telegram polling stopped");
}

#[derive(Clone)]
struct TelegramInbound {
    account_id: String,
    inbox: Arc<TelegramInbox>,
    db: Db,
    brain: Brain,
    bot_id: i64,
    bot_username_lower: Option<String>,
}

impl TelegramInbound {
    async fn process_message(
        self,
        msg: TgMessage,
        chat_id_str: String,
        is_group: bool,
        permission: Arc<ConnectionHandle>,
        received_at: DateTime<Utc>,
    ) {
        let Self {
            account_id,
            inbox,
            db,
            brain,
            bot_id,
            bot_username_lower,
        } = self;
        let cancel = permission.cancel_token();
        let guard = permission.guard();
        if !guard.is_current()
            || !db
                .is_chat_allowed(ChannelKind::Telegram, &chat_id_str)
                .unwrap_or(false)
        {
            return;
        }
        let raw_text = msg.text_or_caption();
        let image_source = msg.image_source();
        let mentioned = bot_username_lower
            .as_deref()
            .is_some_and(|tag| contains_bot_mention(raw_text, tag));
        let replied_to_bot = msg
            .reply_to_message
            .as_ref()
            .and_then(|r| r.from.as_ref())
            .is_some_and(|u| u.id == bot_id);

        let mentioned_or_replied = mentioned || replied_to_bot;

        let sender_name = msg
            .from
            .as_ref()
            .map(telegram_display_name)
            .unwrap_or_else(|| "Telegram 用户".to_string());

        let chat_title = if is_group {
            msg.chat
                .title
                .clone()
                .unwrap_or_else(|| format!("Telegram 群 {chat_id_str}"))
        } else {
            sender_name.clone()
        };

        let cleaned_text = if let Some(tag) = bot_username_lower.as_deref() {
            strip_bot_mention(raw_text, tag).trim().to_string()
        } else {
            raw_text.to_string()
        };
        // A message that is only `@botname` (or only the mention) still needs content for the
        // reply policy, so it falls back to the raw text.
        let final_text = if cleaned_text.is_empty() {
            raw_text.to_string()
        } else {
            cleaned_text
        };

        let mut attachments = Vec::new();
        let mut image_failed = false;
        if let Some((file_id, mime_hint, name_hint)) = image_source {
            let adapter = inbox.adapter();
            let download = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                result = guard.run(adapter.download_file(&file_id)) => match result {
                    Some(result) => result,
                    None => return,
                },
            };
            match download {
                Ok(file) => {
                    let mime = file
                        .mime_type
                        .as_deref()
                        .filter(|m| m.starts_with("image/"))
                        .or(mime_hint);
                    match brain.media().save_image(
                        &file.bytes,
                        mime,
                        name_hint.or(file.filename.as_deref()),
                    ) {
                        Ok(attachment) => attachments.push(attachment),
                        Err(err) => {
                            tracing::warn!(error = %err, "telegram image rejected while saving");
                            image_failed = true;
                        }
                    }
                }
                Err(_) => {
                    tracing::warn!(account_id = %account_id, "telegram image download failed");
                    image_failed = true;
                }
            }
        }
        let final_text = if final_text.trim().is_empty() && attachments.is_empty() && image_failed {
            "[图片]".to_string()
        } else {
            final_text
        };

        // Usernames can be renamed or reassigned. Never use them as identity keys.
        let sender_handle = msg.from.as_ref().map(|user| user.id.to_string());

        let reply_to = msg
            .reply_to_message
            .as_deref()
            .and_then(telegram_quote_snapshot);

        let inbound = InboundMessage {
            received_at,
            channel: ChannelKind::Telegram,
            channel_account_id: Some(account_id.clone()),
            external_chat_id: chat_id_str.clone(),
            chat_title,
            is_group,
            external_message_id: Some(msg.message_id.to_string()),
            sender_name,
            sender_handle,
            content: final_text,
            attachments,
            mentioned_or_replied,
            reply_to,
        };

        if !is_group || mentioned_or_replied {
            let adapter = inbox.adapter();
            tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                _ = guard.start(adapter.send_typing(&chat_id_str)) => {}
            }
        }

        let reply = tokio::select! {
            biased;
            _ = cancel.cancelled() => return,
            result = guard.run(brain.handle_inbound(inbound)) => result,
        };
        let Some(reply) = reply else { return };
        match reply {
            Ok(Some(reply)) => {
                let reply_msg_id = reply.message_id.clone();
                let outbound = OutboundMessage {
                    external_chat_id: chat_id_str,
                    reply_to_message_id: reply.reply_to_original.then(|| msg.message_id.to_string()),
                    content: reply.content,
                    media_paths: reply.media_paths,
                    mentions: reply.mentions,
                };
                let outcome = if db
                    .is_chat_allowed(ChannelKind::Telegram, &outbound.external_chat_id)
                    .unwrap_or(false)
                {
                    inbox
                        .adapter()
                        .deliver(outbound, Some((&guard, &cancel)))
                        .await
                } else {
                    DeliveryOutcome::failed("Telegram 会话权限已撤销")
                };
                record_delivery(&db, &reply_msg_id, &account_id, "telegram", &outcome);
            }
            Ok(None) => {}
            Err(_) => {
                tracing::error!(account_id = %account_id, "failed to process telegram inbound message");
            }
        }
    }
}

/// Display name of a Telegram user (`First Last`).
fn telegram_display_name(user: &TgUser) -> String {
    match (&user.first_name, &user.last_name) {
        (first, Some(last)) if !last.is_empty() => format!("{first} {last}"),
        (first, _) => first.clone(),
    }
}

/// Byte range of the first `@username` mention in `text`.
///
/// The match is case-insensitive on ASCII (Telegram usernames are `[A-Za-z0-9_]+`), and only
/// counts when the character right after it is not a word character, so `@botname2` or
/// `@botname_test` never counts as a mention of `@botname`.
fn find_bot_mention(text: &str, tag_lower: &str) -> Option<(usize, usize)> {
    if tag_lower.is_empty() || !tag_lower.is_ascii() {
        return None;
    }
    let tag = tag_lower.as_bytes();
    let haystack = text.as_bytes();
    if haystack.len() < tag.len() {
        return None;
    }
    for start in 0..=(haystack.len() - tag.len()) {
        if !text.is_char_boundary(start) {
            continue;
        }
        let end = start + tag.len();
        if !text.is_char_boundary(end) {
            continue;
        }
        if !haystack[start..end].eq_ignore_ascii_case(tag) {
            continue;
        }
        let boundary_ok = match text[end..].chars().next() {
            Some(next) => !(next.is_ascii_alphanumeric() || next == '_'),
            None => true,
        };
        if boundary_ok {
            return Some((start, end));
        }
    }
    None
}

/// Whether `text` mentions `tag_lower` as a whole username.
fn contains_bot_mention(text: &str, tag_lower: &str) -> bool {
    find_bot_mention(text, tag_lower).is_some()
}

/// Remove the first real mention of `tag_lower`, leaving the rest of the text untouched.
fn strip_bot_mention(text: &str, tag_lower: &str) -> String {
    match find_bot_mention(text, tag_lower) {
        Some((start, end)) => {
            let mut out = String::with_capacity(text.len());
            out.push_str(&text[..start]);
            out.push_str(&text[end..]);
            out
        }
        None => text.to_string(),
    }
}

/// Whether an inbound message passes the account's legacy group whitelist.
/// Private chats were never filtered, and an empty whitelist leaves group
/// admission to the global access list.
fn telegram_group_allowed(allowed_groups: &HashSet<String>, is_group: bool, chat_id: &str) -> bool {
    !is_group || allowed_groups.is_empty() || allowed_groups.contains(chat_id)
}

/// Quote snapshot of the Telegram message an inbound message replies to.
fn telegram_quote_snapshot(reply: &TgReplyMessage) -> Option<MessageQuoteDto> {
    let message_id = reply.message_id?;
    let sender_name = reply
        .from
        .as_ref()
        .map(telegram_display_name)
        .unwrap_or_else(|| "Telegram 用户".to_string());
    let has_media =
        reply.photo.as_ref().is_some_and(|list| !list.is_empty()) || reply.document.is_some();
    let text = reply
        .text
        .as_deref()
        .or(reply.caption.as_deref())
        .unwrap_or_default();
    Some(MessageQuoteDto {
        message_id: message_id.to_string(),
        sender_name,
        snippet: quote_snippet(text, has_media),
    })
}

fn split_telegram_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut count = 0usize;
    for ch in text.chars() {
        current.push(ch);
        count += 1;
        if count >= max_chars {
            chunks.push(std::mem::take(&mut current));
            count = 0;
        }
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    if chunks.is_empty() {
        chunks.push(String::new());
    }
    chunks
}

#[derive(Debug, Deserialize)]
struct TgResponse<T> {
    ok: bool,
    result: Option<T>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct TgUser {
    pub id: i64,
    #[serde(default)]
    pub is_bot: bool,
    pub first_name: String,
    pub last_name: Option<String>,
    pub username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChat {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChatFullInfo {
    id: i64,
    #[serde(rename = "type")]
    kind: String,
    username: Option<String>,
    bio: Option<String>,
    description: Option<String>,
    invite_link: Option<String>,
    slow_mode_delay: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TgReplyMessage {
    message_id: Option<i64>,
    from: Option<TgUser>,
    text: Option<String>,
    caption: Option<String>,
    photo: Option<Vec<TgPhotoSize>>,
    document: Option<TgDocument>,
}

#[derive(Debug, Deserialize)]
struct TgPhotoSize {
    file_id: String,
    #[serde(default)]
    width: i64,
    #[serde(default)]
    height: i64,
    file_size: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TgDocument {
    file_id: String,
    file_name: Option<String>,
    mime_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgFile {
    file_path: Option<String>,
}

struct DownloadedFile {
    bytes: Vec<u8>,
    mime_type: Option<String>,
    filename: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgMessage {
    message_id: i64,
    from: Option<TgUser>,
    chat: TgChat,
    text: Option<String>,
    caption: Option<String>,
    photo: Option<Vec<TgPhotoSize>>,
    document: Option<TgDocument>,
    reply_to_message: Option<Box<TgReplyMessage>>,
}

impl TgMessage {
    fn text_or_caption(&self) -> &str {
        self.text
            .as_deref()
            .or(self.caption.as_deref())
            .map(str::trim)
            .unwrap_or("")
    }

    /// Pick the highest-resolution photo, or an image document, as the downloadable image source.
    fn image_source(&self) -> Option<(String, Option<&str>, Option<&str>)> {
        if let Some(photos) = self.photo.as_ref().filter(|list| !list.is_empty()) {
            let best = photos
                .iter()
                .max_by_key(|p| (p.file_size.unwrap_or(0), p.width.saturating_mul(p.height)))
                .expect("non-empty photo list");
            return Some((best.file_id.clone(), None, None));
        }
        let doc = self.document.as_ref()?;
        let is_image_mime = doc
            .mime_type
            .as_deref()
            .is_some_and(|m| m.starts_with("image/"));
        let is_image_ext = doc.file_name.as_deref().is_some_and(|name| {
            let lower = name.to_ascii_lowercase();
            [".png", ".jpg", ".jpeg", ".webp", ".gif"]
                .iter()
                .any(|ext| lower.ends_with(ext))
        });
        if is_image_mime || is_image_ext {
            Some((
                doc.file_id.clone(),
                doc.mime_type.as_deref(),
                doc.file_name.as_deref(),
            ))
        } else {
            None
        }
    }
}

#[derive(Debug, Deserialize)]
struct TgUpdate {
    update_id: i64,
    message: Option<TgMessage>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mention(name: &str, handle: &str) -> OutboundMention {
        OutboundMention {
            name: name.to_string(),
            handle: handle.to_string(),
        }
    }

    #[test]
    fn legacy_group_whitelist_only_admits_its_own_listed_groups() {
        let legacy = HashSet::from(["-1001".to_string()]);
        assert!(telegram_group_allowed(&legacy, true, "-1001"));
        assert!(!telegram_group_allowed(&legacy, true, "-2002"));
        // Private chats were never covered by the account-level group whitelist.
        assert!(telegram_group_allowed(&legacy, false, "424242"));
        // A cleared whitelist leaves group admission to the global list.
        assert!(telegram_group_allowed(&HashSet::new(), true, "-2002"));
    }

    #[test]
    fn renders_username_mentions_as_plain_at_username() {
        let mentions = vec![mention("阿强", "@aqiang")];
        let (text, html) = render_telegram_mentions("你好 @阿强 来看看", &mentions);
        assert!(!html);
        assert_eq!(text, "你好 @aqiang 来看看");

        // ASCII word chars right after a Chinese mention need a separating space once rewritten.
        let (spaced, html) = render_telegram_mentions("@阿强123", &mentions);
        assert!(!html);
        assert_eq!(spaced, "@aqiang 123");
    }

    #[test]
    fn renders_numeric_mentions_as_tg_user_links_in_html_mode() {
        let mentions = vec![mention("阿强", "123456"), mention("小美", "@xiaomei")];
        let (text, html) = render_telegram_mentions("@阿强 和 @小美 <script>", &mentions);
        assert!(html);
        assert_eq!(
            text,
            "<a href=\"tg://user?id=123456\">@阿强</a> 和 <a href=\"https://t.me/xiaomei\">@xiaomei</a> &lt;script&gt;"
        );
    }

    #[test]
    fn unknown_mentions_stay_plain_text() {
        let mentions = vec![mention("阿强", "@aqiang")];
        let (text, html) = render_telegram_mentions("找 @路人 和 @阿强", &mentions);
        assert!(!html);
        assert_eq!(text, "找 @路人 和 @aqiang");
    }

    // ── inbound mention boundary and quotes ──────────────────────────────────

    #[test]
    fn mention_needs_a_whole_username() {
        assert!(contains_bot_mention("@bebot 帮我看看", "@bebot"));
        assert!(contains_bot_mention("帮我看看 @BeBot", "@bebot"));
        assert!(contains_bot_mention("@bebot你好", "@bebot"));
        assert!(contains_bot_mention("@bebot", "@bebot"));

        // A longer username that merely starts with the bot name is not a mention.
        assert!(!contains_bot_mention("@bebot2 在吗", "@bebot"));
        assert!(!contains_bot_mention("@bebot_dev 在吗", "@bebot"));
        assert!(!contains_bot_mention("@bebotx", "@bebot"));
        assert!(!contains_bot_mention("看 bebots 的文档", "@bebot"));
    }

    #[test]
    fn stripping_a_mention_keeps_the_rest_of_the_text() {
        assert_eq!(strip_bot_mention("@BeBot 你好", "@bebot").trim(), "你好");
        // A longer username is left alone.
        assert_eq!(
            strip_bot_mention("@bebot2 你好", "@bebot").trim(),
            "@bebot2 你好"
        );
        // Pure mention strips to empty; the caller falls back to the raw text.
        assert!(strip_bot_mention("@bebot", "@bebot").trim().is_empty());
    }

    #[test]
    fn quote_snapshot_uses_text_caption_and_media_placeholder() {
        let text_reply: TgReplyMessage = serde_json::from_value(json!({
            "message_id": 77,
            "from": {"id": 5, "first_name": "小明", "last_name": "王"},
            "text": "  上次   说的那个   ",
        }))
        .unwrap();
        let quote = telegram_quote_snapshot(&text_reply).unwrap();
        assert_eq!(quote.message_id, "77");
        assert_eq!(quote.sender_name, "小明 王");
        assert_eq!(quote.snippet, "上次 说的那个");

        let photo_reply: TgReplyMessage = serde_json::from_value(json!({
            "message_id": 78,
            "from": {"id": 5, "first_name": "小明"},
            "photo": [{"file_id": "abc", "width": 10, "height": 10}],
        }))
        .unwrap();
        let quote = telegram_quote_snapshot(&photo_reply).unwrap();
        assert_eq!(quote.snippet, "[图片]");

        let caption_reply: TgReplyMessage = serde_json::from_value(json!({
            "message_id": 79,
            "from": {"id": 5, "first_name": "小明"},
            "caption": "图上的字",
            "document": {"file_id": "doc"},
        }))
        .unwrap();
        assert_eq!(
            telegram_quote_snapshot(&caption_reply).unwrap().snippet,
            "图上的字"
        );

        // No message id means there is nothing to quote.
        let no_id: TgReplyMessage = serde_json::from_value(json!({"text": "hi"})).unwrap();
        assert!(telegram_quote_snapshot(&no_id).is_none());

        // Long text is cut at 60 characters with an ellipsis.
        let long = "字".repeat(80);
        assert_eq!(quote_snippet(&long, false), format!("{}…", "字".repeat(60)));
    }

    // ── delivery outcome classification ──────────────────────────────────────

    use crate::types::DeliveryStatus;
    use std::sync::Arc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// One scripted HTTP response of the local Telegram mock.
    #[derive(Clone)]
    struct TgReply {
        status: u16,
        body: String,
        delay: Duration,
        resume: Option<Arc<tokio::sync::Notify>>,
    }

    impl TgReply {
        fn json(body: &serde_json::Value) -> Self {
            Self {
                status: 200,
                body: body.to_string(),
                delay: Duration::ZERO,
                resume: None,
            }
        }

        fn delayed_json(body: &serde_json::Value, delay: Duration) -> Self {
            Self {
                status: 200,
                body: body.to_string(),
                delay,
                resume: None,
            }
        }

        fn held_json(body: &serde_json::Value, resume: Arc<tokio::sync::Notify>) -> Self {
            Self {
                resume: Some(resume),
                ..Self::json(body)
            }
        }

        fn text(status: u16, body: &str) -> Self {
            Self {
                status,
                body: body.to_string(),
                delay: Duration::ZERO,
                resume: None,
            }
        }
    }

    /// Local HTTP gateway that records the requested methods and replies in script order.
    struct TgMock {
        base_url: String,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl TgMock {
        async fn start(script: Vec<TgReply>) -> Self {
            Self::start_with(move |index, _, _| {
                script
                    .get(index)
                    .or_else(|| script.last())
                    .cloned()
                    .unwrap_or_else(|| TgReply::text(500, "no scripted reply"))
            })
            .await
        }

        async fn start_with(
            reply: impl Fn(usize, &str, &str) -> TgReply + Send + Sync + 'static,
        ) -> Self {
            let reply = Arc::new(reply);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
            let counter = requests.clone();
            let task = tokio::spawn(async move {
                let mut index = 0usize;
                while let Ok((mut socket, _)) = listener.accept().await {
                    let reply_for = reply.clone();
                    let request_index = index;
                    index += 1;
                    let counter = counter.clone();
                    tokio::spawn(async move {
                        // Drain the request head and body so the client never blocks on a write.
                        let mut buf: Vec<u8> = Vec::new();
                        let mut chunk = [0u8; 1024];
                        loop {
                            if let Some(end) = buf
                                .windows(4)
                                .position(|window| window == b"\r\n\r\n")
                                .map(|pos| pos + 4)
                            {
                                let head = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                                let length = head
                                    .lines()
                                    .find_map(|line| line.strip_prefix("content-length:"))
                                    .and_then(|value| value.trim().parse::<usize>().ok())
                                    .unwrap_or(0);
                                if buf.len() >= end + length {
                                    break;
                                }
                            }
                            match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(read) => buf.extend_from_slice(&chunk[..read]),
                            }
                        }
                        let head = String::from_utf8_lossy(&buf);
                        let path = head
                            .lines()
                            .next()
                            .and_then(|line| line.split_whitespace().nth(1))
                            .unwrap_or_default();
                        let method = path
                            .split('?')
                            .next()
                            .unwrap_or_default()
                            .rsplit('/')
                            .next()
                            .unwrap_or_default();
                        counter.lock().unwrap().push(method.to_string());
                        let body = head.split_once("\r\n\r\n").map_or("", |(_, body)| body);
                        let reply = reply_for(request_index, path, body);
                        if let Some(resume) = reply.resume {
                            resume.notified().await;
                        }
                        if !reply.delay.is_zero() {
                            tokio::time::sleep(reply.delay).await;
                        }
                        let head = format!(
                            "HTTP/1.1 {} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            reply.status,
                            reply.body.len()
                        );
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(reply.body.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            });
            Self {
                base_url: format!("http://{addr}"),
                requests,
                task,
            }
        }

        fn base_url(&self) -> &str {
            &self.base_url
        }

        fn request_count(&self) -> usize {
            self.requests.lock().unwrap().len()
        }

        fn methods(&self) -> Vec<String> {
            self.requests.lock().unwrap().clone()
        }
    }

    impl Drop for TgMock {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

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
            std::env::temp_dir().join(format!("bebot-tg-{}-{name}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&path, b"\x89PNG\r\n\x1a\nfake").unwrap();
        path.to_string_lossy().to_string()
    }

    async fn closed_port_base() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn text_only_success_is_sent_with_the_platform_id() {
        let server = TgMock::start(vec![TgReply::json(&json!({
            "ok": true,
            "result": {"message_id": 42}
        }))])
        .await;
        let adapter = TelegramAdapter::for_test(server.base_url());

        let outcome = adapter.send(outbound("1001", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("42"));
        assert_eq!(outcome.detail, None);
        assert!(!outcome.is_failed());
    }

    #[tokio::test]
    async fn success_without_a_message_id_is_still_sent() {
        let server = TgMock::start(vec![TgReply::json(&json!({
            "ok": true,
            "result": {}
        }))])
        .await;
        let adapter = TelegramAdapter::for_test(server.base_url());

        let outcome = adapter.send(outbound("1001", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id, None);
    }

    #[tokio::test]
    async fn text_sent_with_a_rejected_photo_is_partial() {
        let server = TgMock::start(vec![
            TgReply::json(&json!({"ok": true, "result": {"message_id": 7}})),
            TgReply::text(
                400,
                "{\"ok\":false,\"description\":\"Bad Request: PHOTO_INVALID\"}",
            ),
        ])
        .await;
        let adapter = TelegramAdapter::for_test(server.base_url());
        let media = temp_media("rejected.png");

        let outcome = adapter
            .send(outbound("1001", "看这张图", vec![media]))
            .await;
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("7"));
        let detail = outcome.detail.unwrap_or_default();
        assert!(detail.contains("图片 1"), "{detail}");
        assert!(detail.contains("HTTP 400"), "{detail}");
    }

    #[tokio::test]
    async fn text_with_an_unreadable_local_photo_is_partial() {
        let server = TgMock::start(vec![TgReply::json(&json!({
            "ok": true,
            "result": {"message_id": 8}
        }))])
        .await;
        let adapter = TelegramAdapter::for_test(server.base_url());

        let outcome = adapter
            .send(outbound(
                "1001",
                "看这张图",
                vec!["/definitely/not/here.png".to_string()],
            ))
            .await;
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("8"));
        let detail = outcome.detail.unwrap_or_default();
        assert!(detail.contains("无法读取"), "{detail}");
        // The text still went out, and the unreadable photo never reached the platform.
        assert_eq!(server.request_count(), 1);
    }

    #[tokio::test]
    async fn only_unreadable_media_is_failed_without_any_request() {
        let server = TgMock::start(vec![TgReply::json(&json!({"ok": true}))]).await;
        let adapter = TelegramAdapter::for_test(server.base_url());

        let outcome = adapter
            .send(outbound(
                "1001",
                "",
                vec!["/definitely/not/here.png".to_string()],
            ))
            .await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        let detail = outcome.detail.unwrap_or_default();
        assert!(detail.contains("无法读取"), "{detail}");
        assert_eq!(server.request_count(), 0);
    }

    #[tokio::test]
    async fn platform_rejection_of_everything_is_failed() {
        let server = TgMock::start(vec![TgReply::text(
            400,
            "{\"ok\":false,\"description\":\"Bad Request: chat not found\"}",
        )])
        .await;
        let adapter = TelegramAdapter::for_test(server.base_url());

        let outcome = adapter.send(outbound("1001", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert!(outcome.is_failed());
        let detail = outcome.error_text();
        assert!(detail.contains("HTTP 400"), "{detail}");
        assert!(detail.contains("chat not found"), "{detail}");
    }

    #[tokio::test]
    async fn a_transport_error_leaves_the_result_unknown() {
        let adapter = TelegramAdapter::for_test(&closed_port_base().await);
        let outcome = adapter.send(outbound("1001", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Unknown);
        assert!(outcome.detail.unwrap_or_default().contains("结果未知"));
    }

    #[tokio::test]
    async fn a_timed_out_request_leaves_the_result_unknown() {
        let server = TgMock::start(vec![TgReply::delayed_json(
            &json!({"ok": true}),
            Duration::from_secs(5),
        )])
        .await;
        let adapter =
            TelegramAdapter::for_test_with_timeout(server.base_url(), Duration::from_millis(120));

        let outcome = adapter.send(outbound("1001", "你好", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Unknown);
    }

    #[tokio::test]
    async fn an_empty_message_is_failed_without_a_request() {
        let server = TgMock::start(vec![TgReply::json(&json!({"ok": true}))]).await;
        let adapter = TelegramAdapter::for_test(server.base_url());

        let outcome = adapter.send(outbound("1001", "   ", Vec::new())).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert_eq!(server.request_count(), 0);
    }

    // ── polling loop health ──────────────────────────────────────────────────

    use crate::channels::tests::{test_db_and_brain, test_db_and_brain_with_reply};
    use crate::db::ChannelRecord;

    async fn wait_for_channel(
        db: &Db,
        id: &str,
        what: &str,
        predicate: impl Fn(&ChannelRecord) -> bool,
    ) -> ChannelRecord {
        for _ in 0..600 {
            if let Some(ch) = db.get_channel(id).unwrap()
                && predicate(&ch)
            {
                return ch;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "channel {id} never reached {what}: {:?}",
            db.get_channel(id).unwrap()
        );
    }

    struct PollingHarness {
        db: Db,
        account_id: String,
        cancel: CancellationToken,
        guard: InstanceGuard,
        handle: tokio::task::JoinHandle<()>,
    }

    fn spawn_polling(adapter: TelegramAdapter) -> PollingHarness {
        spawn_polling_with_brain(adapter, test_db_and_brain())
    }

    fn spawn_polling_with_brain(
        adapter: TelegramAdapter,
        (db, brain): (Db, Brain),
    ) -> PollingHarness {
        let created = db
            .create_channel(
                ChannelKind::Telegram,
                "测试 Bot",
                true,
                "123456:TEST-TOKEN",
                None,
                None,
            )
            .unwrap();
        let cancel = CancellationToken::new();
        let guard = InstanceGuard::new();
        let inbox = Arc::new(TelegramInbox::new(
            adapter.clone(),
            HashSet::new(),
            Arc::new(tokio::sync::Mutex::new(0)),
        ));
        let run = run_polling_loop(
            created.id.clone(),
            adapter,
            db.clone(),
            brain,
            inbox.clone(),
            cancel.clone(),
            guard.clone(),
        );
        let handle = tokio::spawn(async move {
            run.await;
            inbox.stop();
        });
        PollingHarness {
            db,
            account_id: created.id,
            cancel,
            guard,
            handle,
        }
    }

    #[tokio::test]
    async fn polling_loop_recovers_when_get_me_fails_then_succeeds() {
        let server = TgMock::start(vec![
            TgReply::text(500, "{\"ok\":false,\"description\":\"internal\"}"),
            TgReply::json(&json!({
                "ok": true,
                "result": {"id": 42, "first_name": "Be", "username": "bebot"}
            })),
            TgReply::delayed_json(
                &json!({"ok": true, "result": []}),
                Duration::from_millis(20),
            ),
        ])
        .await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));

        let connected = wait_for_channel(&harness.db, &harness.account_id, "connected", |ch| {
            ch.status == "connected"
        })
        .await;
        assert_eq!(connected.account_label, "@bebot");
        // The retry did happen: the failed attempt and the successful one both hit the server.
        assert!(server.request_count() >= 2);

        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), harness.handle)
            .await
            .expect("polling loop must stop on cancel")
            .unwrap();
        let stopped = harness
            .db
            .get_channel(&harness.account_id)
            .unwrap()
            .unwrap();
        assert_eq!(stopped.status, "disconnected");
        assert!(
            stopped.last_error.unwrap_or_default().contains("已停止"),
            "a deliberate stop writes a neutral note"
        );
    }

    #[tokio::test]
    async fn polling_loop_gives_up_on_a_rejected_token_without_retrying() {
        let server = TgMock::start(vec![TgReply::text(
            401,
            "{\"ok\":false,\"description\":\"Unauthorized\"}",
        )])
        .await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));

        tokio::time::timeout(Duration::from_secs(2), harness.handle)
            .await
            .expect("an invalid token must not be retried")
            .unwrap();
        let ch = harness
            .db
            .get_channel(&harness.account_id)
            .unwrap()
            .unwrap();
        assert_eq!(ch.status, "disconnected");
        let note = ch.last_error.unwrap_or_default();
        assert!(note.contains("Bot Token"), "{note}");
        assert_eq!(server.request_count(), 1, "401 不得重试");
    }

    #[tokio::test]
    async fn consecutive_poll_failures_disconnect_and_recovery_reconnects() {
        let server = TgMock::start(vec![
            TgReply::json(&json!({
                "ok": true,
                "result": {"id": 42, "first_name": "Be", "username": "bebot"}
            })),
            TgReply::text(502, "bad gateway"),
            TgReply::text(502, "bad gateway"),
            TgReply::text(502, "bad gateway"),
            // A slow successful poll keeps the disconnected state observable.
            TgReply::delayed_json(
                &json!({"ok": true, "result": []}),
                Duration::from_millis(300),
            ),
        ])
        .await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));

        let broken = wait_for_channel(&harness.db, &harness.account_id, "poll failure", |ch| {
            ch.status == "disconnected"
                && ch
                    .last_error
                    .as_deref()
                    .is_some_and(|note| note.contains("轮询连续失败"))
        })
        .await;
        assert!(broken.last_error.unwrap_or_default().contains("502"));

        let recovered = wait_for_channel(&harness.db, &harness.account_id, "recovery", |ch| {
            ch.status == "connected"
        })
        .await;
        assert_eq!(recovered.last_error, None);

        harness.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), harness.handle).await;
    }

    async fn wait_for_requests(server: &TgMock, count: usize) {
        tokio::time::timeout(Duration::from_secs(2), async {
            while server.request_count() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the fake gateway did not receive the expected request");
    }

    #[tokio::test]
    async fn cancel_interrupts_an_in_flight_get_me() {
        let server = TgMock::start(vec![TgReply::delayed_json(
            &json!({"ok": true, "result": {"id": 42, "first_name": "Be"}}),
            Duration::from_secs(5),
        )])
        .await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        wait_for_requests(&server, 1).await;

        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), harness.handle)
            .await
            .expect("getMe must not hold up worker stop")
            .unwrap();
        assert_eq!(server.methods(), ["getMe"]);
    }

    #[tokio::test]
    async fn smart_batch_arrival_survives_fifo_and_poll_backpressure() {
        let update = |id, chat, text| {
            json!({
                "update_id": id,
                "message": {
                    "message_id": id,
                    "chat": {"id": chat, "type": "group", "title": format!("Test {chat}")},
                    "from": {"id": 555, "first_name": "Test"},
                    "text": text,
                }
            })
        };
        let release = Arc::new(tokio::sync::Notify::new());
        let resume = release.clone();
        let (sent, mut events) = tokio::sync::mpsc::unbounded_channel();
        let server = TgMock::start_with(move |_, path, body| {
            let (route, query) = path.split_once('?').unwrap_or((path, ""));
            match route.rsplit('/').next().unwrap() {
                "getMe" => TgReply::json(&json!({
                    "ok": true, "result": {"id": 42, "first_name": "Be", "username": "bebot"}
                })),
                "getUpdates" => {
                    let offset = query
                        .split('&')
                        .find_map(|field| field.strip_prefix("offset="))
                        .unwrap()
                        .parse::<i64>()
                        .unwrap();
                    sent.send(("poll", offset)).unwrap();
                    match offset {
                        0 => TgReply::json(
                            &json!({"ok": true, "result": [update(1, -100, "@bebot first")]}),
                        ),
                        2 => {
                            let mut batch = vec![update(2, -200, "@bebot other group")];
                            batch.extend((3..=18).map(|id| update(id, -100, "hello")));
                            // Update 18 waits for queue space. Update 19 is only reached
                            // after the first reply, but was received in the same batch.
                            batch.push(update(19, -100, "那如果换成群聊呢"));
                            batch.push(update(20, -100, "@bebot second"));
                            batch.push(json!({"update_id": 21}));
                            TgReply::json(&json!({"ok": true, "result": batch}))
                        }
                        _ => TgReply::delayed_json(
                            &json!({"ok": true, "result": []}),
                            Duration::from_secs(5),
                        ),
                    }
                }
                "sendChatAction" => TgReply::json(&json!({"ok": true, "result": true})),
                "sendMessage" => {
                    let body: serde_json::Value = serde_json::from_str(body).unwrap();
                    let id = body["reply_to_message_id"].as_i64().unwrap();
                    sent.send(("reply", id)).unwrap();
                    let receipt = json!({"ok": true, "result": {"message_id": 1000 + id}});
                    if id == 1 {
                        TgReply::held_json(&receipt, resume.clone())
                    } else {
                        TgReply::json(&receipt)
                    }
                }
                method => panic!("unexpected Telegram method: {method}"),
            }
        })
        .await;
        let fixture = test_db_and_brain_with_reply(Some("test reply"));
        crate::channels::tests::set_smart_test_policy(&fixture.0, ChannelKind::Telegram, "-100");
        let harness = spawn_polling_with_brain(TelegramAdapter::for_test(server.base_url()), fixture);
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut seen = HashSet::new();
            for _ in 0..4 {
                assert!(seen.insert(events.recv().await.unwrap()));
            }
            assert_eq!(
                seen,
                HashSet::from([("poll", 0), ("poll", 2), ("reply", 1), ("reply", 2)])
            );
            while harness
                .db
                .find_message_by_external_id(
                    ChannelKind::Telegram,
                    Some(&harness.account_id),
                    "-200",
                    "1002",
                )
                .unwrap()
                .is_none()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
            assert!(
                tokio::time::timeout(Duration::from_millis(40), events.recv())
                    .await
                    .is_err()
            );
            release.notify_one();
            let resumed =
                HashSet::from([events.recv().await.unwrap(), events.recv().await.unwrap()]);
            assert_eq!(resumed, HashSet::from([("poll", 22), ("reply", 20)]));
            let queued = harness
                .db
                .find_message_by_external_id(
                    ChannelKind::Telegram,
                    Some(&harness.account_id),
                    "-100",
                    "19",
                )
                .unwrap()
                .expect("the queued message must still be stored");
            assert!(!queued.is_assistant());
        })
        .await
        .unwrap();
        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), harness.handle)
            .await
            .unwrap()
            .unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hot_reload_carries_admitted_work_and_repolls_only_the_unadmitted_tail() {
        fn update(id: i64, chat: i64) -> serde_json::Value {
            json!({
                "update_id": id,
                "message": {
                    "message_id": id,
                    "chat": {"id": chat, "type": "group"},
                    "from": {"id": 555, "first_name": "Test", "username": "transferable"},
                    "text": if id == 2 { "@bebot run channel probe" } else { "@bebot hello" }
                }
            })
        }
        let first = Arc::new(tokio::sync::Notify::new());
        let removed = Arc::new(tokio::sync::Notify::new());
        let (events, mut observe) = tokio::sync::mpsc::unbounded_channel();
        let pending = Mutex::new(vec![update(1, -100)]);
        let mut burst = vec![update(2, -200), update(3, -300)];
        burst.extend((4..=20).map(|id| update(id, -100)));
        let burst = Mutex::new(Some(burst));
        let server = TgMock::start_with({
            let first = first.clone();
            let removed = removed.clone();
            let first_typing = std::sync::atomic::AtomicBool::new(true);
            move |_, path, body| {
                let (route, query) = path.split_once('?').unwrap_or((path, ""));
                match route.rsplit('/').next().unwrap() {
                    "getMe" => {
                        events.send(("me", 42, Vec::new())).unwrap();
                        TgReply::json(&json!({
                            "ok": true, "result": {"id": 42, "first_name": "Be", "username": "bebot"}
                        }))
                    }
                    "getUpdates" => {
                        let offset: i64 = query.split('&').find_map(|q| q.strip_prefix("offset="))
                            .unwrap().parse().unwrap();
                        let mut pending = pending.lock().unwrap();
                        if offset >= 2 && let Some(burst) = burst.lock().unwrap().take() {
                            pending.extend(burst);
                        }
                        // Telegram confirms every smaller ID when the request arrives, not
                        // when the client receives its response. Others remain redeliverable.
                        pending.retain(|update| update["update_id"].as_i64().unwrap() >= offset);
                        let returned = pending.iter().map(|u| u["update_id"].as_i64().unwrap()).collect();
                        events.send(("poll", offset, returned)).unwrap();
                        let response = json!({"ok": true, "result": *pending});
                        if pending.is_empty() {
                            TgReply::delayed_json(&response, Duration::from_secs(5))
                        } else {
                            TgReply::json(&response)
                        }
                    }
                    "sendChatAction" => {
                        let body: serde_json::Value = serde_json::from_str(body).unwrap();
                        let chat: i64 = body["chat_id"].as_str().unwrap().parse().unwrap();
                        let response = json!({"ok": true, "result": true});
                        if chat == -100 && first_typing.swap(false, std::sync::atomic::Ordering::Relaxed) {
                            events.send(("typing", chat, Vec::new())).unwrap();
                            TgReply::held_json(&response, first.clone())
                        } else if chat == -300 {
                            events.send(("typing", chat, Vec::new())).unwrap();
                            TgReply::held_json(&response, removed.clone())
                        } else {
                            TgReply::json(&response)
                        }
                    }
                    "sendMessage" => {
                        let body: serde_json::Value = serde_json::from_str(body).unwrap();
                        let id = body["reply_to_message_id"].as_i64().unwrap();
                        events.send(("reply", id, Vec::new())).unwrap();
                        TgReply::json(&json!({"ok": true, "result": {"message_id": 1000 + id}}))
                    }
                    method => panic!("unexpected method: {method}"),
                }
            }
        }).await;
        let tool_runs = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let (db, brain) = crate::channels::tests::test_db_and_brain_with_probe(
            Some("reply"),
            Some(tool_runs.clone()),
        );
        let mut manager = crate::channels::ChannelManager::new(db.clone(), brain);
        manager.telegram_api_base = Some(server.base_url().to_owned());
        let account = db
            .create_channel(
                ChannelKind::Telegram,
                "Test",
                true,
                "123456:TEST-TOKEN",
                Some("-100,-200,-300"),
                None,
            )
            .unwrap();
        manager.reload_channel(&account.id).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut initial = HashMap::new();
            for _ in 0..6 {
                let (kind, id, returned) = observe.recv().await.unwrap();
                assert!(initial.insert((kind, id), returned).is_none());
            }
            assert_eq!(initial.get(&("poll", 0)), Some(&vec![1]));
            assert_eq!(initial.get(&("poll", 2)), Some(&(2..=20).collect()));
            for event in [("me", 42), ("typing", -100), ("typing", -300), ("reply", 2)] {
                assert!(initial.contains_key(&event), "missing {event:?}");
            }
            // First group is full before the rename; neither it nor a new poll may get ahead.
            let edit = |value| serde_json::from_value(value).unwrap();
            manager
                .update_channel(&account.id, &edit(json!({"name": "new remark"})))
                .await
                .unwrap();
            assert!(
                tokio::time::timeout(Duration::from_millis(50), observe.recv())
                    .await
                    .is_err()
            );
            manager
                .update_channel(
                    &account.id,
                    &edit(json!({
                        "secondaryValue": "-100,-200",
                        "proxyUrl": server.base_url(),
                    })),
                )
                .await
                .unwrap();
            assert_eq!(observe.recv().await.unwrap(), ("me", 42, vec![]));
            assert_eq!(observe.recv().await.unwrap(), ("poll", 19, vec![19, 20]));
            first.notify_one();
            removed.notify_one();
            let mut replies = Vec::new();
            let mut confirmed_tail = false;
            while replies.len() < 18 || !confirmed_tail {
                match observe.recv().await.unwrap() {
                    ("reply", id, _) => replies.push(id),
                    ("poll", 21, returned) if !confirmed_tail => {
                        assert!(returned.is_empty());
                        confirmed_tail = true;
                    }
                    event => panic!("unexpected after reload: {event:?}"),
                }
            }
            assert_eq!(replies, [vec![1], (4..=20).collect()].concat());
            assert_eq!(tool_runs.load(std::sync::atomic::Ordering::Relaxed), 1);
            assert!(
                db.find_message_by_external_id(
                    ChannelKind::Telegram,
                    Some(&account.id),
                    "-300",
                    "3"
                )
                .unwrap()
                .is_none()
            );
            let conversation = db
                .list_conversations()
                .unwrap()
                .into_iter()
                .find(|conv| conv.external_id.as_deref() == Some("-200"))
                .unwrap();
            let messages = db.list_messages(&conversation.id, 10).unwrap();
            let message = messages
                .iter()
                .find(|msg| msg.sender_role == "user")
                .unwrap();
            assert_eq!(message.sender_handle.as_deref(), Some("555"));
            assert_eq!(message.sender_name, "Test");
        })
        .await
        .unwrap();
        manager.delete_channel(&account.id).await.unwrap();
    }

    #[tokio::test]
    async fn disable_discards_pending_work_and_a_new_token_cannot_route_old_conversations() {
        let resume = Arc::new(tokio::sync::Notify::new());
        let (events, mut observe) = tokio::sync::mpsc::unbounded_channel();
        let server = TgMock::start_with({
            let resume = resume.clone();
            move |_, path, _| {
                let new_bot = path.contains("654321:NEW-TOKEN");
                let (route, query) = path.split_once('?').unwrap_or((path, ""));
                match route.rsplit('/').next().unwrap() {
                    "getMe" => TgReply::json(&json!({
                        "ok": true, "result": {"id": if new_bot { 654321 } else { 123456 }, "first_name": "Be", "username": "bebot"}
                    })),
                    "getUpdates" => {
                        let offset: i64 = query.split('&').find_map(|q| q.strip_prefix("offset="))
                            .unwrap().parse().unwrap();
                        events.send((new_bot, "poll", offset)).unwrap();
                        if offset == 0 {
                            TgReply::json(&json!({"ok": true, "result": [{
                                "update_id": 10, "message": {"message_id": 10,
                                    "chat": {"id": -100, "type": "group"},
                                    "from": {"id": 555, "first_name": "Test"}, "text": "@bebot hello"}
                            }]}))
                        } else {
                            TgReply::delayed_json(&json!({"ok": true, "result": []}), Duration::from_secs(5))
                        }
                    }
                    "sendChatAction" if !new_bot => {
                        events.send((false, "typing", 0)).unwrap();
                        TgReply::held_json(&json!({"ok": true, "result": true}), resume.clone())
                    }
                    "sendChatAction" => TgReply::json(&json!({"ok": true, "result": true})),
                    "sendMessage" => {
                        events.send((new_bot, "reply", 0)).unwrap();
                        TgReply::json(&json!({"ok": true, "result": {"message_id": 100}}))
                    }
                    method => panic!("unexpected method: {method}"),
                }
            }
        }).await;
        let (db, brain) = test_db_and_brain_with_reply(Some("reply"));
        let mut manager = crate::channels::ChannelManager::new(db.clone(), brain);
        manager.telegram_api_base = Some(server.base_url().to_owned());
        let old = db
            .create_channel(
                ChannelKind::Telegram,
                "Old",
                true,
                "123456:TEST-TOKEN",
                None,
                None,
            )
            .unwrap();
        let history = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some(&old.id),
                "-100",
                "Old group",
                true,
                "Test",
            )
            .unwrap();
        manager.reload_channel(&old.id).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            assert_eq!(observe.recv().await.unwrap(), (false, "poll", 0));
            let events =
                HashSet::from([observe.recv().await.unwrap(), observe.recv().await.unwrap()]);
            assert_eq!(
                events,
                HashSet::from([(false, "poll", 11), (false, "typing", 0)])
            );
            let edit = |value| serde_json::from_value(value).unwrap();
            manager
                .update_channel(&old.id, &edit(json!({"enabled": false})))
                .await
                .unwrap();
            resume.notify_one();
            manager
                .update_channel(&old.id, &edit(json!({"enabled": true})))
                .await
                .unwrap();
            assert_eq!(observe.recv().await.unwrap(), (false, "poll", 11));
            let new = manager
                .update_channel(
                    &old.id,
                    &edit(json!({"endpointOrToken": "654321:NEW-TOKEN"})),
                )
                .await
                .unwrap();
            assert_ne!(old.id, new.id);
            assert_eq!(observe.recv().await.unwrap(), (true, "poll", 0));
            let events =
                HashSet::from([observe.recv().await.unwrap(), observe.recv().await.unwrap()]);
            assert_eq!(
                events,
                HashSet::from([(true, "poll", 11), (true, "reply", 0)])
            );
            assert!(
                db.find_message_by_external_id(ChannelKind::Telegram, Some(&old.id), "-100", "10")
                    .unwrap()
                    .is_none()
            );
            assert!(
                db.find_message_by_external_id(ChannelKind::Telegram, Some(&new.id), "-100", "10")
                    .unwrap()
                    .is_some()
            );
            assert_eq!(
                db.get_conversation(&history.id)
                    .unwrap()
                    .unwrap()
                    .channel_account_id
                    .as_deref(),
                Some(old.id.as_str())
            );
            let stale = manager
                .send_external(
                    ChannelKind::Telegram,
                    history.channel_account_id.as_deref(),
                    outbound("-100", "old queued reply", Vec::new()),
                )
                .await;
            assert_eq!(stale.status, DeliveryStatus::Failed);
            let unowned = manager
                .send_external(
                    ChannelKind::Telegram,
                    None,
                    outbound("-100", "unknown owner", Vec::new()),
                )
                .await;
            assert_eq!(unowned.status, DeliveryStatus::Failed);
            manager.delete_channel(&new.id).await.unwrap();
            assert!(manager.runtime.lock().await.telegram_accounts.is_empty());
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn replacement_leaves_the_rest_of_an_old_update_batch_unprocessed() {
        let update = |id| {
            json!({
                "update_id": id,
                "message": {
                    "message_id": id,
                    "chat": {"id": 555, "type": "private"},
                    "from": {"id": 555, "first_name": "Test"},
                    "text": "hello"
                }
            })
        };
        let server = TgMock::start_with(move |_, path, _| {
            if path.ends_with("/getMe") {
                TgReply::json(&json!({"ok": true, "result": {"id": 42, "first_name": "Be"}}))
            } else if path.contains("/getUpdates?") && path.contains("offset=0&") {
                TgReply::json(&json!({"ok": true, "result": [update(1), update(2)]}))
            } else {
                TgReply::delayed_json(&json!({"ok": true, "result": []}), Duration::from_secs(5))
            }
        })
        .await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        wait_for_requests(&server, 4).await;

        harness.guard.revoke();
        harness.cancel.cancel();
        harness
            .db
            .set_channel_runtime_state_by_id(
                &harness.account_id,
                "connected",
                Some("@replacement"),
                None,
            )
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), harness.handle)
            .await
            .expect("old updates must not keep the worker alive")
            .unwrap();

        let state = harness
            .db
            .get_channel(&harness.account_id)
            .unwrap()
            .unwrap();
        assert_eq!(state.status, "connected");
        assert_eq!(state.account_label, "@replacement");
        assert!(
            !harness
                .db
                .list_conversations()
                .unwrap()
                .iter()
                .any(|conv| conv.channel == ChannelKind::Telegram)
        );
        let mut methods = server.methods();
        methods.sort_unstable();
        assert_eq!(
            methods,
            ["getMe", "getUpdates", "getUpdates", "sendChatAction"]
        );
    }

    #[tokio::test]
    async fn stopping_between_parts_keeps_the_in_flight_receipt_but_sends_no_further_parts() {
        let resume = Arc::new(tokio::sync::Notify::new());
        let server = TgMock::start(vec![TgReply::held_json(
            &json!({"ok": true, "result": {"message_id": 771}}),
            resume.clone(),
        )])
        .await;
        let adapter = TelegramAdapter::for_test(server.base_url());
        let guard = InstanceGuard::new();
        let cancel = CancellationToken::new();
        let send = {
            let guard = guard.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move {
                let msg = outbound("555", &"a".repeat(4100), Vec::new());
                adapter.deliver(msg, Some((&guard, &cancel))).await
            })
        };
        wait_for_requests(&server, 1).await;
        guard.revoke();
        cancel.cancel();
        resume.notify_one();

        let outcome = tokio::time::timeout(Duration::from_secs(2), send)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("771"));
        assert_eq!(server.methods(), ["sendMessage"]);
    }

    #[tokio::test]
    async fn cancel_during_the_init_retry_exits_promptly() {
        let server = TgMock::start(vec![TgReply::text(503, "unavailable")]).await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));

        let retrying = wait_for_channel(&harness.db, &harness.account_id, "retrying", |ch| {
            ch.last_error
                .as_deref()
                .is_some_and(|note| note.contains("正在重试"))
        })
        .await;
        assert_eq!(retrying.status, "disconnected");

        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), harness.handle)
            .await
            .expect("cancel during init retry must return at once")
            .unwrap();
    }
}
