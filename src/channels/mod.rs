pub mod qq;
pub mod telegram;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::Arc;
use std::sync::Mutex as SyncMutex;

use tokio::sync::{Mutex, Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::channels::qq::QqHub;
use crate::channels::telegram::{TelegramAdapter, TelegramInbox};
use crate::core::Brain;
use crate::core::channel::{ChannelAdapter, DeliveryOutcome, OutboundMessage};
use crate::db::{ChannelRecord, ConversationRecord, Db};
use crate::error::{AppError, AppResult};
use crate::types::{
    ChannelKind, ConversationDetailFieldDto, CreateChannelRequest, DeliveryStatus,
    UpdateChannelRequest,
};

const MAX_PENDING_MESSAGES: usize = 64;
const MAX_PENDING_PER_CONVERSATION: usize = 16;
const MAX_CONCURRENT_MESSAGES: usize = 4;

/// One dispatcher per live account worker. Capacity includes queued and running jobs.
struct ConversationDispatcher {
    inner: Arc<DispatcherInner>,
}

struct DispatcherInner {
    cancel: CancellationToken,
    gate: Semaphore,
    state: SyncMutex<DispatcherState>,
    capacity_changed: Notify,
}

#[derive(Default)]
struct DispatcherState {
    total: usize,
    chains: HashMap<String, ConversationChain>,
}

struct ConversationChain {
    pending: usize,
    tail: tokio::task::JoinHandle<()>,
}

#[derive(Debug, PartialEq, Eq)]
enum EnqueueError {
    Full,
    Cancelled,
}

struct Admission {
    inner: Arc<DispatcherInner>,
    conversation: String,
}

impl Drop for Admission {
    fn drop(&mut self) {
        let mut state = self.inner.state.lock().unwrap();
        state.total -= 1;
        let chain = state.chains.get_mut(&self.conversation).unwrap();
        chain.pending -= 1;
        if chain.pending == 0 {
            state.chains.remove(&self.conversation);
        }
        drop(state);
        self.inner.capacity_changed.notify_waiters();
    }
}

impl ConversationDispatcher {
    fn new(cancel: &CancellationToken) -> Self {
        Self {
            inner: Arc::new(DispatcherInner {
                cancel: cancel.child_token(),
                gate: Semaphore::new(MAX_CONCURRENT_MESSAGES),
                state: SyncMutex::new(DispatcherState::default()),
                capacity_changed: Notify::new(),
            }),
        }
    }

    fn try_enqueue<F: Future<Output = ()> + Send + 'static>(
        &self,
        conversation: &str,
        work: impl FnOnce(CancellationToken) -> F + Send + 'static,
    ) -> Result<(), EnqueueError> {
        self.try_admit(conversation, &mut Some(work))
    }

    async fn enqueue<F: Future<Output = ()> + Send + 'static>(
        &self,
        conversation: &str,
        work: impl FnOnce(CancellationToken) -> F + Send + 'static,
    ) -> Result<(), EnqueueError> {
        let mut work = Some(work);
        self.until_capacity(|| self.try_admit(conversation, &mut work))
            .await
    }

    async fn wait_for_global_capacity(&self) -> Result<(), EnqueueError> {
        self.until_capacity(|| {
            if self.inner.state.lock().unwrap().total < MAX_PENDING_MESSAGES {
                Ok(())
            } else {
                Err(EnqueueError::Full)
            }
        })
        .await
    }

    async fn until_capacity(
        &self,
        mut attempt: impl FnMut() -> Result<(), EnqueueError>,
    ) -> Result<(), EnqueueError> {
        loop {
            // Subscribe before the check so a completion between the check and wait isn't lost.
            let changed = self.inner.capacity_changed.notified();
            if self.inner.cancel.is_cancelled() {
                return Err(EnqueueError::Cancelled);
            }
            match attempt() {
                Err(EnqueueError::Full) => tokio::select! {
                    _ = self.inner.cancel.cancelled() => return Err(EnqueueError::Cancelled),
                    _ = changed => {},
                },
                result => return result,
            }
        }
    }

    fn try_admit<F: Future<Output = ()> + Send + 'static>(
        &self,
        conversation: &str,
        work: &mut Option<impl FnOnce(CancellationToken) -> F + Send + 'static>,
    ) -> Result<(), EnqueueError> {
        let mut state = self.inner.state.lock().unwrap();
        if self.inner.cancel.is_cancelled() {
            return Err(EnqueueError::Cancelled);
        }
        if state.total >= MAX_PENDING_MESSAGES
            || state
                .chains
                .get(conversation)
                .is_some_and(|chain| chain.pending >= MAX_PENDING_PER_CONVERSATION)
        {
            return Err(EnqueueError::Full);
        }
        let (pending, previous) = state
            .chains
            .remove(conversation)
            .map_or((0, None), |chain| (chain.pending, Some(chain.tail)));
        let admission = Admission {
            inner: self.inner.clone(),
            conversation: conversation.to_owned(),
        };
        let work = work.take().unwrap();
        let tail = tokio::spawn(async move {
            let admission = admission;
            let inner = &admission.inner;
            let ready = async {
                if let Some(previous) = previous {
                    let _ = previous.await;
                }
                inner.gate.acquire().await.unwrap()
            };
            let _permit = tokio::select! {
                biased;
                _ = inner.cancel.cancelled() => return,
                permit = ready => permit,
            };
            // The channel chooses how to cancel running work, including in-flight delivery.
            work(inner.cancel.clone()).await;
        });
        state.chains.insert(
            conversation.to_owned(),
            ConversationChain {
                pending: pending + 1,
                tail,
            },
        );
        state.total += 1;
        Ok(())
    }
}

impl Drop for ConversationDispatcher {
    fn drop(&mut self) {
        self.inner.cancel.cancel();
    }
}

/// Ownership token for one channel worker instance.
///
/// `ChannelManager` keeps a clone for every worker (or connection) it started and revokes it
/// when that instance is replaced or stopped. Revocation and synchronous state updates use
/// the same lock.
#[derive(Clone)]
pub struct InstanceGuard {
    current: Arc<SyncMutex<bool>>,
}

impl InstanceGuard {
    pub fn new() -> Self {
        Self {
            current: Arc::new(SyncMutex::new(true)),
        }
    }

