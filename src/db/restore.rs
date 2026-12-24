//! Offline restore of private, disposable SQLite work copies (media already removed).

use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::io::{ErrorKind, Read};
use std::path::Path;
use std::sync::{Arc, Mutex};

use rusqlite::config::DbConfig;
use rusqlite::limits::Limit;
use rusqlite::types::ToSqlOutput;
use rusqlite::{
    Connection, OpenFlags, OptionalExtension, PrepFlags, Transaction, TransactionBehavior, params,
};

use super::{Db, MIGRATIONS, MIGRATIONS_TABLE_SQL, now_iso};
use crate::error::{AppError, AppResult};
use crate::types::MemoryDigestConfigDto;

// Parent tables precede their children. In reverse order, group_lore is removed before
// deleting conversations can fire the v19 quarantine trigger. Neither sessions nor the
// migration ledger is imported; settings has its own credential/receipt exclusions.
const BUSINESS_TABLES: &[&str] = &[
    "settings",
    "providers",
    "model_roles",
    "channels",
    "conversations",
    "messages",
    "people",
    "person_identities",
    "person_memories",
    "group_lore",
    "episodes",
    "soul_config",
    "tool_settings",
    "routines",
    "chat_policies",
    "chat_access_lists",
];
const BUSINESS_SETTINGS: &str = " WHERE key IS NOT 'admin_password_hash'
                                  AND key IS NOT 'last_restore_id'
                                  AND key IS NOT 'pending_restore_json'";
const SCHEMA_SQL: &str = "SELECT type, name, tbl_name, sql FROM main.sqlite_schema
                          ORDER BY type COLLATE BINARY, name COLLATE BINARY LIMIT ?1";
const OLDEST_VERSION: i64 = 17;

/// Validate a standalone work file before opening it for writes. The caller owns this
/// file exclusively until the returned read-only handle is dropped; it must never be
/// a live DB, original backup, or a link to either. No defaults are seeded here.
pub(crate) fn prepare(path: &Path) -> AppResult<Db> {
    check_work_file(path).map_err(|_| invalid_backup())?;
    let source = open_read_only(path).map_err(|_| invalid_backup())?;
    let expected = expected_schemas().map_err(|_| restore_failed())?;
    let version = {
        let tx = source
            .unchecked_transaction()
            .map_err(|_| invalid_backup())?;
        let version = validate(&tx, &expected).map_err(|_| invalid_backup())?;
        tx.commit().map_err(|_| invalid_backup())?;
        version
    };
    let current = MIGRATIONS.last().unwrap().0;
    let source = if version == current {
        source
    } else {
        drop(source);
        check_work_file(path).map_err(|_| invalid_backup())?;
        // The immutable pass never opens a sidecar. Remove stale shared memory and an
        // empty WAL before the writer can see them; the caller owns this work path.
        for suffix in ["-shm", "-wal"] {
            match fs::remove_file(sidecar(path, suffix)) {
                Ok(()) => {}
                Err(err) if err.kind() == ErrorKind::NotFound => {}
                Err(_) => return Err(restore_failed()),
            }
        }
        let writer = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(|_| restore_failed())?;
        restrict(&writer).map_err(|_| restore_failed())?;
        // Leave the migrated copy self-contained for another prepare at cold startup.
        let journal_mode: String = writer
            .query_row("PRAGMA main.journal_mode = DELETE", [], |row| row.get(0))
            .map_err(|_| restore_failed())?;
        if journal_mode != "delete" {
            return Err(restore_failed());
        }
        let tx = Transaction::new_unchecked(&writer, TransactionBehavior::Immediate)
            .map_err(|_| restore_failed())?;
        // Recheck the schema and version on the actual connection used to migrate.
        if verified_version(&tx, &expected).map_err(|_| invalid_backup())? != version {
            return Err(invalid_backup());
        }
        for &(next, name, sql) in MIGRATIONS.iter().filter(|(next, _, _)| *next > version) {
            tx.execute_batch(sql).map_err(|_| restore_failed())?;
            tx.execute(
                "INSERT INTO _migrations (version, name, applied_at) VALUES (?1, ?2, ?3)",
                params![next, name, now_iso()],
            )
            .map_err(|_| restore_failed())?;
        }
        if validate(&tx, &expected).map_err(|_| restore_failed())? != current {
            return Err(restore_failed());
        }
        tx.commit().map_err(|_| restore_failed())?;
        drop(writer);
        open_read_only(path).map_err(|_| restore_failed())?
    };

    Ok(Db {
        conn: Arc::new(Mutex::new(source)),
        prepared_restore: true,
    })
}

fn sidecar(path: &Path, suffix: &str) -> OsString {
    let mut sibling = path.as_os_str().to_os_string();
    sibling.push(suffix);
    sibling
}

