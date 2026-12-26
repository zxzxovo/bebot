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
    ConnectionHandle, ConversationDispatcher, InstanceGuard, detail_field, non_empty_trimmed,
    push_detail, record_delivery, strip_local_media_markdown, write_channel_state,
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
const MAX_CONSECUTIVE_POLL_FAILURES: u32 = 3;
const STOPPED_NOTE: &str = "Telegram 轮询已停止。";
const RETRYING_NOTE: &str = "连接 Telegram 失败，正在重试…";

#[cfg(not(test))]
const INIT_RETRY_BASE: Duration = Duration::from_secs(3);
#[cfg(test)]
const INIT_RETRY_BASE: Duration = Duration::from_millis(10);
#[cfg(not(test))]
const INIT_RETRY_MAX: Duration = Duration::from_secs(60);
#[cfg(test)]
const INIT_RETRY_MAX: Duration = Duration::from_millis(40);
#[cfg(not(test))]
const POLL_ERROR_BACKOFF: Duration = Duration::from_secs(3);
#[cfg(test)]
const POLL_ERROR_BACKOFF: Duration = Duration::from_millis(10);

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

    fn build(token: String, proxy_url: Option<&str>, api_base: &str, timeout: Duration) -> AppResult<Self> {
        let mut builder = Client::builder()
            .connect_timeout(Duration::from_secs(15).min(timeout))
            .timeout(timeout);
        if let Some(proxy_str) = non_empty_trimmed(proxy_url) {
            let proxy = reqwest::Proxy::all(proxy_str)
                .map_err(|e| AppError::BadRequest(format!("Telegram 代理地址无效: {e}")))?;
            builder = builder.proxy(proxy);
        }
        let client = builder.build()
            .map_err(|e| AppError::Internal(format!("构建 Telegram 客户端失败: {e}")))?;
        Ok(Self { token, client, api_base: api_base.trim_end_matches('/').to_owned() })
    }

    #[cfg(test)]
    pub(crate) fn for_test(api_base: &str) -> Self {
        Self::build("123456:TEST-TOKEN".into(), None, api_base, Duration::from_secs(5)).expect("test adapter")
    }

    #[cfg(test)]
    pub(super) fn for_test_account(token: &str, proxy_url: Option<&str>, api_base: &str) -> AppResult<Self> {
        Self::build(token.to_owned(), proxy_url, api_base, Duration::from_secs(5))
    }

    #[cfg(test)]
    pub(crate) fn for_test_with_timeout(api_base: &str, timeout: Duration) -> Self {
        Self::build("123456:TEST-TOKEN".into(), None, api_base, timeout).expect("test adapter")
    }

    fn url(&self, method: &str) -> String {
        format!("{}/bot{}/{}", self.api_base, self.token, method)
    }

    pub async fn get_me(&self) -> Result<TgUser, TelegramInitError> {
        let resp = self.client.get(self.url("getMe")).send().await
            .map_err(|err| TelegramInitError::Transient(format!("请求 getMe 失败：{err}")))?;
        let status = resp.status();
        if matches!(status.as_u16(), 401 | 403 | 404) {
            let body = resp.text().await.unwrap_or_default();
            return Err(TelegramInitError::Config(config_problem(status.as_u16(), &body)));
        }
        if !status.is_success() {
            return Err(TelegramInitError::Transient(format!("Telegram getMe HTTP {status}")));
        }
        let parsed: TgResponse<TgUser> = resp.json().await
            .map_err(|err| TelegramInitError::Transient(format!("Telegram getMe 响应无法解析：{err}")))?;
        if !parsed.ok {
            return Err(describe_problem(parsed.description.as_deref().unwrap_or("Telegram getMe 失败")));
        }
        parsed.result.ok_or_else(|| TelegramInitError::Transient("Telegram getMe 缺少结果".into()))
    }

    pub async fn get_chat_detail(&self, chat_id: &str) -> AppResult<Vec<ConversationDetailFieldDto>> {
        let resp: TgResponse<TgChatFullInfo> = self.client.get(self.url("getChat"))
            .query(&[("chat_id", chat_id)]).timeout(Duration::from_secs(6))
            .send().await?.json().await?;
        if !resp.ok {
            return Err(AppError::Upstream(resp.description.unwrap_or_else(|| "Telegram getChat 失败".into())));
        }
        let info = resp.result.ok_or_else(|| AppError::Upstream("Telegram getChat 缺少结果".into()))?;
        let kind_label = match info.kind.as_str() {
            "private" => "私聊 (private)",
            "group" => "普通群组 (group)",
            "supergroup" => "超级群组 (supergroup)",
            "channel" => "频道 (channel)",
            other => other,
        };
        let mut fields = vec![detail_field("Chat ID", info.id.to_string()), detail_field("会话类型", kind_label)];
        if let Some(u) = non_empty_trimmed(info.username.as_deref()) {
            fields.push(detail_field("用户名", format!("@{u}")));
        }
        if matches!(info.kind.as_str(), "group" | "supergroup" | "channel")
            && let Ok(r) = self.client.get(self.url("getChatMemberCount")).query(&[("chat_id", chat_id)]).timeout(Duration::from_secs(4)).send().await
            && let Ok(c) = r.json::<TgResponse<i64>>().await
            && c.ok
            && let Some(count) = c.result
        {
            fields.push(detail_field("成员数", format!("{count} 人")));
        }
        push_detail(&mut fields, "群简介", info.description.as_deref());
        push_detail(&mut fields, "个人简介", info.bio.as_deref());
        if let Some(delay) = info.slow_mode_delay.filter(|&d| d > 0) {
            fields.push(detail_field("慢速模式", format!("每 {delay} 秒 1 条")));
        }
        push_detail(&mut fields, "邀请链接", info.invite_link.as_deref());
        Ok(fields)
    }

    pub async fn send_typing(&self, chat_id: &str) {
        let _ = self.client.post(self.url("sendChatAction"))
            .json(&json!({"chat_id": chat_id, "action": "typing"})).send().await;
    }

    async fn download_file(&self, file_id: &str) -> AppResult<DownloadedFile> {
        let resp: TgResponse<TgFile> = self.client.get(self.url("getFile"))
            .query(&[("file_id", file_id)]).timeout(Duration::from_secs(15))
            .send().await?.json().await?;
        if !resp.ok {
            return Err(AppError::Upstream(resp.description.unwrap_or_else(|| "Telegram getFile 失败".into())));
        }
        let file_path = resp.result.and_then(|f| f.file_path).filter(|p| !p.trim().is_empty())
            .ok_or_else(|| AppError::Upstream("Telegram getFile 缺少 file_path".into()))?;
        let url = format!("{}/file/bot{}/{}", self.api_base, self.token, file_path);
        let resp = self.client.get(&url).timeout(Duration::from_secs(30)).send().await?;
        if !resp.status().is_success() {
            return Err(AppError::Upstream(format!("Telegram 下载文件失败: HTTP {}", resp.status())));
        }
        let mime_type = resp.headers().get(reqwest::header::CONTENT_TYPE).and_then(|v| v.to_str().ok()).map(str::to_owned);
        Ok(DownloadedFile {
            bytes: resp.bytes().await?.to_vec(),
            mime_type,
            filename: file_path.rsplit('/').next().map(str::to_owned),
        })
    }

    async fn get_updates(&self, offset: i64) -> AppResult<Vec<TgUpdate>> {
        let resp = self.client.get(self.url("getUpdates"))
            .query(&[("timeout", "25"), ("offset", &offset.to_string()), ("allowed_updates", "[\"message\"]")])
            .send().await?;
        let status = resp.status();
        if !status.is_success() {
            let body = resp.text().await.unwrap_or_default();
            return Err(AppError::Upstream(format!("Telegram getUpdates HTTP {status}: {}", clip_detail(&body))));
        }
        let resp: TgResponse<Vec<TgUpdate>> = resp.json().await?;
        if !resp.ok {
            return Err(AppError::Upstream(resp.description.unwrap_or_else(|| "Telegram getUpdates 失败".into())));
        }
        Ok(resp.result.unwrap_or_default())
    }

    pub(super) async fn deliver(
        &self,
        msg: OutboundMessage,
        owner: Option<(&InstanceGuard, &CancellationToken)>,
    ) -> DeliveryOutcome {
        let cleaned = strip_local_media_markdown(&msg.content);
        let trimmed = cleaned.trim();
        let reply_id = msg.reply_to_message_id.as_deref().and_then(|s| s.parse::<i64>().ok());
        let mut report = SendReport::default();

        if !trimmed.is_empty() {
            let html_mode = split_mentions(trimmed, &msg.mentions).iter()
                .any(|p| matches!(p, OutboundPart::Mention(m) if is_numeric_tg_handle(&m.handle)));
            let chunks = split_telegram_chunks(trimmed, if html_mode { 3500 } else { 4000 });
            let total = chunks.len();
            for (i, raw_chunk) in chunks.into_iter().enumerate() {
                let (chunk, needs_html) = render_telegram_mentions(&raw_chunk, &msg.mentions);
                if chunk.trim().is_empty() { continue; }
                let label = if total > 1 { format!("文本分段 {}/{total}", i + 1) } else { "文本".into() };
                let mut body = json!({"chat_id": msg.external_chat_id, "text": chunk});
                if needs_html { body["parse_mode"] = json!("HTML"); }
                if let Some(rid) = reply_id { body["reply_to_message_id"] = json!(rid); }
                report.record(self.await_part(self.client.post(self.url("sendMessage")).json(&body), &label, owner).await);
            }
        }

        for (i, path) in msg.media_paths.iter().enumerate() {
            let label = format!("图片 {}", i + 1);
            let bytes = match tokio::fs::read(path).await {
                Ok(b) => b,
                Err(err) => { report.record(PartResult::Rejected(format!("{label} 无法读取本地文件（{path}）：{err}"))); continue; }
            };
            let filename = std::path::Path::new(path).file_name().and_then(|n| n.to_str()).unwrap_or("image.png").to_owned();
            let mut form = reqwest::multipart::Form::new()
                .text("chat_id", msg.external_chat_id.clone())
                .part("photo", reqwest::multipart::Part::bytes(bytes).file_name(filename));
            if let Some(rid) = reply_id { form = form.text("reply_to_message_id", rid.to_string()); }
            report.record(self.await_part(self.client.post(self.url("sendPhoto")).multipart(form), &label, owner).await);
        }
        report.finish()
    }

    async fn await_part(
        &self,
        request: reqwest::RequestBuilder,
        label: &str,
        owner: Option<(&InstanceGuard, &CancellationToken)>,
    ) -> PartResult {
        let response = if let Some((guard, cancel)) = owner {
            let Some(response) = guard
                .start(async {
                    if cancel.is_cancelled() { None } else { Some(request.send().await) }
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
            Ok(r) => r,
            Err(err) => return PartResult::Uncertain(format!("{label} 结果未知：请求未确认送达（{err}）")),
        };
        let status = resp.status();
        if !status.is_success() {
            let detail = clip_detail(&resp.text().await.unwrap_or_default());
            let suffix = if detail.is_empty() { String::new() } else { format!(" {detail}") };
            return PartResult::Rejected(format!("{label} 被平台拒绝：HTTP {status}{suffix}"));
        }
        match resp.json::<serde_json::Value>().await {
            Ok(val) => PartResult::Confirmed(extract_sent_message_id(&val)),
            Err(_) => PartResult::Confirmed(None),
        }
    }
}

#[async_trait]
impl ChannelAdapter for TelegramAdapter {
    async fn send(&self, msg: OutboundMessage) -> DeliveryOutcome { self.deliver(msg, None).await }
}

enum PartResult {
    Confirmed(Option<String>),
    Rejected(String),
    Uncertain(String),
}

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
                if self.first_message_id.is_none() { self.first_message_id = id; }
            }
            PartResult::Rejected(d) => self.failures.push(d),
            PartResult::Uncertain(d) => { self.uncertain = true; self.failures.push(d); }
        }
    }

    fn finish(self) -> DeliveryOutcome {
        let failed_detail = self.failures.join("；");
        if self.confirmed > 0 {
            if self.failures.is_empty() {
                DeliveryOutcome::sent(self.first_message_id)
            } else {
                DeliveryOutcome::partial(self.first_message_id, format!("已确认送达 {} 部分，{} 部分失败：{failed_detail}", self.confirmed, self.failures.len()))
            }
        } else if self.failures.is_empty() {
            DeliveryOutcome::failed("消息没有可发送的文本或图片")
        } else if self.uncertain {
            DeliveryOutcome::unknown(failed_detail)
        } else {
            DeliveryOutcome::failed(failed_detail)
        }
    }
}

