pub(crate) mod cache;
mod channels;
mod conversations;
mod memory;
mod providers;
pub(crate) mod restore;
pub mod soul;

pub use channels::ChannelRecord;
#[allow(unused_imports)]
pub use conversations::{
    ConversationRecord, ExternalMessageRecord, RelatedMemoryIds, StoredMessageRecord,
};
pub(crate) use memory::DigestWrite;
pub use providers::{ProviderRecord, validate_model_configs};

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, RwLock};

use chrono::{DateTime, Local, NaiveDate, Utc};
use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{AppError, AppResult};

const MIGRATIONS_TABLE_SQL: &str = "CREATE TABLE IF NOT EXISTS _migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                );";

const MIGRATIONS: &[(i64, &str, &str)] = &[
    (1, "0001_init", include_str!("migrations/0001_init.sql")),
    (2, "0002_memory", include_str!("migrations/0002_memory.sql")),
    (3, "0003_soul_tools_routines", include_str!("migrations/0003_soul_tools_routines.sql")),
    (4, "0004_provider_models_detail", include_str!("migrations/0004_provider_models_detail.sql")),
    (5, "0005_chat_policies", include_str!("migrations/0005_chat_policies.sql")),
    (6, "0006_gemini_multi_channel_digest_policy", include_str!("migrations/0006_gemini_multi_channel_digest_policy.sql")),
    (7, "0007_memory_conversation_sources", include_str!("migrations/0007_memory_conversation_sources.sql")),
    (8, "0008_person_memories", include_str!("migrations/0008_person_memories.sql")),
    (9, "0009_message_attachments", include_str!("migrations/0009_message_attachments.sql")),
    (10, "0010_message_replies", include_str!("migrations/0010_message_replies.sql")),
    (11, "0011_digest_seq", include_str!("migrations/0011_digest_seq.sql")),
    (12, "0012_conversation_account_identity", include_str!("migrations/0012_conversation_account_identity.sql")),
    (13, "0013_message_delivery", include_str!("migrations/0013_message_delivery.sql")),
    (14, "0014_routine_execution", include_str!("migrations/0014_routine_execution.sql")),
    (15, "0015_tool_config", include_str!("migrations/0015_tool_config.sql")),
    (16, "0016_model_role_policy", include_str!("migrations/0016_model_role_policy.sql")),
    (17, "0017_episode_lifecycle", include_str!("migrations/0017_episode_lifecycle.sql")),
    (18, "0018_message_delivery_time", include_str!("migrations/0018_message_delivery_time.sql")),
    (19, "0019_quarantine_private_lore", include_str!("migrations/0019_quarantine_private_lore.sql")),
];

#[derive(Debug, Clone)]
pub struct SystemCounts {
    pub conversations: i32,
    pub messages: i32,
    pub people: i32,
    pub lore: i32,
    pub episodes: i32,
    pub routines: i32,
}

#[derive(Clone)]
pub struct Db {
    conn: Arc<Mutex<Connection>>,
    pub(crate) versions: Arc<cache::DbVersions>,
    pub(crate) cache: cache::SharedDbCache,
    prepared_restore: bool,
}

impl Db {
    pub(crate) fn from_conn(conn: Connection, prepared_restore: bool) -> Self {
        let versions = Arc::new(cache::DbVersions::default());
        versions.install_hook(&conn);
        Self {
            conn: Arc::new(Mutex::new(conn)),
            versions,
            cache: Arc::new(RwLock::new(cache::DbCache::default())),
            prepared_restore,
        }
    }

    fn init_db(conn: Connection) -> AppResult<Self> {
        let db = Self::from_conn(conn, false);
        db.run_migrations()?;
        db.seed_defaults()?;
        db.seed_soul_and_tools()?;
        Ok(db)
    }

    pub fn open(path: &Path) -> AppResult<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)
                .map_err(|e| AppError::Internal(format!("创建数据目录失败: {e}")))?;
        }
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        conn.pragma_update(None, "cache_size", -16000)?;
        let _ = conn.pragma_update(None, "mmap_size", 67_108_864i64);
        Self::init_db(conn)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        Self::init_db(conn)
    }

    pub(crate) fn with_conn<T>(&self, f: impl FnOnce(&Connection) -> AppResult<T>) -> AppResult<T> {
        #[cfg(test)]
        let lock_started = std::time::Instant::now();
        #[cfg(test)]
        bench::bump_db_call();
        let guard = self
            .conn
            .lock()
            .map_err(|_| AppError::Internal("数据库锁损坏".to_string()))?;
        #[cfg(test)]
        bench::record_lock_wait(lock_started.elapsed());
        f(&guard)
    }

    fn run_migrations(&self) -> AppResult<()> {
        self.with_conn(|conn| {
            conn.execute_batch(MIGRATIONS_TABLE_SQL)?;
            for (version, name, sql) in MIGRATIONS {
                let exists: bool = conn.query_row(
                    "SELECT EXISTS(SELECT 1 FROM _migrations WHERE version = ?1)",
                    params![version],
                    |row| row.get(0),
                )?;
                if !exists {
                    // Pre-0018 scripts manage their own rebuild transactions; 0018+ commit atomically.
                    let tx = (*version >= 18).then(|| conn.unchecked_transaction()).transpose()?;
                    conn.execute_batch(sql)?;
                    conn.execute(
                        "INSERT INTO _migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                        params![version, name, now_iso()],
                    )?;
                    if let Some(tx) = tx {
                        tx.commit()?;
                    }
                    tracing::info!(version, name, "applied sqlite migration");
                }
            }
            self.versions.bump_all();
            Ok(())
        })
    }

    fn seed_defaults(&self) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            for role in ["chat", "memory", "image"] {
                conn.execute(
                    "INSERT OR IGNORE INTO model_roles (role, provider_id, model, updated_at) VALUES (?1, NULL, NULL, ?2)",
                    params![role, now],
                )?;
            }

            conn.execute(
                "INSERT OR IGNORE INTO channels
                 (id, kind, name, enabled, status, account_label, summary, secret_or_endpoint, secondary_label, secondary_value, proxy_url, last_error, updated_at)
                 VALUES
                 ('ch-web', 'web', 'Web 内置对话', 1, 'connected', '当前控制台内置渠道',
                  '与外部聊天平台平级的第一渠道，直接共用同一套对话与模型网关。', '同源 Cookie 会话（无需额外配置）', NULL, NULL, NULL, NULL, ?1)",
                params![now],
            )?;

            let ext_channel_count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM channels WHERE kind != 'web'",
                [],
                |r| r.get(0),
            )?;
            let seeded_flag: Option<String> = query_opt(
                conn,
                "SELECT value FROM settings WHERE key = 'channels_initial_seeded'",
                [],
                |r| r.get(0),
            )?;
            if ext_channel_count == 0 && seeded_flag.is_none() {
                conn.execute(
                    "INSERT OR IGNORE INTO channels
                     (id, kind, name, enabled, status, account_label, summary, secret_or_endpoint, secondary_label, secondary_value, proxy_url, last_error, updated_at)
                     VALUES
                     ('ch-telegram', 'telegram', 'Telegram', 0, 'disconnected', '未配置 Bot', '', '', NULL, '', NULL, NULL, ?1),
                     ('ch-qq', 'qq', 'QQ（OneBot 11）', 0, 'disconnected', '未连接', '', 'ws://127.0.0.1:3001', 'Access Token', '', NULL, NULL, ?1)",
                    params![now],
                )?;
                conn.execute(
                    "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES ('channels_initial_seeded', '1', ?1)",
                    params![now],
                )?;
            }

            let conv_count: i64 = conn.query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))?;
            if conv_count == 0 {
                let participants = serde_json::to_string(&["你", "BeBot"])?;
                conn.execute(
                    "INSERT INTO conversations
                     (id, channel, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at)
                     VALUES ('conv-web-default', 'web', 'default', '网页私聊', 0, ?1, '在「连接」配置大模型后，随时可以直接聊。', ?2, ?2)",
                    params![participants, now],
                )?;
            }
            Ok(())
        })
    }

    // ── Settings & Auth ──────────────────────────────────────────────────────

    pub fn get_setting(&self, key: &str) -> AppResult<Option<String>> {
        let ver = self.versions.settings.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.settings.0 == ver
            && let Some(map) = &guard.settings.1
        {
            return Ok(map.get(key).cloned());
        }

        let (loaded_ver, map) = self.with_conn(|conn| {
            let v = self.versions.settings.load(Ordering::Acquire);
            let rows = query_vec(conn, "SELECT key, value FROM settings", [], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?;
            Ok((v, rows.into_iter().collect::<HashMap<_, _>>()))
        })?;
        let out = map.get(key).cloned();
        if let Ok(mut guard) = self.cache.write()
            && self.versions.settings.load(Ordering::Acquire) == loaded_ver
        {
            guard.settings = (loaded_ver, Some(map));
        }
        Ok(out)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            conn.prepare_cached(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            )?
            .execute(params![key, value, now])?;
            Ok(())
        })
    }

    pub fn create_session(&self, token: &str, expires_at: &str) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            conn.prepare_cached("INSERT INTO sessions (token, created_at, expires_at) VALUES (?1, ?2, ?3)")?
                .execute(params![token, now, expires_at])?;
            Ok(())
        })
    }

    pub fn validate_session(&self, token: &str) -> AppResult<bool> {
        let ver = self.versions.sessions.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.sessions.0 == ver
            && let Some(map) = &guard.sessions.1
        {
            return match map.get(token) {
                Some((raw, parsed)) if session_entry_valid(raw, *parsed) => Ok(true),
                None => Ok(false),
                Some(_) => {
                    drop(guard);
                    let _ = self.delete_session(token);
                    Ok(false)
                }
            };
        }

        let (loaded_ver, map) = self.with_conn(|conn| {
            let v = self.versions.sessions.load(Ordering::Acquire);
            let rows = query_vec(conn, "SELECT token, expires_at FROM sessions", [], |r| {
                let (k, exp): (String, String) = (r.get(0)?, r.get(1)?);
                let parsed = DateTime::parse_from_rfc3339(&exp).ok().map(|dt| dt.with_timezone(&Utc));
                Ok((k, (exp, parsed)))
            })?;
            Ok((v, rows.into_iter().collect::<HashMap<_, _>>()))
        })?;
        let status = map.get(token).map(|(raw, parsed)| session_entry_valid(raw, *parsed));
        if let Ok(mut guard) = self.cache.write()
            && self.versions.sessions.load(Ordering::Acquire) == loaded_ver
        {
            guard.sessions = (loaded_ver, Some(map));
        }
        match status {
            Some(true) => Ok(true),
            Some(false) => {
                let _ = self.delete_session(token);
                Ok(false)
            }
            None => Ok(false),
        }
    }

    pub fn delete_session(&self, token: &str) -> AppResult<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM sessions WHERE token = ?1", params![token])?;
            Ok(())
        })
    }

    pub fn delete_all_sessions(&self) -> AppResult<()> {
        self.with_conn(|conn| {
            conn.execute("DELETE FROM sessions", [])?;
            Ok(())
        })
    }

    pub fn collect_system_counts(&self) -> AppResult<SystemCounts> {
        self.with_conn(|conn| {
            let count = |table: &str| -> rusqlite::Result<i32> {
                conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0))
            };
            Ok(SystemCounts {
                conversations: count("conversations")?,
                messages: count("messages")?,
                people: count("people")?,
                lore: count("group_lore")?,
                episodes: count("episodes")?,
                routines: count("routines")?,
            })
        })
    }

    /// Create an atomic online SQLite snapshot file safe under WAL mode via `VACUUM INTO`.
    pub fn backup_to_path(&self, dest: &Path) -> AppResult<()> {
        if dest.exists() {
            let _ = std::fs::remove_file(dest);
        }
        let path_str = dest
            .to_str()
            .ok_or_else(|| AppError::Internal("备份路径包含无效字符".to_string()))?;
        let escaped = path_str.replace('\'', "''");
        self.with_conn(|conn| {
            conn.execute(&format!("VACUUM INTO '{escaped}'"), [])?;
            Ok(())
        })
    }
}

fn session_entry_valid(raw: &str, parsed: Option<DateTime<Utc>>) -> bool {
    match parsed {
        Some(dt) => dt > Utc::now(),
        None => raw > now_iso().as_str(),
    }
}

pub fn now_iso() -> String {
    Utc::now().to_rfc3339()
}

