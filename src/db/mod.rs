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
    (
        3,
        "0003_soul_tools_routines",
        include_str!("migrations/0003_soul_tools_routines.sql"),
    ),
    (
        4,
        "0004_provider_models_detail",
        include_str!("migrations/0004_provider_models_detail.sql"),
    ),
    (
        5,
        "0005_chat_policies",
        include_str!("migrations/0005_chat_policies.sql"),
    ),
    (
        6,
        "0006_gemini_multi_channel_digest_policy",
        include_str!("migrations/0006_gemini_multi_channel_digest_policy.sql"),
    ),
    (
        7,
        "0007_memory_conversation_sources",
        include_str!("migrations/0007_memory_conversation_sources.sql"),
    ),
    (
        8,
        "0008_person_memories",
        include_str!("migrations/0008_person_memories.sql"),
    ),
    (
        9,
        "0009_message_attachments",
        include_str!("migrations/0009_message_attachments.sql"),
    ),
    (
        10,
        "0010_message_replies",
        include_str!("migrations/0010_message_replies.sql"),
    ),
    (
        11,
        "0011_digest_seq",
        include_str!("migrations/0011_digest_seq.sql"),
    ),
    (
        12,
        "0012_conversation_account_identity",
        include_str!("migrations/0012_conversation_account_identity.sql"),
    ),
    (
        13,
        "0013_message_delivery",
        include_str!("migrations/0013_message_delivery.sql"),
    ),
    (
        14,
        "0014_routine_execution",
        include_str!("migrations/0014_routine_execution.sql"),
    ),
    (
        15,
        "0015_tool_config",
        include_str!("migrations/0015_tool_config.sql"),
    ),
    (
        16,
        "0016_model_role_policy",
        include_str!("migrations/0016_model_role_policy.sql"),
    ),
    (
        17,
        "0017_episode_lifecycle",
        include_str!("migrations/0017_episode_lifecycle.sql"),
    ),
    (
        18,
        "0018_message_delivery_time",
        include_str!("migrations/0018_message_delivery_time.sql"),
    ),
    (
        19,
        "0019_quarantine_private_lore",
        include_str!("migrations/0019_quarantine_private_lore.sql"),
    ),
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

        let db = Self::from_conn(conn, false);
        db.run_migrations()?;
        db.seed_defaults()?;
        db.seed_soul_and_tools()?;
        Ok(db)
    }

    #[cfg(test)]
    pub fn open_in_memory() -> AppResult<Self> {
        let conn = Connection::open_in_memory()?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "temp_store", "MEMORY")?;
        let db = Self::from_conn(conn, false);
        db.run_migrations()?;
        db.seed_defaults()?;
        db.seed_soul_and_tools()?;
        Ok(db)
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
                    // The pre-0018 scripts include self-managed rebuilds (PRAGMA + BEGIN).
                    // From 0018 on, schema, backfill and version marker must commit together.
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
                    "INSERT OR IGNORE INTO model_roles (role, provider_id, model, updated_at)
                     VALUES (?1, NULL, NULL, ?2)",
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
            let seeded_flag: Option<String> = conn
                .query_row(
                    "SELECT value FROM settings WHERE key = 'channels_initial_seeded'",
                    [],
                    |r| r.get(0),
                )
                .optional()?;
            if ext_channel_count == 0 && seeded_flag.is_none() {
                conn.execute(
                    "INSERT OR IGNORE INTO channels
                     (id, kind, name, enabled, status, account_label, summary, secret_or_endpoint, secondary_label, secondary_value, proxy_url, last_error, updated_at)
                     VALUES
                     ('ch-telegram', 'telegram', 'Telegram', 0, 'disconnected', '未配置 Bot',
                      '', '', NULL, '', NULL, NULL, ?1)",
                    params![now],
                )?;

                conn.execute(
                    "INSERT OR IGNORE INTO channels
                     (id, kind, name, enabled, status, account_label, summary, secret_or_endpoint, secondary_label, secondary_value, proxy_url, last_error, updated_at)
                     VALUES
                     ('ch-qq', 'qq', 'QQ（OneBot 11）', 0, 'disconnected', '未连接',
                      '', 'ws://127.0.0.1:3001', 'Access Token', '', NULL, NULL, ?1)",
                    params![now],
                )?;

                conn.execute(
                    "INSERT OR REPLACE INTO settings (key, value, updated_at)
                     VALUES ('channels_initial_seeded', '1', ?1)",
                    params![now],
                )?;
            }

            let conv_count: i64 =
                conn.query_row("SELECT COUNT(*) FROM conversations", [], |r| r.get(0))?;
            if conv_count == 0 {
                let conv_id = "conv-web-default";
                let participants = serde_json::to_string(&["你", "BeBot"])?;
                conn.execute(
                    "INSERT INTO conversations
                     (id, channel, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at)
                     VALUES (?1, 'web', 'default', '网页私聊', 0, ?2, '在「连接」配置大模型后，随时可以直接聊。', ?3, ?3)",
                    params![conv_id, participants, now],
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
            let mut stmt = conn.prepare_cached("SELECT key, value FROM settings")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut map = std::collections::HashMap::new();
            for row in rows {
                let (k, val) = row?;
                map.insert(k, val);
            }
            Ok((v, map))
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
            let mut stmt = conn.prepare_cached(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
            )?;
            stmt.execute(params![key, value, now])?;
            Ok(())
        })
    }

    pub fn create_session(&self, token: &str, expires_at: &str) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                "INSERT INTO sessions (token, created_at, expires_at) VALUES (?1, ?2, ?3)",
            )?;
            stmt.execute(params![token, now, expires_at])?;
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
            let mut stmt = conn.prepare_cached("SELECT token, expires_at FROM sessions")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut map = std::collections::HashMap::new();
            for row in rows {
                let (k, exp) = row?;
                let parsed = DateTime::parse_from_rfc3339(&exp)
                    .ok()
                    .map(|dt| dt.with_timezone(&Utc));
                map.insert(k, (exp, parsed));
            }
            Ok((v, map))
        })?;
        let status = map
            .get(token)
            .map(|(raw, parsed)| session_entry_valid(raw, *parsed));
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