fn clip_detail(body: &str) -> String {
    let collapsed = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.chars().count() <= 200 { collapsed } else { format!("{}…", collapsed.chars().take(200).collect::<String>()) }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TelegramInitError {
    Config(String),
    Transient(String),
}

impl TelegramInitError {
    pub fn message(&self) -> &str {
        match self { Self::Config(m) | Self::Transient(m) => m }
    }
    pub fn needs_config_change(&self) -> bool { matches!(self, Self::Config(_)) }
}

impl std::fmt::Display for TelegramInitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(self.message()) }
}

impl std::error::Error for TelegramInitError {}

fn config_problem(status: u16, body: &str) -> String {
    match status {
        401 => "Bot Token 无效或已失效，请在渠道配置中更新 Telegram Bot Token。".into(),
        403 => "Telegram 拒绝访问该 Bot（403），请检查 Bot 是否被停用或权限受限。".into(),
        404 => "Telegram 找不到该 Bot（404），请检查 Bot Token 是否完整。".into(),
        other => format!("Telegram 拒绝了配置（HTTP {other}）：{}", clip_detail(body)),
    }
}

fn describe_problem(description: &str) -> TelegramInitError {
    let lower = description.to_lowercase();
    if ["unauthorized", "forbidden", "not found", "invalid token"].iter().any(|k| lower.contains(k)) {
        TelegramInitError::Config(format!("Bot Token 无效或无权访问该 Bot：{}", clip_detail(description)))
    } else {
        TelegramInitError::Transient(format!("Telegram 初始化失败：{}", clip_detail(description)))
    }
}

fn is_numeric_tg_handle(handle: &str) -> bool {
    let t = handle.trim();
    !t.is_empty() && t.chars().all(|c| c.is_ascii_digit())
}