pub(crate) fn query_vec<T, P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
    f: impl FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> AppResult<Vec<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    let rows = stmt.query_map(params, f)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(crate) fn query_opt<T, P: rusqlite::Params>(
    conn: &Connection,
    sql: &str,
    params: P,
    f: impl FnOnce(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
) -> AppResult<Option<T>> {
    let mut stmt = conn.prepare_cached(sql)?;
    Ok(stmt.query_row(params, f).optional()?)
}

pub(crate) fn parse_json_or_default<T: serde::de::DeserializeOwned + Default>(raw: &str) -> T {
    let t = raw.trim();
    if t.is_empty() || t == "[]" || t == "{}" {
        return T::default();
    }
    serde_json::from_str(t).unwrap_or_default()
}

pub fn format_display_time_with_today(iso: &str, today: NaiveDate) -> String {
    let Ok(parsed) = DateTime::parse_from_rfc3339(iso) else {
        return iso.to_string();
    };
    let local = parsed.with_timezone(&Local);
    if local.date_naive() == today {
        local.format("%H:%M").to_string()
    } else {
        local.format("%m/%d %H:%M").to_string()
    }
}

pub fn format_display_time(iso: &str) -> String {
    format_display_time_with_today(iso, Local::now().date_naive())
}

/// Test-only measurement hooks for the query-shape benchmarks (P2-07 / P2-08).
#[cfg(test)]
pub(crate) mod bench {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Duration;

    static DB_CALLS: AtomicU64 = AtomicU64::new(0);
    static ROWS_MAPPED: AtomicU64 = AtomicU64::new(0);
    static LOCK_WAIT_NANOS: AtomicU64 = AtomicU64::new(0);

    #[derive(Debug, Clone, Copy, Default)]
    pub struct Snapshot {
        pub db_calls: u64,
        pub rows_mapped: u64,
        pub lock_wait_nanos: u64,
    }

    pub fn reset() {
        DB_CALLS.store(0, Ordering::SeqCst);
        ROWS_MAPPED.store(0, Ordering::SeqCst);
        LOCK_WAIT_NANOS.store(0, Ordering::SeqCst);
    }

    pub fn snapshot() -> Snapshot {
        Snapshot {
            db_calls: DB_CALLS.load(Ordering::SeqCst),
            rows_mapped: ROWS_MAPPED.load(Ordering::SeqCst),
            lock_wait_nanos: LOCK_WAIT_NANOS.load(Ordering::SeqCst),
        }
    }

    pub(crate) fn bump_db_call() { DB_CALLS.fetch_add(1, Ordering::Relaxed); }
    pub(crate) fn bump_rows() { ROWS_MAPPED.fetch_add(1, Ordering::Relaxed); }
    pub(crate) fn record_lock_wait(d: Duration) { LOCK_WAIT_NANOS.fetch_add(d.as_nanos() as u64, Ordering::Relaxed); }
}

/// Synthetic dataset shared by the P2-07 / P2-08 harnesses.
#[cfg(test)]
pub(crate) mod bench_data {
    use super::*;

    pub const PEOPLE: usize = 400;
    pub const IDENTITIES_PER_PERSON: usize = 2;
    pub const MEMORIES_PER_PERSON: usize = 4;
    pub const LORE_ROWS: usize = 400;
    pub const EPISODE_ROWS: usize = 400;
    pub const GROUP_CONVERSATIONS: usize = 8;
    pub const BIG_MESSAGES: usize = 1200;
    pub const BIG_SENDERS: usize = 300;
    pub const OTHER_MESSAGES: usize = 400;
    pub const OTHER_SENDERS: usize = 40;
    pub const WEB_MESSAGES: usize = 400;

    const BASE_EPOCH: i64 = 1_767_225_600;
    fn iso(offset_secs: i64) -> String {
        DateTime::from_timestamp(BASE_EPOCH + offset_secs, 0).expect("valid timestamp").to_rfc3339()
    }

    pub struct BenchDataset {
        pub web_conversation_id: String,
        pub big_conversation_id: String,
        pub target_lore_conversation_id: String,
        pub target_lore_id: String,
        pub target_lore_phrase: String,
        pub target_lore_group: String,
        pub target_episode_id: String,
        pub target_episode_title: String,
        pub person_id: String,
        pub person_name: String,
        pub identity_handle: String,
        pub messages: usize,
    }

    pub fn seed(db: &Db) -> BenchDataset {
        db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;

            let (web_conv, big_conv) = ("bench-web".to_string(), "bench-group-0".to_string());
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO conversations
                     (id, channel, channel_account_id, external_id, title, is_group, participants_json,
                      last_message_preview, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, '[]', '', ?7, ?7)",
                )?;
                stmt.execute(params![web_conv, "web", "ch-web", web_conv, "基准网页对话", 0, iso(0)])?;
                for n in 0..GROUP_CONVERSATIONS {
                    stmt.execute(params![format!("bench-group-{n}"), "telegram", Option::<String>::None, format!("tg-bench-{n}"), format!("基准群聊{n}"), 1, iso(0)])?;
                }
            }

            {
                let mut person = tx.prepare(
                    "INSERT INTO people (id, name, nickname, relationship, summary, traits_json, last_seen_at, created_at, updated_at)
                     VALUES (?1, ?2, ?3, '常驻群友', ?4, '[\"基准标签A\",\"基准标签B\"]', ?5, ?5, ?5)",
                )?;
                let mut ident = tx.prepare(
                    "INSERT INTO person_identities (id, person_id, channel, handle, display_name, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                let mut memory = tx.prepare(
                    "INSERT INTO person_memories (id, person_id, event_date, event_text, source_label, conversation_id, created_at)
                     VALUES (?1, ?2, ?3, ?4, 'bench', ?5, ?6)",
                )?;
                for i in 0..PEOPLE {
                    let pid = format!("bench-person-{i}");
                    person.execute(params![pid, format!("基准成员{i}"), format!("nick{i}"), format!("合成的成员简介 {i}"), iso(10_000 + i as i64)])?;
                    for k in 0..IDENTITIES_PER_PERSON {
                        let (ch, pfx) = if k == 0 { ("telegram", "tg-bench") } else { ("qq", "qq-bench") };
                        ident.execute(params![format!("bench-ident-{i}-{k}"), pid, ch, format!("{pfx}-{i}"), format!("基准成员{i}"), iso(20_000 + (i * IDENTITIES_PER_PERSON + k) as i64)])?;
                    }
                    for m in 0..MEMORIES_PER_PERSON {
                        memory.execute(params![format!("bench-pm-{i}-{m}"), pid, format!("2026-01-{:02}", m + 1), format!("合成人物记忆 {i}-{m}"), big_conv, iso(30_000 + (i * MEMORIES_PER_PERSON + m) as i64)])?;
                    }
                }
            }

            {
                let mut lore = tx.prepare(
                    "INSERT INTO group_lore (id, group_name, channel, phrase, meaning, origin, created_at, updated_at, conversation_id)
                     VALUES (?1, ?2, 'telegram', ?3, ?4, NULL, ?5, ?5, ?6)",
                )?;
                for i in 0..LORE_ROWS {
                    let n = i % GROUP_CONVERSATIONS;
                    lore.execute(params![format!("bench-lore-{i}"), format!("基准群聊{n}"), format!("群梗{i}"), format!("群梗 {i} 的合成含义"), iso(40_000 + i as i64), format!("bench-group-{n}")])?;
                }
                let mut ep = tx.prepare(
                    "INSERT INTO episodes (id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id)
                     VALUES (?1, ?2, '基准范围', 'telegram', ?3, ?4, ?5, ?5, ?6)",
                )?;
                for i in 0..EPISODE_ROWS {
                    let n = i % GROUP_CONVERSATIONS;
                    ep.execute(params![format!("bench-ep-{i}"), format!("话题{i}"), if i % 2 == 0 { "open" } else { "resolved" }, format!("话题 {i} 的合成摘要"), iso(50_000 + i as i64), format!("bench-group-{n}")])?;
                }
            }

            let mut total_messages = 0usize;
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO messages
                     (id, conversation_id, external_id, sender_role, sender_name, sender_handle, content,
                      memory_refs_json, tool_calls_json, attachments_json, reply_to_json, created_at, seq,
                      delivery_status, delivery_detail)
                     VALUES (?1, ?2, NULL, ?3, ?4, ?5, ?6, '[]', '[]', '[]', NULL, ?7, ?8, NULL, NULL)",
                )?;
                for j in 0..BIG_MESSAGES {
                    let (sender, round) = (j % BIG_SENDERS, j / BIG_SENDERS);
                    let handle = if round + 1 == BIG_MESSAGES / BIG_SENDERS { format!("h-{sender}-new") } else { format!("h-{sender}") };
                    stmt.execute(params![format!("bench-msg-big-{j}"), big_conv, if sender.is_multiple_of(7) { "assistant" } else { "user" }, format!("说话人{sender}"), handle, format!("合成消息 {j}"), iso(64_000 + j as i64), j as i64 + 1])?;
                    total_messages += 1;
                }
                let mut seq = BIG_MESSAGES as i64;
                for n in 1..GROUP_CONVERSATIONS {
                    for j in 0..OTHER_MESSAGES {
                        let sender = j % OTHER_SENDERS;
                        seq += 1;
                        stmt.execute(params![format!("bench-msg-g{n}-{j}"), format!("bench-group-{n}"), if sender.is_multiple_of(9) { "assistant" } else { "user" }, format!("群{n}成员{sender}"), format!("o{n}-h{sender}"), format!("合成群消息 {n}-{j}"), iso(70_000 + (n * OTHER_MESSAGES + j) as i64), seq])?;
                        total_messages += 1;
                    }
                }
                for j in 0..WEB_MESSAGES {
                    seq += 1;
                    stmt.execute(params![format!("bench-msg-web-{j}"), web_conv, if j % 2 == 0 { "user" } else { "assistant" }, if j % 2 == 0 { "你" } else { "BeBot" }, Option::<String>::None, format!("网页历史消息 {j}"), iso(90_000 + j as i64), seq])?;
                    total_messages += 1;
                }
            }
            tx.commit()?;
            Ok(BenchDataset {
                web_conversation_id: web_conv,
                big_conversation_id: big_conv.clone(),
                target_lore_conversation_id: big_conv,
                target_lore_id: "bench-lore-0".into(),
                target_lore_phrase: "群梗0".into(),
                target_lore_group: "基准群聊0".into(),
                target_episode_id: "bench-ep-0".into(),
                target_episode_title: "话题0".into(),
                person_id: "bench-person-0".into(),
                person_name: "基准成员0".into(),
                identity_handle: "tg-bench-0".into(),
                messages: total_messages,
            })
        })
        .expect("seed bench dataset")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{
        AttachmentDto, ChannelKind, ChatMessageDto, ChatReplyLengthPreference, ChatReplyMode,
        DeliveryStatus, EpisodeStatus, MemoryRefDto, MessageQuoteDto, ModelCategory,
        ModelConfigDto, ModelRole, ModelRoleDto, OutputModality, PersonDto, ProviderProtocol,
        ToolCallDto, UpdateChatPolicyRequest,
    };
    use chrono::{TimeZone, Utc};
    use uuid::Uuid;

    struct TempDir(std::path::PathBuf);
    impl TempDir {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("bebot-{tag}-{}", Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
        fn file(&self, name: &str) -> std::path::PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn seed_legacy_db(path: &Path, take_migrations: usize, applied_at: &str, seed_sql: impl FnOnce(&Connection)) {
        let conn = Connection::open(path).unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        conn.execute_batch(MIGRATIONS_TABLE_SQL).unwrap();
        for (version, name, sql) in MIGRATIONS.iter().take(take_migrations) {
            conn.execute_batch(sql).unwrap();
            conn.execute(
                "INSERT INTO _migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                params![version, name, applied_at],
            )
            .unwrap();
        }
        seed_sql(&conn);
    }

    fn model(id: &str) -> ModelConfigDto {
        ModelConfigDto::conservative_gpt56_sol(id, "manual")
    }
    fn named_model(id: &str, display_name: &str) -> ModelConfigDto {
        let mut m = model(id);
        m.display_name = display_name.into();
        m
    }
    fn disabled_model(id: &str) -> ModelConfigDto {
        let mut m = model(id);
        m.enabled = false;
        m
    }
    fn add_openai(db: &Db, name: &str, models: &[ModelConfigDto]) -> AppResult<ProviderRecord> {
        db.create_provider(name, ProviderProtocol::OpenaiCompletions, "https://example.com/v1", "sk-1", models)
    }
    fn edit_openai(db: &Db, id: &str, name: &str, models: &[ModelConfigDto]) -> AppResult<ProviderRecord> {
        db.update_provider(id, name, ProviderProtocol::OpenaiCompletions, "https://example.com/v1", None, models)
    }
    fn role_of(db: &Db, role: ModelRole) -> ModelRoleDto {
        db.list_model_roles().unwrap().into_iter().find(|r| r.role == role).unwrap()
    }
    fn chat_role(db: &Db) -> ModelRoleDto {
        role_of(db, ModelRole::Chat)
    }
    fn image_attachment(name: &str) -> AttachmentDto {
        AttachmentDto { url: format!("/api/media/{name}"), mime_type: "image/png".into(), filename: name.into(), size_bytes: 42 }
    }
    fn delivery_detail(db: &Db, msg_id: &str) -> Option<String> {
        db.with_conn(|c| Ok(c.query_row("SELECT delivery_detail FROM messages WHERE id = ?1", params![msg_id], |r| r.get(0))?)).unwrap()
    }
    fn seed_merge_pair(db: &Db) -> (PersonDto, PersonDto) {
        let target = db.create_person("阿强", Some("强哥"), "群友", "喜欢摸鱼", &["摸鱼".into()]).unwrap();
        db.link_person_identity(&target.id, ChannelKind::Qq, "111", "阿强").unwrap();
        let source = db.create_person("小强", Some("强子"), "同事", "周末常打桌游", &["桌游".into()]).unwrap();
        db.link_person_identity(&source.id, ChannelKind::Telegram, "@xiaoqiang", "小强").unwrap();
        (target, source)
    }

    #[test]
    fn interrupted_v17_upgrade_rolls_back_schema_and_retries_without_losing_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(&format!("PRAGMA foreign_keys = ON; {MIGRATIONS_TABLE_SQL}")).unwrap();
        for (version, name, sql) in MIGRATIONS.iter().take(17) {
            conn.execute_batch(sql).unwrap();
            conn.execute("INSERT INTO _migrations VALUES (?1, ?2, 't')", params![version, name]).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO conversations (id, channel, title, is_group, created_at, updated_at) VALUES
                ('dm', 'qq', 'shared', 0, 't', 't'), ('group', 'qq', 'shared', 1, 't', 't');
             INSERT INTO messages (id, conversation_id, sender_role, sender_name, content, created_at, delivery_status, seq)
                VALUES ('legacy', 'group', 'assistant', 'bot', 'fixture', 't', 'sent', 1);
             INSERT INTO group_lore (id, group_name, channel, phrase, meaning, created_at, updated_at, conversation_id) VALUES
                ('private', 'shared', 'qq', 'x', 'fixture', 't', 't', 'dm'),
                ('valid', 'shared', 'qq', 'y', 'fixture', 't', 't', 'group');",
        ).unwrap();
        let db = Db::from_conn(conn, false);
        for (version, table, column) in [(18, "messages", "delivered_at"), (19, "group_lore", "private_source")] {
            db.with_conn(|c| {
                c.execute_batch(&format!(
                    "CREATE TEMP TRIGGER interrupt BEFORE INSERT ON _migrations WHEN NEW.version = {version}
                     BEGIN SELECT RAISE(ABORT, 'simulated interruption'); END;"
                ))?;
                Ok(())
            }).unwrap();
            assert!(db.run_migrations().unwrap_err().to_string().contains("simulated interruption"));
            db.with_conn(|c| {
                assert_eq!(c.query_row("SELECT max(version) FROM _migrations", [], |r| r.get::<_, i32>(0))?, version - 1);
                assert!(!c.query_row("SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)", params![table, column], |r| r.get::<_, bool>(0))?);
                c.execute_batch("DROP TRIGGER interrupt;")?;
                Ok(())
            }).unwrap();
        }
        db.run_migrations().unwrap();
        db.run_migrations().unwrap();
        db.with_conn(|c| {
            assert!(c.query_row("SELECT delivered_at IS NULL AND content = 'fixture' FROM messages WHERE id = 'legacy'", [], |r| r.get::<_, bool>(0))?);
            assert_eq!(c.query_row("SELECT count(*) FROM group_lore", [], |r| r.get::<_, i32>(0))?, 2);
            Ok(())
        }).unwrap();
        let visible = db.list_lore().unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "valid");
    }

    #[test]
    fn episode_lifecycle_migrates_legacy_rows_and_applies_transitions() {
        let tmp = TempDir::new("episode-lifecycle");
        let path = tmp.file("legacy.db");
        let old = "2026-12-01T00:00:00+00:00";
        seed_legacy_db(&path, 16, old, |conn| {
            conn.execute(
                "INSERT INTO episodes (id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id)
                 VALUES ('ep-open', '旧进行中', '网页私聊', 'web', 'open', '', ?1, ?1, 'conv-legacy'),
                        ('ep-resolved', '旧已完结', '网页私聊', 'web', 'resolved', '', ?1, ?1, 'conv-legacy')",
                params![old],
            ).unwrap();
        });

        let db = Db::open(&path).unwrap();
        let legacy_statuses: Vec<String> = db.with_conn(|c| query_vec(c, "SELECT status FROM episodes ORDER BY id", [], |r| r.get(0))).unwrap();
        assert_eq!(legacy_statuses, vec!["open", "resolved"]);

        let transitioned = db.with_conn(|c| Db::refresh_stale_episodes_conn(c, Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap())).unwrap();
        assert_eq!(transitioned, 1);
        let migrated = db.list_episodes().unwrap();
        assert_eq!(migrated.len(), 2);
        assert!(migrated.iter().any(|ep| ep.status == EpisodeStatus::Stale));
        assert!(migrated.iter().any(|ep| ep.status == EpisodeStatus::Resolved));

        let upsert = |title: &str, summary: &str, reopen: bool| {
            db.with_conn(|c| Db::upsert_episode_from_digest_conn_with_reopen(c, title, "网页私聊", (ChannelKind::Web, "conv-legacy"), EpisodeStatus::Open, summary, reopen)).unwrap().status
        };
        assert_eq!(upsert("旧进行中", "有新进展", false), EpisodeStatus::Open);
        assert_eq!(upsert("旧已完结", "普通新消息", false), EpisodeStatus::Resolved);
        assert_eq!(db.upsert_episode_from_digest("旧已完结", "网页私聊", ChannelKind::Web, EpisodeStatus::Open, "用户明确重新安排", "conv-legacy").unwrap().status, EpisodeStatus::Open);
    }

    #[test]
    fn migrations_seed_and_crud_work() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!((db.list_channels().unwrap().len(), db.list_model_roles().unwrap().len(), db.list_conversations().unwrap().len()), (3, 3, 1));

        let prov = db.create_provider("Test Gateway", ProviderProtocol::OpenaiCompletions, "https://example.com/v1", "sk-test-secret-1234", &[model("gpt-4.1-mini")]).unwrap();
        assert!(prov.to_dto().api_key_masked.contains("••••••") && !prov.to_dto().api_key_masked.contains("secret"));
        assert_eq!(db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1, "gpt-4.1-mini");

        let conv = db.create_web_conversation(Some("测试对话")).unwrap();
        assert_eq!(db.append_message(&conv.id, None, "user", "你", "你好呀").unwrap().content, "你好呀");
        assert_eq!(db.list_messages(&conv.id, 10).unwrap().len(), 1);
    }

    #[test]
    fn migration_0004_preserves_legacy_providers_and_role_links() {
        let tmp = TempDir::new("mig0004");
        let db_path = tmp.file("legacy.db");
        seed_legacy_db(&db_path, 3, "2026-12-09T00:00:00Z", |conn| {
            conn.execute_batch(
                "INSERT INTO providers (id, name, protocol, base_url, api_key, status, models_json, created_at, updated_at)
                 VALUES ('prov-legacy', 'Legacy', 'openai', 'https://api.example.com/v1', 'sk-123456789', 'connected', '[\"gpt-4o\"]', '2026-12-09T00:00:00Z', '2026-12-09T00:00:00Z');
                 INSERT INTO model_roles (role, provider_id, model, updated_at)
                 VALUES ('chat', 'prov-legacy', 'gpt-4o', '2026-12-09T00:00:00Z');",
            ).unwrap();
        });
        let db = Db::open(&db_path).unwrap();
        let prov = db.get_provider("prov-legacy").unwrap().unwrap();
        assert_eq!((prov.protocol, prov.model_configs.len(), prov.model_configs[0].id.as_str()), (ProviderProtocol::OpenaiCompletions, 1, "gpt-4o"));
        let (linked_prov, linked_model) = db.resolve_role_target(ModelRole::Chat).unwrap().unwrap();
        assert_eq!((linked_prov.id.as_str(), linked_model.as_str()), ("prov-legacy", "gpt-4o"));
        assert_eq!(db.role_policy(ModelRole::Chat).unwrap(), Default::default());
    }

    #[test]
    fn delete_conversations_keeps_or_cleans_related_memory_safely() {
        let db = Db::open_in_memory().unwrap();
        let group_a = db.upsert_external_conversation(ChannelKind::Qq, "group:10001", "摸鱼一班", true, "阿强").unwrap();
        let group_b = db.upsert_external_conversation(ChannelKind::Qq, "group:10002", "桌游二班", true, "小红").unwrap();
        for (conv, name, account, text) in [
            (&group_a, "阿强", "111", "今天摸鱼"),
            (&group_a, "小红", "222", "我也来"),
            (&group_b, "改名的小红", "222", "周末桌游吗"),
        ] {
            db.append_message_with_handle(&conv.id, None, "user", name, Some(account), text).unwrap();
        }
        let aqiang = db.create_person("阿强", None, "群友", "喜欢摸鱼", &[]).unwrap();
        db.link_person_identity(&aqiang.id, ChannelKind::Qq, "111", "阿强").unwrap();
        let xiaohong = db.create_person("小红", None, "群友", "喜欢桌游", &[]).unwrap();
        db.link_person_identity(&xiaohong.id, ChannelKind::Qq, "222", "小红").unwrap();

        db.create_lore("摸鱼一班", ChannelKind::Qq, "带薪拉屎", "摸鱼黑话", None, Some(&group_a.id)).unwrap();
        db.create_lore("桌游二班", ChannelKind::Qq, "开局背刺", "桌游梗", None, Some(&group_b.id)).unwrap();
        db.create_episode("周五聚餐", "摸鱼一班", ChannelKind::Qq, EpisodeStatus::Open, "定在周五晚上", Some(&group_a.id)).unwrap();
        db.create_episode("周六桌游", "桌游二班", ChannelKind::Qq, EpisodeStatus::Open, "定在周六下午", Some(&group_b.id)).unwrap();

        let temp_group = db.upsert_external_conversation(ChannelKind::Qq, "group:999", "临时对话", true, "群友").unwrap();
        let linked_lore = db.create_lore("临时对话", ChannelKind::Qq, "留存梗", "保留", None, Some(&temp_group.id)).unwrap();
        let linked_ep = db.create_episode("留存话题", "临时对话", ChannelKind::Web, EpisodeStatus::Open, "保留", Some(&temp_group.id)).unwrap();

        let res1 = db.delete_conversations(std::slice::from_ref(&temp_group.id), false).unwrap();
        assert_eq!((res1.deleted_conversations, res1.deleted_people, db.list_people().unwrap().len()), (1, 0, 2));
        let orphan_lore = db.list_lore().unwrap().into_iter().find(|i| i.id == linked_lore.id).unwrap();
        let orphan_ep = db.list_episodes().unwrap().into_iter().find(|i| i.id == linked_ep.id).unwrap();
        assert_eq!((orphan_lore.conversation_id.as_deref(), orphan_lore.source_missing), (Some(temp_group.id.as_str()), true));
        assert_eq!((orphan_ep.conversation_id.as_deref(), orphan_ep.source_missing), (Some(temp_group.id.as_str()), true));

        let preview = db.find_related_memory_ids(std::slice::from_ref(&group_a.id)).unwrap();
        let res2 = db.delete_conversations(std::slice::from_ref(&group_a.id), true).unwrap();
        assert_eq!(preview.person_ids, [aqiang.id]);
        assert_eq!((res2.deleted_conversations, res2.deleted_people, res2.deleted_lore, res2.deleted_episodes), (1, 1, 1, 1));
        assert_eq!((preview.lore_ids.len(), preview.episode_ids.len()), (1, 1));

        let people = db.list_people().unwrap();
        assert_eq!((people.len(), people[0].name.as_str()), (1, "小红"));
        let lore = db.list_lore().unwrap();
        assert_eq!(lore.len(), 2);
        assert!(lore.iter().any(|i| i.group_name == "桌游二班") && lore.iter().any(|i| i.id == linked_lore.id && i.source_missing));
        let eps = db.list_episodes().unwrap();
        assert_eq!(eps.len(), 2);
        assert!(eps.iter().any(|i| i.scope_label == "桌游二班") && eps.iter().any(|i| i.id == linked_ep.id && i.source_missing));
    }

    #[test]
    fn delete_conversations_only_nominates_proven_accounts_across_the_selection() {
        let db = Db::open_in_memory().unwrap();
        let qq = db.upsert_external_conversation(ChannelKind::Qq, "group:10001", "测试群", true, "同名").unwrap();
        let tg = db.upsert_external_conversation(ChannelKind::Telegram, "111", "测试私聊", false, "同名").unwrap();
        let tg_group = db.upsert_external_conversation(ChannelKind::Telegram, "-10001", "测试群", true, "可变账号").unwrap();
        let other = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some("other-bot"), "private:222", "同名", false, "同名").unwrap();
        let other_tg = db.upsert_external_conversation(ChannelKind::Telegram, "-10002", "保留群", true, "改名").unwrap();

        let mk = |name, nick| db.create_person(name, nick, "", "", &[]).unwrap();
        let (exclusive, same_name, alias, display_only, mentioned, event_only, unknown_link, cross_platform, mutable_handle) = (
            mk("同名", None), mk("同名", None), mk("其他人", Some("会话昵称")), mk("仅显示名相同", None),
            mk("只被提到", None), mk("无账号", None), mk("未证实的账号", None), mk("跨平台共享", None), mk("可变账号", None),
        );
        for (p, ch, handle, disp) in [
            (&exclusive, ChannelKind::Qq, "111", "同名"), (&exclusive, ChannelKind::Telegram, "111", "同名"),
            (&same_name, ChannelKind::Qq, "222", "同名"), (&alias, ChannelKind::Qq, "333", "其他人"),
            (&mentioned, ChannelKind::Qq, "444", "只被提到"), (&display_only, ChannelKind::Qq, "999", "会话昵称"),
            (&unknown_link, ChannelKind::Qq, "555", "未证实的账号"), (&unknown_link, ChannelKind::Qq, "666", "未见过的账号"),
            (&cross_platform, ChannelKind::Qq, "777", "跨平台共享"), (&cross_platform, ChannelKind::Telegram, "888", "跨平台共享"),
            (&mutable_handle, ChannelKind::Telegram, "@old_name", "可变账号"),
        ] {
            db.link_person_identity(&p.id, ch, handle, disp).unwrap();
        }
        for (c, name, handle) in [
            (&qq, "会话昵称", "111"), (&qq, "未证实的账号", "555"), (&qq, "跨平台共享", "777"),
            (&tg_group, "可变账号", "@old_name"), (&other, "同名", "222"), (&other_tg, "改名", "888"),
        ] {
            db.append_message_with_handle(&c.id, None, "user", name, Some(handle), "测试正文").unwrap();
        }
        db.append_message_with_refs(&qq.id, None, "assistant", "BeBot", "仅引用", &[MemoryRefDto { id: mentioned.id.clone(), kind: "person".into(), title: "只被提到".into(), snippet: String::new() }], &[], None).unwrap();
        for p in [&exclusive, &event_only] {
            db.append_person_memory(&p.id, "2026-01-01", "所选会话事件", None, Some(&qq.id)).unwrap();
        }

        for id in [&qq.id, &tg.id] {
            assert!(db.find_related_memory_ids(std::slice::from_ref(id)).unwrap().person_ids.is_empty());
        }
        let selection = [format!(" {} ", qq.id), tg.id, tg_group.id, qq.id, "missing".into()];
        let preview = db.find_related_memory_ids(&selection).unwrap();
        assert_eq!(preview.person_ids, std::slice::from_ref(&exclusive.id));
        let deleted = db.delete_conversations(&selection, true).unwrap();
        assert_eq!((deleted.deleted_conversations, deleted.deleted_people as usize), (3, preview.person_ids.len()));
        assert!(db.get_person(&exclusive.id).unwrap().is_none() && db.list_person_memories(&exclusive.id).unwrap().is_empty());
        for p in [same_name, alias, display_only, mentioned, event_only, unknown_link, cross_platform, mutable_handle] {
            assert!(db.get_person(&p.id).unwrap().is_some(), "{}", p.name);
        }
    }

    #[test]
    fn delete_conversations_rechecks_surviving_events_and_refs_after_preview() {
        let db = Db::open_in_memory().unwrap();
        let target = db.upsert_external_conversation(ChannelKind::Qq, "group:10001", "所选群", true, "测试").unwrap();
        let other = db.create_web_conversation(Some("保留会话")).unwrap();
        let people: Vec<String> = ["111", "222", "333", "444", "555"]
            .map(|h| {
                let p = db.create_person(h, None, "", "", &[]).unwrap();
                db.link_person_identity(&p.id, ChannelKind::Qq, h, h).unwrap();
                db.append_message_with_handle(&target.id, None, "user", h, Some(h), "测试正文").unwrap();
                p.id
            })
            .into();
        let [outside, unknown, direct_ref, event_ref, orphan] = people.as_slice() else { unreachable!() };
        let lore = db.create_lore("所选群", ChannelKind::Qq, "测试梗", "测试", None, Some(&target.id)).unwrap();
        let episode = db.create_episode("测试话题", "所选群", ChannelKind::Qq, EpisodeStatus::Open, "测试", Some(&target.id)).unwrap();
        let ids = [target.id.clone()];
        let preview = db.find_related_memory_ids(&ids).unwrap();
        assert_eq!((preview.person_ids.len(), preview.lore_ids, preview.episode_ids), (people.len(), vec![lore.id.clone()], vec![episode.id.clone()]));

        for (p, src) in [(outside, Some(other.id.as_str())), (unknown, None), (orphan, Some("missing"))] {
            db.append_person_memory(p, "2026-01-01", "应保留的事件", None, src).unwrap();
        }
        let event = db.append_person_memory(event_ref, "2026-01-01", "仍在引用的事件", None, Some(&target.id)).unwrap();
        let refs = [("person", direct_ref), ("person_event", &event.id), ("lore", &lore.id), ("episode", &episode.id)]
            .map(|(kind, id)| MemoryRefDto { id: id.clone(), kind: kind.into(), title: "引用".into(), snippet: String::new() });
        db.append_message_with_refs(&other.id, None, "assistant", "BeBot", "仍在引用", &refs, &[], None).unwrap();

        let deleted = db.delete_conversations(&ids, true).unwrap();
        assert_eq!((deleted.deleted_conversations, deleted.deleted_people, deleted.deleted_lore, deleted.deleted_episodes), (1, 0, 0, 0));
        assert!(people.iter().all(|id| db.get_person(id).unwrap().is_some()));
        assert_eq!(db.list_person_memories(event_ref).unwrap()[0].id, event.id);
        assert_eq!((db.list_lore().unwrap()[0].id.as_str(), db.list_episodes().unwrap()[0].id.as_str()), (lore.id.as_str(), episode.id.as_str()));
    }

    #[test]
    fn delete_conversations_preserves_uncertain_legacy_group_speakers() {
        let db = Db::open_in_memory().unwrap();
        let target = db.upsert_external_conversation(ChannelKind::Telegram, "111", "测试私聊", false, "测试").unwrap();
        let group = db.upsert_external_conversation(ChannelKind::Telegram, "-10001", "测试群", true, "其他昵称").unwrap();
        let person = db.create_person("测试", None, "", "", &[]).unwrap();
        db.link_person_identity(&person.id, ChannelKind::Telegram, "111", "测试").unwrap();
        db.append_message_with_handle(&group.id, None, "user", "其他昵称", Some("@alias"), "测试正文").unwrap();

        let ids = [target.id];
        assert!(db.find_related_memory_ids(&ids).unwrap().person_ids.is_empty());
        assert_eq!(db.delete_conversations(&ids, true).unwrap().deleted_people, 0);
        assert!(db.get_person(&person.id).unwrap().is_some());
    }

    #[test]
    fn multi_account_channels_gemini_provider_and_extended_policy_crud() {
        let tmp = TempDir::new("v6-test");
        let db_path = tmp.file("bebot.db");
        {
            let db = Db::open(&db_path).unwrap();
            let gemini = db.create_provider(
                "Google Gemini", ProviderProtocol::Gemini, "https://generativelanguage.googleapis.com/v1beta",
                "AIzaTestKey123456", &[model("gemini-2.5-flash"), model("imagen-3.0-generate-002")],
            ).unwrap();
            assert_eq!((gemini.protocol, gemini.model_configs.len()), (ProviderProtocol::Gemini, 2));

            let tg2 = db.create_channel(ChannelKind::Telegram, "Telegram 备用号", false, "123456:ABC-DEF", None, Some("http://127.0.0.1:7890")).unwrap();
            assert_eq!((tg2.kind, tg2.proxy_url.as_deref()), (ChannelKind::Telegram, Some("http://127.0.0.1:7890")));
            let qq2 = db.create_channel(ChannelKind::Qq, "QQ 游戏群专号", false, "", Some("secret-token"), None).unwrap();
            assert_eq!((qq2.kind, qq2.secondary_value.as_deref()), (ChannelKind::Qq, Some("secret-token")));
            assert_eq!(db.list_channels_by_kind(ChannelKind::Telegram).unwrap().len(), 2);

            db.delete_channel("ch-telegram").unwrap();
            assert_eq!(db.list_channels_by_kind(ChannelKind::Telegram).unwrap().len(), 1);

            let p = db.update_chat_policy(&UpdateChatPolicyRequest {
                channel: ChannelKind::Telegram, external_id: "-100888".into(), is_group: true,
                reply_mode: ChatReplyMode::Smart, cooldown_seconds: 90, daily_proactive_limit: 15,
                quiet_hours_start: Some("23:30".into()), quiet_hours_end: Some("07:30".into()),
                trigger_keywords: Some("咖啡, 桌游".into()), context_history_limit: Some(40),
                reply_length: Some(ChatReplyLengthPreference::Concise),
                custom_instruction: Some("在这个群里更毒舌一点".into()),
                allow_tools: Some(true), allow_image_gen: Some(false), allow_routine_tools: Some(false),
                enable_memory_digest: Some(false), allow_cross_chat_memory: Some(false),
            }).unwrap();
            assert_eq!((p.trigger_keywords.as_str(), p.context_history_limit, p.reply_length, p.custom_instruction.as_str()), ("咖啡, 桌游", 40, ChatReplyLengthPreference::Concise, "在这个群里更毒舌一点"));
            assert!(!p.allow_image_gen && !p.allow_routine_tools && !p.enable_memory_digest && !p.allow_cross_chat_memory);
        }
        let db = Db::open(&db_path).unwrap();
        let tg_list = db.list_channels_by_kind(ChannelKind::Telegram).unwrap();
        assert_eq!((tg_list.len(), tg_list[0].name.as_str()), (1, "Telegram 备用号"));
    }

    #[test]
    fn merge_people_keeps_target_and_notes_conflicts() {
        let db = Db::open_in_memory().unwrap();
        let (target, source) = seed_merge_pair(&db);
        db.append_person_memory(&target.id, "2026-12-01", "一起摸鱼", None, None).unwrap();
        db.append_person_memory(&source.id, "2026-12-02", "一起打桌游", None, None).unwrap();

        let merged = db.merge_people(&target.id, &source.id).unwrap();
        assert_eq!((merged.id.as_str(), merged.name.as_str(), merged.nickname.as_deref()), (target.id.as_str(), "阿强", Some("强哥 / 强子")));
        assert!(merged.relationship.contains("同事") && merged.summary.contains("来自「小强」") && merged.summary.contains("称呼"));
        assert!(merged.traits.iter().any(|i| i == "摸鱼") && merged.traits.iter().any(|i| i == "桌游"));
        assert_eq!(merged.identities.len(), 2);
        assert!(merged.identities.iter().any(|i| i.handle == "111") && merged.identities.iter().any(|i| i.handle == "@xiaoqiang"));
        assert!(db.get_person(&source.id).unwrap().is_none());
        let memories = db.list_person_memories(&target.id).unwrap();
        assert_eq!(memories.len(), 2);
        assert!(memories.iter().all(|m| m.person_id == target.id));
        assert!(db.merge_people(&target.id, &target.id).is_err() && db.get_person(&target.id).unwrap().is_some());
    }

    #[test]
    fn merge_people_migrates_all_event_memories_and_persists_across_restart() {
        let tmp = TempDir::new("merge");
        let db_path = tmp.file("merge.db");
        let (target_id, source_id, expected_texts) = {
            let db = Db::open(&db_path).unwrap();
            let (target, source) = seed_merge_pair(&db);
            db.link_person_identity(&source.id, ChannelKind::Web, "xiaoqiang-web", "小强").unwrap();
            for i in 1..=3 {
                db.append_person_memory(&target.id, &format!("2026-12-0{i}"), &format!("目标事件{i}"), Some("群聊"), Some("conv-a")).unwrap();
            }
            for i in 1..=5 {
                let text = if i == 1 { "目标事件1".into() } else { format!("来源事件{i}") };
                db.append_person_memory(&source.id, &format!("2026-12-1{i}"), &text, Some("私聊"), Some("conv-b")).unwrap();
            }
            let (src_before, mut all) = (db.list_person_memories(&source.id).unwrap(), db.list_person_memories(&target.id).unwrap());
            assert_eq!((src_before.len(), all.len()), (5, 3));
            all.extend(src_before);
            let merged = db.merge_people(&target.id, &source.id).unwrap();
            assert_eq!((merged.identities.len(), db.list_person_memories(&target.id).unwrap().len()), (3, 8));
            (target.id, source.id, all)
        };

        let db = Db::open(&db_path).unwrap();
        assert!(db.get_person(&source_id).unwrap().is_none());
        assert_eq!(db.get_person(&target_id).unwrap().unwrap().identities.len(), 3);
        let memories = db.list_person_memories(&target_id).unwrap();
        assert_eq!(memories.len(), 8);
        for exp in &expected_texts {
            let found = memories.iter().find(|m| m.id == exp.id).unwrap_or_else(|| panic!("missing {}", exp.id));
            assert_eq!(
                (&found.person_id, &found.event_date, &found.event_text, &found.source_label, &found.conversation_id, &found.created_at),
                (&target_id, &exp.event_date, &exp.event_text, &exp.source_label, &exp.conversation_id, &exp.created_at)
            );
        }
    }

    #[test]
    fn merge_people_rolls_back_on_midway_failure_and_missing_source() {
        let db = Db::open_in_memory().unwrap();
        let (target, source) = seed_merge_pair(&db);
        for i in 1..=3 { db.append_person_memory(&target.id, "2026-12-01", &format!("目标{i}"), None, None).unwrap(); }
        for i in 1..=2 { db.append_person_memory(&source.id, "2026-12-02", &format!("来源{i}"), None, None).unwrap(); }

        let snap = db.get_person(&target.id).unwrap().unwrap();
        assert!(db.merge_people(&target.id, "person-missing").is_err());
        let after_missing = db.get_person(&target.id).unwrap().unwrap();
        assert_eq!((&after_missing.nickname, &after_missing.summary), (&snap.nickname, &snap.summary));
        assert_eq!((db.get_person(&source.id).unwrap().unwrap().identities.len(), db.list_person_memories(&source.id).unwrap().len()), (1, 2));

        assert!(db.merge_people(&target.id, &target.id).is_err());
        assert_eq!((db.list_person_memories(&target.id).unwrap().len(), db.list_person_memories(&source.id).unwrap().len()), (3, 2));
        assert!(db.get_person(&source.id).unwrap().is_some());

        db.with_conn(|c| {
            c.execute_batch("CREATE TRIGGER fail_person_memory_move BEFORE UPDATE ON person_memories BEGIN SELECT RAISE(ABORT, 'simulated mid-merge failure'); END;")?;
            Ok(())
        }).unwrap();
        assert!(db.merge_people(&target.id, &source.id).is_err());

        let t_after = db.get_person(&target.id).unwrap().unwrap();
        assert_eq!((t_after.nickname.as_deref(), t_after.summary.as_str(), t_after.traits.as_slice(), t_after.identities.len()), (Some("强哥"), "喜欢摸鱼", &["摸鱼".to_string()][..], 1));
        assert_eq!((db.list_person_memories(&target.id).unwrap().len(), db.get_person(&source.id).unwrap().unwrap().identities.len(), db.list_person_memories(&source.id).unwrap().len()), (3, 1, 2));

        db.with_conn(|c| { c.execute_batch("DROP TRIGGER fail_person_memory_move;")?; Ok(()) }).unwrap();
        let merged = db.merge_people(&target.id, &source.id).unwrap();
        assert_eq!((merged.identities.len(), db.list_person_memories(&target.id).unwrap().len(), db.get_person(&source.id).unwrap().is_none()), (2, 5, true));
    }

    #[test]
    fn message_attachments_roundtrip_and_image_only_preview() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("图片")).unwrap();
        let att = AttachmentDto { url: "/api/media/img-test.png".into(), mime_type: "image/png".into(), filename: "photo.png".into(), size_bytes: 123 };
        let stored = db.append_message_with_attachments(&conv.id, None, "user", "你", None, "", std::slice::from_ref(&att), None).unwrap();
        assert_eq!(stored.attachments, vec![att.clone()]);
        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!((listed.len(), listed[0].attachments.as_slice()), (1, std::slice::from_ref(&att)));
        assert_eq!(db.list_conversations().unwrap().into_iter().find(|c| c.id == conv.id).unwrap().last_message_preview, "[图片]");
    }

    #[test]
    fn message_reply_quote_roundtrip_and_sender_handles() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Qq, "group:123", "测试群", true, "阿强").unwrap();
        let original = db.append_message_with_handle(&conv.id, Some("9001"), "user", "阿强", Some("10001"), "今晚打桌游吗").unwrap();
        db.append_message_with_handle(&conv.id, Some("9002"), "user", "小美", Some("10002"), "好呀").unwrap();
        let quote = MessageQuoteDto { message_id: original.id, sender_name: "阿强".into(), snippet: "今晚打桌游吗".into() };
        let reply = db.append_message_with_attachments(&conv.id, Some("9003"), "assistant", "BeBot", None, "@阿强 必须来！", &[], Some(&quote)).unwrap();
        assert_eq!(reply.reply_to.as_ref(), Some(&quote));
        db.set_message_delivery_status(&reply.id, DeliveryStatus::Sent, Some("777"), None).unwrap();

        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!((listed.len(), &listed[1].reply_to, listed[2].reply_to.as_ref()), (3, &None, Some(&quote)));
        let rec = db.get_message_record(&conv.id, &reply.id).unwrap().unwrap();
        assert_eq!((rec.external_id.as_deref(), rec.sender_name.as_str()), (Some("777"), "BeBot"));
        assert!(db.get_message_record(&conv.id, "missing").unwrap().is_none());
        assert_eq!(db.list_conversation_sender_handles(&conv.id).unwrap(), vec![("阿强".to_string(), "10001".to_string()), ("小美".to_string(), "10002".to_string())]);
    }

    #[test]
    fn assistant_messages_in_external_conversations_start_pending() {
        let db = Db::open_in_memory().unwrap();
        let web = db.create_web_conversation(Some("网页对话")).unwrap();
        let ext = db.upsert_external_conversation(ChannelKind::Telegram, "chat-1", "私聊", false, "小明").unwrap();
        assert_eq!(db.append_message(&web.id, None, "assistant", "BeBot", "网页回复").unwrap().delivery_status, None);
        assert_eq!(db.append_message(&web.id, None, "user", "你", "网页提问").unwrap().delivery_status, None);
        assert_eq!(db.append_message(&ext.id, Some("tg-1"), "user", "小明", "在吗").unwrap().delivery_status, None);
        let bot_msg = db.append_message(&ext.id, Some("tg-2"), "assistant", "BeBot", "在的").unwrap();
        assert_eq!(bot_msg.delivery_status, Some(DeliveryStatus::Pending));

        let listed = db.list_messages(&ext.id, 10).unwrap();
        assert_eq!((listed[0].delivery_status, listed[1].delivery_status, listed[1].id.as_str()), (None, Some(DeliveryStatus::Pending), bot_msg.id.as_str()));
    }

    #[test]
    fn set_message_delivery_status_writes_status_detail_and_external_id() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Qq, "group:9", "测试群", true, "阿强").unwrap();
        let msg = db.append_message(&conv.id, None, "assistant", "BeBot", "早上好").unwrap();
        assert_eq!(msg.delivery_status, Some(DeliveryStatus::Pending));

        db.set_message_delivery_status(&msg.id, DeliveryStatus::Partial, Some("plat-42"), Some("文本已送达，图片被拒绝")).unwrap();
        assert_eq!(db.list_messages(&conv.id, 10).unwrap()[0].delivery_status, Some(DeliveryStatus::Partial));
        assert_eq!(db.get_message_record(&conv.id, &msg.id).unwrap().unwrap().external_id.as_deref(), Some("plat-42"));
        assert_eq!(delivery_detail(&db, &msg.id).as_deref(), Some("文本已送达，图片被拒绝"));

        db.set_message_delivery_status(&msg.id, DeliveryStatus::Unknown, Some("  "), None).unwrap();
        assert_eq!(db.get_message_record(&conv.id, &msg.id).unwrap().unwrap().external_id.as_deref(), Some("plat-42"));
        assert_eq!(db.list_messages(&conv.id, 10).unwrap()[0].delivery_status, Some(DeliveryStatus::Unknown));
    }

    #[test]
    fn failed_delivery_rolls_the_conversation_preview_back() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Qq, "group:9", "测试群", true, "阿强").unwrap();
        let conv_meta = || {
            let c = db.get_conversation(&conv.id).unwrap().unwrap();
            (c.last_message_preview, c.updated_at)
        };

        let lonely = db.append_message(&conv.id, None, "assistant", "BeBot", "只有这一条").unwrap();
        let (prev, stamp) = conv_meta();
        assert_eq!(prev, "只有这一条");
        db.set_message_delivery_status(&lonely.id, DeliveryStatus::Failed, None, Some("平台拒绝")).unwrap();
        assert_eq!(conv_meta(), (String::new(), stamp));

        db.append_message(&conv.id, None, "user", "阿强", "今天摸鱼").unwrap();
        let failed = db.append_message(&conv.id, None, "assistant", "BeBot", "这条没送出去").unwrap();
        assert_eq!(conv_meta().0, "这条没送出去");
        db.set_message_delivery_status(&failed.id, DeliveryStatus::Failed, None, Some("平台拒绝")).unwrap();
        assert_eq!(conv_meta().0, "今天摸鱼");

        for status in [DeliveryStatus::Sent, DeliveryStatus::Partial, DeliveryStatus::Unknown] {
            let reply = db.append_message(&conv.id, None, "assistant", "BeBot", "送达状态测试").unwrap();
            db.set_message_delivery_status(&reply.id, status, None, None).unwrap();
            assert_eq!(conv_meta().0, "送达状态测试");
        }

        let img_conv = db.upsert_external_conversation(ChannelKind::Telegram, "chat-8", "私聊", false, "小明").unwrap();
        db.append_message_with_attachments(&img_conv.id, None, "user", "小明", None, "", std::slice::from_ref(&image_attachment("cat.png")), None).unwrap();
        let img_reply = db.append_message(&img_conv.id, None, "assistant", "BeBot", "没送出去的回复").unwrap();
        db.set_message_delivery_status(&img_reply.id, DeliveryStatus::Failed, None, None).unwrap();
        assert_eq!(db.get_conversation(&img_conv.id).unwrap().unwrap().last_message_preview, "[图片]");
    }

    #[test]
    fn set_message_delivery_status_rejects_an_unknown_message_id() {
        let db = Db::open_in_memory().unwrap();
        let err = db.set_message_delivery_status("msg-does-not-exist", DeliveryStatus::Sent, None, None).unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)), "got {err:?}");
    }

    #[test]
    fn delivery_history_limit_skips_failed_attempts_but_keeps_unconfirmed_and_partial() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Telegram, "chat", "测试", false, "小明").unwrap();
        let append = |role, content| db.append_message(&conv.id, None, role, "测试", content).unwrap();
        let pending = append("assistant", "待确认");
        let unknown = append("assistant", "结果未知");
        db.set_message_delivery_status(&unknown.id, DeliveryStatus::Unknown, None, None).unwrap();
        let partial = append("assistant", "部分送达");
        db.set_message_delivery_status(&partial.id, DeliveryStatus::Partial, Some("receipt"), None).unwrap();
        for _ in 0..3 {
            let f = append("assistant", "未送达");
            db.set_message_delivery_status(&f.id, DeliveryStatus::Failed, None, None).unwrap();
        }
        let current = append("user", "本轮");
        append("user", "下一轮");
        let history: Vec<_> = db.list_context_before(&conv.id, &current.id, 3).unwrap().into_iter().map(|m| m.id).collect();
        assert_eq!(history, vec![pending.id, unknown.id, partial.id]);
        assert_eq!(db.list_messages(&conv.id, 10).unwrap().len(), 8);

        let page = db.list_messages_before(&conv.id, &current.id, 2).unwrap();
        assert_eq!(page.len(), 2);
        assert!(page.iter().all(|m| m.delivery_status == Some(DeliveryStatus::Failed)));
    }

    #[test]
    fn history_pages_use_the_same_order_as_the_latest_window() {
        let db = Db::open_in_memory().unwrap();
        let (conv, other) = (db.create_web_conversation(None).unwrap(), db.create_web_conversation(None).unwrap());
        let append = |cid: &str, ts: &str| {
            let msg = db.append_message(cid, None, "user", "测试", "消息").unwrap();
            db.with_conn(|c| { c.execute("UPDATE messages SET created_at = ?1 WHERE id = ?2", params![ts, msg.id])?; Ok(()) }).unwrap();
            msg.id
        };
        let same = "2026-01-02T00:00:00Z";
        let (a, b, oldest, newest, foreign) = (
            append(&conv.id, same), append(&conv.id, same),
            append(&conv.id, "2026-01-01T00:00:00Z"), append(&conv.id, "2026-01-03T00:00:00Z"),
            append(&other.id, same),
        );
        let ids = |p: Vec<ChatMessageDto>| p.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(ids(db.list_messages(&conv.id, 2).unwrap()), vec![b.clone(), newest]);
        assert_eq!(ids(db.list_messages_before(&conv.id, &b, 2).unwrap()), vec![oldest.clone(), a]);
        assert!(db.list_messages_before(&conv.id, &oldest, 2).unwrap().is_empty());
        assert!(db.list_messages_before(&conv.id, &foreign, 2).unwrap().is_empty());
    }

    #[test]
    fn startup_reconciles_pending_external_deliveries_once_without_replacing_messages() {
        let tmp = TempDir::new("recovery");
        let path = tmp.file("delivery.db");
        let (external, web_id, pending_id, stamp) = {
            let db = Db::open(&path).unwrap();
            let ext = db.upsert_external_conversation(ChannelKind::Telegram, "chat", "测试", false, "小明").unwrap();
            let web = db.create_web_conversation(None).unwrap();
            db.append_message(&web.id, None, "assistant", "BeBot", "本地回复").unwrap();
            for st in [DeliveryStatus::Sent, DeliveryStatus::Partial, DeliveryStatus::Failed, DeliveryStatus::Unknown] {
                let m = db.append_message(&ext.id, None, "assistant", "BeBot", st.as_str()).unwrap();
                db.set_message_delivery_status(&m.id, st, None, Some("原有结果")).unwrap();
            }
            let pending = db.append_message_with_refs(&ext.id, None, "assistant", "BeBot", "未确认的回复", &[], &[ToolCallDto {
                id: "synthetic-tool".into(), tool_name: "counter".into(), summary: String::new(),
                result_snippet: "执行结果".into(), duration_label: String::new(),
            }], None).unwrap();
            let stamp = db.get_conversation(&ext.id).unwrap().unwrap().updated_at;
            (ext.id, web.id, pending.id, stamp)
        };

        let db = Db::open(&path).unwrap();
        assert_eq!((db.reconcile_pending_external_deliveries().unwrap(), db.reconcile_pending_external_deliveries().unwrap()), (1, 0));
        let msgs = db.list_messages(&external, 10).unwrap();
        assert_eq!(
            msgs.iter().map(|m| m.delivery_status).collect::<Vec<_>>(),
            vec![Some(DeliveryStatus::Sent), Some(DeliveryStatus::Partial), Some(DeliveryStatus::Failed), Some(DeliveryStatus::Unknown), Some(DeliveryStatus::Unknown)]
        );
        let recovered = msgs.last().unwrap();
        assert_eq!((recovered.id.as_str(), recovered.tool_calls[0].result_snippet.as_str()), (pending_id.as_str(), "执行结果"));
        assert_eq!(db.list_messages(&web_id, 10).unwrap()[0].delivery_status, None);
        let conv = db.get_conversation(&external).unwrap().unwrap();
        assert_eq!((conv.last_message_preview.as_str(), conv.updated_at), ("未确认的回复", stamp));
    }

    #[test]
    fn delivery_status_survives_reopening_a_file_backed_database() {
        let tmp = TempDir::new("delivery");
        let path = tmp.file("delivery.db");
        let (conv_id, msg_id) = {
            let db = Db::open(&path).unwrap();
            let conv = db.upsert_external_conversation(ChannelKind::Telegram, "chat-1", "私聊", false, "小明").unwrap();
            let msg = db.append_message(&conv.id, None, "assistant", "BeBot", "早上好").unwrap();
            db.set_message_delivery_status(&msg.id, DeliveryStatus::Failed, Some("tg-77"), Some("平台拒绝：chat not found")).unwrap();
            (conv.id, msg.id)
        };
        let db = Db::open(&path).unwrap();
        let listed = db.list_messages(&conv_id, 10).unwrap();
        assert_eq!((listed.len(), listed[0].id.as_str(), listed[0].delivery_status), (1, msg_id.as_str(), Some(DeliveryStatus::Failed)));
        assert_eq!(db.get_message_record(&conv_id, &msg_id).unwrap().unwrap().external_id.as_deref(), Some("tg-77"));
        assert_eq!(delivery_detail(&db, &msg_id).as_deref(), Some("平台拒绝：chat not found"));
        assert_eq!(db.get_conversation(&conv_id).unwrap().unwrap().last_message_preview, "");
    }

    #[test]
    fn find_message_by_external_id_scopes_by_account_and_builds_quote_snapshots() {
        let db = Db::open_in_memory().unwrap();
        let ga = db.upsert_external_conversation_for_account(ChannelKind::Telegram, Some("acct-a"), "chat-1", "群聊", true, "阿强").unwrap();
        let gb = db.upsert_external_conversation_for_account(ChannelKind::Telegram, Some("acct-b"), "chat-1", "群聊", true, "小美").unwrap();
        db.append_message_with_handle(&ga.id, Some("9001"), "user", "阿强", Some("10001"), "今晚打桌游吗").unwrap();
        db.append_message_with_handle(&gb.id, Some("9001"), "user", "小美", Some("10002"), "明晚开黑").unwrap();

        let fa = db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9001").unwrap().unwrap();
        assert_eq!((fa.sender_name.as_str(), fa.is_assistant()), ("阿强", false));
        let fb = db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-b"), "chat-1", "9001").unwrap().unwrap();
        assert_eq!(fb.sender_name, "小美");

        for (ch, acct, chat, mid) in [
            (ChannelKind::Telegram, Some("acct-c"), "chat-1", "9001"),
            (ChannelKind::Telegram, Some("acct-a"), "chat-2", "9001"),
            (ChannelKind::Qq, Some("acct-a"), "chat-1", "9001"),
            (ChannelKind::Telegram, Some("acct-a"), "chat-1", "  "),
        ] {
            assert!(db.find_message_by_external_id(ch, acct, chat, mid).unwrap().is_none());
        }

        db.append_message_with_handle(&ga.id, Some("9002"), "assistant", "BeBot", None, "必须来！").unwrap();
        let bot = db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9002").unwrap().unwrap();
        assert!(bot.is_assistant());
        let snap = bot.quote_snapshot();
        assert_eq!((snap.message_id.as_str(), snap.sender_name.as_str(), snap.snippet.as_str()), (bot.message_id.as_str(), "BeBot", "必须来！"));

        db.append_message_with_attachments(&ga.id, Some("9003"), "user", "阿强", Some("10001"), "", std::slice::from_ref(&image_attachment("dog.png")), None).unwrap();
        assert_eq!(db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9003").unwrap().unwrap().quote_snapshot().snippet, "[图片]");

        db.append_message(&ga.id, Some("9004"), "user", "阿强", &"话".repeat(80)).unwrap();
        assert_eq!(db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9004").unwrap().unwrap().quote_snapshot().snippet, format!("{}…", "话".repeat(60)));
    }

    #[test]
    fn migration_0011_backfills_sequence_and_resolves_legacy_cursor() {
        let tmp = TempDir::new("mig11");
        let path = tmp.file("old.db");
        seed_legacy_db(&path, 10, "2026-12-18T00:00:00+00:00", |conn| {
            conn.execute_batch(
                "INSERT INTO conversations
                 (id, channel, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at, last_digest_at, last_digest_msg_created_at)
                 VALUES ('conv-old', 'web', NULL, '旧会话', 0, '[]', '', '2026-12-18T10:00:00+00:00', '2026-12-18T10:00:02+00:00', NULL, '2026-12-18T10:00:01+00:00');
                 INSERT INTO messages (id, conversation_id, sender_role, sender_name, content, created_at) VALUES
                 ('m1', 'conv-old', 'user', '你', '第一条', '2026-12-18T10:00:00+00:00'),
                 ('m2', 'conv-old', 'user', '你', '第二条', '2026-12-18T10:00:01+00:00'),
                 ('m3', 'conv-old', 'user', '你', '第三条', '2026-12-18T10:00:01+00:00');",
            ).unwrap();
        });
        let db = Db::open(&path).unwrap();
        let seqs = || db.list_messages_for_digest("conv-old", 0, 10).unwrap().into_iter().map(|r| r.seq).collect::<Vec<_>>();
        assert_eq!(seqs(), vec![1, 2, 3]);
        let cursor = db.get_conversation_digest_cursor("conv-old").unwrap().unwrap();
        assert_eq!((cursor.last_msg_seq, db.count_pending_user_messages("conv-old", cursor.last_msg_seq).unwrap()), (3, 0));

        db.append_message("conv-old", None, "user", "你", "第四条").unwrap();
        assert_eq!((seqs(), db.count_pending_user_messages("conv-old", 3).unwrap()), (vec![1, 2, 3, 4], 1));
    }

    #[test]
    fn two_accounts_of_one_kind_keep_independent_conversations_for_the_same_group() {
        let db = Db::open_in_memory().unwrap();
        let first = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some("ch-qq"), "group:10001", "摸鱼一班", true, "阿强").unwrap();
        let second = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some("ch-qq-2"), "group:10001", "摸鱼一班", true, "阿强").unwrap();
        assert_ne!(first.id, second.id);
        assert_eq!((first.channel_account_id.as_deref(), second.channel_account_id.as_deref()), (Some("ch-qq"), Some("ch-qq-2")));

        db.append_message(&first.id, None, "user", "阿强", "主号收到的消息").unwrap();
        db.append_message(&second.id, None, "user", "阿强", "备用号收到的消息").unwrap();
        db.append_message(&second.id, None, "user", "小红", "只在备用号说话").unwrap();
        assert_eq!((db.list_messages(&first.id, 10).unwrap().len(), db.list_messages(&second.id, 10).unwrap().len()), (1, 2));

        let again = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some("ch-qq"), "group:10001", "摸鱼一班（改名）", true, "小美").unwrap();
        assert_eq!((again.id.as_str(), again.title.as_str()), (first.id.as_str(), "摸鱼一班（改名）"));
        assert!(again.participants.contains(&"小美".to_string()));
        let other = db.get_conversation(&second.id).unwrap().unwrap();
        assert_eq!(other.title, "摸鱼一班");
        assert!(!other.participants.contains(&"小美".to_string()) && db.list_conversations().unwrap().len() == 3);
    }

    #[test]
    fn unowned_legacy_conversation_is_neither_adopted_nor_duplicated() {
        let db = Db::open_in_memory().unwrap();
        let legacy = db.upsert_external_conversation(ChannelKind::Telegram, "-100555", "旧群", true, "阿强").unwrap();
        assert!(legacy.channel_account_id.is_none());
        db.append_message(&legacy.id, None, "user", "阿强", "旧历史").unwrap();

        let owned = db.upsert_external_conversation_for_account(ChannelKind::Telegram, Some("ch-tg"), "-100555", "旧群", true, "阿强").unwrap();
        assert_ne!(owned.id, legacy.id);
        assert_eq!(owned.channel_account_id.as_deref(), Some("ch-tg"));
        assert!(db.get_conversation(&legacy.id).unwrap().unwrap().channel_account_id.is_none());
        assert_eq!((db.list_messages(&legacy.id, 10).unwrap().len(), db.list_messages(&owned.id, 10).unwrap().len()), (1, 0));
    }

    #[tokio::test]
    async fn concurrent_inbound_for_one_identity_creates_a_single_conversation() {
        let db = Db::open_in_memory().unwrap();
        let tasks: Vec<_> = (0..8)
            .map(|i| {
                let db = db.clone();
                tokio::spawn(async move {
                    db.upsert_external_conversation_for_account(ChannelKind::Qq, Some("ch-qq"), "group:888", "并发群", true, &format!("用户{i}"))
                })
            })
            .collect();
        let mut ids = Vec::new();
        for task in tasks { ids.push(task.await.unwrap().unwrap().id); }
        assert!(ids.windows(2).all(|p| p[0] == p[1]), "{ids:?}");

        let rows: Vec<_> = db.list_conversations().unwrap().into_iter()
            .filter(|c| c.channel == ChannelKind::Qq && c.external_id.as_deref() == Some("group:888"))
            .collect();
        assert_eq!((rows.len(), rows[0].channel_account_id.as_deref(), rows[0].participants.len()), (1, Some("ch-qq"), 9));
    }

    #[test]
    fn disabling_one_account_leaves_the_other_account_conversation_untouched() {
        let db = Db::open_in_memory().unwrap();
        let main = db.create_channel(ChannelKind::Qq, "QQ 主号", true, "", None, None).unwrap();
        let backup = db.create_channel(ChannelKind::Qq, "QQ 备用号", true, "", None, None).unwrap();
        let main_conv = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some(&main.id), "group:42", "桌游群", true, "阿强").unwrap();
        let backup_conv = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some(&backup.id), "group:42", "桌游群", true, "阿强").unwrap();
        db.append_message(&main_conv.id, None, "user", "阿强", "主号历史").unwrap();
        db.append_message(&backup_conv.id, None, "user", "阿强", "备用号历史").unwrap();

        db.update_channel(&main.id, None, Some(false), None, None, false, None, None).unwrap();
        assert!(!db.get_channel(&main.id).unwrap().unwrap().enabled);

        let again = db.upsert_external_conversation_for_account(ChannelKind::Qq, Some(&backup.id), "group:42", "桌游群", true, "小红").unwrap();
        assert_eq!(again.id, backup_conv.id);
        db.append_message(&backup_conv.id, None, "user", "小红", "备用号新消息").unwrap();
        assert_eq!(db.list_messages(&backup_conv.id, 10).unwrap().len(), 2);

        let stopped = db.get_conversation(&main_conv.id).unwrap().unwrap();
        assert_eq!((stopped.channel_account_id.as_deref(), db.list_messages(&main_conv.id, 10).unwrap().len()), (Some(main.id.as_str()), 1));
    }

    #[test]
    fn migration_0012_preserves_legacy_data_and_enforces_account_identity() {
        let tmp = TempDir::new("mig12");
        let path = tmp.file("legacy.db");
        let ts = "2026-12-18T10:00:00+00:00";
        seed_legacy_db(&path, 11, ts, |conn| {
            conn.execute_batch(&format!(
                r#"
                INSERT INTO channels (id, kind, name, enabled, status, account_label, summary, secret_or_endpoint, secondary_label, secondary_value, proxy_url, last_error, updated_at) VALUES
                    ('ch-tg-a', 'telegram', 'TG A', 1, 'connected', 'a', '', '1:AAA', NULL, '', NULL, NULL, '{ts}'),
                    ('ch-tg-b', 'telegram', 'TG B', 1, 'connected', 'b', '', '2:BBB', NULL, '', NULL, NULL, '{ts}');
                INSERT INTO conversations (id, channel, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at, channel_account_id, last_digest_at, last_digest_msg_created_at, last_digest_msg_seq) VALUES
                    ('conv-web', 'web', 'conv-web', '网页私聊', 0, '["你","BeBot"]', '', '{ts}', '{ts}', 'ch-web', NULL, NULL, NULL),
                    ('conv-legacy', 'telegram', '-100777', '旧群', 1, '["阿强","BeBot"]', '', '{ts}', '{ts}', NULL, '{ts}', '{ts}', 2),
                    ('conv-owned', 'telegram', '-100778', '旧群', 1, '["小红","BeBot"]', '', '{ts}', '{ts}', 'ch-tg-a', NULL, NULL, NULL);
                INSERT INTO messages (id, conversation_id, external_id, sender_role, sender_name, content, memory_refs_json, tool_calls_json, created_at, sender_handle, attachments_json, reply_to_json, seq) VALUES
                    ('m1', 'conv-legacy', 'e1', 'user', '阿强', '第一条', '[]', '[]', '{ts}', '10001', '[]', NULL, 1),
                    ('m2', 'conv-legacy', 'e2', 'assistant', 'BeBot', '回复', '[]', '[]', '{ts}', NULL, '[]', '{{"messageId":"m1","senderName":"阿强","snippet":"第一条"}}', 2),
                    ('m3', 'conv-owned', 'e3', 'user', '小红', '另一账号', '[]', '[]', '{ts}', '10002', '[]', NULL, 3);
                INSERT INTO chat_policies (channel, external_id, is_group, reply_mode, cooldown_seconds, daily_proactive_limit, quiet_hours_start, quiet_hours_end, updated_at) VALUES
                    ('telegram', '-100777', 1, 'smart', 30, 5, NULL, NULL, '{ts}');
                INSERT INTO routines (id, name, conversation_id, schedule_kind, schedule_spec, prompt, enabled, created_at, updated_at) VALUES
                    ('rt-1', '早安', 'conv-legacy', 'daily', '08:00', '说早安', 1, '{ts}', '{ts}');
                INSERT INTO people (id, name, nickname, relationship, summary, traits_json, last_seen_at, created_at, updated_at) VALUES
                    ('p1', '阿强', NULL, '常驻群友', '', '[]', '{ts}', '{ts}', '{ts}');
                INSERT INTO episodes (id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id) VALUES
                    ('ep-1', '话题', '旧群', 'telegram', 'open', '', '{ts}', '{ts}', 'conv-legacy');
                INSERT INTO group_lore (id, group_name, channel, phrase, meaning, origin, created_at, updated_at, conversation_id) VALUES
                    ('lore-1', '梗', 'telegram', '摸鱼', '上班摸鱼', NULL, '{ts}', '{ts}', 'conv-legacy');
                INSERT INTO person_memories (id, person_id, event_date, event_text, source_label, conversation_id, created_at) VALUES
                    ('pm-1', 'p1', '2026-12-18', '在旧群说话', '旧群', 'conv-legacy', '{ts}');
                "#
            )).unwrap();
        });

        let db = Db::open(&path).unwrap();
        let count = |sql: &str| -> i64 { db.with_conn(|c| Ok(c.query_row(sql, [], |r| r.get(0))?)).unwrap() };
        for (sql, exp) in [
            ("SELECT COUNT(*) FROM conversations", 3),
            ("SELECT COUNT(*) FROM messages", 3),
            ("SELECT COUNT(*) FROM routines WHERE conversation_id = 'conv-legacy'", 1),
            ("SELECT COUNT(*) FROM episodes WHERE conversation_id = 'conv-legacy'", 1),
            ("SELECT COUNT(*) FROM group_lore WHERE conversation_id = 'conv-legacy'", 1),
            ("SELECT COUNT(*) FROM person_memories WHERE conversation_id = 'conv-legacy'", 1),
            ("SELECT COUNT(*) FROM chat_policies WHERE external_id = '-100777'", 1),
            ("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND tbl_name = 'conversations' AND name LIKE 'sqlite_autoindex%'", 1),
            ("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_conversations_external_identity'", 1),
            ("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_conversations_updated'", 1),
        ] {
            assert_eq!(count(sql), exp, "{sql}");
        }

        let legacy = db.get_conversation("conv-legacy").unwrap().unwrap();
        assert_eq!((legacy.channel_account_id, legacy.title.as_str()), (None, "旧群"));
        let legacy_msgs = db.list_messages("conv-legacy", 10).unwrap();
        assert_eq!(legacy_msgs.len(), 2);
        let reply = legacy_msgs.iter().find(|m| m.id == "m2").and_then(|m| m.reply_to.clone()).unwrap();
        assert_eq!((reply.message_id.as_str(), reply.sender_name.as_str()), ("m1", "阿强"));
        assert_eq!(db.get_conversation_digest_cursor("conv-legacy").unwrap().unwrap().last_msg_seq, 2);
        assert_eq!(db.get_conversation("conv-owned").unwrap().unwrap().channel_account_id.as_deref(), Some("ch-tg-a"));
        assert_eq!(db.get_conversation("conv-web").unwrap().unwrap().channel_account_id.as_deref(), Some("ch-web"));

        assert_eq!(count("SELECT COUNT(*) FROM pragma_foreign_key_check"), 0);
        assert_eq!(db.with_conn(|c| Ok(c.query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?)).unwrap(), "ok");

        let upsert = |acct, ext| db.upsert_external_conversation_for_account(ChannelKind::Telegram, acct, ext, "旧群", true, "阿强").unwrap();
        assert_eq!(upsert(None, "-100777").id, "conv-legacy");
        let acct_a = upsert(Some("ch-tg-a"), "-100777");
        assert_ne!(acct_a.id, "conv-legacy");
        let acct_b = upsert(Some("ch-tg-b"), "-100777");
        assert_ne!(acct_b.id, acct_a.id);
        assert_eq!(acct_b.channel_account_id.as_deref(), Some("ch-tg-b"));
        assert_eq!(upsert(Some("ch-tg-a"), "-100778").id, "conv-owned");
        assert_eq!(db.list_conversations().unwrap().len(), 5);

        let dup = |acct: Option<&str>| db.with_conn(|c| Ok(c.execute(
            "INSERT INTO conversations (id, channel, channel_account_id, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at)
             VALUES (?1, 'telegram', ?2, '-100777', '重复', 1, '[]', '', ?3, ?3)",
            params![format!("conv-dup-{}", Uuid::new_v4().simple()), acct, ts],
        )?));
        assert!(dup(Some("ch-tg-b")).is_err() && dup(None).is_err() && dup(Some("ch-tg-c")).is_ok());
        assert_ne!(db.create_web_conversation(Some("网页 1")).unwrap().id, db.create_web_conversation(Some("网页 2")).unwrap().id);
    }

    #[test]
    fn model_ids_stay_unique_within_a_provider() {
        let db = Db::open_in_memory().unwrap();
        let err = add_openai(&db, "Dup", &[model("gpt-4.1-mini"), model(" gpt-4.1-mini ")]).unwrap_err();
        assert!(err.to_string().contains("模型 ID 重复：gpt-4.1-mini"), "{err}");
        assert!(db.list_providers().unwrap().is_empty());

        let created = add_openai(&db, "Main", &[model("gpt-4.1-mini")]).unwrap();
        let err = edit_openai(&db, &created.id, "Main", &[model("gpt-4.1-mini"), model("gpt-4.1-mini")]).unwrap_err();
        assert!(err.to_string().contains("模型 ID 重复：gpt-4.1-mini"), "{err}");
        assert_eq!(db.get_provider(&created.id).unwrap().unwrap().models, vec!["gpt-4.1-mini"]);
    }

    #[test]
    fn provider_edit_rebinds_an_unambiguous_rename_and_clears_an_ambiguous_one() {
        let db = Db::open_in_memory().unwrap();
        let old_other = named_model("gpt-4.1-nano", "GPT-4.1 Nano");
        let provider = add_openai(&db, "Main", &[named_model("gpt-4.1-mini", "GPT-4.1 Mini"), old_other.clone()]).unwrap();
        assert_eq!(chat_role(&db).model.as_deref(), Some("gpt-4.1-mini"));

        edit_openai(&db, &provider.id, "Main", &[named_model("gpt-4.1-mini-2026", "GPT-4.1 Mini"), old_other]).unwrap();
        let role = chat_role(&db);
        assert_eq!((role.provider_id.as_deref(), role.model.as_deref()), (Some(provider.id.as_str()), Some("gpt-4.1-mini-2026")));
        let (rp, rm) = db.resolve_role_target(ModelRole::Chat).unwrap().unwrap();
        assert_eq!((rp.id.as_str(), rm.as_str()), (provider.id.as_str(), "gpt-4.1-mini-2026"));

        edit_openai(&db, &provider.id, "Main", &[named_model("gpt-4.1-mini-a", "GPT-4.1 Mini"), named_model("gpt-4.1-mini-b", "GPT-4.1 Mini")]).unwrap();
        let role = chat_role(&db);
        assert_eq!((role.provider_id, role.model), (None, None));
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_none());
    }

    #[test]
    fn rename_clears_roles_when_the_new_model_cannot_be_bound() {
        for incompatible in [false, true] {
            let db = Db::open_in_memory().unwrap();
            let original = named_model("old-model", "Renamed model");
            let provider = add_openai(&db, "Main", std::slice::from_ref(&original)).unwrap();
            assert_eq!(chat_role(&db).model.as_deref(), Some("old-model"));
            let mut renamed = original;
            renamed.id = "new-model".into();
            if incompatible {
                renamed.category = ModelCategory::Image;
                renamed.output_modalities = vec![OutputModality::Image];
            } else {
                renamed.enabled = false;
            }
            edit_openai(&db, &provider.id, "Main", &[renamed]).unwrap();
            let role = chat_role(&db);
            assert_eq!((role.provider_id, role.model), (None, None));
            assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_none());
        }
    }

    #[test]
    fn role_binding_is_cleared_when_the_only_matching_display_name_is_a_known_id() {
        let db = Db::open_in_memory().unwrap();
        let second = named_model("model-b", "同名模型");
        let provider = add_openai(&db, "Main", &[named_model("model-a", "同名模型"), second.clone()]).unwrap();
        assert_eq!(chat_role(&db).model.as_deref(), Some("model-a"));
        edit_openai(&db, &provider.id, "Main", &[second]).unwrap();
        let role = chat_role(&db);
        assert_eq!((role.provider_id, role.model), (None, None));
    }

    #[test]
    fn disabled_bound_model_reports_an_error_and_re_enabling_restores_it() {
        let db = Db::open_in_memory().unwrap();
        let enabled = model("gpt-4.1-mini");
        let provider = add_openai(&db, "Main", std::slice::from_ref(&enabled)).unwrap();
        assert_eq!(db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1, "gpt-4.1-mini");

        edit_openai(&db, &provider.id, "Main", &[disabled_model("gpt-4.1-mini")]).unwrap();
        assert_eq!(chat_role(&db).model.as_deref(), Some("gpt-4.1-mini"));
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap_err().to_string().contains("已被禁用"));

        edit_openai(&db, &provider.id, "Main", &[enabled]).unwrap();
        assert_eq!(db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1, "gpt-4.1-mini");
    }

    #[test]
    fn provider_with_no_enabled_chat_model_does_not_auto_assign_chat() {
        let db = Db::open_in_memory().unwrap();
        let image = model("imagen-3.0-generate-002");
        assert_eq!(image.category, ModelCategory::Image);
        db.create_provider("Main", ProviderProtocol::Gemini, "https://generativelanguage.googleapis.com/v1beta", "AIza-test", &[disabled_model("gpt-4.1-mini"), image]).unwrap();
        let role = chat_role(&db);
        assert_eq!((role.provider_id, role.model), (None, None));
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_none());
    }

    #[test]
    fn role_binding_validates_provider_model_state_and_capability() {
        let db = Db::open_in_memory().unwrap();
        let image_cfg = model("imagen-3.0-generate-002");
        let provider = add_openai(&db, "Main", &[model("gpt-4.1-mini"), image_cfg.clone(), disabled_model("gpt-4.1-nano")]).unwrap();
        let pid = provider.id.as_str();

        for (role, p, m, expected_err) in [
            (ModelRole::Chat, Some("prov-missing"), Some("gpt-4.1-mini"), "未找到该模型提供商"),
            (ModelRole::Chat, Some(pid), Some("gpt-404"), "不存在模型：gpt-404"),
            (ModelRole::Chat, Some(pid), Some("gpt-4.1-nano"), "已禁用"),
            (ModelRole::Chat, Some(pid), Some("imagen-3.0-generate-002"), "能力不适用于"),
            (ModelRole::Image, Some(pid), Some("gpt-4.1-mini"), "能力不适用于"),
            (ModelRole::Chat, Some(pid), None, "缺少模型"),
            (ModelRole::Chat, None, Some("gpt-4.1-mini"), "缺少提供商"),
        ] {
            let err = db.update_model_role(role, p, m).unwrap_err();
            assert!(err.to_string().contains(expected_err), "expected {expected_err}, got {err}");
        }
        assert_eq!(chat_role(&db).model.as_deref(), Some("gpt-4.1-mini"));

        db.update_model_role(ModelRole::Memory, Some(pid), Some("gpt-4.1-mini")).unwrap();
        db.update_model_role(ModelRole::Image, Some(pid), Some(&image_cfg.id)).unwrap();
        assert_eq!(db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1, "gpt-4.1-mini");
        assert_eq!(db.resolve_role_target(ModelRole::Memory).unwrap().unwrap().1, "gpt-4.1-mini");
        assert_eq!(db.resolve_role_target(ModelRole::Image).unwrap().unwrap().1, image_cfg.id);

        db.update_model_role(ModelRole::Image, None, None).unwrap();
        assert_eq!(role_of(&db, ModelRole::Image).provider_id, None);
        assert!(db.resolve_role_target(ModelRole::Image).unwrap().is_none());
    }

    #[test]
    fn memory_role_falls_back_only_when_truly_unconfigured() {
        let db = Db::open_in_memory().unwrap();
        let chat_cfg = model("gpt-4.1-mini");
        let provider = add_openai(&db, "Main", &[chat_cfg.clone(), model("gpt-4.1-nano")]).unwrap();

        let memory = role_of(&db, ModelRole::Memory);
        assert_eq!((memory.provider_id, memory.model), (None, None));
        assert!(db.resolve_role_target(ModelRole::Memory).unwrap().is_none());

        db.update_model_role(ModelRole::Memory, Some(&provider.id), Some("gpt-4.1-nano")).unwrap();
        assert_eq!(db.resolve_role_target(ModelRole::Memory).unwrap().unwrap().1, "gpt-4.1-nano");

        edit_openai(&db, &provider.id, "Main", &[chat_cfg, disabled_model("gpt-4.1-nano")]).unwrap();
        assert!(db.resolve_role_target(ModelRole::Memory).unwrap_err().to_string().contains("已被禁用"));
        assert_eq!(db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1, "gpt-4.1-mini");
    }

    #[test]
    fn deleting_a_provider_clears_the_roles_bound_to_it() {
        let db = Db::open_in_memory().unwrap();
        let provider = add_openai(&db, "Main", &[model("gpt-4.1-mini")]).unwrap();
        db.update_model_role(ModelRole::Memory, Some(&provider.id), Some("gpt-4.1-mini")).unwrap();
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_some() && db.resolve_role_target(ModelRole::Memory).unwrap().is_some());

        db.delete_provider(&provider.id).unwrap();
        for role in db.list_model_roles().unwrap() {
            assert_eq!((role.provider_id, role.model), (None, None), "{}", role.role.as_str());
        }
        for r in [ModelRole::Chat, ModelRole::Memory, ModelRole::Image] {
            assert!(db.resolve_role_target(r).unwrap().is_none());
        }
    }

    // ── P2-07: single-row reads ─────────────────────────────────────────────

    #[test]
    fn get_lore_and_get_episode_return_the_same_dto_as_the_list() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Telegram, "-101", "单行读取", true, "群友").unwrap();
        let lore = db.create_lore("群聊", ChannelKind::Telegram, "梗", "含义", Some("来源"), Some(&conv.id)).unwrap();
        let ep = db.create_episode("话题", "范围", ChannelKind::Telegram, EpisodeStatus::Open, "摘要", Some(&conv.id)).unwrap();

        let ll = db.list_lore().unwrap().into_iter().find(|l| l.id == lore.id).unwrap();
        let fl = db.get_lore(&lore.id).unwrap().unwrap();
        assert_eq!(
            (fl.id, fl.group_name, fl.channel, fl.conversation_id, fl.source_missing, fl.phrase, fl.meaning, fl.origin, fl.updated_at),
            (ll.id, ll.group_name, ll.channel, ll.conversation_id, ll.source_missing, ll.phrase, ll.meaning, ll.origin, ll.updated_at)
        );
        let le = db.list_episodes().unwrap().into_iter().find(|e| e.id == ep.id).unwrap();
        let fe = db.get_episode(&ep.id).unwrap().unwrap();
        assert_eq!(
            (fe.id, fe.title, fe.status, fe.conversation_id, fe.source_missing, fe.summary),
            (le.id, le.title, le.status, le.conversation_id, le.source_missing, le.summary)
        );
        assert!(db.get_lore("missing").unwrap().is_none() && db.get_episode("missing").unwrap().is_none());

        db.delete_conversations(std::slice::from_ref(&conv.id), false).unwrap();
        assert!(db.get_lore(&lore.id).unwrap().unwrap().source_missing && db.get_episode(&ep.id).unwrap().unwrap().source_missing);
    }

    #[test]
    fn get_person_matches_the_list_entry_including_identity_order() {
        let db = Db::open_in_memory().unwrap();
        let person = db.create_person("单行人物", Some("别名"), "常驻群友", "简介", &["标签".into()]).unwrap();
        db.link_person_identity(&person.id, ChannelKind::Telegram, "tg-one", "一").unwrap();
        db.link_person_identity(&person.id, ChannelKind::Qq, "qq-one", "二").unwrap();
        db.create_person("别人", None, "常驻群友", "", &[]).unwrap();

        let l = db.list_people().unwrap().into_iter().find(|p| p.id == person.id).unwrap();
        let f = db.get_person(&person.id).unwrap().unwrap();
        assert_eq!(
            (f.id, f.name, f.nickname, f.relationship, f.summary, f.traits, f.last_seen_at),
            (l.id, l.name, l.nickname, l.relationship, l.summary, l.traits, l.last_seen_at)
        );
        assert_eq!(f.identities.len(), l.identities.len());
        for (a, b) in f.identities.iter().zip(l.identities.iter()) {
            assert_eq!((&a.id, a.channel, &a.handle, &a.display_name), (&b.id, b.channel, &b.handle, &b.display_name));
        }
        assert!(db.get_person("missing").unwrap().is_none());
    }

    #[test]
    fn digest_upserts_only_touch_their_own_conversation() {
        let db = Db::open_in_memory().unwrap();
        let conv_a = db.upsert_external_conversation(ChannelKind::Telegram, "group-a", "桌游群", true, "甲").unwrap();
        let conv_b = db.upsert_external_conversation(ChannelKind::Telegram, "group-b", "桌游群", true, "乙").unwrap();
        let lore_a = db.create_lore("桌游群", ChannelKind::Telegram, "同一个梗", "A 的含义", Some("A 来源"), Some(&conv_a.id)).unwrap();
        let lore_b = db.create_lore("桌游群", ChannelKind::Telegram, "同一个梗", "B 的含义", Some("B 来源"), Some(&conv_b.id)).unwrap();
        let ep_a = db.create_episode("同一个话题", "范围", ChannelKind::Telegram, EpisodeStatus::Open, "A 摘要", Some(&conv_a.id)).unwrap();
        let ep_b = db.create_episode("同一个话题", "范围", ChannelKind::Telegram, EpisodeStatus::Open, "B 摘要", Some(&conv_b.id)).unwrap();

        let updated = db.upsert_lore_from_digest("桌游群", ChannelKind::Telegram, "同一个梗", "B 新含义", None, &conv_b.id).unwrap();
        assert_eq!((updated.id.as_str(), updated.origin.as_deref(), db.list_lore().unwrap().len()), (lore_b.id.as_str(), Some("B 来源"), 2));
        assert_eq!(db.get_lore(&lore_a.id).unwrap().unwrap().meaning, "A 的含义");

        let renamed = db.upsert_external_conversation(ChannelKind::Telegram, "group-b", "新版桌游群", true, "乙").unwrap();
        assert_eq!(renamed.id, conv_b.id);
        let deduped = db.upsert_lore_from_digest(&conv_b.title, ChannelKind::Telegram, "  同一个梗  ", "B 新含义", None, &renamed.id).unwrap();
        assert_eq!((deduped.id.as_str(), deduped.origin.as_deref()), (lore_b.id.as_str(), Some("B 来源")));
        let stored = db.get_lore(&lore_b.id).unwrap().unwrap();
        assert_eq!((stored.group_name.as_str(), stored.meaning.as_str(), db.list_lore().unwrap().len()), (renamed.title.as_str(), "B 新含义", 2));

        let created = db.upsert_lore_from_digest(&renamed.title, ChannelKind::Telegram, "全新的梗", "新含义", None, &conv_b.id).unwrap();
        assert!(created.id != lore_a.id && created.id != lore_b.id && db.list_lore().unwrap().len() == 3);

        let updated_ep = db.upsert_episode_from_digest("同一个话题", "范围", ChannelKind::Telegram, EpisodeStatus::Resolved, "B 新摘要", &conv_b.id).unwrap();
        assert_eq!((updated_ep.id.as_str(), updated_ep.status, db.list_episodes().unwrap().len()), (ep_b.id.as_str(), EpisodeStatus::Resolved, 2));
        let untouched = db.get_episode(&ep_a.id).unwrap().unwrap();
        assert_eq!((untouched.summary.as_str(), untouched.status), ("A 摘要", EpisodeStatus::Open));

        let created_ep = db.upsert_episode_from_digest("另一个话题", "范围", ChannelKind::Telegram, EpisodeStatus::Open, "新摘要", &conv_b.id).unwrap();
        assert!(created_ep.id != ep_a.id && created_ep.id != ep_b.id && db.list_episodes().unwrap().len() == 3);
    }

    #[test]
    fn append_person_memory_returns_the_row_it_wrote() {
        let db = Db::open_in_memory().unwrap();
        let person = db.create_person("记忆人物", None, "常驻群友", "", &[]).unwrap();
        let created = db.append_person_memory(&person.id, "2026-03-04", "  记住这件事  ", Some(" 手动 "), None).unwrap();
        assert_eq!((created.person_id.as_str(), created.event_date.as_str(), created.event_text.as_str(), created.source_label.as_deref(), &created.conversation_id), (person.id.as_str(), "2026-03-04", "记住这件事", Some("手动"), &None));

        let stored = db.list_person_memories(&person.id).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!((&stored[0].id, &stored[0].event_text, &stored[0].source_label, &stored[0].created_at), (&created.id, &created.event_text, &created.source_label, &created.created_at));

        let bare = db.append_person_memory(&person.id, "", "第二个事件", Some("   "), Some("")).unwrap();
        assert_eq!((bare.source_label, bare.conversation_id, db.list_person_memories(&person.id).unwrap().len()), (None, None, 2));
        assert!(matches!(db.append_person_memory("missing-person", "2026-03-04", "事件", None, None).unwrap_err(), AppError::NotFound(_)));
        assert!(matches!(db.append_person_memory(&person.id, "2026-03-04", "   ", None, None).unwrap_err(), AppError::BadRequest(_)));
    }

    #[test]
    fn person_memory_edit_and_delete_require_the_owning_person() {
        let db = Db::open_in_memory().unwrap();
        let owner = db.create_person("记忆主人", None, "常驻群友", "", &[]).unwrap();
        let other = db.create_person("另一个人", None, "常驻群友", "", &[]).unwrap();
        let first = db.append_person_memory(&owner.id, "2026-03-01", "一起熬夜", None, None).unwrap();
        let second = db.append_person_memory(&owner.id, "2026-03-20", "换了个键盘", None, None).unwrap();

        assert!(matches!(db.update_person_memory(&other.id, &first.id, "2026-03-09", "被改掉").unwrap_err(), AppError::NotFound(_)));
        assert!(matches!(db.delete_person_memory(&other.id, &first.id).unwrap_err(), AppError::NotFound(_)));
        assert_eq!(db.list_person_memories(&owner.id).unwrap().len(), 2);

        let moved = db.update_person_memory(&owner.id, &second.id, "2026-02-01", "  换成静音键盘  ").unwrap();
        assert_eq!((moved.event_date.as_str(), moved.event_text.as_str(), moved.created_at), ("2026-02-01", "换成静音键盘", second.created_at));
        assert_eq!(db.list_person_memories(&owner.id).unwrap().into_iter().map(|e| e.id).collect::<Vec<_>>(), vec![second.id, first.id.clone()]);
        assert!(matches!(db.update_person_memory(&owner.id, &first.id, "2026-03-01", "  ").unwrap_err(), AppError::BadRequest(_)));

        assert!(db.list_recent_person_memories(&owner.id, 10).unwrap().iter().any(|e| e.id == first.id));
        db.delete_person_memory(&owner.id, &first.id).unwrap();
        assert!(!db.list_recent_person_memories(&owner.id, 10).unwrap().iter().any(|e| e.id == first.id));
        assert_eq!(db.list_person_memories(&owner.id).unwrap().len(), 1);
        assert!(matches!(db.delete_person_memory(&owner.id, &first.id).unwrap_err(), AppError::NotFound(_)));
    }

    #[test]
    fn digest_person_upsert_requires_identity_to_update_name_or_nickname_matches() {
        let db = Db::open_in_memory().unwrap();
        let by_id = db.create_person("第一个", None, "常驻群友", "", &[]).unwrap();
        db.link_person_identity(&by_id.id, ChannelKind::Telegram, "tg-digest", "一").unwrap();
        let by_nick = db.create_person("第二个", Some("阿二"), "常驻群友", "", &[]).unwrap();

        let hit = db.upsert_person_from_digest("另一个名字", None, None, None, &["新标签".into()], Some((ChannelKind::Telegram, "tg-digest", "第一个"))).unwrap();
        assert_eq!(hit.id, by_id.id);
        assert!(hit.traits.contains(&"新标签".to_string()));

        for title in ["第一个", "阿二", "一"] {
            assert!(matches!(db.upsert_person_from_digest(title, None, None, Some("不能覆盖"), &[], None).unwrap_err(), AppError::BadRequest(_)));
        }
        assert!(db.get_person(&by_id.id).unwrap().unwrap().summary.is_empty() && db.get_person(&by_nick.id).unwrap().unwrap().summary.is_empty());

        let created = db.upsert_person_from_digest("全新人物", None, None, None, &[], None).unwrap();
        assert!(created.id != by_id.id && created.id != by_nick.id && db.list_people().unwrap().len() == 3);
        db.upsert_person_from_digest("   ", None, None, None, &[], None).unwrap();
        assert_eq!(db.list_people().unwrap().len(), 4);
    }

    // ── P2-08: atomic append, lock reuse ───────────────────────────────────

    #[test]
    fn append_message_rolls_back_when_the_preview_update_fails() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Telegram, "chat-rollback", "群聊", true, "小美").unwrap();
        let before = db.get_conversation(&conv.id).unwrap().unwrap().last_message_preview;

        db.with_conn(|c| {
            c.execute_batch("CREATE TEMP TRIGGER block_preview BEFORE UPDATE OF last_message_preview ON conversations BEGIN SELECT RAISE(ABORT, 'preview update blocked'); END;")?;
            Ok(())
        }).unwrap();
        let err = db.append_message_with_handle(&conv.id, None, "assistant", "BeBot", Some("999"), "这条消息必须回滚").unwrap_err();
        assert!(err.to_string().contains("preview update blocked"), "{err}");
        assert!(db.list_messages(&conv.id, 10).unwrap().is_empty());
        assert_eq!(db.get_conversation(&conv.id).unwrap().unwrap().last_message_preview, before);

        db.with_conn(|c| { c.execute_batch("DROP TRIGGER block_preview")?; Ok(()) }).unwrap();
        let msg = db.append_message_with_handle(&conv.id, None, "assistant", "BeBot", Some("999"), "这条消息应当落库").unwrap();
        assert_eq!(msg.delivery_status, Some(DeliveryStatus::Pending));
        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!((listed.len(), listed[0].id.as_str()), (1, msg.id.as_str()));
        assert_eq!(db.get_conversation(&conv.id).unwrap().unwrap().last_message_preview, "这条消息应当落库");
    }

    #[test]
    fn sender_handles_keep_first_seen_order_and_the_latest_non_empty_handle() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.upsert_external_conversation(ChannelKind::Telegram, "chat-handles", "群聊", true, "阿强").unwrap();
        let other = db.upsert_external_conversation(ChannelKind::Telegram, "chat-other", "别的群", true, "阿强").unwrap();
        let (at, later, latest) = ("2026-03-01T10:00:00+00:00", "2026-03-01T10:05:00+00:00", "2026-03-01T10:09:00+00:00");
        for (name, handle, created) in [
            (" 阿强 ", Some("10001"), at), ("小美", Some("10002"), at), ("\t", Some("10009"), at),
            ("阿强", Some("  "), at), ("小美", Some(" 10002-new "), later),
            ("阿强", Some("10001-latest"), later), ("\t小美", Some("10002-tab"), later), ("阿强", Some("   "), latest),
        ] {
            db.with_conn(|c| {
                c.execute(
                    "INSERT INTO messages
                     (id, conversation_id, external_id, sender_role, sender_name, sender_handle, content,
                      memory_refs_json, tool_calls_json, attachments_json, reply_to_json, created_at, seq)
                     VALUES (?1, ?2, NULL, 'user', ?3, ?4, 'x', '[]', '[]', '[]', NULL, ?5,
                             (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages))",
                    params![format!("m-{}", Uuid::new_v4().simple()), conv.id, name, handle, created],
                )?;
                Ok(())
            }).unwrap();
        }
        db.append_message_with_handle(&other.id, None, "user", "别人", Some("20001"), "x").unwrap();

        assert_eq!(db.list_conversation_sender_handles(&conv.id).unwrap(), vec![("阿强".to_string(), "10001-latest".to_string()), ("小美".to_string(), "10002-tab".to_string())]);
        assert_eq!(db.list_conversation_sender_handles(&other.id).unwrap(), vec![("别人".to_string(), "20001".to_string())]);
        let web = db.create_web_conversation(Some("空会话")).unwrap();
        assert!(db.list_conversation_sender_handles(&web.id).unwrap().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connection_reuse_paths_never_deadlock_the_connection_lock() {
        let db = Db::open_in_memory().unwrap();
        let h = db.clone();
        let work = tokio::task::spawn_blocking(move || {
            let p = h.create_person("锁测试", None, "常驻群友", "", &[]).unwrap();
            h.link_person_identity(&p.id, ChannelKind::Telegram, "lock-one", "锁测试").unwrap();
            h.find_person_by_identity(ChannelKind::Telegram, "lock-one").unwrap().unwrap();
            h.append_person_memory(&p.id, "2026-03-01", "事件", None, None).unwrap();
            h.update_person(&p.id, "锁测试2", None, "常驻群友", "", &[]).unwrap();
            h.upsert_person_from_digest("锁测试2", None, None, None, &[], Some((ChannelKind::Telegram, "lock-one", "锁测试2"))).unwrap();
            let other = h.create_person("另一个人", None, "常驻群友", "", &[]).unwrap();
            h.merge_people(&p.id, &other.id).unwrap();
            let group = h.upsert_external_conversation(ChannelKind::Telegram, "-301", "群", true, "群友").unwrap();
            h.upsert_lore_from_digest("群", ChannelKind::Telegram, "梗", "义", None, &group.id).unwrap();
            h.upsert_episode_from_digest("题", "范围", ChannelKind::Telegram, EpisodeStatus::Open, "摘要", "conv-lock").unwrap();
            h.upsert_person_from_digest("锁测试2", None, None, None, &[], Some((ChannelKind::Telegram, "lock-two", "锁测试2"))).unwrap();
            h.list_conversation_sender_handles("conv-lock").unwrap();
            h.get_lore("missing").unwrap();
            h.get_episode("missing").unwrap();
            h.list_conversation_sender_handles("conv-lock").unwrap();
        });
        tokio::time::timeout(std::time::Duration::from_secs(15), work)
            .await
            .expect("database lock must never be re-entered")
            .unwrap();
    }

    // ── P2-07 benchmark harness ─────────────────────────────────────────────

    fn measure_op(iters: usize, mut setup: impl FnMut(), mut op: impl FnMut()) -> (f64, f64, f64, f64, f64) {
        setup();
        op();
        let (mut samples, mut db_calls, mut rows) = (Vec::with_capacity(iters), 0u64, 0u64);
        for _ in 0..iters {
            setup();
            bench::reset();
            let started = std::time::Instant::now();
            op();
            samples.push(started.elapsed());
            let snap = bench::snapshot();
            db_calls += snap.db_calls;
            rows += snap.rows_mapped;
        }
        samples.sort();
        let mean_us = samples.iter().map(|d| d.as_secs_f64()).sum::<f64>() / iters as f64 * 1e6;
        (mean_us, samples[iters / 2].as_secs_f64() * 1e6, samples[iters - 1].as_secs_f64() * 1e6, db_calls as f64 / iters as f64, rows as f64 / iters as f64)
    }

    fn explain_plan(db: &Db, label: &str, sql: &str) {
        db.with_conn(|c| {
            let lines = query_vec(c, &format!("EXPLAIN QUERY PLAN {sql}"), [], |r| r.get::<_, String>(3))?;
            println!("  {label:<28} {}", lines.join(" | "));
            Ok(())
        }).unwrap();
    }

    #[test]
    #[ignore = "benchmark harness: cargo test bench_p2_07 -- --ignored --nocapture --test-threads=1"]
    fn bench_p2_07_single_row_ops() {
        const ITERS: usize = 100;
        let mut results: Vec<(String, f64, f64, f64, f64, f64)> = Vec::new();
        let mut bench_simple = |name: &str, op: fn(&Db, &bench_data::BenchDataset)| {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(ITERS, || {}, || op(&db, &d));
            results.push((name.into(), m.0.min(1e9), m.1.min(1e9), m.2.min(1e9), m.3, m.4));
        };

        bench_simple("api_update_lore_source_lookup", |db, d| {
            assert_eq!(db.get_lore(&d.target_lore_id).unwrap().and_then(|i| i.conversation_id).as_deref(), Some(d.target_lore_conversation_id.as_str()));
        });
        bench_simple("api_update_episode_source_lookup", |db, d| {
            assert_eq!(db.get_episode(&d.target_episode_id).unwrap().and_then(|i| i.conversation_id).as_deref(), Some(d.target_lore_conversation_id.as_str()));
        });
        bench_simple("append_person_memory", |db, d| {
            assert_eq!(db.append_person_memory(&d.person_id, "2026-02-01", "合成的追加记忆", Some("bench"), Some(&d.big_conversation_id)).unwrap().event_text, "合成的追加记忆");
        });
        bench_simple("upsert_lore_from_digest", |db, d| {
            assert_eq!(db.upsert_lore_from_digest(&d.target_lore_group, ChannelKind::Telegram, &d.target_lore_phrase, "更新后的含义", None, &d.target_lore_conversation_id).unwrap().id, d.target_lore_id);
        });
        bench_simple("upsert_episode_from_digest", |db, d| {
            assert_eq!(db.upsert_episode_from_digest(&d.target_episode_title, "基准范围", ChannelKind::Telegram, EpisodeStatus::Open, "更新后的摘要", &d.target_lore_conversation_id).unwrap().id, d.target_episode_id);
        });
        bench_simple("list_conversation_sender_handles", |db, d| {
            let handles = db.list_conversation_sender_handles(&d.big_conversation_id).unwrap();
            assert_eq!((handles.len(), handles[0].0.as_str(), handles[0].1.as_str()), (bench_data::BIG_SENDERS, "说话人0", "h-0-new"));
        });
        bench_simple("get_person", |db, d| {
            assert_eq!(db.get_person(&d.person_id).unwrap().unwrap().identities.len(), bench_data::IDENTITIES_PER_PERSON);
        });
        bench_simple("find_person_by_identity", |db, d| {
            assert_eq!(db.find_person_by_identity(ChannelKind::Telegram, &d.identity_handle).unwrap().unwrap().id, d.person_id);
        });
        bench_simple("upsert_person_from_digest", |db, d| {
            assert!(matches!(db.upsert_person_from_digest(&d.person_name, None, None, None, &[], None).unwrap_err(), AppError::BadRequest(_)));
        });
        drop(bench_simple);
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let (next_identity, seq) = (std::cell::RefCell::new(String::new()), std::cell::Cell::new(0usize));
            let m = measure_op(
                ITERS,
                || {
                    let n = seq.get();
                    seq.set(n + 1);
                    let handle = format!("bench-unlink-{n}");
                    let person = db.link_person_identity(&d.person_id, ChannelKind::Telegram, &handle, "基准").unwrap();
                    *next_identity.borrow_mut() = person.identities.into_iter().find(|i| i.handle == handle).expect("linked identity").id;
                },
                || {
                    let person = db.unlink_person_identity(&d.person_id, &next_identity.borrow()).unwrap();
                    assert!(person.identities.len() >= bench_data::IDENTITIES_PER_PERSON);
                },
            );
            results.push(("unlink_person_identity".into(), m.0.min(1e9), m.1.min(1e9), m.2.min(1e9), m.3, m.4));
        }

        println!("\n=== P2-07 single-row operations (in-memory dataset) ===");
        println!(
            "dataset: people={} identities={} person_memories={} lore={} episodes={} messages={}",
            bench_data::PEOPLE,
            bench_data::PEOPLE * bench_data::IDENTITIES_PER_PERSON,
            bench_data::PEOPLE * bench_data::MEMORIES_PER_PERSON,
            bench_data::LORE_ROWS,
            bench_data::EPISODE_ROWS,
            bench_data::BIG_MESSAGES + bench_data::OTHER_MESSAGES * (bench_data::GROUP_CONVERSATIONS - 1) + bench_data::WEB_MESSAGES
        );
        println!("iters={ITERS} (warmup run before each measurement, single test thread)");
        println!("{:<36} {:>9} {:>9} {:>9} {:>9} {:>9}", "op", "dbfetch", "rows/op", "mean_us", "p50_us", "max_us");
        for (name, mean, p50, max, calls, rows) in &results {
            println!("{name:<36} {calls:>9.2} {rows:>9.1} {mean:>9.1} {p50:>9.1} {max:>9.1}");
        }

        println!("\n=== EXPLAIN QUERY PLAN (SQL the measured paths run) ===");
        let db = Db::open_in_memory().unwrap();
        bench_data::seed(&db);
        for (label, sql) in [
            ("get_lore by pk", "SELECT id, group_name, channel, conversation_id, CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM conversations c WHERE c.id = group_lore.conversation_id) THEN 1 ELSE 0 END, phrase, meaning, origin, updated_at FROM group_lore WHERE id = 'bench-lore-0'"),
            ("get_episode by pk", "SELECT id, title, scope_label, channel, conversation_id, CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (SELECT 1 FROM conversations c WHERE c.id = episodes.conversation_id) THEN 1 ELSE 0 END, status, summary, updated_at FROM episodes WHERE id = 'bench-ep-0'"),
            ("lore dedupe scoped to conv", "SELECT id, group_name, phrase, origin FROM group_lore WHERE conversation_id = 'bench-group-0' ORDER BY updated_at DESC"),
            ("episode dedupe scoped to conv", "SELECT id, title FROM episodes WHERE conversation_id = 'bench-group-0' ORDER BY CASE status WHEN 'open' THEN 0 ELSE 1 END, updated_at DESC"),
            ("get_person by pk", "SELECT id, name, nickname, relationship, summary, traits_json, last_seen_at FROM people WHERE id = 'bench-person-0'"),
            ("get_person identities", "SELECT id, person_id, channel, handle, display_name FROM person_identities WHERE person_id = 'bench-person-0' ORDER BY created_at ASC, rowid ASC"),
            ("find_person_by_name scan", "SELECT id, name, nickname FROM people ORDER BY last_seen_at DESC"),
            ("list_person_memories", "SELECT id, person_id, event_date, event_text, source_label, conversation_id, created_at FROM person_memories WHERE person_id = 'bench-person-0' ORDER BY event_date ASC, created_at ASC"),
            ("sender_handles first pass", "SELECT sender_name, MIN(created_at) AS first_at, rowid AS first_rid FROM messages WHERE conversation_id = 'bench-group-0' AND sender_handle IS NOT NULL AND trim(sender_handle) <> '' GROUP BY sender_name"),
            ("sender_handles last pass", "SELECT sender_name, MAX(created_at) AS last_at, rowid AS last_rid, sender_handle FROM messages WHERE conversation_id = 'bench-group-0' AND sender_handle IS NOT NULL AND trim(sender_handle) <> '' GROUP BY sender_name"),
            ("list_lore (list endpoint)", "SELECT id, group_name, channel, conversation_id, phrase, meaning, origin, updated_at FROM group_lore ORDER BY updated_at DESC"),
        ] {
            explain_plan(&db, label, sql);
        }
    }
}