fn check_work_file(path: &Path) -> std::io::Result<()> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(ErrorKind::InvalidInput.into());
    }
    // Do not silently drop uncheckpointed updates or recover an untrusted journal.
    // A stale -shm (possibly beside an empty WAL) has no database contents.
    for suffix in ["-wal", "-journal"] {
        match fs::symlink_metadata(sidecar(path, suffix)) {
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(err) => return Err(err),
            Ok(meta) if suffix == "-wal" && meta.is_file() && meta.len() == 0 => {}
            Ok(_) => return Err(ErrorKind::InvalidInput.into()),
        }
    }
    let mut header = [0; 20];
    fs::File::open(path)?.read_exact(&mut header)?;
    if &header[..16] != b"SQLite format 3\0" || !matches!(header[18..20], [1, 1] | [2, 2]) {
        return Err(ErrorKind::InvalidInput.into());
    }
    Ok(())
}

fn open_read_only(path: &Path) -> rusqlite::Result<Connection> {
    // Immutable opens do not consult WAL/SHM or create new sidecars. Encode the path
    // so that no filename character can introduce a SQLite URI option or authority.
    let path = path.to_str().ok_or(rusqlite::Error::InvalidQuery)?;
    let mut uri = String::from("file:");
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.".contains(&byte) {
            uri.push(char::from(byte));
        } else {
            write!(uri, "%{byte:02X}").expect("writing to a String cannot fail");
        }
    }
    uri.push_str("?immutable=1");
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    restrict(&conn)?;
    conn.pragma_update(None, "query_only", "ON")?;
    Ok(conn)
}

fn restrict(conn: &Connection) -> rusqlite::Result<()> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, 32 * 1024 * 1024)?;
    conn.pragma_update(None, "cell_size_check", "ON")?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok(())
}

type SchemaEntry = (String, String, String, Option<String>);
type VersionedSchema = (i64, Vec<SchemaEntry>);

fn schema(conn: &Connection, limit: i64) -> rusqlite::Result<Vec<SchemaEntry>> {
    let mut stmt = conn.prepare_with_flags(SCHEMA_SQL, PrepFlags::SQLITE_PREPARE_NO_VTAB)?;
    stmt.query_map([limit], |row| {
        // SQLite preserves CRLF from the migration scripts on some checkouts. No
        // other whitespace, quoting, case, or trigger body changes are accepted.
        let sql = row
            .get::<_, Option<String>>(3)?
            .map(|sql| sql.replace("\r\n", "\n"));
        Ok((row.get(0)?, row.get(1)?, row.get(2)?, sql))
    })?
    .collect()
}

fn expected_schemas() -> rusqlite::Result<Vec<VersionedSchema>> {
    let conn = Connection::open_in_memory()?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.execute_batch(MIGRATIONS_TABLE_SQL)?;
    let mut expected = Vec::new();
    for &(version, _, sql) in MIGRATIONS {
        conn.execute_batch(sql)?;
        if version >= OLDEST_VERSION {
            expected.push((version, schema(&conn, -1)?));
        }
    }
    Ok(expected)
}

fn verified_version(conn: &Connection, expected: &[VersionedSchema]) -> rusqlite::Result<i64> {
    // One row past the largest expected catalog is sufficient to reject any extras.
    let max_entries = expected
        .iter()
        .map(|(_, shape)| shape.len())
        .max()
        .unwrap_or(0);
    let actual = schema(conn, max_entries as i64 + 1)?;
    let &(version, _) = expected
        .iter()
        .find(|(_, shape)| *shape == actual)
        .ok_or(rusqlite::Error::InvalidQuery)?;
    // Do not read a named application object until the entire catalog matches.
    let mut stmt = conn.prepare(
        "SELECT version, name, typeof(applied_at) FROM main._migrations ORDER BY version",
    )?;
    let mut rows = stmt.query([])?;
    for &(number, name, _) in MIGRATIONS
        .iter()
        .take_while(|(number, _, _)| *number <= version)
    {
        let row = rows.next()?.ok_or(rusqlite::Error::InvalidQuery)?;
        if row.get::<_, i64>(0)? != number
            || row.get_ref(1)?.as_str().ok() != Some(name)
            || row.get_ref(2)?.as_str().ok() != Some("text")
        {
            return Err(rusqlite::Error::InvalidQuery);
        }
    }
    if rows.next()?.is_some() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(version)
}