fn html_escape(input: &str) -> String {
    input.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

fn extract_sent_message_id(val: &serde_json::Value) -> Option<String> {
    val.pointer("/result/message_id").and_then(|v| v.as_i64().map(|n| n.to_string()))
}

fn render_telegram_mentions(content: &str, mentions: &[OutboundMention]) -> (String, bool) {
    let parts = split_mentions(content, mentions);
    let has_numeric = parts.iter().any(|p| matches!(p, OutboundPart::Mention(m) if is_numeric_tg_handle(&m.handle)));
    let mut out = String::with_capacity(content.len());
    if !has_numeric {
        for (i, part) in parts.iter().enumerate() {
            match part {
                OutboundPart::Text(t) => out.push_str(t),
                OutboundPart::Mention(m) => {
                    let username = m.handle.trim().trim_start_matches('@');
                    if !username.is_empty() {
                        out.push('@');
                        out.push_str(username);
                        if matches!(parts.get(i + 1), Some(OutboundPart::Text(next)) if next.chars().next().is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')) {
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
            OutboundPart::Text(t) => out.push_str(&html_escape(&t)),
            OutboundPart::Mention(m) => {
                let handle = m.handle.trim();
                if is_numeric_tg_handle(handle) {
                    out.push_str(&format!("<a href=\"tg://user?id={handle}\">{}</a>", html_escape(&format!("@{}", m.name))));
                } else {
                    let u = handle.trim_start_matches('@');
                    if !u.is_empty() {
                        let esc = html_escape(u);
                        out.push_str(&format!("<a href=\"https://t.me/{esc}\">@{esc}</a>"));
                    } else {
                        out.push_str(&html_escape(&format!("@{}", m.name)));
                    }
                }
            }
        }
    }
    (out, true)
}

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
                tracing::error!(account_id = %account_id, "telegram bot cannot connect until its configuration is fixed");
                write_channel_state(guard, db, account_id, "disconnected", None, Some(err.message()));
                return None;
            }
            Err(err) => {
                tracing::warn!(account_id = %account_id, backoff_ms = backoff.as_millis() as u64, "telegram bot failed to verify token, retrying");
                write_channel_state(guard, db, account_id, "disconnected", None, Some(&format!("{RETRYING_NOTE}（{err}）")));
                tokio::select! {
                    _ = cancel.cancelled() => return None,
                    _ = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(INIT_RETRY_MAX);
            }
        }
    }
}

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
    pub(super) fn new(adapter: TelegramAdapter, allowed_groups: HashSet<String>, offset: Arc<tokio::sync::Mutex<i64>>) -> Self {
        let cancel = CancellationToken::new();
        Self {
            offset,
            dispatcher: ConversationDispatcher::new(&cancel),
            cancel,
            config: Mutex::new(InboxConfig { adapter, allowed_groups, permissions: HashMap::new() }),
        }
    }

    pub(super) fn adapter(&self) -> TelegramAdapter { self.config.lock().unwrap().adapter.clone() }
    pub(super) fn has_groups(&self, groups: &HashSet<String>) -> bool { &self.config.lock().unwrap().allowed_groups == groups }

    pub(super) fn reconfigure(&self, adapter: TelegramAdapter, allowed_groups: HashSet<String>) {
        let mut config = self.config.lock().unwrap();
        config.permissions.retain(|(chat_id, is_group), weak| {
            let Some(perm) = weak.upgrade() else { return false };
            if telegram_group_allowed(&allowed_groups, *is_group, chat_id) { true } else { perm.stop(); false }
        });
        config.adapter = adapter;
        config.allowed_groups = allowed_groups;
    }

    pub(super) fn stop(&self) {
        let mut config = self.config.lock().unwrap();
        self.cancel.cancel();
        for perm in config.permissions.drain().filter_map(|(_, w)| w.upgrade()) { perm.stop(); }
    }

    fn permission(&self, chat_id: &str, is_group: bool) -> Option<Arc<ConnectionHandle>> {
        let mut config = self.config.lock().unwrap();
        if self.cancel.is_cancelled() || !telegram_group_allowed(&config.allowed_groups, is_group, chat_id) {
            return None;
        }
        config.permissions.retain(|_, w| w.strong_count() != 0);
        let entry = config.permissions.entry((chat_id.to_owned(), is_group)).or_default();
        if let Some(perm) = entry.upgrade() { return Some(perm); }
        let perm = Arc::new(ConnectionHandle::new());
        *entry = Arc::downgrade(&perm);
        Some(perm)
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
            write_channel_state(&guard, &db, &account_id, "disconnected", None, Some(STOPPED_NOTE));
        }
        return;
    };

    let bot_label = me.username.as_ref().map(|u| format!("@{u}")).unwrap_or_else(|| me.first_name.clone());
    let session = TelegramInbound {
        account_id: account_id.clone(), inbox: inbox.clone(), db: db.clone(), brain,
        bot_id: me.id, bot_username_lower: me.username.map(|u| format!("@{}", u.to_lowercase())),
    };
    write_channel_state(&guard, &db, &account_id, "connected", Some(&bot_label), None);
    tracing::info!(account_id = %account_id, "telegram bot connected");

    let mut consecutive_failures = 0u32;
    'polling: loop {
        let cap = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = inbox.dispatcher.wait_for_global_capacity() => res,
        };
        if cap.is_err() { break; }
        let updates = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            res = guard.start(adapter.get_updates(*offset)) => match res { Some(r) => r, None => break },
        };
        let received_at = Utc::now();
        let mut updates = match updates {
            Ok(list) => {
                if consecutive_failures > 0 {
                    consecutive_failures = 0;
                    write_channel_state(&guard, &db, &account_id, "connected", Some(&bot_label), None);
                    tracing::info!(account_id = %account_id, "telegram polling recovered");
                }
                list
            }
            Err(err) => {
                consecutive_failures += 1;
                tracing::warn!(account_id = %account_id, consecutive_failures, "telegram getUpdates error, retrying shortly");
                if consecutive_failures >= MAX_CONSECUTIVE_POLL_FAILURES {
                    write_channel_state(&guard, &db, &account_id, "disconnected", None, Some(&format!("Telegram 轮询连续失败 {consecutive_failures} 次：{err}")));
                }
                tokio::select! {
                    _ = cancel.cancelled() => break,
                    _ = tokio::time::sleep(POLL_ERROR_BACKOFF) => continue,
                }
            }
        };

        updates.sort_by_key(|u| u.update_id);
        for update in updates {
            if cancel.is_cancelled() || !guard.is_current() { break 'polling; }
            if update.update_id < *offset { continue; }
            if let Some(msg) = update.message {
                let chat_id = msg.chat.id.to_string();
                let is_group = matches!(msg.chat.kind.as_str(), "group" | "supergroup");
                if !msg.from.as_ref().is_some_and(|u| u.is_bot)
                    && (!msg.text_or_caption().is_empty() || msg.image_source().is_some())
                    && let Some(permission) = inbox.permission(&chat_id, is_group)
                {
                    let (session, job_chat_id) = (session.clone(), chat_id.clone());
                    let admitted = tokio::select! {
                        biased;
                        _ = cancel.cancelled() => break 'polling,
                        res = inbox.dispatcher.enqueue(&chat_id, move |_| session.process_message(msg, job_chat_id, is_group, permission, received_at)) => res,
                    };
                    if admitted.is_err() { break 'polling; }
                }
            }
            *offset = update.update_id + 1;
        }
    }

    write_channel_state(&guard, &db, &account_id, "disconnected", None, Some(STOPPED_NOTE));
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
        let Self { account_id, inbox, db, brain, bot_id, bot_username_lower } = self;
        let (cancel, guard) = (permission.cancel_token(), permission.guard());
        if !guard.is_current() || !db.is_chat_allowed(ChannelKind::Telegram, &chat_id_str).unwrap_or(false) {
            return;
        }
        let (raw_text, image_source) = (msg.text_or_caption(), msg.image_source());
        let mentioned = bot_username_lower.as_deref().is_some_and(|tag| contains_bot_mention(raw_text, tag));
        let replied_to_bot = msg.reply_to_message.as_ref().and_then(|r| r.from.as_ref()).is_some_and(|u| u.id == bot_id);
        let mentioned_or_replied = mentioned || replied_to_bot;
        let sender_name = msg.from.as_ref().map(telegram_display_name).unwrap_or_else(|| "Telegram 用户".into());
        let chat_title = if is_group {
            msg.chat.title.clone().unwrap_or_else(|| format!("Telegram 群 {chat_id_str}"))
        } else {
            sender_name.clone()
        };
        let cleaned = bot_username_lower.as_deref()
            .map(|tag| strip_bot_mention(raw_text, tag).trim().to_owned())
            .unwrap_or_else(|| raw_text.to_owned());
        let mut final_text = if cleaned.is_empty() { raw_text.to_owned() } else { cleaned };

        let (mut attachments, mut image_failed) = (Vec::new(), false);
        if let Some((file_id, mime_hint, name_hint)) = image_source {
            let adapter = inbox.adapter();
            let download = tokio::select! {
                biased;
                _ = cancel.cancelled() => return,
                res = guard.run(adapter.download_file(&file_id)) => match res { Some(r) => r, None => return },
            };
            match download {
                Ok(file) => {
                    let mime = file.mime_type.as_deref().filter(|m| m.starts_with("image/")).or(mime_hint);
                    match brain.media().save_image(&file.bytes, mime, name_hint.or(file.filename.as_deref())) {
                        Ok(att) => attachments.push(att),
                        Err(err) => { tracing::warn!(error = %err, "telegram image rejected while saving"); image_failed = true; }
                    }
                }
                Err(_) => { tracing::warn!(account_id = %account_id, "telegram image download failed"); image_failed = true; }
            }
        }
        if final_text.trim().is_empty() && attachments.is_empty() && image_failed {
            final_text = "[图片]".into();
        }

        let inbound = InboundMessage {
            received_at, channel: ChannelKind::Telegram, channel_account_id: Some(account_id.clone()),
            external_chat_id: chat_id_str.clone(), chat_title, is_group,
            external_message_id: Some(msg.message_id.to_string()),
            sender_name, sender_handle: msg.from.as_ref().map(|u| u.id.to_string()),
            content: final_text, attachments, mentioned_or_replied,
            reply_to: msg.reply_to_message.as_deref().and_then(telegram_quote_snapshot),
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
            res = guard.run(brain.handle_inbound(inbound)) => res,
        };
        let Some(reply) = reply else { return };

        match reply {
            Ok(Some(reply)) => {
                let outbound = OutboundMessage {
                    external_chat_id: chat_id_str,
                    reply_to_message_id: reply.reply_to_original.then(|| msg.message_id.to_string()),
                    content: reply.content, media_paths: reply.media_paths, mentions: reply.mentions,
                };
                let outcome = if db.is_chat_allowed(ChannelKind::Telegram, &outbound.external_chat_id).unwrap_or(false) {
                    inbox.adapter().deliver(outbound, Some((&guard, &cancel))).await
                } else {
                    DeliveryOutcome::failed("Telegram 会话权限已撤销")
                };
                record_delivery(&db, &reply.message_id, &account_id, "telegram", &outcome);
            }
            Ok(None) => {}
            Err(_) => tracing::error!(account_id = %account_id, "failed to process telegram inbound message"),
        }
    }
}