    pub fn is_current(&self) -> bool {
        self.while_current(|| ()).is_some()
    }

    fn while_current<T>(&self, work: impl FnOnce() -> T) -> Option<T> {
        let current = self.current.lock().unwrap();
        (*current).then(work)
    }

    /// Admit the first poll atomically with revocation. Once started, the caller decides
    /// whether to wait for the result or cancel its own wait.
    async fn start<F: Future>(&self, work: F) -> Option<F::Output> {
        let mut work = std::pin::pin!(work);
        let mut started = false;
        std::future::poll_fn(|cx| {
            if started {
                return work.as_mut().poll(cx).map(Some);
            }
            match self.while_current(|| work.as_mut().poll(cx)) {
                Some(poll) => {
                    started = true;
                    poll.map(Some)
                }
                None => std::task::Poll::Ready(None),
            }
        })
        .await
    }

    /// Unlike `start`, check ownership on each poll of cancellable inbound work.
    async fn run<F: Future>(&self, work: F) -> Option<F::Output> {
        let mut work = std::pin::pin!(work);
        std::future::poll_fn(|cx| match self.while_current(|| work.as_mut().poll(cx)) {
            Some(poll) => poll.map(Some),
            None => std::task::Poll::Ready(None),
        })
        .await
    }

    /// This instance no longer owns the account.
    pub fn revoke(&self) {
        *self.current.lock().unwrap() = false;
    }
}

impl Default for InstanceGuard {
    fn default() -> Self {
        Self::new()
    }
}

/// Cancel token plus ownership guard of one connection to a platform account.
#[derive(Clone)]
pub struct ConnectionHandle {
    cancel: CancellationToken,
    guard: InstanceGuard,
}

impl ConnectionHandle {
    pub fn new() -> Self {
        Self {
            cancel: CancellationToken::new(),
            guard: InstanceGuard::new(),
        }
    }

    pub fn cancel_token(&self) -> CancellationToken {
        self.cancel.clone()
    }

    pub fn guard(&self) -> InstanceGuard {
        self.guard.clone()
    }

    /// Stop the connection and take its right to write state away at once.
    fn stop(&self) {
        self.guard.revoke();
        self.cancel.cancel();
    }
}

impl Default for ConnectionHandle {
    fn default() -> Self {
        Self::new()
    }
}

struct TelegramAccount {
    token: String,
    // Keep the admission watermark on explicit disable, but not pending work or permissions.
    offset: Arc<Mutex<i64>>,
    running: Option<ActiveTelegram>,
}

struct ActiveTelegram {
    inbox: Arc<TelegramInbox>,
    proxy_url: Option<String>,
    poll: ConnectionHandle,
}

impl ActiveTelegram {
    fn stop(self) {
        self.poll.stop();
        self.inbox.stop();
    }
}

struct ActiveQq {
    hub: QqHub,
    forward: Option<ConnectionHandle>,
    reverse: Option<ConnectionHandle>,
}

impl ActiveQq {
    fn stop_connections(&mut self) {
        if let Some(handle) = self.forward.take() {
            handle.stop();
        }
        if let Some(handle) = self.reverse.take() {
            handle.stop();
        }
    }
}

#[derive(Clone)]
pub struct ChannelManager {
    db: Db,
    brain: Brain,
    // Serialize DB configuration mutations, worker reconciliation and reverse-WS admission.
    runtime: Arc<Mutex<ChannelRuntime>>,
    #[cfg(test)]
    telegram_api_base: Option<String>,
}

#[derive(Default)]
struct ChannelRuntime {
    telegram_accounts: HashMap<String, TelegramAccount>,
    qq_accounts: HashMap<String, ActiveQq>,
}

impl ChannelRuntime {
    fn stop(&mut self, id: &str) {
        if let Some(prev) = self
            .telegram_accounts
            .remove(id)
            .and_then(|account| account.running)
        {
            prev.stop();
        }
        if let Some(mut prev) = self.qq_accounts.remove(id) {
            prev.stop_connections();
            prev.hub.reset_connection();
        }
    }
}