fn check_foreign_keys(conn: &Connection) -> rusqlite::Result<()> {
    if conn
        .prepare("PRAGMA main.foreign_key_check")?
        .query([])?
        .next()?
        .is_some()
    {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(())
}

fn validate(conn: &Connection, expected: &[VersionedSchema]) -> rusqlite::Result<i64> {
    let version = verified_version(conn, expected)?;
    let mut stmt = conn.prepare("PRAGMA main.integrity_check")?;
    let mut rows = stmt.query([])?;
    let row = rows.next()?.ok_or(rusqlite::Error::InvalidQuery)?;
    if row.get_ref(0)?.as_str()? != "ok" || rows.next()?.is_some() {
        return Err(rusqlite::Error::InvalidQuery);
    }
    check_foreign_keys(conn)?;
    // SQLite omits CHECK expressions when loading a read-only schema. Validate the
    // v17–v19 CHECK domains explicitly before any old copy is opened for migration.
    let bad_row = conn.prepare(
        "SELECT 1 FROM main.providers WHERE protocol NOT IN ('openai_completions', 'openai_responses', 'anthropic', 'gemini')
         UNION ALL SELECT 1 FROM main.model_roles WHERE role NOT IN ('chat', 'memory', 'image')
         UNION ALL SELECT 1 FROM main.channels WHERE kind NOT IN ('web', 'telegram', 'qq')
         UNION ALL SELECT 1 FROM main.conversations WHERE channel NOT IN ('web', 'telegram', 'qq')
         UNION ALL SELECT 1 FROM main.messages WHERE sender_role NOT IN ('user', 'assistant')
         UNION ALL SELECT 1 FROM main.person_identities WHERE channel NOT IN ('web', 'telegram', 'qq')
         UNION ALL SELECT 1 FROM main.group_lore WHERE channel NOT IN ('web', 'telegram', 'qq')
         UNION ALL SELECT 1 FROM main.episodes WHERE channel NOT IN ('web', 'telegram', 'qq')
             OR status NOT IN ('open', 'stale', 'resolved')
         UNION ALL SELECT 1 FROM main.soul_config WHERE id <> 'default'
         UNION ALL SELECT 1 FROM main.routines WHERE schedule_kind NOT IN ('once', 'daily', 'weekly', 'interval')
             OR last_status NOT IN ('idle', 'ok', 'error', 'unknown')
         UNION ALL SELECT 1 FROM main.chat_policies WHERE channel NOT IN ('telegram', 'qq')
             OR reply_mode NOT IN ('mention_only', 'smart', 'active', 'muted')
         UNION ALL SELECT 1 FROM main.chat_access_lists WHERE channel NOT IN ('telegram', 'qq')
             OR list_mode NOT IN ('whitelist', 'blacklist')
         LIMIT 1",
    )?.query([])?.next()?.is_some();
    if bad_row {
        return Err(rusqlite::Error::InvalidQuery);
    }
    Ok(version)
}

/// On cold startup, before workers start, replace the target's business contents from
/// `prepare`. Keep its administrator and invalidate all imported and existing sessions.
/// Repeating a receipt only clears the pending pointer, without replacing data or
/// invalidating new sessions. No SQL from the work file is executed on the target.
pub(crate) fn apply(target: &Db, prepared: &Db, restore_id: &str) -> AppResult<()> {
    if !prepared.prepared_restore || target.prepared_restore {
        return Err(restore_failed());
    }
    prepared.with_conn(|source| {
        let source = source.unchecked_transaction().map_err(|_| restore_failed())?;
        target.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)
                .map_err(|_| restore_failed())?;
            let has_admin = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM main.settings WHERE key = 'admin_password_hash'
                               AND typeof(value) = 'text' AND length(value) > 0)",
                [], |row| row.get::<_, bool>(0),
            ).map_err(|_| restore_failed())?;
            if !has_admin {
                return Err(AppError::Conflict("目标数据库尚未设置管理员密码，无法恢复".into()));
            }
            let already_restored = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM main.settings WHERE key = 'last_restore_id' AND value = ?1)",
                [restore_id], |row| row.get::<_, bool>(0),
            ).map_err(|_| restore_failed())?;
            if already_restored {
                tx.execute("DELETE FROM main.settings WHERE key = 'pending_restore_json'", [])
                    .map_err(|_| restore_failed())?;
            } else {
                replace_business(&tx, &source, restore_id).map_err(|_| restore_failed())?;
            }
            tx.commit().map_err(|_| restore_failed())
        })
    })
}