fn telegram_display_name(user: &TgUser) -> String {
    match (&user.first_name, &user.last_name) {
        (first, Some(last)) if !last.is_empty() => format!("{first} {last}"),
        (first, _) => first.clone(),
    }
}

fn find_bot_mention(text: &str, tag_lower: &str) -> Option<(usize, usize)> {
    if tag_lower.is_empty() || !tag_lower.is_ascii() || text.len() < tag_lower.len() { return None; }
    let (tag, haystack) = (tag_lower.as_bytes(), text.as_bytes());
    for start in 0..=(haystack.len() - tag.len()) {
        let end = start + tag.len();
        if !text.is_char_boundary(start) || !text.is_char_boundary(end) || !haystack[start..end].eq_ignore_ascii_case(tag) {
            continue;
        }
        if text[end..].chars().next().is_none_or(|c| !(c.is_ascii_alphanumeric() || c == '_')) {
            return Some((start, end));
        }
    }
    None
}

fn contains_bot_mention(text: &str, tag_lower: &str) -> bool { find_bot_mention(text, tag_lower).is_some() }

fn strip_bot_mention(text: &str, tag_lower: &str) -> String {
    match find_bot_mention(text, tag_lower) {
        Some((s, e)) => format!("{}{}", &text[..s], &text[e..]),
        None => text.to_owned(),
    }
}

fn telegram_group_allowed(allowed_groups: &HashSet<String>, is_group: bool, chat_id: &str) -> bool {
    !is_group || allowed_groups.is_empty() || allowed_groups.contains(chat_id)
}

fn telegram_quote_snapshot(reply: &TgReplyMessage) -> Option<MessageQuoteDto> {
    let message_id = reply.message_id?;
    let sender_name = reply.from.as_ref().map(telegram_display_name).unwrap_or_else(|| "Telegram 用户".into());
    let has_media = reply.photo.as_ref().is_some_and(|l| !l.is_empty()) || reply.document.is_some();
    let text = reply.text.as_deref().or(reply.caption.as_deref()).unwrap_or_default();
    Some(MessageQuoteDto { message_id: message_id.to_string(), sender_name, snippet: quote_snippet(text, has_media) })
}

fn split_telegram_chunks(text: &str, max_chars: usize) -> Vec<String> {
    let (mut chunks, mut cur, mut count) = (Vec::new(), String::new(), 0);
    for ch in text.chars() {
        cur.push(ch);
        count += 1;
        if count >= max_chars { chunks.push(std::mem::take(&mut cur)); count = 0; }
    }
    if !cur.is_empty() || chunks.is_empty() { chunks.push(cur); }
    chunks
}

#[derive(Debug, Deserialize)]
struct TgResponse<T> { ok: bool, result: Option<T>, description: Option<String> }

#[derive(Debug, Deserialize)]
pub struct TgUser {
    pub id: i64,
    #[serde(default)] pub is_bot: bool,
    pub first_name: String,
    pub last_name: Option<String>,
    pub username: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TgChat { id: i64, #[serde(rename = "type")] kind: String, title: Option<String> }

#[derive(Debug, Deserialize)]
struct TgChatFullInfo {
    id: i64, #[serde(rename = "type")] kind: String,
    username: Option<String>, bio: Option<String>, description: Option<String>,
    invite_link: Option<String>, slow_mode_delay: Option<i64>,
}

#[derive(Debug, Deserialize)]
struct TgReplyMessage {
    message_id: Option<i64>, from: Option<TgUser>, text: Option<String>,
    caption: Option<String>, photo: Option<Vec<TgPhotoSize>>, document: Option<TgDocument>,
}

#[derive(Debug, Deserialize)]
struct TgPhotoSize { file_id: String, #[serde(default)] width: i64, #[serde(default)] height: i64, file_size: Option<i64> }

#[derive(Debug, Deserialize)]
struct TgDocument { file_id: String, file_name: Option<String>, mime_type: Option<String> }

#[derive(Debug, Deserialize)]
struct TgFile { file_path: Option<String> }

struct DownloadedFile { bytes: Vec<u8>, mime_type: Option<String>, filename: Option<String> }

#[derive(Debug, Deserialize)]
struct TgMessage {
    message_id: i64, from: Option<TgUser>, chat: TgChat,
    text: Option<String>, caption: Option<String>,
    photo: Option<Vec<TgPhotoSize>>, document: Option<TgDocument>,
    reply_to_message: Option<Box<TgReplyMessage>>,
}

impl TgMessage {
    fn text_or_caption(&self) -> &str {
        self.text.as_deref().or(self.caption.as_deref()).map(str::trim).unwrap_or("")
    }

    fn image_source(&self) -> Option<(String, Option<&str>, Option<&str>)> {
        if let Some(photos) = self.photo.as_ref().filter(|l| !l.is_empty()) {
            let best = photos.iter().max_by_key(|p| (p.file_size.unwrap_or(0), p.width.saturating_mul(p.height))).unwrap();
            return Some((best.file_id.clone(), None, None));
        }
        let doc = self.document.as_ref()?;
        let is_img = doc.mime_type.as_deref().is_some_and(|m| m.starts_with("image/"))
            || doc.file_name.as_deref().is_some_and(|n| {
                let lower = n.to_ascii_lowercase();
                [".png", ".jpg", ".jpeg", ".webp", ".gif"].iter().any(|ext| lower.ends_with(ext))
            });
        is_img.then(|| (doc.file_id.clone(), doc.mime_type.as_deref(), doc.file_name.as_deref()))
    }
}

#[derive(Debug, Deserialize)]
struct TgUpdate { update_id: i64, message: Option<TgMessage> }

#[cfg(test)]
mod tests {
    use super::*;
    use crate::channels::tests::{
        set_smart_test_policy, test_db_and_brain, test_db_and_brain_with_probe,
        test_db_and_brain_with_reply, test_outbound, test_temp_media, wait_until,
    };
    use crate::db::ChannelRecord;
    use crate::types::DeliveryStatus;
    use serde_json::Value;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn mention(name: &str, handle: &str) -> OutboundMention {
        OutboundMention { name: name.into(), handle: handle.into() }
    }

    #[derive(Clone)]
    struct TgReply {
        status: u16,
        body: String,
        delay: Duration,
        resume: Option<Arc<tokio::sync::Notify>>,
    }

    impl TgReply {
        fn json(body: &Value) -> Self { Self { status: 200, body: body.to_string(), delay: Duration::ZERO, resume: None } }
        fn delayed_json(body: &Value, delay: Duration) -> Self { Self { delay, ..Self::json(body) } }
        fn held_json(body: &Value, resume: Arc<tokio::sync::Notify>) -> Self { Self { resume: Some(resume), ..Self::json(body) } }
        fn text(status: u16, body: &str) -> Self { Self { status, body: body.into(), delay: Duration::ZERO, resume: None } }
    }

    struct TgMock {
        base_url: String,
        requests: Arc<Mutex<Vec<String>>>,
        task: tokio::task::JoinHandle<()>,
    }

    impl TgMock {
        async fn start(script: Vec<TgReply>) -> Self {
            Self::start_with(move |i, _, _| script.get(i).or_else(|| script.last()).cloned().unwrap_or_else(|| TgReply::text(500, "no scripted reply"))).await
        }

        async fn start_with(reply: impl Fn(usize, &str, &str) -> TgReply + Send + Sync + 'static) -> Self {
            let reply = Arc::new(reply);
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let requests = Arc::new(Mutex::new(Vec::new()));
            let counter = requests.clone();
            let task = tokio::spawn(async move {
                let mut index = 0usize;
                while let Ok((mut socket, _)) = listener.accept().await {
                    let (reply_for, req_idx, counter) = (reply.clone(), index, counter.clone());
                    index += 1;
                    tokio::spawn(async move {
                        let (mut buf, mut chunk) = (Vec::new(), [0u8; 1024]);
                        loop {
                            if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n").map(|p| p + 4) {
                                let length = String::from_utf8_lossy(&buf[..end]).to_lowercase().lines()
                                    .find_map(|l| l.strip_prefix("content-length:")).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
                                if buf.len() >= end + length { break; }
                            }
                            match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => break,
                                Ok(n) => buf.extend_from_slice(&chunk[..n]),
                            }
                        }
                        let raw = String::from_utf8_lossy(&buf);
                        let path = raw.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or_default();
                        let method = path.split('?').next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
                        counter.lock().unwrap().push(method.into());
                        let body = raw.split_once("\r\n\r\n").map_or("", |(_, b)| b);
                        let rep = reply_for(req_idx, path, body);
                        if let Some(resume) = rep.resume { resume.notified().await; }
                        if !rep.delay.is_zero() { tokio::time::sleep(rep.delay).await; }
                        let head = format!("HTTP/1.1 {} OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", rep.status, rep.body.len());
                        let _ = socket.write_all(head.as_bytes()).await;
                        let _ = socket.write_all(rep.body.as_bytes()).await;
                        let _ = socket.shutdown().await;
                    });
                }
            });
            Self { base_url: format!("http://{addr}"), requests, task }
        }

        fn base_url(&self) -> &str { &self.base_url }
        fn request_count(&self) -> usize { self.requests.lock().unwrap().len() }
        fn methods(&self) -> Vec<String> { self.requests.lock().unwrap().clone() }
    }

    impl Drop for TgMock { fn drop(&mut self) { self.task.abort(); } }

    async fn closed_port_base() -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        drop(listener);
        format!("http://{addr}")
    }