/// Account-level Telegram group whitelist kept in `channels.secondary_value` by
/// older versions. Each Telegram account carries its own list; an empty set
/// means the account has no account-level filter and the global list decides.
fn legacy_telegram_allowed_groups(secondary_value: Option<&str>) -> HashSet<String> {
    secondary_value
        .unwrap_or_default()
        .split([',', '，', '\n', ' '])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

impl ChannelManager {
    pub fn new(db: Db, brain: Brain) -> Self {
        Self {
            db,
            brain,
            runtime: Arc::new(Mutex::new(ChannelRuntime::default())),
            #[cfg(test)]
            telegram_api_base: None,
        }
    }

    /// Start all enabled external channel accounts from SQLite.
    pub async fn reload_all(&self) {
        let mut runtime = self.runtime.lock().await;
        let Ok(list) = self.db.list_channels() else {
            return;
        };
        for ch in list {
            self.reconcile_channel_record(&mut runtime, ch);
        }
    }

    #[cfg(test)]
    async fn reload_channel(&self, id: &str) {
        let mut runtime = self.runtime.lock().await;
        match self.db.get_channel(id) {
            Ok(Some(ch)) => self.reconcile_channel_record(&mut runtime, ch),
            Ok(None) => runtime.stop(id),
            Err(_) => {}
        }
    }

    pub async fn create_channel(&self, req: &CreateChannelRequest) -> AppResult<ChannelRecord> {
        let mut runtime = self.runtime.lock().await;
        let created = self.db.create_channel(
            req.kind,
            &req.name,
            req.enabled,
            req.endpoint_or_token.as_deref().unwrap_or_default(),
            req.secondary_value.as_deref(),
            req.proxy_url.as_deref(),
        )?;
        self.reconcile_channel_record(&mut runtime, created.clone());
        Ok(self.db.get_channel(&created.id)?.unwrap_or(created))
    }

    pub async fn update_channel(
        &self,
        id: &str,
        req: &UpdateChannelRequest,
    ) -> AppResult<ChannelRecord> {
        let mut runtime = self.runtime.lock().await;
        let updated = self.db.update_channel(
            id,
            req.name.as_deref(),
            req.enabled,
            req.account_label.as_deref(),
            req.endpoint_or_token.as_deref(),
            req.clear_endpoint.unwrap_or(false),
            req.secondary_value.as_deref(),
            req.proxy_url.as_deref(),
        )?;
        if updated.id != id {
            runtime.stop(id);
        }
        self.reconcile_channel_record(&mut runtime, updated.clone());
        Ok(self.db.get_channel(&updated.id)?.unwrap_or(updated))
    }

    pub async fn delete_channel(&self, id: &str) -> AppResult<()> {
        let mut runtime = self.runtime.lock().await;
        self.db.delete_channel(id)?;
        runtime.stop(id);
        Ok(())
    }

    #[cfg(test)]
    async fn stop_channel(&self, id: &str) {
        self.runtime.lock().await.stop(id);
    }

    pub async fn authorize_qq_reverse_connection(
        &self,
        account_id: Option<&str>,
        token: Option<&str>,
    ) -> Option<(String, QqHub, ConnectionHandle)> {
        let mut runtime = self.runtime.lock().await;
        let id = qq::resolve_reverse_ws_account(&self.db, account_id, token)?;
        let (hub, connection) = Self::register_qq_reverse(&mut runtime, &id);
        Some((id, hub, connection))
    }

    #[cfg(test)]
    async fn register_qq_reverse_connection(&self, account_id: &str) -> (QqHub, ConnectionHandle) {
        let mut runtime = self.runtime.lock().await;
        Self::register_qq_reverse(&mut runtime, account_id)
    }

    /// A newer reverse connection for the same account revokes the previous socket.
    fn register_qq_reverse(
        runtime: &mut ChannelRuntime,
        account_id: &str,
    ) -> (QqHub, ConnectionHandle) {
        let entry = runtime
            .qq_accounts
            .entry(account_id.to_string())
            .or_insert_with(|| ActiveQq {
                hub: QqHub::new(),
                forward: None,
                reverse: None,
            });
        if let Some(prev) = entry.reverse.take() {
            prev.stop();
        }
        let handle = ConnectionHandle::new();
        entry.reverse = Some(handle.clone());
        (entry.hub.clone(), handle)
    }

    fn reconcile_channel_record(&self, runtime: &mut ChannelRuntime, ch: ChannelRecord) {
        match ch.kind {
            ChannelKind::Telegram => self.reconcile_telegram(&mut runtime.telegram_accounts, ch),
            ChannelKind::Qq => self.reconcile_qq(&mut runtime.qq_accounts, ch),
            ChannelKind::Web => {}
        }
    }

    fn reconcile_telegram(
        &self,
        accounts: &mut HashMap<String, TelegramAccount>,
        ch: ChannelRecord,
    ) {
        let token = ch.secret_or_endpoint.trim();
        if accounts.get(&ch.id).is_some_and(|prev| prev.token != token)
            && let Some(prev) = accounts.remove(&ch.id).and_then(|account| account.running)
        {
            prev.stop();
        }
        let account = accounts
            .entry(ch.id.clone())
            .or_insert_with(|| TelegramAccount {
                token: token.to_owned(),
                offset: Arc::new(Mutex::new(0)),
                running: None,
            });

        if !ch.enabled || token.is_empty() {
            if let Some(prev) = account.running.take() {
                prev.stop();
            }
            let _ = self
                .db
                .set_channel_runtime_state_by_id(&ch.id, "disconnected", None, None);
            return;
        }

        let allowed_groups = legacy_telegram_allowed_groups(ch.secondary_value.as_deref());
        let proxy_url = ch
            .proxy_url
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if account.running.as_ref().is_some_and(|current| {
            current.proxy_url.as_deref() == proxy_url && current.inbox.has_groups(&allowed_groups)
        }) {
            return;
        }

        let adapter = TelegramAdapter::new(token.to_owned(), proxy_url);
        #[cfg(test)]
        let adapter = match self.telegram_api_base.as_deref() {
            Some(base) => TelegramAdapter::for_test_account(token, proxy_url, base),
            None => adapter,
        };
        let adapter = match adapter {
            Ok(adapter) => adapter,
            Err(err) => {
                if let Some(prev) = account.running.take() {
                    prev.stop();
                }
                let _ = self.db.set_channel_runtime_state_by_id(
                    &ch.id,
                    "disconnected",
                    None,
                    Some(&err.to_string()),
                );
                return;
            }
        };

        let inbox = if let Some(prev) = account.running.take() {
            let inbox = prev.inbox.clone();
            // Revoke removed groups before waiting for the old poller. Allowed work stays on
            // the same FIFO and uses the new transport for its subsequent operations.
            prev.poll.stop();
            inbox.reconfigure(adapter.clone(), allowed_groups);
            inbox
        } else {
            Arc::new(TelegramInbox::new(
                adapter.clone(),
                allowed_groups,
                account.offset.clone(),
            ))
        };
        let poll = ConnectionHandle::new();
        tokio::spawn(telegram::run_polling_loop(
            ch.id,
            adapter,
            self.db.clone(),
            self.brain.clone(),
            inbox.clone(),
            poll.cancel_token(),
            poll.guard(),
        ));
        account.running = Some(ActiveTelegram {
            inbox,
            proxy_url: proxy_url.map(str::to_owned),
            poll,
        });
    }

    fn reconcile_qq(&self, guard: &mut HashMap<String, ActiveQq>, ch: ChannelRecord) {
        let existing_hub = if let Some(mut prev) = guard.remove(&ch.id) {
            // A replaced configuration never keeps its old forward or reverse connection.
            prev.stop_connections();
            prev.hub.reset_connection();
            Some(prev.hub)
        } else {
            None
        };

        if !ch.enabled {
            let _ = self
                .db
                .set_channel_runtime_state_by_id(&ch.id, "disconnected", None, None);
            return;
        }

        let hub = existing_hub.unwrap_or_else(QqHub::new);
        let endpoint = ch.secret_or_endpoint.trim().to_string();

        if endpoint.is_empty() {
            // Reverse-WS-only mode: keep the hub ready for the NapCat inbound connection.
            let _ = self.db.set_channel_runtime_state_by_id(
                &ch.id,
                "disconnected",
                None,
                Some("等待 NapCat 反向 WebSocket 接入"),
            );
            guard.insert(
                ch.id,
                ActiveQq {
                    hub,
                    forward: None,
                    reverse: None,
                },
            );
            return;
        }

        let token = ch.secondary_value.unwrap_or_default();
        let handle = ConnectionHandle::new();
        let account_id = ch.id.clone();
        let runner_hub = hub.clone();
        let runner_db = self.db.clone();
        let runner_brain = self.brain.clone();
        let runner_cancel = handle.cancel_token();
        let runner_guard = handle.guard();

        tokio::spawn(async move {
            qq::run_forward_ws_loop(
                account_id,
                runner_hub,
                runner_db,
                runner_brain,
                endpoint,
                token,
                runner_cancel,
                runner_guard,
            )
            .await;
        });

        guard.insert(
            ch.id,
            ActiveQq {
                hub,
                forward: Some(handle),
                reverse: None,
            },
        );
    }

    /// Send to an external channel and report the delivery outcome.
    ///
    /// A conversation that names an account only ever sends through that account. QQ retains
    /// its legacy any-account fallback for unnamed conversations. Telegram fails closed for
    /// an unknown owner: an old conversation must not reach a replacement bot by fallback.
    pub async fn send_external(
        &self,
        kind: ChannelKind,
        account_id: Option<&str>,
        msg: OutboundMessage,
    ) -> DeliveryOutcome {
        match kind {
            ChannelKind::Telegram => match self.telegram_account(account_id).await {
                Some((adapter, poll)) => {
                    adapter
                        .deliver(msg, Some((&poll.guard, &poll.cancel)))
                        .await
                }
                None if account_id.is_none() => {
                    DeliveryOutcome::failed("此 Telegram 会话没有可验证的账号归属，无法安全发送")
                }
                None => DeliveryOutcome::failed(
                    missing_account_error("Telegram 渠道", account_id).to_string(),
                ),
            },
            ChannelKind::Qq => match self.qq_hub(account_id).await {
                Some(hub) => hub.send(msg).await,
                None => DeliveryOutcome::failed(
                    missing_account_error("QQ（OneBot 11）渠道", account_id).to_string(),
                ),
            },
            ChannelKind::Web => DeliveryOutcome::sent(None),
        }
    }

    async fn telegram_account(
        &self,
        account_id: Option<&str>,
    ) -> Option<(TelegramAdapter, ConnectionHandle)> {
        let id = account_id?;
        let state = self.runtime.lock().await;
        let account = state.telegram_accounts.get(id)?.running.as_ref()?;
        Some((account.inbox.adapter(), account.poll.clone()))
    }

    /// The hub of the account a conversation names. A QQ conversation without an owner on record
    /// prefers a connected hub, because only a connected one can send or answer a query.
    async fn qq_hub(&self, account_id: Option<&str>) -> Option<QqHub> {
        let state = self.runtime.lock().await;
        let guard = &state.qq_accounts;
        match account_id {
            Some(id) => guard.get(id).map(|e| e.hub.clone()),
            None => guard
                .values()
                .find(|e| e.hub.is_connected())
                .or_else(|| guard.values().next())
                .map(|e| e.hub.clone()),
        }
    }

    pub async fn fetch_conversation_channel_detail(
        &self,
        conv: &ConversationRecord,
    ) -> (Vec<ConversationDetailFieldDto>, Option<String>) {
        match conv.channel {
            ChannelKind::Web => {
                let fields = vec![
                    ConversationDetailFieldDto {
                        label: "会话类型".to_string(),
                        value: "网页内置私聊".to_string(),
                    },
                    ConversationDetailFieldDto {
                        label: "交互视角".to_string(),
                        value: "用户与 BeBot 直接对话（BeBot 在左侧）".to_string(),
                    },
                ];
                (fields, None)
            }
            ChannelKind::Telegram => {
                let Some(chat_id) = conv.external_id.as_deref().filter(|s| !s.is_empty()) else {
                    return (
                        Vec::new(),
                        Some("缺少 Telegram Chat ID，无法向平台查询。".to_string()),
                    );
                };

                let account = self
                    .telegram_account(conv.channel_account_id.as_deref())
                    .await;

                let Some((adapter, poll)) = account else {
                    let fields = vec![
                        ConversationDetailFieldDto {
                            label: "Chat ID".to_string(),
                            value: chat_id.to_string(),
                        },
                        ConversationDetailFieldDto {
                            label: "会话类型".to_string(),
                            value: if conv.is_group {
                                "群组".to_string()
                            } else {
                                "私聊".to_string()
                            },
                        },
                    ];
                    return (
                        fields,
                        Some(missing_account_note(
                            "Telegram 渠道",
                            conv.channel_account_id.as_deref(),
                        )),
                    );
                };

                let detail = tokio::select! {
                    biased;
                    _ = poll.cancel.cancelled() => None,
                    result = poll.guard.start(adapter.get_chat_detail(chat_id)) => result,
                };
                match detail.unwrap_or_else(|| {
                    Err(missing_account_error(
                        "Telegram 渠道",
                        conv.channel_account_id.as_deref(),
                    ))
                }) {
                    Ok(fields) => (fields, None),
                    Err(err) => {
                        let fields = vec![
                            ConversationDetailFieldDto {
                                label: "Chat ID".to_string(),
                                value: chat_id.to_string(),
                            },
                            ConversationDetailFieldDto {
                                label: "会话类型".to_string(),
                                value: if conv.is_group {
                                    "群组".to_string()
                                } else {
                                    "私聊".to_string()
                                },
                            },
                        ];
                        (fields, Some(format!("未能实时拉取 Telegram 详情：{err}")))
                    }
                }
            }
            ChannelKind::Qq => {
                let Some(ext_id) = conv.external_id.as_deref().filter(|s| !s.is_empty()) else {
                    return (
                        Vec::new(),
                        Some("缺少 QQ 会话标识，无法向平台查询。".to_string()),
                    );
                };
                let hub_opt = self.qq_hub(conv.channel_account_id.as_deref()).await;
                match hub_opt {
                    Some(hub) => hub.fetch_chat_detail(ext_id).await,
                    None => (
                        vec![ConversationDetailFieldDto {
                            label: "会话标识".to_string(),
                            value: ext_id.to_string(),
                        }],
                        Some(missing_account_note(
                            "QQ 渠道",
                            conv.channel_account_id.as_deref(),
                        )),
                    ),
                }
            }
        }
    }
}

/// Error for a send whose target account is disabled or not connected. When the conversation
/// names an account, the message names it instead of blaming the whole channel.
fn missing_account_error(label: &str, account_id: Option<&str>) -> AppError {
    match account_id {
        Some(id) => AppError::BadRequest(format!("{label}账号 {id} 未启用或未连接，无法发送消息")),
        None => AppError::BadRequest(format!("{label}当前未启用或未连接")),
    }
}

/// Note attached to conversation detail when live platform data cannot be fetched.
fn missing_account_note(label: &str, account_id: Option<&str>) -> String {
    match account_id {
        Some(id) => format!("{label}账号 {id} 未启用或未连接，仅展示本地已知信息。"),
        None => format!("{label}当前未连接，仅展示本地已知信息。"),
    }
}

/// Drop `![...](/api/media/...)` image markdown from message text.
///
/// A local media path means nothing to a chat platform, so it never leaves this server. Any
/// other markdown stays as written, including an image with a remote URL and a `![` whose
/// closing bracket or parenthesis is missing.
pub(crate) fn strip_local_media_markdown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut cursor = text;
    while let Some(start) = cursor.find("![") {
        let rest = &cursor[start..];
        if let Some(mid) = rest.find("](/api/media/")
            && let Some(end) = rest[mid..].find(')')
        {
            out.push_str(&cursor[..start]);
            cursor = &rest[mid + end + 1..];
            continue;
        }
        out.push_str(&cursor[..start + 2]);
        cursor = &cursor[start + 2..];
    }
    out.push_str(cursor);
    out
}