fn replace_business(
    target: &Connection,
    source: &Connection,
    restore_id: &str,
) -> rusqlite::Result<()> {
    target.execute("DELETE FROM main.sessions", [])?;
    for &table in BUSINESS_TABLES.iter().rev() {
        let filter = if table == "settings" {
            " WHERE key IS NOT 'admin_password_hash'"
        } else {
            ""
        };
        target.execute(&format!("DELETE FROM main.{table}{filter}"), [])?;
    }
    for &table in BUSINESS_TABLES {
        let filter = if table == "settings" {
            BUSINESS_SETTINGS
        } else {
            ""
        };
        let mut read = source.prepare(&format!(
            "SELECT * FROM main.{table}{filter} ORDER BY rowid"
        ))?;
        let count = read.column_count();
        let placeholders = vec!["?"; count].join(", ");
        let mut insert =
            target.prepare(&format!("INSERT INTO main.{table} VALUES ({placeholders})"))?;
        let mut rows = read.query([])?;
        while let Some(row) = rows.next()? {
            for index in 0..count {
                insert.raw_bind_parameter(index + 1, ToSqlOutput::Borrowed(row.get_ref(index)?))?;
            }
            insert.raw_execute()?;
        }
    }
    target.execute_batch(
        "UPDATE main.channels SET enabled = 0, status = 'disconnected' WHERE kind <> 'web';
         UPDATE main.routines SET enabled = 0, next_run_at = NULL,
             last_status = CASE WHEN claim_token IS NOT NULL THEN 'unknown' ELSE last_status END,
             last_error = CASE WHEN claim_token IS NOT NULL THEN '恢复前的执行结果未知' ELSE last_error END,
             claim_token = NULL, claimed_at = NULL;",
    )?;
    pause_digest_timer(target)?;
    target.execute(
        "INSERT INTO main.settings (key, value, updated_at) VALUES ('last_restore_id', ?1, ?2)",
        params![restore_id, now_iso()],
    )?;
    check_foreign_keys(target)
}

fn pause_digest_timer(conn: &Connection) -> rusqlite::Result<()> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT value FROM main.settings WHERE key = 'memory_digest_config_json'",
            [],
            |row| row.get(0),
        )
        .optional()?;
    // Match the application's parser; a missing or malformed config defaults to timer off.
    if let Some(raw) = raw
        && let Ok(mut effective) = serde_json::from_str::<MemoryDigestConfigDto>(&raw)
        && effective.timer_trigger_enabled
    {
        let paused = if let Ok(serde_json::Value::Object(mut object)) = serde_json::from_str(&raw) {
            object.insert("timerTriggerEnabled".into(), serde_json::Value::Bool(false));
            serde_json::Value::Object(object).to_string()
        } else {
            // A valid DTO may still contain unknown fields that Value cannot represent.
            effective.timer_trigger_enabled = false;
            serde_json::to_string(&effective).map_err(|_| rusqlite::Error::InvalidQuery)?
        };
        conn.execute(
            "UPDATE main.settings SET value = ?1 WHERE key = 'memory_digest_config_json'",
            [paused],
        )?;
    }
    Ok(())
}

// SQLite errors can include schema fragments, data, or filenames. Never pass them through
// AppError::from (which would log them as well as returning their text).
fn invalid_backup() -> AppError {
    AppError::BadRequest("不是支持的 BeBot 数据库备份，或备份已损坏".into())
}