    async fn wait_for_channel(db: &Db, id: &str, what: &str, pred: impl Fn(&ChannelRecord) -> bool) -> ChannelRecord {
        wait_until(what, || db.get_channel(id).unwrap().filter(&pred)).await
    }

    async fn wait_for_requests(server: &TgMock, count: usize) {
        wait_until("expected request count", || (server.request_count() >= count).then_some(())).await;
    }

    struct PollingHarness {
        db: Db,
        account_id: String,
        cancel: CancellationToken,
        guard: InstanceGuard,
        handle: tokio::task::JoinHandle<()>,
    }

    fn spawn_polling(adapter: TelegramAdapter) -> PollingHarness { spawn_polling_with_brain(adapter, test_db_and_brain()) }

    fn spawn_polling_with_brain(adapter: TelegramAdapter, (db, brain): (Db, Brain)) -> PollingHarness {
        let created = db.create_channel(ChannelKind::Telegram, "测试 Bot", true, "123456:TEST-TOKEN", None, None).unwrap();
        let (cancel, guard) = (CancellationToken::new(), InstanceGuard::new());
        let inbox = Arc::new(TelegramInbox::new(adapter.clone(), HashSet::new(), Arc::new(tokio::sync::Mutex::new(0))));
        let run = run_polling_loop(created.id.clone(), adapter, db.clone(), brain, inbox.clone(), cancel.clone(), guard.clone());
        let handle = tokio::spawn(async move { run.await; inbox.stop(); });
        PollingHarness { db, account_id: created.id, cancel, guard, handle }
    }

    fn query_offset(query: &str) -> i64 {
        query.split('&').find_map(|f| f.strip_prefix("offset=")).unwrap().parse().unwrap()
    }

    fn me_ok(id: i64) -> TgReply {
        TgReply::json(&json!({"ok": true, "result": {"id": id, "first_name": "Be", "username": "bebot"}}))
    }

    #[test]
    fn legacy_group_whitelist_only_admits_its_own_listed_groups() {
        let legacy = HashSet::from(["-1001".to_string()]);
        assert!(telegram_group_allowed(&legacy, true, "-1001"));
        assert!(!telegram_group_allowed(&legacy, true, "-2002"));
        assert!(telegram_group_allowed(&legacy, false, "424242"));
        assert!(telegram_group_allowed(&HashSet::new(), true, "-2002"));
    }

    #[test]
    fn renders_username_mentions_as_plain_at_username() {
        let mentions = vec![mention("阿强", "@aqiang")];
        assert_eq!(render_telegram_mentions("你好 @阿强 来看看", &mentions), ("你好 @aqiang 来看看".into(), false));
        assert_eq!(render_telegram_mentions("@阿强123", &mentions), ("@aqiang 123".into(), false));
    }

    #[test]
    fn renders_numeric_mentions_as_tg_user_links_in_html_mode() {
        let mentions = vec![mention("阿强", "123456"), mention("小美", "@xiaomei")];
        assert_eq!(
            render_telegram_mentions("@阿强 和 @小美 <script>", &mentions),
            ("<a href=\"tg://user?id=123456\">@阿强</a> 和 <a href=\"https://t.me/xiaomei\">@xiaomei</a> &lt;script&gt;".into(), true)
        );
    }

    #[test]
    fn unknown_mentions_stay_plain_text() {
        assert_eq!(render_telegram_mentions("找 @路人 和 @阿强", &[mention("阿强", "@aqiang")]), ("找 @路人 和 @aqiang".into(), false));
    }

    #[test]
    fn mention_needs_a_whole_username() {
        for (text, expected) in [
            ("@bebot 帮我看看", true), ("帮我看看 @BeBot", true), ("@bebot你好", true), ("@bebot", true),
            ("@bebot2 在吗", false), ("@bebot_dev 在吗", false), ("@bebotx", false), ("看 bebots 的文档", false),
        ] {
            assert_eq!(contains_bot_mention(text, "@bebot"), expected, "{text}");
        }
    }

    #[test]
    fn stripping_a_mention_keeps_the_rest_of_the_text() {
        assert_eq!(strip_bot_mention("@BeBot 你好", "@bebot").trim(), "你好");
        assert_eq!(strip_bot_mention("@bebot2 你好", "@bebot").trim(), "@bebot2 你好");
        assert!(strip_bot_mention("@bebot", "@bebot").trim().is_empty());
    }

    #[test]
    fn quote_snapshot_uses_text_caption_and_media_placeholder() {
        let quote = telegram_quote_snapshot(&serde_json::from_value(json!({
            "message_id": 77, "from": {"id": 5, "first_name": "小明", "last_name": "王"}, "text": "  上次   说的那个   "
        })).unwrap()).unwrap();
        assert_eq!((quote.message_id.as_str(), quote.sender_name.as_str(), quote.snippet.as_str()), ("77", "小明 王", "上次 说的那个"));

        let photo = telegram_quote_snapshot(&serde_json::from_value(json!({
            "message_id": 78, "from": {"id": 5, "first_name": "小明"}, "photo": [{"file_id": "abc", "width": 10, "height": 10}]
        })).unwrap()).unwrap();
        assert_eq!(photo.snippet, "[图片]");

        let caption = telegram_quote_snapshot(&serde_json::from_value(json!({
            "message_id": 79, "from": {"id": 5, "first_name": "小明"}, "caption": "图上的字", "document": {"file_id": "doc"}
        })).unwrap()).unwrap();
        assert_eq!(caption.snippet, "图上的字");

        assert!(telegram_quote_snapshot(&serde_json::from_value(json!({"text": "hi"})).unwrap()).is_none());
        assert_eq!(quote_snippet(&"字".repeat(80), false), format!("{}…", "字".repeat(60)));
    }