/// Write channel runtime state unless a newer instance took the account over.
///
/// A worker that was replaced or stopped loses its right to write state at once, so a slow
/// dying instance can never report over the instance that replaced it.
pub(crate) fn write_channel_state(
    guard: &InstanceGuard,
    db: &Db,
    account_id: &str,
    status: &str,
    account_label: Option<&str>,
    last_error: Option<&str>,
) {
    guard.while_current(|| {
        let _ = db.set_channel_runtime_state_by_id(account_id, status, account_label, last_error);
    });
}

/// Persist the real delivery result (and the platform id it carries) of a sent reply.
pub(crate) fn record_delivery(
    db: &Db,
    message_id: &str,
    account_id: &str,
    platform: &str,
    outcome: &DeliveryOutcome,
) {
    if outcome.status != DeliveryStatus::Sent {
        tracing::warn!(
            account_id = %account_id,
            message_id = %message_id,
            platform = %platform,
            status = outcome.status.as_str(),
            "{platform} reply was not fully delivered"
        );
    }
    if let Err(err) = db.set_message_delivery_status(
        message_id,
        outcome.status,
        outcome.platform_message_id.as_deref(),
        outcome.detail.as_deref(),
    ) {
        tracing::warn!(error = %err, platform = %platform, "failed to record delivery outcome");
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::core::llm::{
        GeneratedImage, LlmGateway, LlmRequest, LlmStream, LlmToolCall, LlmTurnOutput,
    };
    use crate::core::tool::{Tool, ToolConfig, ToolContext, ToolOutput};
    use crate::db::ProviderRecord;
    use crate::error::AppResult;
    use async_trait::async_trait;
    use serde_json::{Value, json};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestLlm(Option<&'static str>, bool, Option<Arc<AtomicUsize>>);

    struct Probe(Arc<AtomicUsize>);

    #[async_trait]
    impl Tool for Probe {
        fn name(&self) -> &'static str {
            "channel_probe"
        }
        fn label(&self) -> &'static str {
            "Channel probe"
        }
        fn setting_key(&self) -> &'static str {
            self.name()
        }
        fn description(&self) -> &'static str {
            self.label()
        }
        fn parameters_schema(&self, _: &ToolConfig) -> Value {
            json!({"type": "object"})
        }
        async fn execute(
            &self,
            _: &ToolContext,
            _: &ToolConfig,
            _: Value,
        ) -> AppResult<ToolOutput> {
            self.0.fetch_add(1, Ordering::Relaxed);
            Ok(ToolOutput {
                content_for_llm: json!({"ok": true}),
                summary: "probe executed".into(),
                result_snippet: String::new(),
                media_paths: Vec::new(),
            })
        }
    }

    #[async_trait]
    impl LlmGateway for TestLlm {
        async fn complete_smart_gate(
            &self,
            _system_prompt: &str,
            _group_context: String,
        ) -> AppResult<Option<LlmTurnOutput>> {
            Ok(self.2.as_ref().map(|calls| {
                calls.fetch_add(1, Ordering::SeqCst);
                LlmTurnOutput { text: "yes".into(), tool_calls: Vec::new() }
            }))
        }

        async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
            Err(AppError::BadRequest("not used".to_string()))
        }

        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
            Err(AppError::BadRequest("not used".to_string()))
        }

        async fn chat_complete_turn(&self, req: LlmRequest) -> AppResult<LlmTurnOutput> {
            if self.1
                && req.messages.last().is_some_and(|turn| {
                    turn.role == "user" && turn.content.contains("run channel probe")
                })
            {
                return Ok(LlmTurnOutput {
                    text: String::new(),
                    tool_calls: vec![LlmToolCall {
                        id: "probe".into(),
                        name: "channel_probe".into(),
                        arguments: json!({}),
                    }],
                });
            }
            self.0
                .map(|text| LlmTurnOutput {
                    text: text.to_owned(),
                    tool_calls: Vec::new(),
                })
                .ok_or_else(|| AppError::BadRequest("not used".to_string()))
        }

        async fn generate_image(
            &self,
            _prompt: &str,
            _size: Option<&str>,
        ) -> AppResult<GeneratedImage> {
            Err(AppError::BadRequest("not used".to_string()))
        }

        async fn test_provider(&self, _provider: &ProviderRecord) -> AppResult<String> {
            Err(AppError::BadRequest("not used".to_string()))
        }
    }

    /// In-memory database plus a Brain wired to it and to an LLM that refuses every request,
    /// so channel workers can run their real inbound path without reaching a model.
    pub(crate) fn test_db_and_brain() -> (Db, Brain) {
        test_db_and_brain_with_reply(None)
    }

    pub(super) fn test_db_and_brain_with_reply(reply: Option<&'static str>) -> (Db, Brain) {
        test_db_and_brain_with_probe(reply, None)
    }

    pub(super) fn test_db_and_brain_with_probe(
        reply: Option<&'static str>,
        probe: Option<Arc<AtomicUsize>>,
    ) -> (Db, Brain) {
        test_brain(reply, probe, None)
    }

    pub(super) fn test_db_and_brain_with_gate(calls: Option<Arc<AtomicUsize>>) -> (Db, Brain) {
        test_brain(Some("test reply"), None, calls)
    }

    fn test_brain(
        reply: Option<&'static str>,
        probe: Option<Arc<AtomicUsize>>,
        gate_calls: Option<Arc<AtomicUsize>>,
    ) -> (Db, Brain) {
        let db = Db::open_in_memory().unwrap();
        let llm: Arc<dyn LlmGateway> = Arc::new(TestLlm(reply, probe.is_some(), gate_calls));
        let media_dir =
            std::env::temp_dir().join(format!("bebot-chan-{}", uuid::Uuid::new_v4().simple()));
        let media = crate::core::media::MediaStore::new(media_dir);
        let mut tools =
            crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        if let Some(probe) = probe {
            tools.register(Arc::new(Probe(probe)));
        }
        let brain = Brain::new(db.clone(), llm, tools, media);
        (db, brain)
    }

    pub(super) fn set_smart_test_policy(db: &Db, channel: ChannelKind, chat: &str) {
        use crate::types::{ChatReplyMode, UpdateChatPolicyRequest};
        db.update_chat_policy(&UpdateChatPolicyRequest {
            channel,
            external_id: chat.into(),
            is_group: true,
            reply_mode: ChatReplyMode::Smart,
            cooldown_seconds: 120,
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
            enable_memory_digest: Some(false),
            allow_cross_chat_memory: None,
        }).unwrap();
    }

    #[tokio::test]
    async fn dispatcher_bounds_and_orders_unfinished_jobs() {
        let dispatcher = ConversationDispatcher::new(&CancellationToken::new());
        let release = CancellationToken::new();
        let (started, mut order) = tokio::sync::mpsc::unbounded_channel();
        for chat in 0..4 {
            for index in 0..16 {
                let started = started.clone();
                let release = release.clone();
                dispatcher
                    .try_enqueue(&chat.to_string(), move |_| async move {
                        started.send((chat, index)).unwrap();
                        if index == 0 {
                            release.cancelled().await;
                        }
                    })
                    .unwrap();
            }
            assert_eq!(
                dispatcher.try_enqueue(&chat.to_string(), |_| async {}),
                Err(EnqueueError::Full)
            );
        }
        assert_eq!(
            dispatcher.try_enqueue("extra", |_| async {}),
            Err(EnqueueError::Full)
        );

        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            let mut heads = HashSet::new();
            for _ in 0..4 {
                let (chat, index) = order.recv().await.unwrap();
                assert_eq!(index, 0);
                assert!(heads.insert(chat));
            }
            assert!(order.try_recv().is_err());
            let capacity = dispatcher.wait_for_global_capacity();
            tokio::pin!(capacity);
            assert!(futures_util::poll!(&mut capacity).is_pending());
            release.cancel();
            capacity.await.unwrap();
            dispatcher.enqueue("extra", |_| async {}).await.unwrap();
            let mut next = [1; 4];
            for _ in 4..64 {
                let (chat, index) = order.recv().await.unwrap();
                assert_eq!(index, next[chat]);
                next[chat] += 1;
            }
            assert_eq!(next, [16; 4]);
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dispatcher_cancel_releases_running_queued_and_waiting_jobs() {
        let cancel = CancellationToken::new();
        let dispatcher = ConversationDispatcher::new(&cancel);
        let (started, mut starts) = tokio::sync::mpsc::unbounded_channel();
        let (held, mut released) = tokio::sync::mpsc::unbounded_channel::<()>();
        for chat in 0..5 {
            let jobs = [16, 16, 16, 15, 1][chat];
            for index in 0..jobs {
                let held = held.clone();
                let started = started.clone();
                dispatcher
                    .try_enqueue(&chat.to_string(), move |cancel| async move {
                        started.send(index).unwrap();
                        cancel.cancelled().await;
                        drop(held);
                    })
                    .unwrap();
            }
        }
        drop(held);
        drop(started);
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            for _ in 0..4 {
                assert_eq!(starts.recv().await, Some(0));
            }
            let waiting = dispatcher.enqueue("extra", |_| async { panic!("unexpected start") });
            tokio::pin!(waiting);
            assert!(futures_util::poll!(&mut waiting).is_pending());
            cancel.cancel();
            assert_eq!(waiting.await, Err(EnqueueError::Cancelled));
            assert_eq!(released.recv().await, None);
            assert_eq!(starts.recv().await, None);
            while dispatcher.inner.state.lock().unwrap().total != 0 {
                tokio::task::yield_now().await;
            }
            assert_eq!(dispatcher.inner.gate.available_permits(), 4);
        })
        .await
        .unwrap();
    }

    fn manager() -> ChannelManager {
        let (db, brain) = test_db_and_brain();
        ChannelManager::new(db, brain)
    }

    fn outbound(chat_id: &str) -> OutboundMessage {
        OutboundMessage {
            external_chat_id: chat_id.to_string(),
            reply_to_message_id: None,
            content: "你好".to_string(),
            media_paths: Vec::new(),
            mentions: Vec::new(),
        }
    }

    fn conv(channel: ChannelKind, account_id: Option<&str>) -> ConversationRecord {
        ConversationRecord {
            id: "conv-1".to_string(),
            channel,
            channel_account_id: account_id.map(ToString::to_string),
            external_id: Some("group:1".to_string()),
            title: "群".to_string(),
            is_group: true,
            participants: vec!["BeBot".to_string()],
            last_message_preview: String::new(),
            updated_at: "2026-12-19T00:00:00+00:00".to_string(),
        }
    }

    fn assert_failed_with(outcome: DeliveryOutcome, needle: &str) {
        assert_eq!(
            outcome.status,
            crate::types::DeliveryStatus::Failed,
            "{outcome:?}"
        );
        let detail = outcome.detail.unwrap_or_default();
        assert!(detail.contains(needle), "{detail}");
    }

    #[test]
    fn legacy_telegram_allowed_groups_stay_account_scoped() {
        let parsed = legacy_telegram_allowed_groups(Some("-1001, -1002\n-1003，-1004"));
        assert_eq!(
            parsed,
            HashSet::from([
                "-1001".to_string(),
                "-1002".to_string(),
                "-1003".to_string(),
                "-1004".to_string(),
            ])
        );
        // Never configured, or explicitly cleared, means no account-level filter.
        assert!(legacy_telegram_allowed_groups(None).is_empty());
        assert!(legacy_telegram_allowed_groups(Some("")).is_empty());
        assert!(legacy_telegram_allowed_groups(Some(" , ")).is_empty());
    }

    #[test]
    fn local_media_markdown_is_dropped_and_every_other_markdown_kept() {
        assert_eq!(
            strip_local_media_markdown("看图 ![猫](/api/media/a.png) 好玩"),
            "看图  好玩"
        );
        // Every occurrence goes, in one pass.
        assert_eq!(
            strip_local_media_markdown("![a](/api/media/1.png)与![b](/api/media/2.png)"),
            "与"
        );
        assert_eq!(strip_local_media_markdown("![a](/api/media/1.png)"), "");
        // A remote image, a plain link and unrelated brackets stay exactly as written.
        assert_eq!(
            strip_local_media_markdown("![远端](https://x.test/a.png)"),
            "![远端](https://x.test/a.png)"
        );
        assert_eq!(
            strip_local_media_markdown("[链接](/api/media/a.png)"),
            "[链接](/api/media/a.png)"
        );
        assert_eq!(
            strip_local_media_markdown("普通的 ! 与 [x] **粗体**"),
            "普通的 ! 与 [x] **粗体**"
        );
        // An unterminated image tag is text, not something to cut the rest of the message for.
        assert_eq!(
            strip_local_media_markdown("![未闭合](/api/media/a.png"),
            "![未闭合](/api/media/a.png"
        );
        // A second `![` before a local media link is cut together with it: the stripper removes
        // everything from the first `![` to the parenthesis that closes the link.
        assert_eq!(
            strip_local_media_markdown("![前![后](/api/media/a.png)"),
            ""
        );
        assert_eq!(
            strip_local_media_markdown("![前 ![后](/api/media/a.png) 尾巴"),
            " 尾巴"
        );
        assert_eq!(strip_local_media_markdown(""), "");
    }

    #[tokio::test]
    async fn send_uses_only_the_named_account_never_another_one() {
        let manager = manager();

        // With no account running at all, a legacy conversation is refused.
        let outcome = manager
            .send_external(ChannelKind::Qq, None, outbound("group:1"))
            .await;
        assert_failed_with(outcome, "未启用或未连接");

        // Only account B is running.
        manager.runtime.lock().await.qq_accounts.insert(
            "acct-b".to_string(),
            ActiveQq {
                hub: QqHub::new(),
                forward: None,
                reverse: None,
            },
        );
        let telegram = manager
            .db
            .create_channel(
                ChannelKind::Telegram,
                "Bot B",
                true,
                "123456:TEST-TOKEN",
                None,
                Some("http://127.0.0.1:1"),
            )
            .unwrap();
        manager.reload_channel(&telegram.id).await;

        // A conversation owned by account A must not go out through B.
        let outcome = manager
            .send_external(ChannelKind::Qq, Some("acct-a"), outbound("group:1"))
            .await;
        assert_failed_with(outcome, "acct-a");
        let outcome = manager
            .send_external(ChannelKind::Telegram, Some("acct-a"), outbound("group:1"))
            .await;
        assert_failed_with(outcome, "acct-a");

        // A legacy conversation without an owner still reaches the running account B, so the
        // error now comes from B's own disconnected transport instead of account lookup.
        let outcome = manager
            .send_external(ChannelKind::Qq, None, outbound("group:1"))
            .await;
        assert_eq!(outcome.detail.as_deref(), Some("QQ（OneBot 11）当前未连接"));
    }

    #[tokio::test]
    async fn conversation_detail_names_the_missing_account_instead_of_another_one() {
        let manager = manager();
        manager.runtime.lock().await.qq_accounts.insert(
            "acct-b".to_string(),
            ActiveQq {
                hub: QqHub::new(),
                forward: None,
                reverse: None,
            },
        );
        let telegram = manager
            .db
            .create_channel(
                ChannelKind::Telegram,
                "Bot B",
                true,
                "123456:TEST-TOKEN",
                None,
                Some("http://127.0.0.1:1"),
            )
            .unwrap();
        manager.reload_channel(&telegram.id).await;

        for channel in [ChannelKind::Qq, ChannelKind::Telegram] {
            let (fields, note) = manager
                .fetch_conversation_channel_detail(&conv(channel, Some("acct-a")))
                .await;
            assert!(!fields.is_empty(), "local fields stay visible");
            let note = note.expect("missing account must be reported");
            assert!(note.contains("acct-a"), "{note}");
        }

        // Legacy conversation without an owner keeps the generic note.
        let (_, note) = manager
            .fetch_conversation_channel_detail(&conv(ChannelKind::Qq, None))
            .await;
        let note = note.expect("note expected");
        assert!(!note.contains("acct-"), "{note}");
        assert!(note.contains("未连接"), "{note}");
    }

    async fn channel_status(manager: &ChannelManager, id: &str) -> (String, Option<String>) {
        let ch = manager.db.get_channel(id).unwrap().unwrap();
        (ch.status, ch.last_error)
    }

    /// Wait until the worker reports that it is retrying, i.e. it has actually attempted a
    /// connection at least once.
    async fn wait_for_retry_note(manager: &ChannelManager, id: &str) {
        for _ in 0..400 {
            let (_, last_error) = channel_status(manager, id).await;
            if last_error
                .as_deref()
                .is_some_and(|note| note.contains("正在重试"))
            {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        panic!(
            "channel {id} never reported a retry: {:?}",
            channel_status(manager, id).await
        );
    }

    #[tokio::test]
    async fn repeated_reconcile_keeps_exactly_one_telegram_instance() {
        let manager = manager();
        let created = manager
            .db
            .create_channel(
                ChannelKind::Telegram,
                "测试 Bot",
                true,
                "123456:TEST-TOKEN",
                None,
                // Nothing listens on this local proxy: init fails fast and keeps retrying.
                Some("http://127.0.0.1:1"),
            )
            .unwrap();

        manager.reload_channel(&created.id).await;
        let first_guard = {
            let map = &manager.runtime.lock().await.telegram_accounts;
            map.get(&created.id)
                .unwrap()
                .running
                .as_ref()
                .expect("worker started")
                .poll
                .guard()
        };
        assert!(first_guard.is_current());

        // A remark edit keeps the worker; changing a runtime setting revokes it.
        manager
            .db
            .update_channel(
                &created.id,
                Some("备注"),
                None,
                None,
                None,
                false,
                None,
                None,
            )
            .unwrap();
        manager.reload_channel(&created.id).await;
        assert!(first_guard.is_current());
        manager
            .db
            .update_channel(
                &created.id,
                None,
                None,
                None,
                None,
                false,
                None,
                Some("http://127.0.0.1:2"),
            )
            .unwrap();
        manager.reload_channel(&created.id).await;
        let second_guard = {
            let map = &manager.runtime.lock().await.telegram_accounts;
            assert_eq!(map.len(), 1, "只保留一个 Telegram 实例");
            map.get(&created.id)
                .unwrap()
                .running
                .as_ref()
                .expect("worker started")
                .poll
                .guard()
        };
        assert!(!first_guard.is_current(), "旧实例必须失去归属");
        assert!(second_guard.is_current());

        manager.stop_channel(&created.id).await;
        assert!(manager.runtime.lock().await.telegram_accounts.is_empty());
        assert!(!second_guard.is_current());
        let (status, _) = channel_status(&manager, &created.id).await;
        assert_eq!(status, "disconnected");
    }

    #[tokio::test]
    async fn a_revoked_telegram_worker_never_overwrites_newer_state() {
        let manager = manager();
        let created = manager
            .db
            .create_channel(
                ChannelKind::Telegram,
                "测试 Bot",
                true,
                "123456:TEST-TOKEN",
                None,
                Some("http://127.0.0.1:1"),
            )
            .unwrap();

        manager.reload_channel(&created.id).await;
        // The worker keeps retrying its initial getMe and reports that on every attempt.
        wait_for_retry_note(&manager, &created.id).await;

        {
            let map = &manager.runtime.lock().await.telegram_accounts;
            map.get(&created.id)
                .unwrap()
                .running
                .as_ref()
                .expect("worker started")
                .poll
                .guard()
                .revoke();
        }
        // Whatever a newer instance reports must survive the old worker's remaining retries.
        manager
            .db
            .set_channel_runtime_state_by_id(&created.id, "connected", Some("@new-bot"), None)
            .unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        let (status, error) = channel_status(&manager, &created.id).await;
        assert_eq!(status, "connected", "{error:?}");
        let ch = manager.db.get_channel(&created.id).unwrap().unwrap();
        assert_eq!(ch.account_label, "@new-bot");

        manager.stop_channel(&created.id).await;
    }

    #[tokio::test]
    async fn qq_reconcile_cancels_forward_and_reverse_connections() {
        let manager = manager();
        let created = manager
            .db
            .create_channel(
                ChannelKind::Qq,
                "测试 QQ",
                true,
                // Unreachable forward endpoint: the loop keeps reconnecting with backoff.
                "ws://127.0.0.1:1",
                Some("token"),
                None,
            )
            .unwrap();

        manager.reload_channel(&created.id).await;
        let (hub, reverse_handle) = manager.register_qq_reverse_connection(&created.id).await;
        let forward_handle = {
            let map = &manager.runtime.lock().await.qq_accounts;
            map.get(&created.id)
                .and_then(|e| e.forward.clone())
                .expect("forward worker started")
        };
        assert!(forward_handle.guard().is_current());
        assert!(reverse_handle.guard().is_current());

        // Saving the config again must cancel both connections of the previous instance.
        manager.reload_channel(&created.id).await;
        assert!(forward_handle.cancel_token().is_cancelled());
        assert!(reverse_handle.cancel_token().is_cancelled());
        assert!(!forward_handle.guard().is_current());
        assert!(!reverse_handle.guard().is_current());
        {
            let map = &manager.runtime.lock().await.qq_accounts;
            let entry = map.get(&created.id).expect("one entry per account");
            assert!(entry.forward.is_some());
            assert!(entry.reverse.is_none(), "旧反向连接已被替换掉");
        }

        // A new reverse connection registers, a second one replaces it.
        let (_, first_reverse) = manager.register_qq_reverse_connection(&created.id).await;
        let (_, second_reverse) = manager.register_qq_reverse_connection(&created.id).await;
        assert!(first_reverse.cancel_token().is_cancelled());
        assert!(second_reverse.guard().is_current());
        assert!(!hub.is_connected(), "hub 还没有新的发送端");

        // Disable then enable leaves one instance and clears the connection state.
        let disabled = manager
            .db
            .update_channel(
                &created.id,
                None,
                Some(false),
                None,
                None,
                false,
                None,
                None,
            )
            .unwrap();
        manager.reload_channel(&disabled.id).await;
        assert!(manager.runtime.lock().await.qq_accounts.is_empty());
        assert!(second_reverse.cancel_token().is_cancelled());

        let enabled = manager
            .db
            .update_channel(&created.id, None, Some(true), None, None, false, None, None)
            .unwrap();
        manager.reload_channel(&enabled.id).await;
        {
            let map = &manager.runtime.lock().await.qq_accounts;
            assert_eq!(map.len(), 1);
            assert!(map.get(&created.id).is_some_and(|e| e.forward.is_some()));
        }
        manager.stop_channel(&created.id).await;
        assert!(manager.runtime.lock().await.qq_accounts.is_empty());
    }
}