fn restore_failed() -> AppError {
    AppError::Internal("无法完成数据库恢复".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth;
    use std::path::PathBuf;
    use uuid::Uuid;

    struct WorkDir(PathBuf);

    impl WorkDir {
        fn new() -> Self {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("target")
                .join(format!("restore-test-{}", Uuid::new_v4()));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for WorkDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn migrate(conn: &Connection, from: i64, to: i64, eol: Option<&str>) {
        for &(version, name, sql) in MIGRATIONS {
            if version > from && version <= to {
                if let Some(eol) = eol {
                    let sql = sql.replace("\r\n", "\n").replace('\n', eol);
                    conn.execute_batch(&sql).unwrap();
                } else {
                    conn.execute_batch(sql).unwrap();
                }
                conn.execute(
                    "INSERT INTO _migrations VALUES (?1, ?2, ?3)",
                    params![version, name, now_iso()],
                )
                .unwrap();
            }
        }
    }

    fn snapshot(dir: &WorkDir, version: i64) -> (Db, PathBuf) {
        snapshot_with_eol(dir, version, None)
    }

    fn snapshot_with_eol(dir: &WorkDir, version: i64, eol: Option<&str>) -> (Db, PathBuf) {
        let conn = Connection::open(dir.file("fixture.db")).unwrap();
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA foreign_keys = ON;")
            .unwrap();
        conn.execute_batch(MIGRATIONS_TABLE_SQL).unwrap();
        migrate(&conn, 0, 17, eol);
        conn.execute_batch(
            "INSERT INTO settings VALUES ('fixture_setting', 'source', 't'), ('last_restore_id', 'old-import', 't'),
                                        ('pending_restore_json', 'source pending', 't');
             INSERT INTO sessions VALUES ('source-session', 't', '9999');
             INSERT INTO providers (id, name, protocol, base_url, api_key, created_at, updated_at)
                VALUES ('p', 'Provider', 'openai_responses', 'https://example.invalid', 'fixture-key', 't', 't');
             INSERT INTO model_roles (role, provider_id, model, updated_at, policy_json)
                VALUES ('chat', 'p', 'test-model', 't', '{\"test\":true}');
             INSERT INTO channels (id, kind, name, enabled, status, secret_or_endpoint, proxy_url, updated_at)
                VALUES ('ch-web', 'web', 'Web', 1, 'connected', '', NULL, 't'),
                       ('bot', 'telegram', 'Fixture Bot', 1, 'connected', 'fixture-token', 'fixture-proxy', 't');
             INSERT INTO conversations (id, channel, channel_account_id, external_id, title, is_group, created_at, updated_at, last_digest_msg_seq)
                VALUES ('dm', 'web', 'ch-web', 'dm', 'Private fixture', 0, 't', 't', 42),
                       ('group', 'telegram', 'bot', 'g', 'Group fixture', 1, 't', 't', NULL);
             INSERT INTO messages (id, conversation_id, sender_role, sender_name, content, seq, created_at, delivery_status)
                VALUES ('msg', 'dm', 'assistant', 'Fixture', 'quote: '' and ? stays content', 42, 't', 'sent');
             INSERT INTO people (id, name, last_seen_at, created_at, updated_at) VALUES ('person', 'Fixture friend', 't', 't', 't');
             INSERT INTO person_identities VALUES ('identity', 'person', 'telegram', 'handle', 'Fixture friend', 't');
             INSERT INTO person_memories VALUES ('memory', 'person', 't', 'fixture event', NULL, 'group', 't');
             INSERT INTO group_lore (id, group_name, channel, phrase, meaning, created_at, updated_at, conversation_id)
                VALUES ('private', 'Private fixture', 'web', 'secret', 'fixture private lore', 't', 't', NULL),
                       ('public', 'Group fixture', 'telegram', 'joke', 'fixture public lore', 't', 't', 'group');
             INSERT INTO episodes (id, title, scope_label, channel, status, created_at, updated_at, conversation_id)
                VALUES ('episode', 'Fixture topic', 'group', 'telegram', 'stale', 't', 't', 'group');
             INSERT INTO soul_config (id, bot_name, persona, speaking_style, boundaries, updated_at)
                VALUES ('default', 'Fixture bot', 'Fixture persona', 'style', 'boundaries', 't');
             INSERT INTO tool_settings (name, enabled, updated_at) VALUES ('web_search', 0, 't');
             INSERT INTO routines (id, name, conversation_id, schedule_kind, schedule_spec, prompt, enabled, last_run_at,
                                   next_run_at, created_at, updated_at, run_version, claim_token, claimed_at)
                VALUES ('routine', 'Fixture routine', 'dm', 'interval', '5', 'Fixture prompt', 1, 'before', '2020-01-01T10:00:00Z',
                         't', 't', 5, 'source-claim', '2020-01-01T10:00:00Z');
             INSERT INTO chat_policies (channel, external_id, updated_at, custom_instruction)
                VALUES ('telegram', 'g', 't', 'fixture policy');
             INSERT INTO chat_access_lists (id, list_mode, channel, external_id, created_at)
                VALUES ('access', 'whitelist', 'telegram', 'g', 't');",
        ).unwrap();
        migrate(&conn, 17, version, eol);
        if version >= 18 {
            conn.execute("UPDATE messages SET delivered_at = 'fixture receipt'", [])
                .unwrap();
        }
        if version >= 19 {
            // Existing v19 quarantine is sticky even if its conversation no longer exists.
            conn.execute(
                "INSERT INTO group_lore (id, group_name, channel, phrase, meaning, created_at, updated_at, conversation_id, private_source)
                 VALUES ('detached', 'Removed', 'web', 'old', 'fixture detached lore', 't', 't', 'deleted', 1)", [],
            ).unwrap();
        }
        let db = Db {
            conn: Arc::new(Mutex::new(conn)),
            prepared_restore: false,
        };
        let config = MemoryDigestConfigDto {
            timer_trigger_enabled: true,
            timer_interval_value: 13,
            ..Default::default()
        };
        db.update_memory_digest_config(&config).unwrap();
        db.set_setting("memory_digest_last_timer_at", "fixture timer history")
            .unwrap();
        let backup = dir.file("vacuum ' work.db");
        db.backup_to_path(&backup).unwrap();
        (db, backup)
    }

    #[test]
    fn vacuum_backups_restore_with_auth_and_pauses() {
        let target_dir = WorkDir::new();
        let target = Db::open(&target_dir.file("target.db")).unwrap();
        auth::setup_admin_password(&target, "target-test-password").unwrap();
        let target_hash = target.get_setting("admin_password_hash").unwrap();
        let source_hash = auth::hash_password("source-test-password").unwrap();
        for version in 17..=19 {
            let dir = WorkDir::new();
            let (original, path) = snapshot(&dir, version);
            original
                .set_setting("admin_password_hash", &source_hash)
                .unwrap();
            original.backup_to_path(&path).unwrap();
            let prepared = prepare(&path).unwrap_or_else(|err| panic!("v{version}: {err}"));
            original
                .with_conn(|conn| {
                    assert_eq!(
                        conn.query_row("SELECT MAX(version) FROM _migrations", [], |row| row
                            .get::<_, i64>(0))?,
                        version
                    );
                    Ok(())
                })
                .unwrap();
            prepared
                .with_conn(|conn| {
                    assert_eq!(
                        conn.query_row("SELECT MAX(version) FROM _migrations", [], |row| row
                            .get::<_, i64>(0))?,
                        19
                    );
                    assert!(conn.execute("DELETE FROM settings", []).is_err());
                    Ok(())
                })
                .unwrap();
            target.set_setting("target_only", "must disappear").unwrap();
            target
                .set_setting("pending_restore_json", "target pending")
                .unwrap();
            target.create_session("target-session", "9999").unwrap();
            let id = format!("restore-'?{version}");
            apply(&target, &prepared, &id).unwrap();
            assert_eq!(
                target.get_setting("last_restore_id").unwrap().as_deref(),
                Some(id.as_str())
            );
            assert_eq!(
                target.get_setting("admin_password_hash").unwrap(),
                target_hash
            );
            assert_eq!(
                target.get_setting("fixture_setting").unwrap().as_deref(),
                Some("source")
            );
            assert_eq!(target.get_setting("target_only").unwrap(), None);
            assert_eq!(target.get_setting("pending_restore_json").unwrap(), None);
            assert!(!target.validate_session("source-session").unwrap());
            assert!(!target.validate_session("target-session").unwrap());
            let config = target.get_memory_digest_config().unwrap();
            assert!(!config.timer_trigger_enabled);
            assert!(config.message_trigger_enabled);
            assert_eq!(config.timer_interval_value, 13);
            assert_eq!(
                target.get_memory_digest_last_timer_at().unwrap().as_deref(),
                Some("fixture timer history")
            );
            let routine = target.get_routine("routine").unwrap().unwrap();
            assert!(!routine.enabled);
            assert!(
                routine.claim_token.is_none()
                    && routine.claimed_at.is_none()
                    && routine.next_run_at.is_none()
            );
            assert_eq!(routine.last_status, "unknown");
            assert_eq!(routine.last_run_at.as_deref(), Some("before"));
            assert!(
                target
                    .claim_due_routines(chrono::Utc::now(), chrono::Duration::minutes(5), &[], 8)
                    .unwrap()
                    .is_empty()
            );
            target.with_conn(|conn| {
                check_foreign_keys(conn)?;
                for sql in [
                    "SELECT count(*) FROM model_roles WHERE provider_id = 'p' AND policy_json = '{\"test\":true}'",
                    "SELECT count(*) FROM channels WHERE id = 'bot' AND enabled = 0 AND status = 'disconnected' AND secret_or_endpoint = 'fixture-token' AND proxy_url = 'fixture-proxy'",
                    "SELECT count(*) FROM channels WHERE kind = 'web' AND enabled = 1",
                    "SELECT count(*) FROM conversations WHERE channel_account_id = 'bot' AND id = 'group'",
                    "SELECT count(*) FROM messages m JOIN conversations c ON m.conversation_id = c.id AND m.seq = c.last_digest_msg_seq WHERE m.content = 'quote: '' and ? stays content'",
                    "SELECT count(*) FROM person_identities i JOIN person_memories m USING(person_id) JOIN people p ON i.person_id = p.id WHERE m.conversation_id = 'group'",
                    "SELECT count(*) FROM group_lore WHERE id = 'private' AND private_source = 1",
                    "SELECT count(*) FROM group_lore WHERE id = 'public' AND private_source = 0",
                    "SELECT count(*) FROM episodes WHERE conversation_id = 'group' AND status = 'stale'",
                    "SELECT count(*) FROM soul_config WHERE persona = 'Fixture persona'",
                    "SELECT count(*) FROM tool_settings WHERE name = 'web_search' AND enabled = 0",
                    "SELECT count(*) FROM chat_policies WHERE custom_instruction = 'fixture policy'",
                    "SELECT count(*) FROM chat_access_lists WHERE id = 'access' AND external_id = 'g'",
                ] {
                    assert_eq!(conn.query_row(sql, [], |row| row.get::<_, i64>(0))?, 1, "{sql}");
                }
                assert_eq!(conn.query_row("SELECT delivered_at FROM messages", [], |row| row.get::<_, Option<String>>(0))?.as_deref(),
                    (version >= 18).then_some("fixture receipt"));
                if version == 19 {
                    assert!(conn.query_row("SELECT private_source FROM group_lore WHERE id = 'detached'", [], |row| row.get::<_, bool>(0))?);
                }
                Ok(())
            }).unwrap();
            // Repeating the same ID must not undo changes or invalidate new sessions.
            target
                .set_setting("fixture_setting", "changed after import")
                .unwrap();
            target
                .set_setting("pending_restore_json", "retry pointer")
                .unwrap();
            target.create_session("new-session", "9999").unwrap();
            apply(&target, &prepared, &id).unwrap();
            assert_eq!(
                target.get_setting("fixture_setting").unwrap().as_deref(),
                Some("changed after import")
            );
            assert_eq!(target.get_setting("pending_restore_json").unwrap(), None);
            assert!(target.validate_session("new-session").unwrap());
            assert!(target.toggle_routine("routine", true).unwrap().enabled);
        }
        assert!(auth::check_admin_password(&target, "target-test-password").unwrap());
        assert!(!auth::check_admin_password(&target, "source-test-password").unwrap());
        target
            .with_conn(|conn| {
                conn.execute_batch(
                    "UPDATE group_lore SET private_source = 0 WHERE id = 'private';
                 DELETE FROM conversations WHERE id = 'dm';",
                )?;
                assert_eq!(
                    conn.query_row(
                        "SELECT private_source FROM group_lore WHERE id = 'private'",
                        [],
                        |row| row.get::<_, i64>(0)
                    )?,
                    1
                );
                Ok(())
            })
            .unwrap();
    }

    #[test]
    fn rejects_untrusted_or_inconsistent_backups_before_writing() {
        let dir = WorkDir::new();
        let (_original, backup) = snapshot(&dir, 17);
        let ordinary = dir.file("ordinary.db");
        Connection::open(&ordinary)
            .unwrap()
            .execute("CREATE TABLE x (y)", [])
            .unwrap();
        assert!(matches!(prepare(&ordinary), Err(AppError::BadRequest(_))));
        for (index, sql) in [
            "CREATE TABLE unexpected (value TEXT)",
            "CREATE VIEW unexpected AS SELECT content FROM messages",
            "CREATE TRIGGER unexpected AFTER INSERT ON settings BEGIN SELECT 1; END",
            "ALTER TABLE messages ADD COLUMN extra TEXT",
            "DROP INDEX idx_messages_conversation_created",
            "INSERT INTO _migrations VALUES (20, 'future', 't')",
            "INSERT INTO _migrations VALUES (18, '0018_message_delivery_time', 't')",
            "UPDATE _migrations SET name = 'forged' WHERE version = 17",
            "DELETE FROM _migrations WHERE version = 16",
            "PRAGMA foreign_keys = OFF; UPDATE messages SET conversation_id = 'missing'",
            "PRAGMA ignore_check_constraints = ON; UPDATE episodes SET status = 'invalid'",
        ]
        .into_iter()
        .enumerate()
        {
            let path = dir.file(&format!("tampered-{index}.db"));
            fs::copy(&backup, &path).unwrap();
            Connection::open(&path).unwrap().execute_batch(sql).unwrap();
            let before = fs::read(&path).unwrap();
            assert!(
                matches!(prepare(&path), Err(AppError::BadRequest(_))),
                "{sql}"
            );
            assert!(
                before == fs::read(&path).unwrap(),
                "validation wrote to {sql}"
            );
        }
        let damaged = dir.file("damaged.db");
        fs::copy(&backup, &damaged).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&damaged)
            .unwrap()
            .set_len(137)
            .unwrap();
        assert!(matches!(prepare(&damaged), Err(AppError::BadRequest(_))));
        let wal = dir.file("vacuum ' work.db-wal");
        fs::write(&wal, b"uncheckpointed WAL").unwrap();
        assert!(matches!(prepare(&backup), Err(AppError::BadRequest(_))));
    }

    #[test]
    fn accepts_lf_and_crlf_catalogs_but_not_a_changed_trigger() {
        for eol in ["\n", "\r\n"] {
            for version in 17..=19 {
                let dir = WorkDir::new();
                let (_, path) = snapshot_with_eol(&dir, version, Some(eol));
                // This came from executing real DDL then VACUUM, not by patching the catalog.
                let conn = Connection::open(&path).unwrap();
                let sql: String = conn
                    .query_row(
                        "SELECT sql FROM sqlite_schema WHERE name = 'settings'",
                        [],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(sql.contains("\r\n"), eol == "\r\n");
                drop(conn);
                assert!(prepare(&path).is_ok(), "v{version} with {eol:?}");
            }
        }
        let dir = WorkDir::new();
        let (_, path) = snapshot_with_eol(&dir, 19, Some("\r\n"));
        Connection::open(&path)
            .unwrap()
            .execute_batch(
                "DROP TRIGGER quarantine_private_lore_before_conversation_delete;
             CREATE TRIGGER quarantine_private_lore_before_conversation_delete
             BEFORE DELETE ON conversations WHEN OLD.is_group = 0
             BEGIN SELECT 1; END;",
            )
            .unwrap();
        assert!(matches!(prepare(&path), Err(AppError::BadRequest(_))));
    }

    #[test]
    fn prepares_checkpointed_wal_file_with_stale_shm() {
        for version in [17, 19] {
            let dir = WorkDir::new();
            let (_original, path) = snapshot(&dir, version);
            let conn = Connection::open(&path).unwrap();
            conn.execute_batch("PRAGMA journal_mode = WAL;").unwrap();
            drop(conn);
            assert_eq!(fs::read(&path).unwrap()[18..20], [2, 2]);
            let shm = sidecar(&path, "-shm");
            let wal = sidecar(&path, "-wal");
            fs::write(&shm, b"leftover shared memory").unwrap();
            fs::File::create(&wal).unwrap();
            let prepared = prepare(&path).unwrap();
            assert_eq!(
                prepared.get_setting("fixture_setting").unwrap().as_deref(),
                Some("source")
            );
            if version == 19 {
                assert_eq!(fs::read(&shm).unwrap(), b"leftover shared memory");
                assert_eq!(fs::metadata(&wal).unwrap().len(), 0);
            } else {
                assert!(!Path::new(&shm).exists());
                assert!(!Path::new(&wal).exists());
                assert!(prepare(&path).is_ok());
            }
        }
    }

    #[test]
    fn late_failure_rolls_back_and_target_admin_is_required() {
        let dir = WorkDir::new();
        let (_original, path) = snapshot(&dir, 19);
        let prepared = prepare(&path).unwrap();
        let target = Db::open_in_memory().unwrap();
        target.set_setting("target_only", "unchanged").unwrap();
        target.set_setting("last_restore_id", "previous").unwrap();
        target
            .set_setting("pending_restore_json", "target pending")
            .unwrap();
        target.create_session("target-session", "9999").unwrap();

        assert!(matches!(
            apply(&target, &prepared, "next"),
            Err(AppError::Conflict(_))
        ));
        assert!(target.validate_session("target-session").unwrap());
        assert!(
            target
                .get_conversation("conv-web-default")
                .unwrap()
                .is_some()
        );
        auth::setup_admin_password(&target, "target-test-password").unwrap();
        let ordinary = Db::open_in_memory().unwrap();
        assert!(apply(&target, &ordinary, "next").is_err());

        target
            .with_conn(|conn| {
                conn.execute_batch(
                    "CREATE TEMP TRIGGER fail_receipt AFTER INSERT ON main.settings
                 WHEN NEW.key = 'last_restore_id'
                 BEGIN SELECT RAISE(ABORT, 'synthetic-private-fault'); END;",
                )?;
                Ok(())
            })
            .unwrap();
        let err = apply(&target, &prepared, "next").unwrap_err();
        assert!(!err.to_string().contains("synthetic-private-fault"));
        assert_eq!(
            target.get_setting("target_only").unwrap().as_deref(),
            Some("unchanged")
        );
        assert_eq!(
            target.get_setting("last_restore_id").unwrap().as_deref(),
            Some("previous")
        );
        assert_eq!(
            target
                .get_setting("pending_restore_json")
                .unwrap()
                .as_deref(),
            Some("target pending")
        );
        assert!(target.validate_session("target-session").unwrap());
        assert!(
            target
                .get_conversation("conv-web-default")
                .unwrap()
                .is_some()
        );
        assert!(target.get_conversation("dm").unwrap().is_none());
        assert!(auth::check_admin_password(&target, "target-test-password").unwrap());
        target
            .with_conn(|conn| {
                check_foreign_keys(conn)?;
                conn.execute("DROP TRIGGER temp.fail_receipt", [])?;
                Ok(())
            })
            .unwrap();
        apply(&target, &prepared, "next").unwrap();
        assert_eq!(
            target.get_setting("last_restore_id").unwrap().as_deref(),
            Some("next")
        );
        assert_eq!(target.get_setting("pending_restore_json").unwrap(), None);
        assert!(
            target
                .get_conversation("conv-web-default")
                .unwrap()
                .is_none()
        );
        assert!(target.get_conversation("dm").unwrap().is_some());
    }
}