    #[tokio::test]
    async fn text_only_success_is_sent_with_the_platform_id() {
        let server = TgMock::start(vec![TgReply::json(&json!({"ok": true, "result": {"message_id": 42}}))]).await;
        let outcome = TelegramAdapter::for_test(server.base_url()).send(test_outbound("1001", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("42"));
        assert_eq!(outcome.detail, None);
        assert!(!outcome.is_failed());
    }

    #[tokio::test]
    async fn success_without_a_message_id_is_still_sent() {
        let server = TgMock::start(vec![TgReply::json(&json!({"ok": true, "result": {}}))]).await;
        let outcome = TelegramAdapter::for_test(server.base_url()).send(test_outbound("1001", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Sent);
        assert_eq!(outcome.platform_message_id, None);
    }

    #[tokio::test]
    async fn text_sent_with_a_rejected_photo_is_partial() {
        let server = TgMock::start(vec![
            TgReply::json(&json!({"ok": true, "result": {"message_id": 7}})),
            TgReply::text(400, "{\"ok\":false,\"description\":\"Bad Request: PHOTO_INVALID\"}"),
        ]).await;
        let outcome = TelegramAdapter::for_test(server.base_url()).send(test_outbound("1001", "看这张图", vec![test_temp_media("tg", "rejected.png")])).await;
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("7"));
        let detail = outcome.detail.unwrap_or_default();
        assert!(detail.contains("图片 1") && detail.contains("HTTP 400"), "{detail}");
    }

    #[tokio::test]
    async fn text_with_an_unreadable_local_photo_is_partial() {
        let server = TgMock::start(vec![TgReply::json(&json!({"ok": true, "result": {"message_id": 8}}))]).await;
        let outcome = TelegramAdapter::for_test(server.base_url()).send(test_outbound("1001", "看这张图", vec!["/definitely/not/here.png".into()])).await;
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("8"));
        assert!(outcome.detail.unwrap_or_default().contains("无法读取"));
        assert_eq!(server.request_count(), 1);
    }

    #[tokio::test]
    async fn only_unreadable_media_is_failed_without_any_request() {
        let server = TgMock::start(vec![TgReply::json(&json!({"ok": true}))]).await;
        let outcome = TelegramAdapter::for_test(server.base_url()).send(test_outbound("1001", "", vec!["/definitely/not/here.png".into()])).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert!(outcome.detail.unwrap_or_default().contains("无法读取"));
        assert_eq!(server.request_count(), 0);
    }

    #[tokio::test]
    async fn platform_rejection_of_everything_is_failed() {
        let server = TgMock::start(vec![TgReply::text(400, "{\"ok\":false,\"description\":\"Bad Request: chat not found\"}")]).await;
        let outcome = TelegramAdapter::for_test(server.base_url()).send(test_outbound("1001", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert!(outcome.is_failed());
        let detail = outcome.error_text();
        assert!(detail.contains("HTTP 400") && detail.contains("chat not found"), "{detail}");
    }

    #[tokio::test]
    async fn a_transport_error_leaves_the_result_unknown() {
        let outcome = TelegramAdapter::for_test(&closed_port_base().await).send(test_outbound("1001", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Unknown);
        assert!(outcome.detail.unwrap_or_default().contains("结果未知"));
    }

    #[tokio::test]
    async fn a_timed_out_request_leaves_the_result_unknown() {
        let server = TgMock::start(vec![TgReply::delayed_json(&json!({"ok": true}), Duration::from_secs(5))]).await;
        let outcome = TelegramAdapter::for_test_with_timeout(server.base_url(), Duration::from_millis(120)).send(test_outbound("1001", "你好", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Unknown);
    }

    #[tokio::test]
    async fn an_empty_message_is_failed_without_a_request() {
        let server = TgMock::start(vec![TgReply::json(&json!({"ok": true}))]).await;
        let outcome = TelegramAdapter::for_test(server.base_url()).send(test_outbound("1001", "   ", vec![])).await;
        assert_eq!(outcome.status, DeliveryStatus::Failed);
        assert_eq!(server.request_count(), 0);
    }

    #[tokio::test]
    async fn polling_loop_recovers_when_get_me_fails_then_succeeds() {
        let server = TgMock::start(vec![
            TgReply::text(500, "{\"ok\":false,\"description\":\"internal\"}"),
            me_ok(42),
            TgReply::delayed_json(&json!({"ok": true, "result": []}), Duration::from_millis(20)),
        ]).await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        let connected = wait_for_channel(&harness.db, &harness.account_id, "connected", |ch| ch.status == "connected").await;
        assert_eq!(connected.account_label, "@bebot");
        assert!(server.request_count() >= 2);

        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), harness.handle).await.expect("polling loop must stop on cancel").unwrap();
        let stopped = harness.db.get_channel(&harness.account_id).unwrap().unwrap();
        assert_eq!(stopped.status, "disconnected");
        assert!(stopped.last_error.unwrap_or_default().contains("已停止"));
    }

    #[tokio::test]
    async fn polling_loop_gives_up_on_a_rejected_token_without_retrying() {
        let server = TgMock::start(vec![TgReply::text(401, "{\"ok\":false,\"description\":\"Unauthorized\"}")]).await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        tokio::time::timeout(Duration::from_secs(2), harness.handle).await.expect("an invalid token must not be retried").unwrap();
        let ch = harness.db.get_channel(&harness.account_id).unwrap().unwrap();
        assert_eq!(ch.status, "disconnected");
        assert!(ch.last_error.unwrap_or_default().contains("Bot Token"));
        assert_eq!(server.request_count(), 1, "401 不得重试");
    }

    #[tokio::test]
    async fn consecutive_poll_failures_disconnect_and_recovery_reconnects() {
        let server = TgMock::start(vec![
            me_ok(42),
            TgReply::text(502, "bad gateway"), TgReply::text(502, "bad gateway"), TgReply::text(502, "bad gateway"),
            TgReply::delayed_json(&json!({"ok": true, "result": []}), Duration::from_millis(300)),
        ]).await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        let broken = wait_for_channel(&harness.db, &harness.account_id, "poll failure", |ch| {
            ch.status == "disconnected" && ch.last_error.as_deref().is_some_and(|n| n.contains("轮询连续失败"))
        }).await;
        assert!(broken.last_error.unwrap_or_default().contains("502"));
        let recovered = wait_for_channel(&harness.db, &harness.account_id, "recovery", |ch| ch.status == "connected").await;
        assert_eq!(recovered.last_error, None);
        harness.cancel.cancel();
        let _ = tokio::time::timeout(Duration::from_secs(2), harness.handle).await;
    }

    #[tokio::test]
    async fn cancel_interrupts_an_in_flight_get_me() {
        let server = TgMock::start(vec![TgReply::delayed_json(&json!({"ok": true, "result": {"id": 42, "first_name": "Be"}}), Duration::from_secs(5))]).await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        wait_for_requests(&server, 1).await;
        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), harness.handle).await.expect("getMe must not hold up worker stop").unwrap();
        assert_eq!(server.methods(), ["getMe"]);
    }