/// Test-only measurement hooks for the query-shape benchmarks (P2-07 / P2-08). Every item here
/// is compiled out of non-test builds, so production behavior and timing are unchanged.
///
/// - `db_calls`: `Db::with_conn` acquisitions (one lock + one statement batch each).
/// - `rows_mapped`: rows the measured read helpers hand to Rust (DTO mapping closures).
/// - `lock_wait_nanos`: time spent waiting for the connection mutex, i.e. contention.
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

    pub(crate) fn bump_db_call() {
        DB_CALLS.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn bump_rows() {
        ROWS_MAPPED.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn record_lock_wait(d: Duration) {
        LOCK_WAIT_NANOS.fetch_add(d.as_nanos() as u64, Ordering::Relaxed);
    }
}

/// Synthetic dataset shared by the P2-07 / P2-08 harnesses, so before and after numbers are
/// measured on identical rows. Deterministic ids and timestamps make the logs reproducible.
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

    /// 2026-01-01T00:00:00Z
    const BASE_EPOCH: i64 = 1_767_225_600;

    fn iso(offset_secs: i64) -> String {
        DateTime::from_timestamp(BASE_EPOCH + offset_secs, 0)
            .expect("valid timestamp")
            .to_rfc3339()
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

    /// Insert the dataset in one transaction on `db`. Returns the ids the harnesses target.
    pub fn seed(db: &Db) -> BenchDataset {
        db.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            tx.execute_batch("PRAGMA defer_foreign_keys = ON")?;

            let web_conv = "bench-web".to_string();
            let big_conv = "bench-group-0".to_string();
            {
                let mut stmt = tx.prepare(
                    "INSERT INTO conversations
                     (id, channel, channel_account_id, external_id, title, is_group, participants_json,
                      last_message_preview, created_at, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, '[]', '', ?7, ?7)",
                )?;
                stmt.execute(params![web_conv, "web", "ch-web", web_conv, "基准网页对话", 0, iso(0)])?;
                for n in 0..GROUP_CONVERSATIONS {
                    stmt.execute(params![
                        format!("bench-group-{n}"),
                        "telegram",
                        Option::<String>::None,
                        format!("tg-bench-{n}"),
                        format!("基准群聊{n}"),
                        1,
                        iso(0)
                    ])?;
                }
            }

            {
                let mut person = tx.prepare(
                    "INSERT INTO people (id, name, nickname, relationship, summary, traits_json,
                                         last_seen_at, created_at, updated_at)
                     VALUES (?1, ?2, ?3, '常驻群友', ?4, '[\"基准标签A\",\"基准标签B\"]', ?5, ?5, ?5)",
                )?;
                let mut ident = tx.prepare(
                    "INSERT INTO person_identities (id, person_id, channel, handle, display_name, created_at)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                )?;
                let mut memory = tx.prepare(
                    "INSERT INTO person_memories
                     (id, person_id, event_date, event_text, source_label, conversation_id, created_at)
                     VALUES (?1, ?2, ?3, ?4, 'bench', ?5, ?6)",
                )?;
                for i in 0..PEOPLE {
                    let person_id = format!("bench-person-{i}");
                    let seen = iso(10_000 + i as i64);
                    person.execute(params![
                        person_id,
                        format!("基准成员{i}"),
                        format!("nick{i}"),
                        format!("合成的成员简介 {i}"),
                        seen
                    ])?;
                    for k in 0..IDENTITIES_PER_PERSON {
                        let channel = if k == 0 { "telegram" } else { "qq" };
                        let prefix = if k == 0 { "tg-bench" } else { "qq-bench" };
                        ident.execute(params![
                            format!("bench-ident-{i}-{k}"),
                            person_id,
                            channel,
                            format!("{prefix}-{i}"),
                            format!("基准成员{i}"),
                            iso(20_000 + (i * IDENTITIES_PER_PERSON + k) as i64)
                        ])?;
                    }
                    for m in 0..MEMORIES_PER_PERSON {
                        memory.execute(params![
                            format!("bench-pm-{i}-{m}"),
                            person_id,
                            format!("2026-01-{:02}", m + 1),
                            format!("合成人物记忆 {i}-{m}"),
                            big_conv,
                            iso(30_000 + (i * MEMORIES_PER_PERSON + m) as i64)
                        ])?;
                    }
                }
            }

            {
                let mut stmt = tx.prepare(
                    "INSERT INTO group_lore
                     (id, group_name, channel, phrase, meaning, origin, created_at, updated_at, conversation_id)
                     VALUES (?1, ?2, 'telegram', ?3, ?4, NULL, ?5, ?5, ?6)",
                )?;
                for i in 0..LORE_ROWS {
                    let n = i % GROUP_CONVERSATIONS;
                    stmt.execute(params![
                        format!("bench-lore-{i}"),
                        format!("基准群聊{n}"),
                        format!("群梗{i}"),
                        format!("群梗 {i} 的合成含义"),
                        iso(40_000 + i as i64),
                        format!("bench-group-{n}")
                    ])?;
                }
            }

            {
                let mut stmt = tx.prepare(
                    "INSERT INTO episodes
                     (id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id)
                     VALUES (?1, ?2, '基准范围', 'telegram', ?3, ?4, ?5, ?5, ?6)",
                )?;
                for i in 0..EPISODE_ROWS {
                    let n = i % GROUP_CONVERSATIONS;
                    stmt.execute(params![
                        format!("bench-ep-{i}"),
                        format!("话题{i}"),
                        if i % 2 == 0 { "open" } else { "resolved" },
                        format!("话题 {i} 的合成摘要"),
                        iso(50_000 + i as i64),
                        format!("bench-group-{n}")
                    ])?;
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

                // Big group: BIG_SENDERS members, each speaking BIG_MESSAGES / BIG_SENDERS times,
                // with the handle changing on the last utterance so "latest handle wins" shows up.
                for j in 0..BIG_MESSAGES {
                    let sender = j % BIG_SENDERS;
                    let round = j / BIG_SENDERS;
                    let handle = if round + 1 == BIG_MESSAGES / BIG_SENDERS {
                        format!("h-{sender}-new")
                    } else {
                        format!("h-{sender}")
                    };
                    stmt.execute(params![
                        format!("bench-msg-big-{j}"),
                        big_conv,
                        if sender.is_multiple_of(7) { "assistant" } else { "user" },
                        format!("说话人{sender}"),
                        handle,
                        format!("合成消息 {j}"),
                        iso(64_000 + j as i64),
                        j as i64 + 1
                    ])?;
                    total_messages += 1;
                }

                // Other group conversations.
                let mut seq = BIG_MESSAGES as i64;
                for n in 1..GROUP_CONVERSATIONS {
                    for j in 0..OTHER_MESSAGES {
                        let sender = j % OTHER_SENDERS;
                        seq += 1;
                        stmt.execute(params![
                            format!("bench-msg-g{n}-{j}"),
                            format!("bench-group-{n}"),
                            if sender.is_multiple_of(9) { "assistant" } else { "user" },
                            format!("群{n}成员{sender}"),
                            format!("o{n}-h{sender}"),
                            format!("合成群消息 {n}-{j}"),
                            iso(70_000 + (n * OTHER_MESSAGES + j) as i64),
                            seq
                        ])?;
                        total_messages += 1;
                    }
                }

                // Web conversation history used by the chat-turn benchmark.
                for j in 0..WEB_MESSAGES {
                    seq += 1;
                    stmt.execute(params![
                        format!("bench-msg-web-{j}"),
                        web_conv,
                        if j % 2 == 0 { "user" } else { "assistant" },
                        if j % 2 == 0 { "你" } else { "BeBot" },
                        Option::<String>::None,
                        format!("网页历史消息 {j}"),
                        iso(90_000 + j as i64),
                        seq
                    ])?;
                    total_messages += 1;
                }
            }

            tx.commit()?;

            Ok(BenchDataset {
                web_conversation_id: web_conv,
                big_conversation_id: big_conv.clone(),
                target_lore_conversation_id: big_conv.clone(),
                target_lore_id: "bench-lore-0".to_string(),
                target_lore_phrase: "群梗0".to_string(),
                target_lore_group: "基准群聊0".to_string(),
                target_episode_id: "bench-ep-0".to_string(),
                target_episode_title: "话题0".to_string(),
                person_id: "bench-person-0".to_string(),
                person_name: "基准成员0".to_string(),
                identity_handle: "tg-bench-0".to_string(),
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
        AttachmentDto, ChannelKind, ChatMessageDto, DeliveryStatus, EpisodeStatus, MessageQuoteDto,
        ModelCategory, ModelConfigDto, ModelRole, ModelRoleDto, OutputModality, ProviderProtocol,
        ToolCallDto,
    };
    use chrono::{TimeZone, Utc};
    use uuid::Uuid;

    #[test]
    fn interrupted_v17_upgrade_rolls_back_schema_and_retries_without_losing_rows() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;
             CREATE TABLE _migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at TEXT NOT NULL);",
        ).unwrap();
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
            db.with_conn(|conn| {
                conn.execute_batch(&format!(
                    "CREATE TEMP TRIGGER interrupt BEFORE INSERT ON _migrations WHEN NEW.version = {version}
                     BEGIN SELECT RAISE(ABORT, 'simulated interruption'); END;"
                ))?;
                Ok(())
            }).unwrap();
            assert!(db.run_migrations().unwrap_err().to_string().contains("simulated interruption"));
            db.with_conn(|conn| {
                assert_eq!(conn.query_row("SELECT max(version) FROM _migrations", [], |row| row.get::<_, i32>(0))?, version - 1);
                assert!(!conn.query_row(
                    "SELECT EXISTS (SELECT 1 FROM pragma_table_info(?1) WHERE name = ?2)",
                    params![table, column], |row| row.get::<_, bool>(0),
                )?);
                conn.execute_batch("DROP TRIGGER interrupt;")?;
                Ok(())
            }).unwrap();
        }
        db.run_migrations().unwrap();
        db.run_migrations().unwrap();
        db.with_conn(|conn| {
            assert!(conn.query_row("SELECT delivered_at IS NULL AND content = 'fixture' FROM messages WHERE id = 'legacy'", [], |r| r.get::<_, bool>(0))?);
            assert_eq!(conn.query_row("SELECT count(*) FROM group_lore", [], |r| r.get::<_, i32>(0))?, 2);
            Ok(())
        }).unwrap();
        let visible = db.list_lore().unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "valid");
    }

    #[test]
    fn episode_lifecycle_migrates_legacy_rows_and_applies_transitions() {
        let dir = std::env::temp_dir().join(format!(
            "bebot-episode-lifecycle-{}",
            Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("legacy.db");
        let old = "2026-12-01T00:00:00+00:00";

        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn.execute_batch(
                "CREATE TABLE _migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at TEXT NOT NULL);",
            )
            .unwrap();
            for (version, name, sql) in MIGRATIONS.iter().take(16) {
                conn.execute_batch(sql).unwrap();
                conn.execute(
                    "INSERT INTO _migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                    params![version, name, old],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO episodes (id, title, scope_label, channel, status, summary, created_at, updated_at, conversation_id)
                 VALUES ('ep-open', '旧进行中', '网页私聊', 'web', 'open', '', ?1, ?1, 'conv-legacy'),
                        ('ep-resolved', '旧已完结', '网页私聊', 'web', 'resolved', '', ?1, ?1, 'conv-legacy')",
                params![old],
            )
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let legacy_statuses = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare("SELECT status FROM episodes ORDER BY id")?;
                let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
                Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
            })
            .unwrap();
        assert_eq!(legacy_statuses, vec!["open", "resolved"]);

        let transitioned = db
            .with_conn(|conn| {
                Db::refresh_stale_episodes_conn(
                    conn,
                    Utc.with_ymd_and_hms(2026, 12, 21, 0, 0, 0).unwrap(),
                )
            })
            .unwrap();
        assert_eq!(transitioned, 1);
        let migrated = db.list_episodes().unwrap();
        assert_eq!(migrated.len(), 2);
        assert!(migrated.iter().any(|ep| ep.status == EpisodeStatus::Stale));
        assert!(
            migrated
                .iter()
                .any(|ep| ep.status == EpisodeStatus::Resolved)
        );

        let restored = db
            .with_conn(|conn| {
                Db::upsert_episode_from_digest_conn_with_reopen(
                    conn,
                    "旧进行中",
                    "网页私聊",
                    (ChannelKind::Web, "conv-legacy"),
                    EpisodeStatus::Open,
                    "有新进展",
                    false,
                )
            })
            .unwrap();
        assert_eq!(restored.status, EpisodeStatus::Open);

        let kept_closed = db
            .with_conn(|conn| {
                Db::upsert_episode_from_digest_conn_with_reopen(
                    conn,
                    "旧已完结",
                    "网页私聊",
                    (ChannelKind::Web, "conv-legacy"),
                    EpisodeStatus::Open,
                    "普通新消息",
                    false,
                )
            })
            .unwrap();
        assert_eq!(kept_closed.status, EpisodeStatus::Resolved);

        let reopened = db
            .upsert_episode_from_digest(
                "旧已完结",
                "网页私聊",
                ChannelKind::Web,
                EpisodeStatus::Open,
                "用户明确重新安排",
                "conv-legacy",
            )
            .unwrap();
        assert_eq!(reopened.status, EpisodeStatus::Open);
        drop(db);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn migrations_seed_and_crud_work() {
        let db = Db::open_in_memory().unwrap();
        assert_eq!(db.list_channels().unwrap().len(), 3);
        assert_eq!(db.list_model_roles().unwrap().len(), 3);
        assert_eq!(db.list_conversations().unwrap().len(), 1);

        let prov = db
            .create_provider(
                "Test Gateway",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-test-secret-1234",
                &[ModelConfigDto::conservative_gpt56_sol(
                    "gpt-4.1-mini",
                    "manual",
                )],
            )
            .unwrap();
        assert!(prov.to_dto().api_key_masked.contains("••••••"));
        assert!(!prov.to_dto().api_key_masked.contains("secret"));

        // First provider automatically assigns chat role
        let target = db.resolve_role_target(ModelRole::Chat).unwrap();
        assert!(target.is_some());
        assert_eq!(target.unwrap().1, "gpt-4.1-mini");

        let conv = db.create_web_conversation(Some("测试对话")).unwrap();
        let msg = db
            .append_message(&conv.id, None, "user", "你", "你好呀")
            .unwrap();
        assert_eq!(msg.content, "你好呀");
        assert_eq!(db.list_messages(&conv.id, 10).unwrap().len(), 1);
    }

    #[test]
    fn migration_0004_preserves_legacy_providers_and_role_links() {
        let dir = std::env::temp_dir().join(format!("bebot-mig0004-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("legacy.db");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn.execute_batch(
                "CREATE TABLE _migrations (
                    version INTEGER PRIMARY KEY,
                    name TEXT NOT NULL,
                    applied_at TEXT NOT NULL
                );",
            )
            .unwrap();
            for (v, name, sql) in &MIGRATIONS[..3] {
                conn.execute_batch(sql).unwrap();
                conn.execute(
                    "INSERT INTO _migrations (version, name, applied_at) VALUES (?1, ?2, '2026-12-09T00:00:00Z')",
                    params![v, name],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO providers (id, name, protocol, base_url, api_key, status, models_json, created_at, updated_at)
                 VALUES ('prov-legacy', 'Legacy', 'openai', 'https://api.example.com/v1', 'sk-123456789', 'connected', '[\"gpt-4o\"]', '2026-12-09T00:00:00Z', '2026-12-09T00:00:00Z')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO model_roles (role, provider_id, model, updated_at)
                 VALUES ('chat', 'prov-legacy', 'gpt-4o', '2026-12-09T00:00:00Z')",
                [],
            )
            .unwrap();
        }

        let db = Db::open(&db_path).unwrap();
        let prov = db.get_provider("prov-legacy").unwrap().unwrap();
        assert_eq!(prov.protocol, ProviderProtocol::OpenaiCompletions);
        assert_eq!(prov.model_configs.len(), 1);
        assert_eq!(prov.model_configs[0].id, "gpt-4o");

        let (linked_prov, linked_model) = db.resolve_role_target(ModelRole::Chat).unwrap().unwrap();
        assert_eq!(linked_prov.id, "prov-legacy");
        assert_eq!(linked_model, "gpt-4o");
        assert_eq!(db.role_policy(ModelRole::Chat).unwrap(), Default::default());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn delete_conversations_keeps_or_cleans_related_memory_safely() {
        let db = Db::open_in_memory().unwrap();

        let group_a = db
            .upsert_external_conversation(ChannelKind::Qq, "group:10001", "摸鱼一班", true, "阿强")
            .unwrap();
        let group_b = db
            .upsert_external_conversation(ChannelKind::Qq, "group:10002", "桌游二班", true, "小红")
            .unwrap();
        // 阿强 only speaks in group_a; 小红 speaks in both group_a and group_b.
        for (conv, name, account, text) in [
            (&group_a, "阿强", "111", "今天摸鱼"),
            (&group_a, "小红", "222", "我也来"),
            (&group_b, "改名的小红", "222", "周末桌游吗"),
        ] {
            db.append_message_with_handle(&conv.id, None, "user", name, Some(account), text)
                .unwrap();
        }

        let aqiang = db
            .create_person("阿强", None, "群友", "喜欢摸鱼", &[])
            .unwrap();
        db.link_person_identity(&aqiang.id, ChannelKind::Qq, "111", "阿强")
            .unwrap();
        let xiaohong = db
            .create_person("小红", None, "群友", "喜欢桌游", &[])
            .unwrap();
        db.link_person_identity(&xiaohong.id, ChannelKind::Qq, "222", "小红")
            .unwrap();

        db.create_lore(
            "摸鱼一班",
            ChannelKind::Qq,
            "带薪拉屎",
            "摸鱼黑话",
            None,
            Some(&group_a.id),
        )
        .unwrap();
        db.create_lore(
            "桌游二班",
            ChannelKind::Qq,
            "开局背刺",
            "桌游梗",
            None,
            Some(&group_b.id),
        )
        .unwrap();
        db.create_episode(
            "周五聚餐",
            "摸鱼一班",
            ChannelKind::Qq,
            crate::types::EpisodeStatus::Open,
            "定在周五晚上",
            Some(&group_a.id),
        )
        .unwrap();
        db.create_episode(
            "周六桌游",
            "桌游二班",
            ChannelKind::Qq,
            crate::types::EpisodeStatus::Open,
            "定在周六下午",
            Some(&group_b.id),
        )
        .unwrap();

        // Delete without related memory preserves exact source IDs and exposes missing sources.
        let temporary_group = db
            .upsert_external_conversation(ChannelKind::Qq, "group:999", "临时对话", true, "群友")
            .unwrap();
        let linked_lore = db
            .create_lore(
                "临时对话",
                ChannelKind::Qq,
                "留存梗",
                "保留",
                None,
                Some(&temporary_group.id),
            )
            .unwrap();
        let linked_episode = db
            .create_episode(
                "留存话题",
                "临时对话",
                ChannelKind::Web,
                crate::types::EpisodeStatus::Open,
                "保留",
                Some(&temporary_group.id),
            )
            .unwrap();
        let res1 = db
            .delete_conversations(std::slice::from_ref(&temporary_group.id), false)
            .unwrap();
        assert_eq!(res1.deleted_conversations, 1);
        assert_eq!(res1.deleted_people, 0);
        assert_eq!(db.list_people().unwrap().len(), 2);
        let orphan_lore = db
            .list_lore()
            .unwrap()
            .into_iter()
            .find(|item| item.id == linked_lore.id)
            .unwrap();
        let orphan_episode = db
            .list_episodes()
            .unwrap()
            .into_iter()
            .find(|item| item.id == linked_episode.id)
            .unwrap();
        assert_eq!(
            orphan_lore.conversation_id.as_deref(),
            Some(temporary_group.id.as_str())
        );
        assert!(orphan_lore.source_missing);
        assert_eq!(
            orphan_episode.conversation_id.as_deref(),
            Some(temporary_group.id.as_str())
        );
        assert!(orphan_episode.source_missing);

        // Delete group_a WITH related memory by exact conversation ID.
        // Shared person remains active in group_b; only group_a memories are removed.
        let preview = db
            .find_related_memory_ids(std::slice::from_ref(&group_a.id))
            .unwrap();
        let res2 = db
            .delete_conversations(std::slice::from_ref(&group_a.id), true)
            .unwrap();
        assert_eq!(res2.deleted_conversations, 1);
        assert_eq!(preview.person_ids, [aqiang.id]);
        assert_eq!(res2.deleted_people, 1);
        assert_eq!(res2.deleted_lore, 1);
        assert_eq!(res2.deleted_episodes, 1);
        assert_eq!(preview.lore_ids.len(), res2.deleted_lore as usize);
        assert_eq!(preview.episode_ids.len(), res2.deleted_episodes as usize);

        let remaining_people = db.list_people().unwrap();
        assert_eq!(remaining_people.len(), 1);
        assert_eq!(remaining_people[0].name, "小红");

        let remaining_lore = db.list_lore().unwrap();
        assert_eq!(remaining_lore.len(), 2);
        assert!(
            remaining_lore
                .iter()
                .any(|item| item.group_name == "桌游二班")
        );
        assert!(
            remaining_lore
                .iter()
                .any(|item| item.id == linked_lore.id && item.source_missing)
        );

        let remaining_eps = db.list_episodes().unwrap();
        assert_eq!(remaining_eps.len(), 2);
        assert!(
            remaining_eps
                .iter()
                .any(|item| item.scope_label == "桌游二班")
        );
        assert!(
            remaining_eps
                .iter()
                .any(|item| item.id == linked_episode.id && item.source_missing)
        );
    }

    #[test]
    fn delete_conversations_only_nominates_proven_accounts_across_the_selection() {
        use crate::types::MemoryRefDto;

        let db = Db::open_in_memory().unwrap();
        let qq = db
            .upsert_external_conversation(ChannelKind::Qq, "group:10001", "测试群", true, "同名")
            .unwrap();
        let tg = db
            .upsert_external_conversation(ChannelKind::Telegram, "111", "测试私聊", false, "同名")
            .unwrap();
        let tg_group = db
            .upsert_external_conversation(ChannelKind::Telegram, "-10001", "测试群", true, "可变账号")
            .unwrap();
        let other = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some("other-bot"),
                "private:222",
                "同名",
                false,
                "同名",
            )
            .unwrap();
        let other_tg = db
            .upsert_external_conversation(ChannelKind::Telegram, "-10002", "保留群", true, "改名")
            .unwrap();
        let exclusive = db.create_person("同名", None, "", "", &[]).unwrap();
        let same_name = db.create_person("同名", None, "", "", &[]).unwrap();
        let alias = db.create_person("其他人", Some("会话昵称"), "", "", &[]).unwrap();
        let display_only = db.create_person("仅显示名相同", None, "", "", &[]).unwrap();
        let mentioned = db.create_person("只被提到", None, "", "", &[]).unwrap();
        let event_only = db.create_person("无账号", None, "", "", &[]).unwrap();
        let unknown_link = db.create_person("未证实的账号", None, "", "", &[]).unwrap();
        let cross_platform = db.create_person("跨平台共享", None, "", "", &[]).unwrap();
        let mutable_handle = db.create_person("可变账号", None, "", "", &[]).unwrap();
        for (person, channel, handle, display_name) in [
            (&exclusive, ChannelKind::Qq, "111", "同名"),
            (&exclusive, ChannelKind::Telegram, "111", "同名"),
            (&same_name, ChannelKind::Qq, "222", "同名"),
            (&alias, ChannelKind::Qq, "333", "其他人"),
            (&mentioned, ChannelKind::Qq, "444", "只被提到"),
            (&display_only, ChannelKind::Qq, "999", "会话昵称"),
            (&unknown_link, ChannelKind::Qq, "555", "未证实的账号"),
            (&unknown_link, ChannelKind::Qq, "666", "未见过的账号"),
            (&cross_platform, ChannelKind::Qq, "777", "跨平台共享"),
            (&cross_platform, ChannelKind::Telegram, "888", "跨平台共享"),
            (&mutable_handle, ChannelKind::Telegram, "@old_name", "可变账号"),
        ] {
            db.link_person_identity(&person.id, channel, handle, display_name)
                .unwrap();
        }
        for (conv, name, handle) in [
            (&qq, "会话昵称", "111"),
            (&qq, "未证实的账号", "555"),
            (&qq, "跨平台共享", "777"),
            (&tg_group, "可变账号", "@old_name"),
            (&other, "同名", "222"),
            (&other_tg, "改名", "888"),
        ] {
            db.append_message_with_handle(&conv.id, None, "user", name, Some(handle), "测试正文")
                .unwrap();
        }
        db.append_message_with_refs(
            &qq.id,
            None,
            "assistant",
            "BeBot",
            "仅引用",
            &[MemoryRefDto {
                id: mentioned.id.clone(),
                kind: "person".into(),
                title: "只被提到".into(),
                snippet: String::new(),
            }],
            &[],
            None,
        )
        .unwrap();
        for person in [&exclusive, &event_only] {
            db.append_person_memory(&person.id, "2026-01-01", "所选会话事件", None, Some(&qq.id))
                .unwrap();
        }

        for id in [&qq.id, &tg.id] {
            assert!(
                db.find_related_memory_ids(std::slice::from_ref(id))
                    .unwrap()
                    .person_ids
                    .is_empty()
            );
        }
        let selection = [format!(" {} ", qq.id), tg.id, tg_group.id, qq.id, "missing".into()];
        let preview = db.find_related_memory_ids(&selection).unwrap();
        assert_eq!(preview.person_ids, std::slice::from_ref(&exclusive.id));
        let deleted = db.delete_conversations(&selection, true).unwrap();
        assert_eq!(deleted.deleted_conversations, 3);
        assert_eq!(deleted.deleted_people as usize, preview.person_ids.len());
        assert!(db.get_person(&exclusive.id).unwrap().is_none());
        assert!(db.list_person_memories(&exclusive.id).unwrap().is_empty());
        for person in [
            same_name,
            alias,
            display_only,
            mentioned,
            event_only,
            unknown_link,
            cross_platform,
            mutable_handle,
        ] {
            assert!(db.get_person(&person.id).unwrap().is_some(), "{}", person.name);
        }
    }

    #[test]
    fn delete_conversations_rechecks_surviving_events_and_refs_after_preview() {
        use crate::types::{EpisodeStatus, MemoryRefDto};

        let db = Db::open_in_memory().unwrap();
        let target = db
            .upsert_external_conversation(ChannelKind::Qq, "group:10001", "所选群", true, "测试")
            .unwrap();
        let other = db.create_web_conversation(Some("保留会话")).unwrap();
        let mut people = Vec::new();
        for handle in ["111", "222", "333", "444", "555"] {
            let person = db.create_person(handle, None, "", "", &[]).unwrap();
            db.link_person_identity(&person.id, ChannelKind::Qq, handle, handle).unwrap();
            db.append_message_with_handle(&target.id, None, "user", handle, Some(handle), "测试正文")
                .unwrap();
            people.push(person.id);
        }
        let [outside, unknown, direct_ref, event_ref, orphan] = people.as_slice() else {
            unreachable!();
        };
        let lore = db
            .create_lore("所选群", ChannelKind::Qq, "测试梗", "测试", None, Some(&target.id))
            .unwrap();
        let episode = db
            .create_episode(
                "测试话题",
                "所选群",
                ChannelKind::Qq,
                EpisodeStatus::Open,
                "测试",
                Some(&target.id),
            )
            .unwrap();
        let ids = [target.id.clone()];
        let preview = db.find_related_memory_ids(&ids).unwrap();
        assert_eq!(preview.person_ids.len(), people.len());
        assert_eq!(preview.lore_ids, std::slice::from_ref(&lore.id));
        assert_eq!(preview.episode_ids, std::slice::from_ref(&episode.id));

        for (person, source) in [
            (outside, Some(other.id.as_str())),
            (unknown, None),
            (orphan, Some("missing")),
        ] {
            db.append_person_memory(person, "2026-01-01", "应保留的事件", None, source)
                .unwrap();
        }
        let event = db
            .append_person_memory(event_ref, "2026-01-01", "仍在引用的事件", None, Some(&target.id))
            .unwrap();
        let refs = [
            ("person", direct_ref),
            ("person_event", &event.id),
            ("lore", &lore.id),
            ("episode", &episode.id),
        ]
        .map(|(kind, id)| MemoryRefDto {
            id: id.clone(),
            kind: kind.into(),
            title: "引用".into(),
            snippet: String::new(),
        });
        db.append_message_with_refs(
            &other.id,
            None,
            "assistant",
            "BeBot",
            "仍在引用",
            &refs,
            &[],
            None,
        )
        .unwrap();

        // Execution must not trust the earlier preview.
        let deleted = db.delete_conversations(&ids, true).unwrap();
        assert_eq!(deleted.deleted_conversations, 1);
        assert_eq!(
            (deleted.deleted_people, deleted.deleted_lore, deleted.deleted_episodes),
            (0, 0, 0)
        );
        for id in &people {
            assert!(db.get_person(id).unwrap().is_some());
        }
        assert_eq!(db.list_person_memories(event_ref).unwrap()[0].id, event.id);
        assert_eq!(db.list_lore().unwrap()[0].id, lore.id);
        assert_eq!(db.list_episodes().unwrap()[0].id, episode.id);
    }

    #[test]
    fn delete_conversations_preserves_uncertain_legacy_group_speakers() {
        let db = Db::open_in_memory().unwrap();
        let target = db
            .upsert_external_conversation(ChannelKind::Telegram, "111", "测试私聊", false, "测试")
            .unwrap();
        let group = db
            .upsert_external_conversation(ChannelKind::Telegram, "-10001", "测试群", true, "其他昵称")
            .unwrap();
        let person = db.create_person("测试", None, "", "", &[]).unwrap();
        db.link_person_identity(&person.id, ChannelKind::Telegram, "111", "测试").unwrap();
        db.append_message_with_handle(&group.id, None, "user", "其他昵称", Some("@alias"), "测试正文")
            .unwrap();

        let ids = [target.id];
        assert!(db.find_related_memory_ids(&ids).unwrap().person_ids.is_empty());
        assert_eq!(db.delete_conversations(&ids, true).unwrap().deleted_people, 0);
        assert!(db.get_person(&person.id).unwrap().is_some());
    }

    #[test]
    fn multi_account_channels_gemini_provider_and_extended_policy_crud() {
        let dir = std::env::temp_dir().join(format!("bebot-v6-test-{}", Uuid::new_v4().simple()));
        let db_path = dir.join("bebot.db");

        {
            let db = Db::open(&db_path).unwrap();

            // 1. Gemini provider persists cleanly with both chat & image models
            let gemini_models = vec![
                ModelConfigDto::conservative_gpt56_sol("gemini-2.5-flash", "manual"),
                ModelConfigDto::conservative_gpt56_sol("imagen-3.0-generate-002", "manual"),
            ];
            let gemini = db
                .create_provider(
                    "Google Gemini",
                    ProviderProtocol::Gemini,
                    "https://generativelanguage.googleapis.com/v1beta",
                    "AIzaTestKey123456",
                    &gemini_models,
                )
                .unwrap();
            assert_eq!(gemini.protocol, ProviderProtocol::Gemini);
            assert_eq!(gemini.model_configs.len(), 2);

            // 2. Multi-account Telegram + QQ channels
            let tg2 = db
                .create_channel(
                    ChannelKind::Telegram,
                    "Telegram 备用号",
                    false,
                    "123456:ABC-DEF",
                    None,
                    Some("http://127.0.0.1:7890"),
                )
                .unwrap();
            assert_eq!(tg2.kind, ChannelKind::Telegram);
            assert_eq!(tg2.proxy_url.as_deref(), Some("http://127.0.0.1:7890"));

            let qq2 = db
                .create_channel(
                    ChannelKind::Qq,
                    "QQ 游戏群专号",
                    false,
                    "",
                    Some("secret-token"),
                    None,
                )
                .unwrap();
            assert_eq!(qq2.kind, ChannelKind::Qq);
            assert_eq!(qq2.secondary_value.as_deref(), Some("secret-token"));

            let tg_list = db.list_channels_by_kind(ChannelKind::Telegram).unwrap();
            assert_eq!(tg_list.len(), 2);

            // Deleting default ch-telegram must stay deleted across DB reopen
            db.delete_channel("ch-telegram").unwrap();
            assert_eq!(
                db.list_channels_by_kind(ChannelKind::Telegram)
                    .unwrap()
                    .len(),
                1
            );

            // 3. Extended ChatPolicy fields round-trip cleanly
            let updated_policy = db
                .update_chat_policy(&crate::types::UpdateChatPolicyRequest {
                    channel: ChannelKind::Telegram,
                    external_id: "-100888".to_string(),
                    is_group: true,
                    reply_mode: crate::types::ChatReplyMode::Smart,
                    cooldown_seconds: 90,
                    daily_proactive_limit: 15,
                    quiet_hours_start: Some("23:30".to_string()),
                    quiet_hours_end: Some("07:30".to_string()),
                    trigger_keywords: Some("咖啡, 桌游".to_string()),
                    context_history_limit: Some(40),
                    reply_length: Some(crate::types::ChatReplyLengthPreference::Concise),
                    custom_instruction: Some("在这个群里更毒舌一点".to_string()),
                    allow_tools: Some(true),
                    allow_image_gen: Some(false),
                    allow_routine_tools: Some(false),
                    enable_memory_digest: Some(false),
                    allow_cross_chat_memory: Some(false),
                })
                .unwrap();
            assert_eq!(updated_policy.trigger_keywords, "咖啡, 桌游");
            assert_eq!(updated_policy.context_history_limit, 40);
            assert_eq!(
                updated_policy.reply_length,
                crate::types::ChatReplyLengthPreference::Concise
            );
            assert_eq!(updated_policy.custom_instruction, "在这个群里更毒舌一点");
            assert!(!updated_policy.allow_image_gen);
            assert!(!updated_policy.allow_routine_tools);
            assert!(!updated_policy.enable_memory_digest);
            assert!(!updated_policy.allow_cross_chat_memory);
        }

        // Reopen DB to verify persistence and that deleted default ch-telegram does NOT respawn
        {
            let db = Db::open(&db_path).unwrap();
            let tg_list = db.list_channels_by_kind(ChannelKind::Telegram).unwrap();
            assert_eq!(tg_list.len(), 1);
            assert_eq!(tg_list[0].name, "Telegram 备用号");
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_people_keeps_target_and_notes_conflicts() {
        let db = Db::open_in_memory().unwrap();
        let target = db
            .create_person(
                "阿强",
                Some("强哥"),
                "群友",
                "喜欢摸鱼",
                &["摸鱼".to_string()],
            )
            .unwrap();
        db.link_person_identity(&target.id, ChannelKind::Qq, "111", "阿强")
            .unwrap();
        let source = db
            .create_person(
                "小强",
                Some("强子"),
                "同事",
                "周末常打桌游",
                &["桌游".to_string()],
            )
            .unwrap();
        db.link_person_identity(&source.id, ChannelKind::Telegram, "@xiaoqiang", "小强")
            .unwrap();
        db.append_person_memory(&target.id, "2026-12-01", "一起摸鱼", None, None)
            .unwrap();
        db.append_person_memory(&source.id, "2026-12-02", "一起打桌游", None, None)
            .unwrap();

        let merged = db.merge_people(&target.id, &source.id).unwrap();
        assert_eq!(merged.id, target.id);
        assert_eq!(merged.name, "阿强");
        assert_eq!(merged.nickname.as_deref(), Some("强哥 / 强子"));
        assert!(merged.relationship.contains("同事"));
        assert!(merged.summary.contains("来自「小强」"));
        assert!(merged.summary.contains("称呼"));
        assert!(merged.traits.iter().any(|item| item == "摸鱼"));
        assert!(merged.traits.iter().any(|item| item == "桌游"));
        assert_eq!(merged.identities.len(), 2);
        assert!(merged.identities.iter().any(|item| item.handle == "111"));
        assert!(
            merged
                .identities
                .iter()
                .any(|item| item.handle == "@xiaoqiang")
        );
        assert!(db.get_person(&source.id).unwrap().is_none());
        let merged_memories = db.list_person_memories(&target.id).unwrap();
        assert_eq!(merged_memories.len(), 2);
        assert!(merged_memories.iter().all(|m| m.person_id == target.id));
        assert!(db.merge_people(&target.id, &target.id).is_err());
        // Self-merge rejection must not touch either side.
        assert!(db.get_person(&target.id).unwrap().is_some());
    }

    #[test]
    fn merge_people_migrates_all_event_memories_and_persists_across_restart() {
        let dir = std::env::temp_dir().join(format!("bebot-merge-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("merge.db");

        let (target_id, source_id, expected_texts);
        {
            let db = Db::open(&db_path).unwrap();
            let target = db
                .create_person("阿强", Some("强哥"), "群友", "喜欢摸鱼", &["摸鱼".into()])
                .unwrap();
            db.link_person_identity(&target.id, ChannelKind::Qq, "111", "阿强")
                .unwrap();
            let source = db
                .create_person(
                    "小强",
                    Some("强子"),
                    "同事",
                    "周末常打桌游",
                    &["桌游".into()],
                )
                .unwrap();
            db.link_person_identity(&source.id, ChannelKind::Telegram, "@xiaoqiang", "小强")
                .unwrap();
            db.link_person_identity(&source.id, ChannelKind::Web, "xiaoqiang-web", "小强")
                .unwrap();

            for i in 1..=3 {
                db.append_person_memory(
                    &target.id,
                    &format!("2026-12-0{i}"),
                    &format!("目标事件{i}"),
                    Some("群聊"),
                    Some("conv-a"),
                )
                .unwrap();
            }
            // Source has 5 events, one sharing the exact same text as a target event.
            for i in 1..=5 {
                let text = if i == 1 {
                    "目标事件1".to_string()
                } else {
                    format!("来源事件{i}")
                };
                db.append_person_memory(
                    &source.id,
                    &format!("2026-12-1{i}"),
                    &text,
                    Some("私聊"),
                    Some("conv-b"),
                )
                .unwrap();
            }
            let source_before = db.list_person_memories(&source.id).unwrap();
            let target_before = db.list_person_memories(&target.id).unwrap();
            assert_eq!(source_before.len(), 5);
            assert_eq!(target_before.len(), 3);
            expected_texts = {
                let mut all = target_before;
                all.extend(source_before);
                all
            };

            let merged = db.merge_people(&target.id, &source.id).unwrap();
            assert_eq!(merged.identities.len(), 3);
            assert_eq!(db.list_person_memories(&target.id).unwrap().len(), 8);
            target_id = target.id.clone();
            source_id = source.id.clone();
        }

        // Reopen: merged memories and identities must survive a restart unchanged.
        {
            let db = Db::open(&db_path).unwrap();
            assert!(db.get_person(&source_id).unwrap().is_none());
            let target = db.get_person(&target_id).unwrap().unwrap();
            assert_eq!(target.identities.len(), 3);
            let memories = db.list_person_memories(&target_id).unwrap();
            assert_eq!(memories.len(), 8);
            for expected in &expected_texts {
                let found = memories
                    .iter()
                    .find(|m| m.id == expected.id)
                    .unwrap_or_else(|| panic!("missing migrated memory {}", expected.id));
                assert_eq!(found.person_id, target_id);
                assert_eq!(found.event_date, expected.event_date);
                assert_eq!(found.event_text, expected.event_text);
                assert_eq!(found.source_label, expected.source_label);
                assert_eq!(found.conversation_id, expected.conversation_id);
                assert_eq!(found.created_at, expected.created_at);
            }
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn merge_people_rolls_back_on_midway_failure_and_missing_source() {
        let db = Db::open_in_memory().unwrap();
        let target = db
            .create_person("阿强", Some("强哥"), "群友", "喜欢摸鱼", &["摸鱼".into()])
            .unwrap();
        db.link_person_identity(&target.id, ChannelKind::Qq, "111", "阿强")
            .unwrap();
        let source = db
            .create_person(
                "小强",
                Some("强子"),
                "同事",
                "周末常打桌游",
                &["桌游".into()],
            )
            .unwrap();
        db.link_person_identity(&source.id, ChannelKind::Telegram, "@xiaoqiang", "小强")
            .unwrap();
        for i in 1..=3 {
            db.append_person_memory(&target.id, "2026-12-01", &format!("目标{i}"), None, None)
                .unwrap();
        }
        for i in 1..=2 {
            db.append_person_memory(&source.id, "2026-12-02", &format!("来源{i}"), None, None)
                .unwrap();
        }

        // Missing source: nothing changes on either side.
        let target_snapshot = db.get_person(&target.id).unwrap().unwrap();
        assert!(db.merge_people(&target.id, "person-missing").is_err());
        let after_missing = db.get_person(&target.id).unwrap().unwrap();
        assert_eq!(after_missing.nickname, target_snapshot.nickname);
        assert_eq!(after_missing.summary, target_snapshot.summary);
        assert_eq!(
            db.get_person(&source.id).unwrap().unwrap().identities.len(),
            1
        );
        assert_eq!(db.list_person_memories(&source.id).unwrap().len(), 2);

        // Self-merge is rejected and leaves both people and all memories untouched.
        assert!(db.merge_people(&target.id, &target.id).is_err());
        assert_eq!(db.list_person_memories(&target.id).unwrap().len(), 3);
        assert_eq!(db.list_person_memories(&source.id).unwrap().len(), 2);
        assert!(db.get_person(&source.id).unwrap().is_some());

        // Simulate a failure after profile and identity updates, during memory migration.
        db.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TRIGGER fail_person_memory_move
                 BEFORE UPDATE ON person_memories
                 BEGIN SELECT RAISE(ABORT, 'simulated mid-merge failure'); END;",
            )?;
            Ok(())
        })
        .unwrap();

        assert!(db.merge_people(&target.id, &source.id).is_err());

        // Every intermediate write rolled back: profiles, identities, memories all untouched.
        let target_after = db.get_person(&target.id).unwrap().unwrap();
        assert_eq!(target_after.nickname.as_deref(), Some("强哥"));
        assert_eq!(target_after.summary, "喜欢摸鱼");
        assert_eq!(target_after.traits, vec!["摸鱼".to_string()]);
        assert_eq!(target_after.identities.len(), 1);
        assert_eq!(db.list_person_memories(&target.id).unwrap().len(), 3);
        let source_after = db.get_person(&source.id).unwrap().unwrap();
        assert_eq!(source_after.identities.len(), 1);
        assert_eq!(db.list_person_memories(&source.id).unwrap().len(), 2);

        // Removing the failure and retrying completes the merge cleanly.
        db.with_conn(|conn| {
            conn.execute_batch("DROP TRIGGER fail_person_memory_move;")?;
            Ok(())
        })
        .unwrap();
        let merged = db.merge_people(&target.id, &source.id).unwrap();
        assert_eq!(merged.identities.len(), 2);
        assert_eq!(db.list_person_memories(&target.id).unwrap().len(), 5);
        assert!(db.get_person(&source.id).unwrap().is_none());
    }

    #[test]
    fn message_attachments_roundtrip_and_image_only_preview() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("图片")).unwrap();
        let attachment = AttachmentDto {
            url: "/api/media/img-test.png".to_string(),
            mime_type: "image/png".to_string(),
            filename: "photo.png".to_string(),
            size_bytes: 123,
        };
        let stored = db
            .append_message_with_attachments(
                &conv.id,
                None,
                "user",
                "你",
                None,
                "",
                std::slice::from_ref(&attachment),
                None,
            )
            .unwrap();
        assert_eq!(stored.attachments, vec![attachment.clone()]);

        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].attachments, vec![attachment]);
        let preview = db
            .list_conversations()
            .unwrap()
            .into_iter()
            .find(|c| c.id == conv.id)
            .unwrap()
            .last_message_preview;
        assert_eq!(preview, "[图片]");
    }

    #[test]
    fn message_reply_quote_roundtrip_and_sender_handles() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(ChannelKind::Qq, "group:123", "测试群", true, "阿强")
            .unwrap();
        let original = db
            .append_message_with_handle(
                &conv.id,
                Some("9001"),
                "user",
                "阿强",
                Some("10001"),
                "今晚打桌游吗",
            )
            .unwrap();
        db.append_message_with_handle(
            &conv.id,
            Some("9002"),
            "user",
            "小美",
            Some("10002"),
            "好呀",
        )
        .unwrap();

        let quote = MessageQuoteDto {
            message_id: original.id.clone(),
            sender_name: "阿强".to_string(),
            snippet: "今晚打桌游吗".to_string(),
        };
        let reply = db
            .append_message_with_attachments(
                &conv.id,
                Some("9003"),
                "assistant",
                "BeBot",
                None,
                "@阿强 必须来！",
                &[],
                Some(&quote),
            )
            .unwrap();
        assert_eq!(reply.reply_to.as_ref(), Some(&quote));
        db.set_message_delivery_status(&reply.id, DeliveryStatus::Sent, Some("777"), None)
            .unwrap();

        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[1].reply_to, None);
        assert_eq!(listed[2].reply_to.as_ref(), Some(&quote));

        let record = db.get_message_record(&conv.id, &reply.id).unwrap().unwrap();
        assert_eq!(record.external_id.as_deref(), Some("777"));
        assert_eq!(record.sender_name, "BeBot");
        assert!(
            db.get_message_record(&conv.id, "missing")
                .unwrap()
                .is_none()
        );

        let handles = db.list_conversation_sender_handles(&conv.id).unwrap();
        assert_eq!(
            handles,
            vec![
                ("阿强".to_string(), "10001".to_string()),
                ("小美".to_string(), "10002".to_string())
            ]
        );
    }

    fn image_attachment(name: &str) -> AttachmentDto {
        AttachmentDto {
            url: format!("/api/media/{name}"),
            mime_type: "image/png".to_string(),
            filename: name.to_string(),
            size_bytes: 42,
        }
    }

    #[test]
    fn assistant_messages_in_external_conversations_start_pending() {
        let db = Db::open_in_memory().unwrap();
        let web = db.create_web_conversation(Some("网页对话")).unwrap();
        let external = db
            .upsert_external_conversation(ChannelKind::Telegram, "chat-1", "私聊", false, "小明")
            .unwrap();

        let web_bot = db
            .append_message(&web.id, None, "assistant", "BeBot", "网页回复")
            .unwrap();
        assert_eq!(web_bot.delivery_status, None);
        let web_user = db
            .append_message(&web.id, None, "user", "你", "网页提问")
            .unwrap();
        assert_eq!(web_user.delivery_status, None);

        let user_msg = db
            .append_message(&external.id, Some("tg-1"), "user", "小明", "在吗")
            .unwrap();
        assert_eq!(user_msg.delivery_status, None);

        // An explicit external id on the assistant reply does not skip the pending state.
        let bot_msg = db
            .append_message(&external.id, Some("tg-2"), "assistant", "BeBot", "在的")
            .unwrap();
        assert_eq!(bot_msg.delivery_status, Some(DeliveryStatus::Pending));

        let listed = db.list_messages(&external.id, 10).unwrap();
        assert_eq!(listed[0].delivery_status, None);
        assert_eq!(listed[1].delivery_status, Some(DeliveryStatus::Pending));
        // The returned DTO matches what a fresh list returns.
        assert_eq!(listed[1].id, bot_msg.id);
        assert_eq!(listed[1].delivery_status, bot_msg.delivery_status);
    }

    #[test]
    fn set_message_delivery_status_writes_status_detail_and_external_id() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(ChannelKind::Qq, "group:9", "测试群", true, "阿强")
            .unwrap();
        let msg = db
            .append_message(&conv.id, None, "assistant", "BeBot", "早上好")
            .unwrap();
        assert_eq!(msg.delivery_status, Some(DeliveryStatus::Pending));

        db.set_message_delivery_status(
            &msg.id,
            DeliveryStatus::Partial,
            Some("plat-42"),
            Some("文本已送达，图片被拒绝"),
        )
        .unwrap();

        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(listed[0].delivery_status, Some(DeliveryStatus::Partial));
        let record = db.get_message_record(&conv.id, &msg.id).unwrap().unwrap();
        assert_eq!(record.external_id.as_deref(), Some("plat-42"));
        let detail = db
            .with_conn(|conn| {
                let value: Option<String> = conn.query_row(
                    "SELECT delivery_detail FROM messages WHERE id = ?1",
                    params![msg.id],
                    |row| row.get(0),
                )?;
                Ok(value)
            })
            .unwrap();
        assert_eq!(detail.as_deref(), Some("文本已送达，图片被拒绝"));

        // A later status change without a platform id keeps the id already stored.
        db.set_message_delivery_status(&msg.id, DeliveryStatus::Unknown, Some("  "), None)
            .unwrap();
        let record = db.get_message_record(&conv.id, &msg.id).unwrap().unwrap();
        assert_eq!(record.external_id.as_deref(), Some("plat-42"));
        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(listed[0].delivery_status, Some(DeliveryStatus::Unknown));
    }

    #[test]
    fn failed_delivery_rolls_the_conversation_preview_back() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(ChannelKind::Qq, "group:9", "测试群", true, "阿强")
            .unwrap();
        let preview = |db: &Db| {
            db.get_conversation(&conv.id)
                .unwrap()
                .unwrap()
                .last_message_preview
        };
        let updated_at = |db: &Db| db.get_conversation(&conv.id).unwrap().unwrap().updated_at;

        // A reply that fails while it is the only message leaves the preview empty.
        let lonely = db
            .append_message(&conv.id, None, "assistant", "BeBot", "只有这一条")
            .unwrap();
        assert_eq!(preview(&db), "只有这一条");
        let stamp_before = updated_at(&db);
        db.set_message_delivery_status(&lonely.id, DeliveryStatus::Failed, None, Some("平台拒绝"))
            .unwrap();
        assert_eq!(preview(&db), "");
        // Only the delivery result changed, so the conversation activity time stays put.
        assert_eq!(updated_at(&db), stamp_before);

        // A failed reply falls back to the newest message that was not a failed reply.
        db.append_message(&conv.id, None, "user", "阿强", "今天摸鱼")
            .unwrap();
        let failed = db
            .append_message(&conv.id, None, "assistant", "BeBot", "这条没送出去")
            .unwrap();
        assert_eq!(preview(&db), "这条没送出去");
        db.set_message_delivery_status(&failed.id, DeliveryStatus::Failed, None, Some("平台拒绝"))
            .unwrap();
        assert_eq!(preview(&db), "今天摸鱼");

        // Sent / Partial / Unknown keep the preview as the newest message.
        for status in [
            DeliveryStatus::Sent,
            DeliveryStatus::Partial,
            DeliveryStatus::Unknown,
        ] {
            let reply = db
                .append_message(&conv.id, None, "assistant", "BeBot", "送达状态测试")
                .unwrap();
            db.set_message_delivery_status(&reply.id, status, None, None)
                .unwrap();
            assert_eq!(preview(&db), "送达状态测试");
        }

        // An image-only reply that failed rolls back to the previous image-only preview rule.
        let image_conv = db
            .upsert_external_conversation(ChannelKind::Telegram, "chat-8", "私聊", false, "小明")
            .unwrap();
        db.append_message_with_attachments(
            &image_conv.id,
            None,
            "user",
            "小明",
            None,
            "",
            std::slice::from_ref(&image_attachment("cat.png")),
            None,
        )
        .unwrap();
        let image_reply = db
            .append_message(&image_conv.id, None, "assistant", "BeBot", "没送出去的回复")
            .unwrap();
        db.set_message_delivery_status(&image_reply.id, DeliveryStatus::Failed, None, None)
            .unwrap();
        assert_eq!(
            db.get_conversation(&image_conv.id)
                .unwrap()
                .unwrap()
                .last_message_preview,
            "[图片]"
        );
    }

    #[test]
    fn set_message_delivery_status_rejects_an_unknown_message_id() {
        let db = Db::open_in_memory().unwrap();
        let err = db
            .set_message_delivery_status("msg-does-not-exist", DeliveryStatus::Sent, None, None)
            .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)), "got {err:?}");
    }

    #[test]
    fn delivery_history_limit_skips_failed_attempts_but_keeps_unconfirmed_and_partial() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(ChannelKind::Telegram, "chat", "测试", false, "小明")
            .unwrap();
        let append = |role, content| {
            db.append_message(&conv.id, None, role, "测试", content)
                .unwrap()
        };
        let pending = append("assistant", "待确认");
        let unknown = append("assistant", "结果未知");
        db.set_message_delivery_status(&unknown.id, DeliveryStatus::Unknown, None, None)
            .unwrap();
        let partial = append("assistant", "部分送达");
        db.set_message_delivery_status(&partial.id, DeliveryStatus::Partial, Some("receipt"), None)
            .unwrap();
        for _ in 0..3 {
            let failed = append("assistant", "未送达");
            db.set_message_delivery_status(&failed.id, DeliveryStatus::Failed, None, None)
                .unwrap();
        }
        let current = append("user", "本轮");
        append("user", "下一轮");
        let history = db.list_context_before(&conv.id, &current.id, 3).unwrap();
        assert_eq!(
            history.into_iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![pending.id, unknown.id, partial.id]
        );
        assert_eq!(db.list_messages(&conv.id, 10).unwrap().len(), 8);

        let page = db.list_messages_before(&conv.id, &current.id, 2).unwrap();
        assert_eq!(page.len(), 2);
        assert!(
            page.iter()
                .all(|m| m.delivery_status == Some(DeliveryStatus::Failed))
        );
    }

    #[test]
    fn history_pages_use_the_same_order_as_the_latest_window() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(None).unwrap();
        let other = db.create_web_conversation(None).unwrap();
        let append = |conversation_id: &str, timestamp: &str| {
            let msg = db
                .append_message(conversation_id, None, "user", "测试", "消息")
                .unwrap();
            db.with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET created_at = ?1 WHERE id = ?2",
                    params![timestamp, msg.id],
                )?;
                Ok(())
            })
            .unwrap();
            msg.id
        };
        let same_time = "2026-01-02T00:00:00Z";
        let a = append(&conv.id, same_time);
        let b = append(&conv.id, same_time);
        let oldest = append(&conv.id, "2026-01-01T00:00:00Z");
        let newest = append(&conv.id, "2026-01-03T00:00:00Z");
        let foreign = append(&other.id, same_time);
        let ids = |page: Vec<ChatMessageDto>| page.into_iter().map(|m| m.id).collect::<Vec<_>>();
        assert_eq!(
            ids(db.list_messages(&conv.id, 2).unwrap()),
            vec![b.clone(), newest]
        );
        assert_eq!(
            ids(db.list_messages_before(&conv.id, &b, 2).unwrap()),
            vec![oldest.clone(), a]
        );
        assert!(
            db.list_messages_before(&conv.id, &oldest, 2)
                .unwrap()
                .is_empty()
        );
        assert!(
            db.list_messages_before(&conv.id, &foreign, 2)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn startup_reconciles_pending_external_deliveries_once_without_replacing_messages() {
        let dir = std::env::temp_dir().join(format!("bebot-recovery-{}", Uuid::new_v4().simple()));
        let path = dir.join("delivery.db");
        let (external, web_id, pending_id, stamp) = {
            let db = Db::open(&path).unwrap();
            let external = db
                .upsert_external_conversation(ChannelKind::Telegram, "chat", "测试", false, "小明")
                .unwrap();
            let web = db.create_web_conversation(None).unwrap();
            db.append_message(&web.id, None, "assistant", "BeBot", "本地回复")
                .unwrap();
            for status in [
                DeliveryStatus::Sent,
                DeliveryStatus::Partial,
                DeliveryStatus::Failed,
                DeliveryStatus::Unknown,
            ] {
                let msg = db
                    .append_message(&external.id, None, "assistant", "BeBot", status.as_str())
                    .unwrap();
                db.set_message_delivery_status(&msg.id, status, None, Some("原有结果"))
                    .unwrap();
            }
            let pending = db
                .append_message_with_refs(
                    &external.id,
                    None,
                    "assistant",
                    "BeBot",
                    "未确认的回复",
                    &[],
                    &[ToolCallDto {
                        id: "synthetic-tool".into(),
                        tool_name: "counter".into(),
                        summary: String::new(),
                        result_snippet: "执行结果".into(),
                        duration_label: String::new(),
                    }],
                    None,
                )
                .unwrap();
            let stamp = db
                .get_conversation(&external.id)
                .unwrap()
                .unwrap()
                .updated_at;
            (external.id, web.id, pending.id, stamp)
        };

        let db = Db::open(&path).unwrap();
        assert_eq!(db.reconcile_pending_external_deliveries().unwrap(), 1);
        assert_eq!(db.reconcile_pending_external_deliveries().unwrap(), 0);
        let messages = db.list_messages(&external, 10).unwrap();
        assert_eq!(
            messages
                .iter()
                .map(|m| m.delivery_status)
                .collect::<Vec<_>>(),
            vec![
                Some(DeliveryStatus::Sent),
                Some(DeliveryStatus::Partial),
                Some(DeliveryStatus::Failed),
                Some(DeliveryStatus::Unknown),
                Some(DeliveryStatus::Unknown),
            ]
        );
        let recovered = messages.last().unwrap();
        assert_eq!(recovered.id, pending_id);
        assert_eq!(recovered.tool_calls[0].result_snippet, "执行结果");
        assert_eq!(
            db.list_messages(&web_id, 10).unwrap()[0].delivery_status,
            None
        );
        let conv = db.get_conversation(&external).unwrap().unwrap();
        assert_eq!(conv.last_message_preview, "未确认的回复");
        assert_eq!(conv.updated_at, stamp);
        drop(db);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn delivery_status_survives_reopening_a_file_backed_database() {
        let dir = std::env::temp_dir().join(format!("bebot-delivery-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("delivery.db");

        let (conv_id, message_id) = {
            let db = Db::open(&path).unwrap();
            let conv = db
                .upsert_external_conversation(
                    ChannelKind::Telegram,
                    "chat-1",
                    "私聊",
                    false,
                    "小明",
                )
                .unwrap();
            let msg = db
                .append_message(&conv.id, None, "assistant", "BeBot", "早上好")
                .unwrap();
            db.set_message_delivery_status(
                &msg.id,
                DeliveryStatus::Failed,
                Some("tg-77"),
                Some("平台拒绝：chat not found"),
            )
            .unwrap();
            (conv.id, msg.id)
        };

        let db = Db::open(&path).unwrap();
        let listed = db.list_messages(&conv_id, 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, message_id);
        assert_eq!(listed[0].delivery_status, Some(DeliveryStatus::Failed));
        let record = db
            .get_message_record(&conv_id, &message_id)
            .unwrap()
            .unwrap();
        assert_eq!(record.external_id.as_deref(), Some("tg-77"));
        let detail: Option<String> = db
            .with_conn(|conn| {
                Ok(conn.query_row(
                    "SELECT delivery_detail FROM messages WHERE id = ?1",
                    params![message_id],
                    |row| row.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(detail.as_deref(), Some("平台拒绝：chat not found"));
        // The failed reply is not the conversation preview after the restart either.
        assert_eq!(
            db.get_conversation(&conv_id)
                .unwrap()
                .unwrap()
                .last_message_preview,
            ""
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn find_message_by_external_id_scopes_by_account_and_builds_quote_snapshots() {
        let db = Db::open_in_memory().unwrap();
        let group_a = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("acct-a"),
                "chat-1",
                "群聊",
                true,
                "阿强",
            )
            .unwrap();
        let group_b = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("acct-b"),
                "chat-1",
                "群聊",
                true,
                "小美",
            )
            .unwrap();

        // The same platform message id inside the same chat, under two different accounts.
        db.append_message_with_handle(
            &group_a.id,
            Some("9001"),
            "user",
            "阿强",
            Some("10001"),
            "今晚打桌游吗",
        )
        .unwrap();
        db.append_message_with_handle(
            &group_b.id,
            Some("9001"),
            "user",
            "小美",
            Some("10002"),
            "明晚开黑",
        )
        .unwrap();

        let found_a = db
            .find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9001")
            .unwrap()
            .expect("account A resolves its own message");
        assert_eq!(found_a.sender_name, "阿强");
        assert!(!found_a.is_assistant());

        let found_b = db
            .find_message_by_external_id(ChannelKind::Telegram, Some("acct-b"), "chat-1", "9001")
            .unwrap()
            .expect("account B resolves its own message");
        assert_eq!(found_b.sender_name, "小美");

        // Another account, another chat, another channel, and an empty id all miss.
        assert!(
            db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-c"), "chat-1", "9001")
                .unwrap()
                .is_none()
        );
        assert!(
            db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-2", "9001")
                .unwrap()
                .is_none()
        );
        assert!(
            db.find_message_by_external_id(ChannelKind::Qq, Some("acct-a"), "chat-1", "9001")
                .unwrap()
                .is_none()
        );
        assert!(
            db.find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "  ")
                .unwrap()
                .is_none()
        );

        // Assistant replies are recognised as such.
        db.append_message_with_handle(
            &group_a.id,
            Some("9002"),
            "assistant",
            "BeBot",
            None,
            "必须来！",
        )
        .unwrap();
        let bot = db
            .find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9002")
            .unwrap()
            .expect("assistant message found");
        assert!(bot.is_assistant());
        let snapshot = bot.quote_snapshot();
        assert_eq!(snapshot.message_id, bot.message_id);
        assert_eq!(snapshot.sender_name, "BeBot");
        assert_eq!(snapshot.snippet, "必须来！");

        // An image-only message snapshots as [图片]; long text is cut to 60 chars.
        db.append_message_with_attachments(
            &group_a.id,
            Some("9003"),
            "user",
            "阿强",
            Some("10001"),
            "",
            std::slice::from_ref(&image_attachment("dog.png")),
            None,
        )
        .unwrap();
        let image_only = db
            .find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9003")
            .unwrap()
            .unwrap();
        assert_eq!(image_only.quote_snapshot().snippet, "[图片]");

        let long_text = "话".repeat(80);
        db.append_message(&group_a.id, Some("9004"), "user", "阿强", &long_text)
            .unwrap();
        let long = db
            .find_message_by_external_id(ChannelKind::Telegram, Some("acct-a"), "chat-1", "9004")
            .unwrap()
            .unwrap();
        assert_eq!(
            long.quote_snapshot().snippet,
            format!("{}…", "话".repeat(60))
        );
    }

    #[test]
    fn migration_0011_backfills_sequence_and_resolves_legacy_cursor() {
        let dir = std::env::temp_dir().join(format!("bebot-mig11-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("old.db");
        {
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch(
                "CREATE TABLE _migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at TEXT NOT NULL);",
            )
            .unwrap();
            for (version, name, sql) in MIGRATIONS.iter().take(10) {
                conn.execute_batch(sql).unwrap();
                conn.execute(
                    "INSERT INTO _migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                    params![version, name, "2026-12-18T00:00:00+00:00"],
                )
                .unwrap();
            }
            conn.execute(
                "INSERT INTO conversations
                 (id, channel, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at, last_digest_at, last_digest_msg_created_at)
                 VALUES ('conv-old', 'web', NULL, '旧会话', 0, '[]', '', '2026-12-18T10:00:00+00:00', '2026-12-18T10:00:02+00:00', NULL, '2026-12-18T10:00:01+00:00')",
                [],
            )
            .unwrap();
            for (id, content, ts) in [
                ("m1", "第一条", "2026-12-18T10:00:00+00:00"),
                ("m2", "第二条", "2026-12-18T10:00:01+00:00"),
                ("m3", "第三条", "2026-12-18T10:00:01+00:00"),
            ] {
                conn.execute(
                    "INSERT INTO messages (id, conversation_id, sender_role, sender_name, content, created_at)
                     VALUES (?1, 'conv-old', 'user', '你', ?2, ?3)",
                    params![id, content, ts],
                )
                .unwrap();
            }
        }

        let db = Db::open(&path).unwrap();
        let rows = db.list_messages_for_digest("conv-old", 0, 10).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.seq).collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        let cursor = db
            .get_conversation_digest_cursor("conv-old")
            .unwrap()
            .unwrap();
        // Legacy timestamp cursor counted every message at or before 10:00:01 as handled.
        assert_eq!(cursor.last_msg_seq, 3);
        assert_eq!(
            db.count_pending_user_messages("conv-old", cursor.last_msg_seq)
                .unwrap(),
            0
        );

        // New inserts continue after the backfilled sequence.
        db.append_message("conv-old", None, "user", "你", "第四条")
            .unwrap();
        let rows = db.list_messages_for_digest("conv-old", 0, 10).unwrap();
        assert_eq!(
            rows.iter().map(|r| r.seq).collect::<Vec<_>>(),
            vec![1, 2, 3, 4]
        );
        assert_eq!(db.count_pending_user_messages("conv-old", 3).unwrap(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn chat_role(db: &Db) -> ModelRoleDto {
        db.list_model_roles()
            .unwrap()
            .into_iter()
            .find(|r| r.role == ModelRole::Chat)
            .unwrap()
    }

    fn role_of(db: &Db, role: ModelRole) -> ModelRoleDto {
        db.list_model_roles()
            .unwrap()
            .into_iter()
            .find(|r| r.role == role)
            .unwrap()
    }

    #[test]
    fn two_accounts_of_one_kind_keep_independent_conversations_for_the_same_group() {
        let db = Db::open_in_memory().unwrap();
        let first = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some("ch-qq"),
                "group:10001",
                "摸鱼一班",
                true,
                "阿强",
            )
            .unwrap();
        let second = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some("ch-qq-2"),
                "group:10001",
                "摸鱼一班",
                true,
                "阿强",
            )
            .unwrap();

        assert_ne!(
            first.id, second.id,
            "two accounts in one group own two conversations"
        );
        assert_eq!(first.channel_account_id.as_deref(), Some("ch-qq"));
        assert_eq!(second.channel_account_id.as_deref(), Some("ch-qq-2"));

        db.append_message(&first.id, None, "user", "阿强", "主号收到的消息")
            .unwrap();
        db.append_message(&second.id, None, "user", "阿强", "备用号收到的消息")
            .unwrap();
        db.append_message(&second.id, None, "user", "小红", "只在备用号说话")
            .unwrap();

        assert_eq!(db.list_messages(&first.id, 10).unwrap().len(), 1);
        assert_eq!(db.list_messages(&second.id, 10).unwrap().len(), 2);

        // A repeat inbound on one account reuses that account's conversation and leaves the
        // other account's title and participants alone.
        let again = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some("ch-qq"),
                "group:10001",
                "摸鱼一班（改名）",
                true,
                "小美",
            )
            .unwrap();
        assert_eq!(again.id, first.id);
        assert_eq!(again.title, "摸鱼一班（改名）");
        assert!(again.participants.contains(&"小美".to_string()));

        let other = db.get_conversation(&second.id).unwrap().unwrap();
        assert_eq!(other.title, "摸鱼一班");
        assert!(!other.participants.contains(&"小美".to_string()));
        assert_eq!(db.list_conversations().unwrap().len(), 3);
    }

    #[test]
    fn unowned_legacy_conversation_is_neither_adopted_nor_duplicated() {
        let db = Db::open_in_memory().unwrap();
        let legacy = db
            .upsert_external_conversation(ChannelKind::Telegram, "-100555", "旧群", true, "阿强")
            .unwrap();
        assert!(legacy.channel_account_id.is_none());
        db.append_message(&legacy.id, None, "user", "阿强", "旧历史")
            .unwrap();

        let owned = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("ch-tg"),
                "-100555",
                "旧群",
                true,
                "阿强",
            )
            .unwrap();
        assert_ne!(
            owned.id, legacy.id,
            "an account must not take over an unowned row"
        );
        assert_eq!(owned.channel_account_id.as_deref(), Some("ch-tg"));

        let reread = db.get_conversation(&legacy.id).unwrap().unwrap();
        assert!(
            reread.channel_account_id.is_none(),
            "the legacy owner stays unknown"
        );
        assert_eq!(db.list_messages(&legacy.id, 10).unwrap().len(), 1);
        assert!(db.list_messages(&owned.id, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn concurrent_inbound_for_one_identity_creates_a_single_conversation() {
        let db = Db::open_in_memory().unwrap();
        let mut tasks = Vec::new();
        for i in 0..8 {
            let db = db.clone();
            tasks.push(tokio::spawn(async move {
                let speaker = format!("用户{i}");
                db.upsert_external_conversation_for_account(
                    ChannelKind::Qq,
                    Some("ch-qq"),
                    "group:888",
                    "并发群",
                    true,
                    &speaker,
                )
            }));
        }

        let mut ids = Vec::new();
        for task in tasks {
            ids.push(task.await.unwrap().unwrap().id);
        }
        assert!(
            ids.windows(2).all(|pair| pair[0] == pair[1]),
            "one identity must resolve to one conversation: {ids:?}"
        );

        let rows: Vec<_> = db
            .list_conversations()
            .unwrap()
            .into_iter()
            .filter(|c| {
                c.channel == ChannelKind::Qq && c.external_id.as_deref() == Some("group:888")
            })
            .collect();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].channel_account_id.as_deref(), Some("ch-qq"));
        assert_eq!(rows[0].participants.len(), 9, "8 speakers + BeBot");
    }

    #[test]
    fn disabling_one_account_leaves_the_other_account_conversation_untouched() {
        let db = Db::open_in_memory().unwrap();
        let main = db
            .create_channel(ChannelKind::Qq, "QQ 主号", true, "", None, None)
            .unwrap();
        let backup = db
            .create_channel(ChannelKind::Qq, "QQ 备用号", true, "", None, None)
            .unwrap();

        let main_conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some(&main.id),
                "group:42",
                "桌游群",
                true,
                "阿强",
            )
            .unwrap();
        let backup_conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some(&backup.id),
                "group:42",
                "桌游群",
                true,
                "阿强",
            )
            .unwrap();
        db.append_message(&main_conv.id, None, "user", "阿强", "主号历史")
            .unwrap();
        db.append_message(&backup_conv.id, None, "user", "阿强", "备用号历史")
            .unwrap();

        db.update_channel(&main.id, None, Some(false), None, None, false, None, None)
            .unwrap();
        assert!(!db.get_channel(&main.id).unwrap().unwrap().enabled);

        // The account that is still enabled keeps receiving into its own conversation.
        let again = db
            .upsert_external_conversation_for_account(
                ChannelKind::Qq,
                Some(&backup.id),
                "group:42",
                "桌游群",
                true,
                "小红",
            )
            .unwrap();
        assert_eq!(again.id, backup_conv.id);
        db.append_message(&backup_conv.id, None, "user", "小红", "备用号新消息")
            .unwrap();
        assert_eq!(db.list_messages(&backup_conv.id, 10).unwrap().len(), 2);

        // The disabled account keeps its history and its owner.
        let stopped = db.get_conversation(&main_conv.id).unwrap().unwrap();
        assert_eq!(
            stopped.channel_account_id.as_deref(),
            Some(main.id.as_str())
        );
        assert_eq!(db.list_messages(&main_conv.id, 10).unwrap().len(), 1);
    }

    #[test]
    fn migration_0012_preserves_legacy_data_and_enforces_account_identity() {
        let dir = std::env::temp_dir().join(format!("bebot-mig12-{}", Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("legacy.db");
        let ts = "2026-12-18T10:00:00+00:00";

        {
            let conn = Connection::open(&path).unwrap();
            conn.pragma_update(None, "foreign_keys", "ON").unwrap();
            conn.execute_batch(
                "CREATE TABLE _migrations (version INTEGER PRIMARY KEY, name TEXT NOT NULL, applied_at TEXT NOT NULL);",
            )
            .unwrap();
            for (version, name, sql) in MIGRATIONS.iter().take(11) {
                conn.execute_batch(sql).unwrap();
                conn.execute(
                    "INSERT INTO _migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                    params![version, name, ts],
                )
                .unwrap();
            }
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
            ))
            .unwrap();
        }

        let db = Db::open(&path).unwrap();
        let count = |sql: &str| -> i64 {
            db.with_conn(|conn| Ok(conn.query_row(sql, [], |r| r.get(0))?))
                .unwrap()
        };

        // Every row survives the table rebuild, and so does every association.
        assert_eq!(count("SELECT COUNT(*) FROM conversations"), 3);
        assert_eq!(count("SELECT COUNT(*) FROM messages"), 3);
        assert_eq!(
            count("SELECT COUNT(*) FROM routines WHERE conversation_id = 'conv-legacy'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM episodes WHERE conversation_id = 'conv-legacy'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM group_lore WHERE conversation_id = 'conv-legacy'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM person_memories WHERE conversation_id = 'conv-legacy'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM chat_policies WHERE external_id = '-100777'"),
            1
        );

        let legacy = db.get_conversation("conv-legacy").unwrap().unwrap();
        assert!(
            legacy.channel_account_id.is_none(),
            "an unknown legacy owner must not be guessed"
        );
        assert_eq!(legacy.title, "旧群");
        let legacy_messages = db.list_messages("conv-legacy", 10).unwrap();
        assert_eq!(legacy_messages.len(), 2);
        let reply = legacy_messages
            .iter()
            .find(|m| m.id == "m2")
            .and_then(|m| m.reply_to.clone())
            .expect("quoted reply snapshot survives the rebuild");
        assert_eq!(reply.message_id, "m1");
        assert_eq!(reply.sender_name, "阿强");
        assert_eq!(
            db.get_conversation_digest_cursor("conv-legacy")
                .unwrap()
                .unwrap()
                .last_msg_seq,
            2
        );
        assert_eq!(
            db.get_conversation("conv-owned")
                .unwrap()
                .unwrap()
                .channel_account_id
                .as_deref(),
            Some("ch-tg-a")
        );
        assert_eq!(
            db.get_conversation("conv-web")
                .unwrap()
                .unwrap()
                .channel_account_id
                .as_deref(),
            Some("ch-web")
        );

        // The old UNIQUE(channel, external_id) autoindex is gone; the new identity index and the
        // primary key autoindex are what is left.
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND tbl_name = 'conversations' AND name LIKE 'sqlite_autoindex%'"
            ),
            1,
            "only the primary key autoindex remains"
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_conversations_external_identity'"
            ),
            1
        );
        assert_eq!(
            count(
                "SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_conversations_updated'"
            ),
            1
        );

        // Referential and structural integrity hold after the rebuild.
        let fk_violations = db
            .with_conn(|conn| {
                let mut stmt = conn.prepare("PRAGMA foreign_key_check")?;
                let rows = stmt.query_map([], |_| Ok(()))?;
                let mut seen = 0;
                for row in rows {
                    row?;
                    seen += 1;
                }
                Ok(seen)
            })
            .unwrap();
        assert_eq!(fk_violations, 0, "PRAGMA foreign_key_check must be empty");
        let integrity: String = db
            .with_conn(|conn| Ok(conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?))
            .unwrap();
        assert_eq!(integrity, "ok");

        // The upgraded database supports the new multi-account identity.
        let unowned = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "-100777",
                "旧群",
                true,
                "阿强",
            )
            .unwrap();
        assert_eq!(
            unowned.id, "conv-legacy",
            "the unowned identity keeps its own slot"
        );
        let account_a = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("ch-tg-a"),
                "-100777",
                "旧群",
                true,
                "阿强",
            )
            .unwrap();
        assert_ne!(
            account_a.id, "conv-legacy",
            "an account must not adopt the unowned row"
        );
        let account_b = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("ch-tg-b"),
                "-100777",
                "旧群",
                true,
                "阿强",
            )
            .unwrap();
        assert_ne!(account_b.id, account_a.id);
        assert_eq!(account_b.channel_account_id.as_deref(), Some("ch-tg-b"));
        let existing_owned = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("ch-tg-a"),
                "-100778",
                "旧群",
                true,
                "阿强",
            )
            .unwrap();
        assert_eq!(
            existing_owned.id, "conv-owned",
            "an already owned row is reused by its account"
        );
        assert_eq!(db.list_conversations().unwrap().len(), 5);

        // Duplicate identities are rejected at the database level, for owned and unowned rows.
        let duplicate = |account: Option<&str>| -> AppResult<usize> {
            db.with_conn(|conn| {
                Ok(conn.execute(
                    "INSERT INTO conversations
                     (id, channel, channel_account_id, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at)
                     VALUES (?1, 'telegram', ?2, '-100777', '重复', 1, '[]', '', ?3, ?3)",
                    params![format!("conv-dup-{}", Uuid::new_v4().simple()), account, ts],
                )?)
            })
        };
        assert!(
            duplicate(Some("ch-tg-b")).is_err(),
            "same channel + account + external id must be rejected"
        );
        assert!(
            duplicate(None).is_err(),
            "two unowned rows for one external chat must be rejected"
        );
        assert!(duplicate(Some("ch-tg-c")).is_ok());

        // Independent web conversations keep their own identity slot.
        let web_a = db.create_web_conversation(Some("网页 1")).unwrap();
        let web_b = db.create_web_conversation(Some("网页 2")).unwrap();
        assert_ne!(web_a.id, web_b.id);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn model_ids_stay_unique_within_a_provider() {
        let db = Db::open_in_memory().unwrap();
        let duplicated = vec![
            ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual"),
            ModelConfigDto::conservative_gpt56_sol(" gpt-4.1-mini ", "manual"),
        ];
        let err = db
            .create_provider(
                "Dup",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                &duplicated,
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("模型 ID 重复：gpt-4.1-mini"),
            "{err}"
        );
        assert!(db.list_providers().unwrap().is_empty());

        let created = db
            .create_provider(
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                &[ModelConfigDto::conservative_gpt56_sol(
                    "gpt-4.1-mini",
                    "manual",
                )],
            )
            .unwrap();

        let err = db
            .update_provider(
                &created.id,
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                None,
                &[
                    ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual"),
                    ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual"),
                ],
            )
            .unwrap_err();
        assert!(
            err.to_string().contains("模型 ID 重复：gpt-4.1-mini"),
            "{err}"
        );

        // The rejected update left the stored provider untouched.
        let reloaded = db.get_provider(&created.id).unwrap().unwrap();
        assert_eq!(reloaded.models, vec!["gpt-4.1-mini".to_string()]);
    }

    #[test]
    fn provider_edit_rebinds_an_unambiguous_rename_and_clears_an_ambiguous_one() {
        let db = Db::open_in_memory().unwrap();
        let mut old_chat = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual");
        old_chat.display_name = "GPT-4.1 Mini".to_string();
        let mut old_other = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-nano", "manual");
        old_other.display_name = "GPT-4.1 Nano".to_string();
        let provider = db
            .create_provider(
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                &[old_chat, old_other.clone()],
            )
            .unwrap();
        assert_eq!(chat_role(&db).model.as_deref(), Some("gpt-4.1-mini"));

        // Unambiguous rename: one new id carries the old display name.
        let mut renamed = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini-2026", "manual");
        renamed.display_name = "GPT-4.1 Mini".to_string();
        db.update_provider(
            &provider.id,
            "Main",
            ProviderProtocol::OpenaiCompletions,
            "https://example.com/v1",
            None,
            &[renamed.clone(), old_other],
        )
        .unwrap();
        let role = chat_role(&db);
        assert_eq!(role.provider_id.as_deref(), Some(provider.id.as_str()));
        assert_eq!(role.model.as_deref(), Some("gpt-4.1-mini-2026"));
        let (resolved_provider, resolved_model) =
            db.resolve_role_target(ModelRole::Chat).unwrap().unwrap();
        assert_eq!(resolved_model, "gpt-4.1-mini-2026");
        assert_eq!(resolved_provider.id, provider.id);

        // Ambiguous rename: two new ids share the old display name, so the binding is cleared
        // instead of guessed and the role asks for a fresh choice.
        let mut twin_a = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini-a", "manual");
        twin_a.display_name = "GPT-4.1 Mini".to_string();
        let mut twin_b = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini-b", "manual");
        twin_b.display_name = "GPT-4.1 Mini".to_string();
        db.update_provider(
            &provider.id,
            "Main",
            ProviderProtocol::OpenaiCompletions,
            "https://example.com/v1",
            None,
            &[twin_a, twin_b],
        )
        .unwrap();
        let role = chat_role(&db);
        assert_eq!(role.provider_id, None);
        assert_eq!(role.model, None);
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_none());
    }

    #[test]
    fn rename_clears_roles_when_the_new_model_cannot_be_bound() {
        for incompatible in [false, true] {
            let db = Db::open_in_memory().unwrap();
            let mut original = ModelConfigDto::conservative_gpt56_sol("old-model", "manual");
            original.display_name = "Renamed model".to_string();
            let provider = db
                .create_provider(
                    "Main",
                    ProviderProtocol::OpenaiCompletions,
                    "https://example.com/v1",
                    "fixture-key",
                    &[original.clone()],
                )
                .unwrap();
            assert_eq!(chat_role(&db).model.as_deref(), Some("old-model"));
            let mut renamed = original;
            renamed.id = "new-model".to_string();
            if incompatible {
                renamed.category = ModelCategory::Image;
                renamed.output_modalities = vec![OutputModality::Image];
            } else {
                renamed.enabled = false;
            }
            db.update_provider(
                &provider.id,
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                None,
                &[renamed],
            )
            .unwrap();
            let role = chat_role(&db);
            assert_eq!((role.provider_id, role.model), (None, None));
            assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_none());
        }
    }

    #[test]
    fn role_binding_is_cleared_when_the_only_matching_display_name_is_a_known_id() {
        let db = Db::open_in_memory().unwrap();
        let mut first = ModelConfigDto::conservative_gpt56_sol("model-a", "manual");
        first.display_name = "同名模型".to_string();
        let mut second = ModelConfigDto::conservative_gpt56_sol("model-b", "manual");
        second.display_name = "同名模型".to_string();
        let provider = db
            .create_provider(
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                &[first, second.clone()],
            )
            .unwrap();
        assert_eq!(chat_role(&db).model.as_deref(), Some("model-a"));

        // model-a disappears and model-b is the only model carrying the old display name, but
        // model-b was already a known id before the edit, so this is a deletion, not a rename.
        db.update_provider(
            &provider.id,
            "Main",
            ProviderProtocol::OpenaiCompletions,
            "https://example.com/v1",
            None,
            &[second],
        )
        .unwrap();
        let role = chat_role(&db);
        assert_eq!(role.provider_id, None);
        assert_eq!(role.model, None);
    }

    #[test]
    fn disabled_bound_model_reports_an_error_and_re_enabling_restores_it() {
        let db = Db::open_in_memory().unwrap();
        let enabled_cfg = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual");
        let provider = db
            .create_provider(
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                std::slice::from_ref(&enabled_cfg),
            )
            .unwrap();
        assert_eq!(
            db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1,
            "gpt-4.1-mini"
        );

        let mut disabled_cfg = enabled_cfg.clone();
        disabled_cfg.enabled = false;
        db.update_provider(
            &provider.id,
            "Main",
            ProviderProtocol::OpenaiCompletions,
            "https://example.com/v1",
            None,
            &[disabled_cfg],
        )
        .unwrap();

        // The binding is kept, and resolution reports the disabled state instead of falling back.
        assert_eq!(
            chat_role(&db).model.as_deref(),
            Some("gpt-4.1-mini"),
            "a disabled model keeps its binding"
        );
        let err = db.resolve_role_target(ModelRole::Chat).unwrap_err();
        assert!(err.to_string().contains("已被禁用"), "{err}");

        // Re-enabling the model restores the same target.
        db.update_provider(
            &provider.id,
            "Main",
            ProviderProtocol::OpenaiCompletions,
            "https://example.com/v1",
            None,
            &[enabled_cfg],
        )
        .unwrap();
        assert_eq!(
            db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1,
            "gpt-4.1-mini"
        );
    }

    #[test]
    fn provider_with_no_enabled_chat_model_does_not_auto_assign_chat() {
        let db = Db::open_in_memory().unwrap();
        let mut disabled = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual");
        disabled.enabled = false;
        let image = ModelConfigDto::conservative_gpt56_sol("imagen-3.0-generate-002", "manual");
        assert_eq!(image.category, ModelCategory::Image);

        db.create_provider(
            "Main",
            ProviderProtocol::Gemini,
            "https://generativelanguage.googleapis.com/v1beta",
            "AIza-test",
            &[disabled, image],
        )
        .unwrap();

        let role = chat_role(&db);
        assert_eq!(
            role.provider_id, None,
            "no enabled chat model, no assignment"
        );
        assert_eq!(role.model, None);
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_none());
    }

    #[test]
    fn role_binding_validates_provider_model_state_and_capability() {
        let db = Db::open_in_memory().unwrap();
        let chat_cfg = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual");
        let image_cfg = ModelConfigDto::conservative_gpt56_sol("imagen-3.0-generate-002", "manual");
        let mut disabled_cfg = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-nano", "manual");
        disabled_cfg.enabled = false;
        let provider = db
            .create_provider(
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                &[chat_cfg, image_cfg.clone(), disabled_cfg],
            )
            .unwrap();
        let pid = provider.id.as_str();

        let err = db
            .update_model_role(ModelRole::Chat, Some("prov-missing"), Some("gpt-4.1-mini"))
            .unwrap_err();
        assert!(err.to_string().contains("未找到该模型提供商"), "{err}");

        let err = db
            .update_model_role(ModelRole::Chat, Some(pid), Some("gpt-404"))
            .unwrap_err();
        assert!(err.to_string().contains("不存在模型：gpt-404"), "{err}");

        let err = db
            .update_model_role(ModelRole::Chat, Some(pid), Some("gpt-4.1-nano"))
            .unwrap_err();
        assert!(err.to_string().contains("已禁用"), "{err}");

        let err = db
            .update_model_role(ModelRole::Chat, Some(pid), Some("imagen-3.0-generate-002"))
            .unwrap_err();
        assert!(err.to_string().contains("能力不适用于"), "{err}");

        let err = db
            .update_model_role(ModelRole::Image, Some(pid), Some("gpt-4.1-mini"))
            .unwrap_err();
        assert!(err.to_string().contains("能力不适用于"), "{err}");

        let err = db
            .update_model_role(ModelRole::Chat, Some(pid), None)
            .unwrap_err();
        assert!(err.to_string().contains("缺少模型"), "{err}");

        let err = db
            .update_model_role(ModelRole::Chat, None, Some("gpt-4.1-mini"))
            .unwrap_err();
        assert!(err.to_string().contains("缺少提供商"), "{err}");

        // None of the rejected calls moved the chat binding.
        assert_eq!(chat_role(&db).model.as_deref(), Some("gpt-4.1-mini"));

        // Valid bindings resolve to the intended targets, and clearing is still allowed.
        db.update_model_role(ModelRole::Memory, Some(pid), Some("gpt-4.1-mini"))
            .unwrap();
        db.update_model_role(ModelRole::Image, Some(pid), Some(&image_cfg.id))
            .unwrap();
        assert_eq!(
            db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1,
            "gpt-4.1-mini"
        );
        assert_eq!(
            db.resolve_role_target(ModelRole::Memory)
                .unwrap()
                .unwrap()
                .1,
            "gpt-4.1-mini"
        );
        assert_eq!(
            db.resolve_role_target(ModelRole::Image).unwrap().unwrap().1,
            image_cfg.id
        );

        db.update_model_role(ModelRole::Image, None, None).unwrap();
        assert_eq!(role_of(&db, ModelRole::Image).provider_id, None);
        assert!(db.resolve_role_target(ModelRole::Image).unwrap().is_none());
    }

    #[test]
    fn memory_role_falls_back_only_when_truly_unconfigured() {
        let db = Db::open_in_memory().unwrap();
        let chat_cfg = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual");
        let aux_cfg = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-nano", "manual");
        let provider = db
            .create_provider(
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                &[chat_cfg.clone(), aux_cfg.clone()],
            )
            .unwrap();

        // Unconfigured memory reports no target, which is what lets the gateway use chat.
        let memory = role_of(&db, ModelRole::Memory);
        assert_eq!(memory.provider_id, None);
        assert_eq!(memory.model, None);
        assert!(db.resolve_role_target(ModelRole::Memory).unwrap().is_none());

        // A configured memory binding that became invalid is an error, never a chat fallback.
        db.update_model_role(ModelRole::Memory, Some(&provider.id), Some("gpt-4.1-nano"))
            .unwrap();
        assert_eq!(
            db.resolve_role_target(ModelRole::Memory)
                .unwrap()
                .unwrap()
                .1,
            "gpt-4.1-nano"
        );
        let mut disabled_aux = aux_cfg;
        disabled_aux.enabled = false;
        db.update_provider(
            &provider.id,
            "Main",
            ProviderProtocol::OpenaiCompletions,
            "https://example.com/v1",
            None,
            &[chat_cfg, disabled_aux],
        )
        .unwrap();
        let err = db.resolve_role_target(ModelRole::Memory).unwrap_err();
        assert!(err.to_string().contains("已被禁用"), "{err}");
        assert_eq!(
            db.resolve_role_target(ModelRole::Chat).unwrap().unwrap().1,
            "gpt-4.1-mini",
            "chat stays resolvable while memory is broken"
        );
    }

    #[test]
    fn deleting_a_provider_clears_the_roles_bound_to_it() {
        let db = Db::open_in_memory().unwrap();
        let cfg = ModelConfigDto::conservative_gpt56_sol("gpt-4.1-mini", "manual");
        let provider = db
            .create_provider(
                "Main",
                ProviderProtocol::OpenaiCompletions,
                "https://example.com/v1",
                "sk-1",
                &[cfg],
            )
            .unwrap();
        db.update_model_role(ModelRole::Memory, Some(&provider.id), Some("gpt-4.1-mini"))
            .unwrap();
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_some());
        assert!(db.resolve_role_target(ModelRole::Memory).unwrap().is_some());

        db.delete_provider(&provider.id).unwrap();
        for role in db.list_model_roles().unwrap() {
            assert_eq!(role.provider_id, None, "{}", role.role.as_str());
            assert_eq!(role.model, None, "{}", role.role.as_str());
        }
        assert!(db.resolve_role_target(ModelRole::Chat).unwrap().is_none());
        assert!(db.resolve_role_target(ModelRole::Memory).unwrap().is_none());
        assert!(db.resolve_role_target(ModelRole::Image).unwrap().is_none());
    }

    // ── P2-07: single-row reads ─────────────────────────────────────────────

    #[test]
    fn get_lore_and_get_episode_return_the_same_dto_as_the_list() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(ChannelKind::Telegram, "-101", "单行读取", true, "群友")
            .unwrap();
        let lore = db
            .create_lore(
                "群聊",
                ChannelKind::Telegram,
                "梗",
                "含义",
                Some("来源"),
                Some(&conv.id),
            )
            .unwrap();
        let episode = db
            .create_episode(
                "话题",
                "范围",
                ChannelKind::Telegram,
                EpisodeStatus::Open,
                "摘要",
                Some(&conv.id),
            )
            .unwrap();

        let listed_lore = db
            .list_lore()
            .unwrap()
            .into_iter()
            .find(|l| l.id == lore.id)
            .unwrap();
        let fetched_lore = db.get_lore(&lore.id).unwrap().unwrap();
        assert_eq!(fetched_lore.id, listed_lore.id);
        assert_eq!(fetched_lore.group_name, listed_lore.group_name);
        assert_eq!(fetched_lore.channel, listed_lore.channel);
        assert_eq!(fetched_lore.conversation_id, listed_lore.conversation_id);
        assert_eq!(fetched_lore.source_missing, listed_lore.source_missing);
        assert_eq!(fetched_lore.phrase, listed_lore.phrase);
        assert_eq!(fetched_lore.meaning, listed_lore.meaning);
        assert_eq!(fetched_lore.origin, listed_lore.origin);
        assert_eq!(fetched_lore.updated_at, listed_lore.updated_at);

        let listed_episode = db
            .list_episodes()
            .unwrap()
            .into_iter()
            .find(|e| e.id == episode.id)
            .unwrap();
        let fetched_episode = db.get_episode(&episode.id).unwrap().unwrap();
        assert_eq!(fetched_episode.id, listed_episode.id);
        assert_eq!(fetched_episode.title, listed_episode.title);
        assert_eq!(fetched_episode.status, listed_episode.status);
        assert_eq!(
            fetched_episode.conversation_id,
            listed_episode.conversation_id
        );
        assert_eq!(
            fetched_episode.source_missing,
            listed_episode.source_missing
        );
        assert_eq!(fetched_episode.summary, listed_episode.summary);

        assert!(db.get_lore("missing").unwrap().is_none());
        assert!(db.get_episode("missing").unwrap().is_none());

        // A deleted source conversation is still reported as a missing source.
        db.delete_conversations(std::slice::from_ref(&conv.id), false)
            .unwrap();
        assert!(db.get_lore(&lore.id).unwrap().unwrap().source_missing);
        assert!(db.get_episode(&episode.id).unwrap().unwrap().source_missing);
    }

    #[test]
    fn get_person_matches_the_list_entry_including_identity_order() {
        let db = Db::open_in_memory().unwrap();
        let person = db
            .create_person(
                "单行人物",
                Some("别名"),
                "常驻群友",
                "简介",
                &["标签".to_string()],
            )
            .unwrap();
        db.link_person_identity(&person.id, ChannelKind::Telegram, "tg-one", "一")
            .unwrap();
        db.link_person_identity(&person.id, ChannelKind::Qq, "qq-one", "二")
            .unwrap();
        let _other = db.create_person("别人", None, "常驻群友", "", &[]).unwrap();

        let listed = db
            .list_people()
            .unwrap()
            .into_iter()
            .find(|p| p.id == person.id)
            .unwrap();
        let fetched = db.get_person(&person.id).unwrap().unwrap();
        assert_eq!(fetched.id, listed.id);
        assert_eq!(fetched.name, listed.name);
        assert_eq!(fetched.nickname, listed.nickname);
        assert_eq!(fetched.relationship, listed.relationship);
        assert_eq!(fetched.summary, listed.summary);
        assert_eq!(fetched.traits, listed.traits);
        assert_eq!(fetched.last_seen_at, listed.last_seen_at);
        assert_eq!(fetched.identities.len(), listed.identities.len());
        for (got, expected) in fetched.identities.iter().zip(listed.identities.iter()) {
            assert_eq!(got.id, expected.id);
            assert_eq!(got.channel, expected.channel);
            assert_eq!(got.handle, expected.handle);
            assert_eq!(got.display_name, expected.display_name);
        }
        assert!(db.get_person("missing").unwrap().is_none());
    }

    #[test]
    fn digest_upserts_only_touch_their_own_conversation() {
        let db = Db::open_in_memory().unwrap();
        let conv_a = db
            .upsert_external_conversation(ChannelKind::Telegram, "group-a", "桌游群", true, "甲")
            .unwrap();
        let conv_b = db
            .upsert_external_conversation(ChannelKind::Telegram, "group-b", "桌游群", true, "乙")
            .unwrap();
        let lore_a = db
            .create_lore(
                "桌游群",
                ChannelKind::Telegram,
                "同一个梗",
                "A 的含义",
                Some("A 来源"),
                Some(&conv_a.id),
            )
            .unwrap();
        let lore_b = db
            .create_lore(
                "桌游群",
                ChannelKind::Telegram,
                "同一个梗",
                "B 的含义",
                Some("B 来源"),
                Some(&conv_b.id),
            )
            .unwrap();
        let episode_a = db
            .create_episode(
                "同一个话题",
                "范围",
                ChannelKind::Telegram,
                EpisodeStatus::Open,
                "A 摘要",
                Some(&conv_a.id),
            )
            .unwrap();
        let episode_b = db
            .create_episode(
                "同一个话题",
                "范围",
                ChannelKind::Telegram,
                EpisodeStatus::Open,
                "B 摘要",
                Some(&conv_b.id),
            )
            .unwrap();

        let updated = db
            .upsert_lore_from_digest(
                "桌游群",
                ChannelKind::Telegram,
                "同一个梗",
                "B 新含义",
                None,
                &conv_b.id,
            )
            .unwrap();
        assert_eq!(updated.id, lore_b.id);
        assert_eq!(updated.origin.as_deref(), Some("B 来源"));
        assert_eq!(db.list_lore().unwrap().len(), 2);
        let untouched = db.get_lore(&lore_a.id).unwrap().unwrap();
        assert_eq!(untouched.meaning, "A 的含义");

        let renamed = db
            .upsert_external_conversation(
                ChannelKind::Telegram,
                "group-b",
                "新版桌游群",
                true,
                "乙",
            )
            .unwrap();
        assert_eq!(renamed.id, conv_b.id);
        let deduped = db
            .upsert_lore_from_digest(
                &conv_b.title,
                ChannelKind::Telegram,
                "  同一个梗  ",
                "B 新含义",
                None,
                &renamed.id,
            )
            .unwrap();
        assert_eq!(deduped.id, lore_b.id);
        assert_eq!(deduped.origin.as_deref(), Some("B 来源"));
        let stored = db.get_lore(&lore_b.id).unwrap().unwrap();
        assert_eq!(stored.group_name, renamed.title);
        assert_eq!(stored.meaning, "B 新含义");
        assert_eq!(db.list_lore().unwrap().len(), 2);

        // A phrase that matches nothing creates one new row in that conversation only.
        let created = db
            .upsert_lore_from_digest(
                &renamed.title,
                ChannelKind::Telegram,
                "全新的梗",
                "新含义",
                None,
                &conv_b.id,
            )
            .unwrap();
        assert_ne!(created.id, lore_a.id);
        assert_ne!(created.id, lore_b.id);
        assert_eq!(db.list_lore().unwrap().len(), 3);

        let updated_episode = db
            .upsert_episode_from_digest(
                "同一个话题",
                "范围",
                ChannelKind::Telegram,
                EpisodeStatus::Resolved,
                "B 新摘要",
                &conv_b.id,
            )
            .unwrap();
        assert_eq!(updated_episode.id, episode_b.id);
        assert_eq!(updated_episode.status, EpisodeStatus::Resolved);
        assert_eq!(db.list_episodes().unwrap().len(), 2);
        let untouched_episode = db.get_episode(&episode_a.id).unwrap().unwrap();
        assert_eq!(untouched_episode.summary, "A 摘要");
        assert_eq!(untouched_episode.status, EpisodeStatus::Open);

        let created_episode = db
            .upsert_episode_from_digest(
                "另一个话题",
                "范围",
                ChannelKind::Telegram,
                EpisodeStatus::Open,
                "新摘要",
                &conv_b.id,
            )
            .unwrap();
        assert_ne!(created_episode.id, episode_a.id);
        assert_ne!(created_episode.id, episode_b.id);
        assert_eq!(db.list_episodes().unwrap().len(), 3);
    }

    #[test]
    fn append_person_memory_returns_the_row_it_wrote() {
        let db = Db::open_in_memory().unwrap();
        let person = db
            .create_person("记忆人物", None, "常驻群友", "", &[])
            .unwrap();
        let created = db
            .append_person_memory(
                &person.id,
                "2026-03-04",
                "  记住这件事  ",
                Some(" 手动 "),
                None,
            )
            .unwrap();
        assert_eq!(created.person_id, person.id);
        assert_eq!(created.event_date, "2026-03-04");
        assert_eq!(created.event_text, "记住这件事");
        assert_eq!(created.source_label.as_deref(), Some("手动"));
        assert_eq!(created.conversation_id, None);

        let stored = db.list_person_memories(&person.id).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, created.id);
        assert_eq!(stored[0].event_text, created.event_text);
        assert_eq!(stored[0].source_label, created.source_label);
        assert_eq!(stored[0].created_at, created.created_at);

        // An empty label / conversation is stored as NULL, not as an empty string.
        let bare = db
            .append_person_memory(&person.id, "", "第二个事件", Some("   "), Some(""))
            .unwrap();
        assert_eq!(bare.source_label, None);
        assert_eq!(bare.conversation_id, None);
        assert_eq!(db.list_person_memories(&person.id).unwrap().len(), 2);

        let err = db
            .append_person_memory("missing-person", "2026-03-04", "事件", None, None)
            .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
        let err = db
            .append_person_memory(&person.id, "2026-03-04", "   ", None, None)
            .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[test]
    fn person_memory_edit_and_delete_require_the_owning_person() {
        let db = Db::open_in_memory().unwrap();
        let owner = db
            .create_person("记忆主人", None, "常驻群友", "", &[])
            .unwrap();
        let other = db
            .create_person("另一个人", None, "常驻群友", "", &[])
            .unwrap();
        let first = db
            .append_person_memory(&owner.id, "2026-03-01", "一起熬夜", None, None)
            .unwrap();
        let second = db
            .append_person_memory(&owner.id, "2026-03-20", "换了个键盘", None, None)
            .unwrap();

        // Another person's timeline cannot reach this entry, for edit or for delete.
        let err = db
            .update_person_memory(&other.id, &first.id, "2026-03-09", "被改掉")
            .unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
        let err = db.delete_person_memory(&other.id, &first.id).unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
        assert_eq!(db.list_person_memories(&owner.id).unwrap().len(), 2);

        // Moving the later entry to an earlier date re-sorts the timeline, and the
        // rewritten row keeps the provenance it was created with.
        let moved = db
            .update_person_memory(&owner.id, &second.id, "2026-02-01", "  换成静音键盘  ")
            .unwrap();
        assert_eq!(moved.event_date, "2026-02-01");
        assert_eq!(moved.event_text, "换成静音键盘");
        assert_eq!(moved.created_at, second.created_at);
        assert_eq!(
            db.list_person_memories(&owner.id)
                .unwrap()
                .into_iter()
                .map(|entry| entry.id)
                .collect::<Vec<_>>(),
            vec![second.id.clone(), first.id.clone()]
        );

        let err = db
            .update_person_memory(&owner.id, &first.id, "2026-03-01", "  ")
            .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));

        // The deleted entry leaves the hot-path read, so it is never recalled again.
        let recent_before = db.list_recent_person_memories(&owner.id, 10).unwrap();
        assert!(recent_before.iter().any(|entry| entry.id == first.id));
        db.delete_person_memory(&owner.id, &first.id).unwrap();
        let recent_after = db.list_recent_person_memories(&owner.id, 10).unwrap();
        assert!(!recent_after.iter().any(|entry| entry.id == first.id));
        assert_eq!(db.list_person_memories(&owner.id).unwrap().len(), 1);
        let err = db.delete_person_memory(&owner.id, &first.id).unwrap_err();
        assert!(matches!(err, AppError::NotFound(_)));
    }

    #[test]
    fn digest_person_upsert_requires_identity_to_update_name_or_nickname_matches() {
        let db = Db::open_in_memory().unwrap();
        let by_identity = db
            .create_person("第一个", None, "常驻群友", "", &[])
            .unwrap();
        db.link_person_identity(&by_identity.id, ChannelKind::Telegram, "tg-digest", "一")
            .unwrap();
        let by_nickname = db
            .create_person("第二个", Some("阿二"), "常驻群友", "", &[])
            .unwrap();

        let hit_identity = db
            .upsert_person_from_digest(
                "另一个名字",
                None,
                None,
                None,
                &["新标签".to_string()],
                Some((ChannelKind::Telegram, "tg-digest", "第一个")),
            )
            .unwrap();
        assert_eq!(hit_identity.id, by_identity.id);
        assert!(hit_identity.traits.contains(&"新标签".to_string()));

        for title in ["第一个", "阿二", "一"] {
            let err = db
                .upsert_person_from_digest(title, None, None, Some("不能覆盖"), &[], None)
                .unwrap_err();
            assert!(matches!(err, AppError::BadRequest(_)));
        }
        for person in [&by_identity, &by_nickname] {
            assert!(db.get_person(&person.id).unwrap().unwrap().summary.is_empty());
        }

        let created = db
            .upsert_person_from_digest("全新人物", None, None, None, &[], None)
            .unwrap();
        assert_ne!(created.id, by_identity.id);
        assert_ne!(created.id, by_nickname.id);
        assert_eq!(db.list_people().unwrap().len(), 3);

        // An empty name matches nobody, so it creates a row like any other unmatched name.
        let _ = db
            .upsert_person_from_digest("   ", None, None, None, &[], None)
            .unwrap();
        assert_eq!(db.list_people().unwrap().len(), 4);
    }

    // ── P2-08: atomic append, lock reuse ───────────────────────────────────

    #[test]
    fn append_message_rolls_back_when_the_preview_update_fails() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(
                ChannelKind::Telegram,
                "chat-rollback",
                "群聊",
                true,
                "小美",
            )
            .unwrap();
        let before_preview = db
            .get_conversation(&conv.id)
            .unwrap()
            .unwrap()
            .last_message_preview;

        db.with_conn(|conn| {
            conn.execute_batch(
                "CREATE TEMP TRIGGER block_preview BEFORE UPDATE OF last_message_preview ON conversations
                 BEGIN SELECT RAISE(ABORT, 'preview update blocked'); END;",
            )?;
            Ok(())
        })
        .unwrap();

        let err = db
            .append_message_with_handle(
                &conv.id,
                None,
                "assistant",
                "BeBot",
                Some("999"),
                "这条消息必须回滚",
            )
            .unwrap_err();
        assert!(err.to_string().contains("preview update blocked"), "{err}");
        assert!(
            db.list_messages(&conv.id, 10).unwrap().is_empty(),
            "a failed preview update must not leave the message behind"
        );
        assert_eq!(
            db.get_conversation(&conv.id)
                .unwrap()
                .unwrap()
                .last_message_preview,
            before_preview
        );

        // With the failure gone the same append writes the message, the preview and the
        // pending delivery state in one commit.
        db.with_conn(|conn| {
            conn.execute_batch("DROP TRIGGER block_preview")?;
            Ok(())
        })
        .unwrap();
        let msg = db
            .append_message_with_handle(
                &conv.id,
                None,
                "assistant",
                "BeBot",
                Some("999"),
                "这条消息应当落库",
            )
            .unwrap();
        assert_eq!(msg.delivery_status, Some(DeliveryStatus::Pending));
        let listed = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, msg.id);
        assert_eq!(
            db.get_conversation(&conv.id)
                .unwrap()
                .unwrap()
                .last_message_preview,
            "这条消息应当落库"
        );
    }

    #[test]
    fn sender_handles_keep_first_seen_order_and_the_latest_non_empty_handle() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(
                ChannelKind::Telegram,
                "chat-handles",
                "群聊",
                true,
                "阿强",
            )
            .unwrap();
        let other = db
            .upsert_external_conversation(
                ChannelKind::Telegram,
                "chat-other",
                "别的群",
                true,
                "阿强",
            )
            .unwrap();
        // Same timestamp for the first rows so the row order decides; whitespace around both
        // name and handle; a blank handle that must be ignored; a tab-only name that trims to
        // empty; and a name whose only difference is a leading tab.
        let at = "2026-03-01T10:00:00+00:00";
        let later = "2026-03-01T10:05:00+00:00";
        let latest = "2026-03-01T10:09:00+00:00";
        for (name, handle, created) in [
            (" 阿强 ", Some("10001"), at),
            ("小美", Some("10002"), at),
            ("\t", Some("10009"), at),
            ("阿强", Some("  "), at),
            ("小美", Some(" 10002-new "), later),
            ("阿强", Some("10001-latest"), later),
            ("\t小美", Some("10002-tab"), later),
            ("阿强", Some("   "), latest),
        ] {
            db.with_conn(|conn| {
                conn.execute(
                    "INSERT INTO messages
                     (id, conversation_id, external_id, sender_role, sender_name, sender_handle, content,
                      memory_refs_json, tool_calls_json, attachments_json, reply_to_json, created_at, seq)
                     VALUES (?1, ?2, NULL, 'user', ?3, ?4, 'x', '[]', '[]', '[]', NULL, ?5,
                             (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages))",
                    params![
                        format!("m-{}", Uuid::new_v4().simple()),
                        conv.id,
                        name,
                        handle,
                        created
                    ],
                )?;
                Ok(())
            })
            .unwrap();
        }
        db.append_message_with_handle(&other.id, None, "user", "别人", Some("20001"), "x")
            .unwrap();

        let handles = db.list_conversation_sender_handles(&conv.id).unwrap();
        assert_eq!(
            handles,
            vec![
                // 阿强 spoke first at `at`, and its newest non-empty handle wins; the blank
                // handle at `latest` is ignored.
                ("阿强".to_string(), "10001-latest".to_string()),
                // 小美 (including the "\t小美" row that trims to the same name) spoke later.
                ("小美".to_string(), "10002-tab".to_string()),
            ]
        );

        // Nothing from the other conversation leaks in, and a conversation without handles
        // returns nothing.
        let other_handles = db.list_conversation_sender_handles(&other.id).unwrap();
        assert_eq!(
            other_handles,
            vec![("别人".to_string(), "20001".to_string())]
        );
        let web = db.create_web_conversation(Some("空会话")).unwrap();
        assert!(
            db.list_conversation_sender_handles(&web.id)
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connection_reuse_paths_never_deadlock_the_connection_lock() {
        let db = Db::open_in_memory().unwrap();
        let handle = db.clone();
        let work = tokio::task::spawn_blocking(move || {
            // Every path that holds the connection lock and calls a connection-level helper
            // underneath it: nesting that lock would hang here instead of returning.
            let person = handle
                .create_person("锁测试", None, "常驻群友", "", &[])
                .unwrap();
            handle
                .link_person_identity(&person.id, ChannelKind::Telegram, "lock-one", "锁测试")
                .unwrap();
            handle
                .find_person_by_identity(ChannelKind::Telegram, "lock-one")
                .unwrap()
                .unwrap();
            handle
                .append_person_memory(&person.id, "2026-03-01", "事件", None, None)
                .unwrap();
            handle
                .update_person(&person.id, "锁测试2", None, "常驻群友", "", &[])
                .unwrap();
            handle
                .upsert_person_from_digest(
                    "锁测试2",
                    None,
                    None,
                    None,
                    &[],
                    Some((ChannelKind::Telegram, "lock-one", "锁测试2")),
                )
                .unwrap();
            let other = handle
                .create_person("另一个人", None, "常驻群友", "", &[])
                .unwrap();
            handle.merge_people(&person.id, &other.id).unwrap();
            let group = handle
                .upsert_external_conversation(ChannelKind::Telegram, "-301", "群", true, "群友")
                .unwrap();
            handle
                .upsert_lore_from_digest("群", ChannelKind::Telegram, "梗", "义", None, &group.id)
                .unwrap();
            handle
                .upsert_episode_from_digest(
                    "题",
                    "范围",
                    ChannelKind::Telegram,
                    EpisodeStatus::Open,
                    "摘要",
                    "conv-lock",
                )
                .unwrap();
            handle
                .upsert_person_from_digest(
                    "锁测试2",
                    None,
                    None,
                    None,
                    &[],
                    Some((ChannelKind::Telegram, "lock-two", "锁测试2")),
                )
                .unwrap();
            handle
                .list_conversation_sender_handles("conv-lock")
                .unwrap();
            handle.get_lore("missing").unwrap();
            handle.get_episode("missing").unwrap();
            handle
                .list_conversation_sender_handles("conv-lock")
                .unwrap();
        });
        tokio::time::timeout(std::time::Duration::from_secs(15), work)
            .await
            .expect("database lock must never be re-entered")
            .unwrap();
    }

    // ── P2-07 benchmark harness ─────────────────────────────────────────────

    /// One measured operation: mean/median/max latency plus the per-call DB counters.
    fn measure_op(
        iters: usize,
        mut setup: impl FnMut(),
        mut op: impl FnMut(),
    ) -> (f64, f64, f64, f64, f64) {
        setup();
        op();
        let mut samples = Vec::with_capacity(iters);
        let mut db_calls = 0u64;
        let mut rows = 0u64;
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
        let p50_us = samples[iters / 2].as_secs_f64() * 1e6;
        let max_us = samples[iters - 1].as_secs_f64() * 1e6;
        (
            mean_us,
            p50_us,
            max_us,
            db_calls as f64 / iters as f64,
            rows as f64 / iters as f64,
        )
    }

    fn explain_plan(db: &Db, label: &str, sql: &str) {
        db.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}"))?;
            let lines: Vec<String> = stmt
                .query_map([], |row| row.get::<_, String>(3))?
                .collect::<Result<Vec<_>, _>>()?;
            println!("  {label:<28} {}", lines.join(" | "));
            Ok(())
        })
        .unwrap();
    }

    #[test]
    #[ignore = "benchmark harness: cargo test bench_p2_07 -- --ignored --nocapture --test-threads=1"]
    fn bench_p2_07_single_row_ops() {
        const ITERS: usize = 100;
        let mut results: Vec<(String, f64, f64, f64, f64, f64)> = Vec::new();
        let mut record = |name: &str, m: (f64, f64, f64, f64, f64)| {
            results.push((
                name.to_string(),
                m.0.min(1e9),
                m.1.min(1e9),
                m.2.min(1e9),
                m.3,
                m.4,
            ));
        };

        // 1. api update_lore: existing source lookup
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let source = db
                        .get_lore(&d.target_lore_id)
                        .unwrap()
                        .and_then(|item| item.conversation_id);
                    assert_eq!(
                        source.as_deref(),
                        Some(d.target_lore_conversation_id.as_str())
                    );
                },
            );
            record("api_update_lore_source_lookup", m);
        }

        // 2. api update_episode: existing source lookup
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let source = db
                        .get_episode(&d.target_episode_id)
                        .unwrap()
                        .and_then(|item| item.conversation_id);
                    assert_eq!(
                        source.as_deref(),
                        Some(d.target_lore_conversation_id.as_str())
                    );
                },
            );
            record("api_update_episode_source_lookup", m);
        }

        // 3. append_person_memory (insert + read back the new row)
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let created = db
                        .append_person_memory(
                            &d.person_id,
                            "2026-02-01",
                            "合成的追加记忆",
                            Some("bench"),
                            Some(&d.big_conversation_id),
                        )
                        .unwrap();
                    assert_eq!(created.event_text, "合成的追加记忆");
                },
            );
            record("append_person_memory", m);
        }

        // 4. upsert_lore_from_digest (updates the existing conversation-scoped row)
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let updated = db
                        .upsert_lore_from_digest(
                            &d.target_lore_group,
                            ChannelKind::Telegram,
                            &d.target_lore_phrase,
                            "更新后的含义",
                            None,
                            &d.target_lore_conversation_id,
                        )
                        .unwrap();
                    assert_eq!(updated.id, d.target_lore_id);
                },
            );
            record("upsert_lore_from_digest", m);
        }

        // 5. upsert_episode_from_digest (updates the existing conversation-scoped row)
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let updated = db
                        .upsert_episode_from_digest(
                            &d.target_episode_title,
                            "基准范围",
                            ChannelKind::Telegram,
                            crate::types::EpisodeStatus::Open,
                            "更新后的摘要",
                            &d.target_lore_conversation_id,
                        )
                        .unwrap();
                    assert_eq!(updated.id, d.target_episode_id);
                },
            );
            record("upsert_episode_from_digest", m);
        }

        // 6. list_conversation_sender_handles on the 1200-message conversation
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let handles = db
                        .list_conversation_sender_handles(&d.big_conversation_id)
                        .unwrap();
                    assert_eq!(handles.len(), bench_data::BIG_SENDERS);
                    assert_eq!(handles[0], ("说话人0".to_string(), "h-0-new".to_string()));
                },
            );
            record("list_conversation_sender_handles", m);
        }

        // 7. get_person
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let person = db.get_person(&d.person_id).unwrap().unwrap();
                    assert_eq!(person.identities.len(), bench_data::IDENTITIES_PER_PERSON);
                },
            );
            record("get_person", m);
        }

        // 8. find_person_by_identity
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let person = db
                        .find_person_by_identity(ChannelKind::Telegram, &d.identity_handle)
                        .unwrap()
                        .unwrap();
                    assert_eq!(person.id, d.person_id);
                },
            );
            record("find_person_by_identity", m);
        }

        // 9. unlink_person_identity (each iteration unlinks a freshly linked identity)
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let next_identity = std::cell::RefCell::new(String::new());
            let seq = std::cell::Cell::new(0usize);
            let m = measure_op(
                ITERS,
                || {
                    let n = seq.get();
                    seq.set(n + 1);
                    let handle = format!("bench-unlink-{n}");
                    let person = db
                        .link_person_identity(&d.person_id, ChannelKind::Telegram, &handle, "基准")
                        .unwrap();
                    *next_identity.borrow_mut() = person
                        .identities
                        .into_iter()
                        .find(|i| i.handle == handle)
                        .expect("linked identity")
                        .id;
                },
                || {
                    let identity_id = next_identity.borrow().clone();
                    let person = db
                        .unlink_person_identity(&d.person_id, &identity_id)
                        .unwrap();
                    assert!(person.identities.len() >= bench_data::IDENTITIES_PER_PERSON);
                },
            );
            record("unlink_person_identity", m);
        }

        // 10. Refuse a name-only digest update of an existing person.
        {
            let db = Db::open_in_memory().unwrap();
            let d = bench_data::seed(&db);
            let m = measure_op(
                ITERS,
                || {},
                || {
                    let err = db
                        .upsert_person_from_digest(&d.person_name, None, None, None, &[], None)
                        .unwrap_err();
                    assert!(matches!(err, AppError::BadRequest(_)));
                },
            );
            record("upsert_person_from_digest", m);
        }

        println!("\n=== P2-07 single-row operations (in-memory dataset) ===");
        println!(
            "dataset: people={} identities={} person_memories={} lore={} episodes={} messages={}",
            bench_data::PEOPLE,
            bench_data::PEOPLE * bench_data::IDENTITIES_PER_PERSON,
            bench_data::PEOPLE * bench_data::MEMORIES_PER_PERSON,
            bench_data::LORE_ROWS,
            bench_data::EPISODE_ROWS,
            bench_data::BIG_MESSAGES
                + bench_data::OTHER_MESSAGES * (bench_data::GROUP_CONVERSATIONS - 1)
                + bench_data::WEB_MESSAGES
        );
        println!("iters={ITERS} (warmup run before each measurement, single test thread)");
        println!(
            "{:<36} {:>9} {:>9} {:>9} {:>9} {:>9}",
            "op", "dbfetch", "rows/op", "mean_us", "p50_us", "max_us"
        );
        for (name, mean, p50, max, calls, rows) in &results {
            println!("{name:<36} {calls:>9.2} {rows:>9.1} {mean:>9.1} {p50:>9.1} {max:>9.1}");
        }

        println!("\n=== EXPLAIN QUERY PLAN (SQL the measured paths run) ===");
        let db = Db::open_in_memory().unwrap();
        bench_data::seed(&db);
        explain_plan(
            &db,
            "get_lore by pk",
            "SELECT id, group_name, channel, conversation_id,
                    CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (
                        SELECT 1 FROM conversations c WHERE c.id = group_lore.conversation_id
                    ) THEN 1 ELSE 0 END,
                    phrase, meaning, origin, updated_at
             FROM group_lore WHERE id = 'bench-lore-0'",
        );
        explain_plan(
            &db,
            "get_episode by pk",
            "SELECT id, title, scope_label, channel, conversation_id,
                    CASE WHEN conversation_id IS NOT NULL AND NOT EXISTS (
                        SELECT 1 FROM conversations c WHERE c.id = episodes.conversation_id
                    ) THEN 1 ELSE 0 END,
                    status, summary, updated_at
             FROM episodes WHERE id = 'bench-ep-0'",
        );
        explain_plan(
            &db,
            "lore dedupe scoped to conv",
            "SELECT id, group_name, phrase, origin FROM group_lore
             WHERE conversation_id = 'bench-group-0' ORDER BY updated_at DESC",
        );
        explain_plan(
            &db,
            "episode dedupe scoped to conv",
            "SELECT id, title FROM episodes
             WHERE conversation_id = 'bench-group-0'
             ORDER BY CASE status WHEN 'open' THEN 0 ELSE 1 END, updated_at DESC",
        );
        explain_plan(
            &db,
            "get_person by pk",
            "SELECT id, name, nickname, relationship, summary, traits_json, last_seen_at
             FROM people WHERE id = 'bench-person-0'",
        );
        explain_plan(
            &db,
            "get_person identities",
            "SELECT id, person_id, channel, handle, display_name
             FROM person_identities WHERE person_id = 'bench-person-0'
             ORDER BY created_at ASC, rowid ASC",
        );
        explain_plan(
            &db,
            "find_person_by_name scan",
            "SELECT id, name, nickname FROM people ORDER BY last_seen_at DESC",
        );
        explain_plan(
            &db,
            "list_person_memories",
            "SELECT id, person_id, event_date, event_text, source_label, conversation_id, created_at
             FROM person_memories WHERE person_id = 'bench-person-0'
             ORDER BY event_date ASC, created_at ASC",
        );
        explain_plan(
            &db,
            "sender_handles first pass",
            "SELECT sender_name, MIN(created_at) AS first_at, rowid AS first_rid
             FROM messages
             WHERE conversation_id = 'bench-group-0'
               AND sender_handle IS NOT NULL AND trim(sender_handle) <> ''
             GROUP BY sender_name",
        );
        explain_plan(
            &db,
            "sender_handles last pass",
            "SELECT sender_name, MAX(created_at) AS last_at, rowid AS last_rid, sender_handle
             FROM messages
             WHERE conversation_id = 'bench-group-0'
               AND sender_handle IS NOT NULL AND trim(sender_handle) <> ''
             GROUP BY sender_name",
        );
        explain_plan(
            &db,
            "list_lore (list endpoint)",
            "SELECT id, group_name, channel, conversation_id, phrase, meaning, origin, updated_at
             FROM group_lore ORDER BY updated_at DESC",
        );
    }
}