    #[tokio::test]
    async fn smart_batch_arrival_survives_fifo_and_poll_backpressure() {
        let update = |id, chat, text| json!({
            "update_id": id,
            "message": {"message_id": id, "chat": {"id": chat, "type": "group", "title": format!("Test {chat}")}, "from": {"id": 555, "first_name": "Test"}, "text": text}
        });
        let (release, (sent, mut events)) = (Arc::new(tokio::sync::Notify::new()), tokio::sync::mpsc::unbounded_channel());
        let resume = release.clone();
        let server = TgMock::start_with(move |_, path, body| {
            let (route, query) = path.split_once('?').unwrap_or((path, ""));
            match route.rsplit('/').next().unwrap() {
                "getMe" => me_ok(42),
                "getUpdates" => {
                    let offset = query_offset(query);
                    sent.send(("poll", offset)).unwrap();
                    match offset {
                        0 => TgReply::json(&json!({"ok": true, "result": [update(1, -100, "@bebot first")]})),
                        2 => {
                            let mut batch = vec![update(2, -200, "@bebot other group")];
                            batch.extend((3..=18).map(|id| update(id, -100, "hello")));
                            batch.extend([update(19, -100, "那如果换成群聊呢"), update(20, -100, "@bebot second"), json!({"update_id": 21})]);
                            TgReply::json(&json!({"ok": true, "result": batch}))
                        }
                        _ => TgReply::delayed_json(&json!({"ok": true, "result": []}), Duration::from_secs(5)),
                    }
                }
                "sendChatAction" => TgReply::json(&json!({"ok": true, "result": true})),
                "sendMessage" => {
                    let id = serde_json::from_str::<Value>(body).unwrap()["reply_to_message_id"].as_i64().unwrap();
                    sent.send(("reply", id)).unwrap();
                    let receipt = json!({"ok": true, "result": {"message_id": 1000 + id}});
                    if id == 1 { TgReply::held_json(&receipt, resume.clone()) } else { TgReply::json(&receipt) }
                }
                method => panic!("unexpected Telegram method: {method}"),
            }
        }).await;
        let fixture = test_db_and_brain_with_reply(Some("test reply"));
        set_smart_test_policy(&fixture.0, ChannelKind::Telegram, "-100");
        let harness = spawn_polling_with_brain(TelegramAdapter::for_test(server.base_url()), fixture);
        tokio::time::timeout(Duration::from_secs(3), async {
            let mut seen = HashSet::new();
            for _ in 0..4 { assert!(seen.insert(events.recv().await.unwrap())); }
            assert_eq!(seen, HashSet::from([("poll", 0), ("poll", 2), ("reply", 1), ("reply", 2)]));
            wait_until("1002", || harness.db.find_message_by_external_id(ChannelKind::Telegram, Some(&harness.account_id), "-200", "1002").unwrap()).await;
            assert!(tokio::time::timeout(Duration::from_millis(40), events.recv()).await.is_err());
            release.notify_one();
            let resumed = HashSet::from([events.recv().await.unwrap(), events.recv().await.unwrap()]);
            assert_eq!(resumed, HashSet::from([("poll", 22), ("reply", 20)]));
            let queued = harness.db.find_message_by_external_id(ChannelKind::Telegram, Some(&harness.account_id), "-100", "19").unwrap().expect("the queued message must still be stored");
            assert!(!queued.is_assistant());
        }).await.unwrap();
        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), harness.handle).await.unwrap().unwrap();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn hot_reload_carries_admitted_work_and_repolls_only_the_unadmitted_tail() {
        let update = |id, chat| json!({
            "update_id": id,
            "message": {"message_id": id, "chat": {"id": chat, "type": "group"}, "from": {"id": 555, "first_name": "Test", "username": "transferable"},
                "text": if id == 2 { "@bebot run channel probe" } else { "@bebot hello" }}
        });
        let (first, removed) = (Arc::new(tokio::sync::Notify::new()), Arc::new(tokio::sync::Notify::new()));
        let (events, mut observe) = tokio::sync::mpsc::unbounded_channel();
        let pending = Mutex::new(vec![update(1, -100)]);
        let mut burst = vec![update(2, -200), update(3, -300)];
        burst.extend((4..=20).map(|id| update(id, -100)));
        let burst = Mutex::new(Some(burst));
        let server = TgMock::start_with({
            let (first, removed, first_typing) = (first.clone(), removed.clone(), AtomicBool::new(true));
            move |_, path, body| {
                let (route, query) = path.split_once('?').unwrap_or((path, ""));
                match route.rsplit('/').next().unwrap() {
                    "getMe" => { events.send(("me", 42, vec![])).unwrap(); me_ok(42) }
                    "getUpdates" => {
                        let offset = query_offset(query);
                        let mut pending = pending.lock().unwrap();
                        if offset >= 2 && let Some(b) = burst.lock().unwrap().take() { pending.extend(b); }
                        pending.retain(|u| u["update_id"].as_i64().unwrap() >= offset);
                        events.send(("poll", offset, pending.iter().map(|u| u["update_id"].as_i64().unwrap()).collect())).unwrap();
                        let resp = json!({"ok": true, "result": *pending});
                        if pending.is_empty() { TgReply::delayed_json(&resp, Duration::from_secs(5)) } else { TgReply::json(&resp) }
                    }
                    "sendChatAction" => {
                        let chat: i64 = serde_json::from_str::<Value>(body).unwrap()["chat_id"].as_str().unwrap().parse().unwrap();
                        let resp = json!({"ok": true, "result": true});
                        if chat == -100 && first_typing.swap(false, Ordering::Relaxed) {
                            events.send(("typing", chat, vec![])).unwrap();
                            TgReply::held_json(&resp, first.clone())
                        } else if chat == -300 {
                            events.send(("typing", chat, vec![])).unwrap();
                            TgReply::held_json(&resp, removed.clone())
                        } else {
                            TgReply::json(&resp)
                        }
                    }
                    "sendMessage" => {
                        let id = serde_json::from_str::<Value>(body).unwrap()["reply_to_message_id"].as_i64().unwrap();
                        events.send(("reply", id, vec![])).unwrap();
                        TgReply::json(&json!({"ok": true, "result": {"message_id": 1000 + id}}))
                    }
                    method => panic!("unexpected method: {method}"),
                }
            }
        }).await;
        let tool_runs = Arc::new(AtomicUsize::new(0));
        let (db, brain) = test_db_and_brain_with_probe(Some("reply"), Some(tool_runs.clone()));
        let mut manager = crate::channels::ChannelManager::new(db.clone(), brain);
        manager.telegram_api_base = Some(server.base_url().to_owned());
        let account = db.create_channel(ChannelKind::Telegram, "Test", true, "123456:TEST-TOKEN", Some("-100,-200,-300"), None).unwrap();
        manager.reload_channel(&account.id).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut initial = HashMap::new();
            for _ in 0..6 {
                let (kind, id, returned) = observe.recv().await.unwrap();
                assert!(initial.insert((kind, id), returned).is_none());
            }
            assert_eq!(initial.get(&("poll", 0)), Some(&vec![1]));
            assert_eq!(initial.get(&("poll", 2)), Some(&(2..=20).collect()));
            for ev in [("me", 42), ("typing", -100), ("typing", -300), ("reply", 2)] {
                assert!(initial.contains_key(&ev), "missing {ev:?}");
            }
            let edit = |v| serde_json::from_value(v).unwrap();
            manager.update_channel(&account.id, &edit(json!({"name": "new remark"}))).await.unwrap();
            assert!(tokio::time::timeout(Duration::from_millis(50), observe.recv()).await.is_err());
            manager.update_channel(&account.id, &edit(json!({"secondaryValue": "-100,-200", "proxyUrl": server.base_url()}))).await.unwrap();
            assert_eq!(observe.recv().await.unwrap(), ("me", 42, vec![]));
            assert_eq!(observe.recv().await.unwrap(), ("poll", 19, vec![19, 20]));
            first.notify_one();
            removed.notify_one();
            let (mut replies, mut confirmed_tail) = (Vec::new(), false);
            while replies.len() < 18 || !confirmed_tail {
                match observe.recv().await.unwrap() {
                    ("reply", id, _) => replies.push(id),
                    ("poll", 21, ret) if !confirmed_tail => { assert!(ret.is_empty()); confirmed_tail = true; }
                    event => panic!("unexpected after reload: {event:?}"),
                }
            }
            assert_eq!(replies, [vec![1], (4..=20).collect()].concat());
            assert_eq!(tool_runs.load(Ordering::Relaxed), 1);
            assert!(db.find_message_by_external_id(ChannelKind::Telegram, Some(&account.id), "-300", "3").unwrap().is_none());
            let conv = db.list_conversations().unwrap().into_iter().find(|c| c.external_id.as_deref() == Some("-200")).unwrap();
            let msg = db.list_messages(&conv.id, 10).unwrap().into_iter().find(|m| m.sender_role == "user").unwrap();
            assert_eq!((msg.sender_handle.as_deref(), msg.sender_name.as_str()), (Some("555"), "Test"));
        }).await.unwrap();
        manager.delete_channel(&account.id).await.unwrap();
    }

    #[tokio::test]
    async fn disable_discards_pending_work_and_a_new_token_cannot_route_old_conversations() {
        let (resume, (events, mut observe)) = (Arc::new(tokio::sync::Notify::new()), tokio::sync::mpsc::unbounded_channel());
        let server = TgMock::start_with({
            let resume = resume.clone();
            move |_, path, _| {
                let new_bot = path.contains("654321:NEW-TOKEN");
                let (route, query) = path.split_once('?').unwrap_or((path, ""));
                match route.rsplit('/').next().unwrap() {
                    "getMe" => me_ok(if new_bot { 654321 } else { 123456 }),
                    "getUpdates" => {
                        let offset = query_offset(query);
                        events.send((new_bot, "poll", offset)).unwrap();
                        if offset == 0 {
                            TgReply::json(&json!({"ok": true, "result": [{"update_id": 10, "message": {"message_id": 10, "chat": {"id": -100, "type": "group"}, "from": {"id": 555, "first_name": "Test"}, "text": "@bebot hello"}}]}))
                        } else {
                            TgReply::delayed_json(&json!({"ok": true, "result": []}), Duration::from_secs(5))
                        }
                    }
                    "sendChatAction" if !new_bot => { events.send((false, "typing", 0)).unwrap(); TgReply::held_json(&json!({"ok": true, "result": true}), resume.clone()) }
                    "sendChatAction" => TgReply::json(&json!({"ok": true, "result": true})),
                    "sendMessage" => { events.send((new_bot, "reply", 0)).unwrap(); TgReply::json(&json!({"ok": true, "result": {"message_id": 100}})) }
                    method => panic!("unexpected method: {method}"),
                }
            }
        }).await;
        let (db, brain) = test_db_and_brain_with_reply(Some("reply"));
        let mut manager = crate::channels::ChannelManager::new(db.clone(), brain);
        manager.telegram_api_base = Some(server.base_url().to_owned());
        let old = db.create_channel(ChannelKind::Telegram, "Old", true, "123456:TEST-TOKEN", None, None).unwrap();
        let history = db.upsert_external_conversation_for_account(ChannelKind::Telegram, Some(&old.id), "-100", "Old group", true, "Test").unwrap();
        manager.reload_channel(&old.id).await;
        tokio::time::timeout(Duration::from_secs(5), async {
            assert_eq!(observe.recv().await.unwrap(), (false, "poll", 0));
            assert_eq!(HashSet::from([observe.recv().await.unwrap(), observe.recv().await.unwrap()]), HashSet::from([(false, "poll", 11), (false, "typing", 0)]));
            let edit = |v| serde_json::from_value(v).unwrap();
            manager.update_channel(&old.id, &edit(json!({"enabled": false}))).await.unwrap();
            resume.notify_one();
            manager.update_channel(&old.id, &edit(json!({"enabled": true}))).await.unwrap();
            assert_eq!(observe.recv().await.unwrap(), (false, "poll", 11));
            let new = manager.update_channel(&old.id, &edit(json!({"endpointOrToken": "654321:NEW-TOKEN"}))).await.unwrap();
            assert_ne!(old.id, new.id);
            assert_eq!(observe.recv().await.unwrap(), (true, "poll", 0));
            assert_eq!(HashSet::from([observe.recv().await.unwrap(), observe.recv().await.unwrap()]), HashSet::from([(true, "poll", 11), (true, "reply", 0)]));
            assert!(db.find_message_by_external_id(ChannelKind::Telegram, Some(&old.id), "-100", "10").unwrap().is_none());
            assert!(db.find_message_by_external_id(ChannelKind::Telegram, Some(&new.id), "-100", "10").unwrap().is_some());
            assert_eq!(db.get_conversation(&history.id).unwrap().unwrap().channel_account_id.as_deref(), Some(old.id.as_str()));
            assert_eq!(manager.send_external(ChannelKind::Telegram, history.channel_account_id.as_deref(), test_outbound("-100", "old queued reply", vec![])).await.status, DeliveryStatus::Failed);
            assert_eq!(manager.send_external(ChannelKind::Telegram, None, test_outbound("-100", "unknown owner", vec![])).await.status, DeliveryStatus::Failed);
            manager.delete_channel(&new.id).await.unwrap();
            assert!(manager.runtime.lock().await.telegram_accounts.is_empty());
        }).await.unwrap();
    }

    #[tokio::test]
    async fn replacement_leaves_the_rest_of_an_old_update_batch_unprocessed() {
        let update = |id| json!({"update_id": id, "message": {"message_id": id, "chat": {"id": 555, "type": "private"}, "from": {"id": 555, "first_name": "Test"}, "text": "hello"}});
        let server = TgMock::start_with(move |_, path, _| {
            if path.ends_with("/getMe") {
                TgReply::json(&json!({"ok": true, "result": {"id": 42, "first_name": "Be"}}))
            } else if path.contains("/getUpdates?") && path.contains("offset=0&") {
                TgReply::json(&json!({"ok": true, "result": [update(1), update(2)]}))
            } else {
                TgReply::delayed_json(&json!({"ok": true, "result": []}), Duration::from_secs(5))
            }
        }).await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        wait_for_requests(&server, 4).await;

        harness.guard.revoke();
        harness.cancel.cancel();
        harness.db.set_channel_runtime_state_by_id(&harness.account_id, "connected", Some("@replacement"), None).unwrap();
        tokio::time::timeout(Duration::from_secs(1), harness.handle).await.expect("old updates must not keep the worker alive").unwrap();

        let state = harness.db.get_channel(&harness.account_id).unwrap().unwrap();
        assert_eq!((state.status.as_str(), state.account_label.as_str()), ("connected", "@replacement"));
        assert!(!harness.db.list_conversations().unwrap().iter().any(|c| c.channel == ChannelKind::Telegram));
        let mut methods = server.methods();
        methods.sort_unstable();
        assert_eq!(methods, ["getMe", "getUpdates", "getUpdates", "sendChatAction"]);
    }

    #[tokio::test]
    async fn stopping_between_parts_keeps_the_in_flight_receipt_but_sends_no_further_parts() {
        let resume = Arc::new(tokio::sync::Notify::new());
        let server = TgMock::start(vec![TgReply::held_json(&json!({"ok": true, "result": {"message_id": 771}}), resume.clone())]).await;
        let (adapter, guard, cancel) = (TelegramAdapter::for_test(server.base_url()), InstanceGuard::new(), CancellationToken::new());
        let send = {
            let (guard, cancel) = (guard.clone(), cancel.clone());
            tokio::spawn(async move { adapter.deliver(test_outbound("555", &"a".repeat(4100), vec![]), Some((&guard, &cancel))).await })
        };
        wait_for_requests(&server, 1).await;
        guard.revoke();
        cancel.cancel();
        resume.notify_one();

        let outcome = tokio::time::timeout(Duration::from_secs(2), send).await.unwrap().unwrap();
        assert_eq!(outcome.status, DeliveryStatus::Partial);
        assert_eq!(outcome.platform_message_id.as_deref(), Some("771"));
        assert_eq!(server.methods(), ["sendMessage"]);
    }

    #[tokio::test]
    async fn cancel_during_the_init_retry_exits_promptly() {
        let server = TgMock::start(vec![TgReply::text(503, "unavailable")]).await;
        let harness = spawn_polling(TelegramAdapter::for_test(server.base_url()));
        let retrying = wait_for_channel(&harness.db, &harness.account_id, "retrying", |ch| {
            ch.last_error.as_deref().is_some_and(|n| n.contains("正在重试"))
        }).await;
        assert_eq!(retrying.status, "disconnected");
        harness.cancel.cancel();
        tokio::time::timeout(Duration::from_secs(1), harness.handle).await.expect("cancel during init retry must return at once").unwrap();
    }
}
