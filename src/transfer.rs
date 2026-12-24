//! Restore is deliberately a cold-start operation. Only a password-confirmed receipt in
//! the destination DB authorizes it; the existence of an uploaded file never does.
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::core::media::MediaStore;
use crate::db::{Db, restore};
use crate::error::{AppError, AppResult};
use crate::transfer_media;
use crate::types::{RestorePreviewDto, RestoreStatusDto};

pub(crate) const MAX_BYTES: u64 = 1024 * 1024 * 1024;
pub(crate) const PREVIEW_TTL: Duration = Duration::from_secs(15 * 60);
const PENDING: &str = "pending_restore_json";

pub(crate) fn storage_error(_: impl std::fmt::Display) -> AppError {
    AppError::Internal("备份文件操作失败，请检查磁盘空间和目录权限".into())
}

fn invalid() -> AppError {
    AppError::BadRequest("文件不是有效的 BeBot 备份，或内容已发生变化".into())
}

fn parent(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn root(db_path: &Path) -> AppResult<PathBuf> {
    let name = db_path.file_name().and_then(|n| n.to_str()).ok_or_else(invalid)?;
    let path = parent(db_path).join(format!(".{name}.bebot-restore"));
    match create_private_dir(&path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            if !fs::symlink_metadata(&path).map_err(storage_error)?.is_dir() {
                return Err(storage_error(e));
            }
        }
        Err(e) => return Err(storage_error(e)),
    }
    Ok(path)
}

fn create_private_dir(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    }
    #[cfg(not(unix))]
    fs::create_dir(path)
}

/// Never use a browser-supplied filename for a local file. Remove disposable copies on
/// every early return, including a disconnected upload or an aborted download.
pub(crate) struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(db_path: &Path) -> AppResult<Self> {
        let path = root(db_path)?.join(format!("work-{}", Uuid::new_v4().simple()));
        create_private_dir(&path).map_err(storage_error)?;
        Ok(Self(path))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    id: String,
    digest: [u8; 32],
    failed: bool,
}

fn valid_id(s: &str) -> bool {
    s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn pending(db: &Db) -> AppResult<Option<Receipt>> {
    db.get_setting(PENDING)?.map(|raw| {
        serde_json::from_str::<Receipt>(&raw).ok().filter(|r| valid_id(&r.id)).ok_or_else(invalid)
    }).transpose()
}

fn save(db: &Db, receipt: &Receipt) -> AppResult<()> {
    db.set_setting(PENDING, &serde_json::to_string(receipt).map_err(storage_error)?)
}

fn backup_name(id: &str) -> String {
    format!("bebot-before-restore-{id}.db")
}

pub(crate) fn status(db: &Db) -> AppResult<RestoreStatusDto> {
    let queued = pending(db)?;
    Ok(RestoreStatusDto {
        restore_error: queued.as_ref().filter(|r| r.failed).map(|_| {
            "未替换原数据库，请检查备份是否完整、磁盘空间、目录权限或同名图片冲突。".into()
        }),
        pending_id: queued.map(|r| r.id),
        last_backup: db.get_setting("last_restore_id")?.filter(|s| valid_id(s)).map(|id| backup_name(&id)),
    })
}

pub(crate) fn expired() -> AppError {
    AppError::NotFound("预览已过期或失效，请重新校验".into())
}

pub(crate) struct Preview {
    pub summary: RestorePreviewDto,
    pub deadline: tokio::time::Instant,
    original: Scratch,
    digest: [u8; 32],
}

impl Preview {
    pub fn new(db_path: &Path, target_media: &Path, original: Scratch, digest: [u8; 32]) -> AppResult<Self> {
        let work = Scratch::new(db_path)?;
        let (db, with_media, (included, missing)) = prepare(&original.0, &work.0, target_media, &digest)?;
        let counts = db.collect_system_counts().map_err(|_| invalid())?;
        let summary = RestorePreviewDto {
            id: Uuid::new_v4().simple().to_string(),
            with_media,
            conversations_count: counts.conversations,
            messages_count: counts.messages,
            people_count: counts.people,
            lore_count: counts.lore,
            episodes_count: counts.episodes,
            routines_count: counts.routines,
            media_count: included as i32,
            missing_media_count: missing as i32,
        };
        Ok(Self { summary, deadline: tokio::time::Instant::now() + PREVIEW_TTL, original, digest })
    }

    pub fn confirm(&self, db: &Db, db_path: &Path) -> AppResult<()> {
        if tokio::time::Instant::now() >= self.deadline { return Err(expired()); }
        if pending(db)?.is_some() {
            return Err(AppError::Conflict("已有待恢复的备份".into()));
        }
        let receipt = Receipt { id: self.summary.id.clone(), digest: self.digest, failed: false };
        let dest = root(db_path)?.join(&receipt.id);
        fs::rename(&self.original.0, &dest).map_err(storage_error)?;
        if let Err(err) = save(db, &receipt) {
            let _ = fs::rename(&dest, &self.original.0);
            return Err(err);
        }
        Ok(())
    }
}

pub(crate) fn cancel(db: &Db, db_path: &Path, id: &str) -> AppResult<()> {
    let receipt = pending(db)?.filter(|r| r.id == id).ok_or_else(expired)?;
    db.with_conn(|conn| {
        conn.execute("DELETE FROM settings WHERE key = ?1", [PENDING])?;
        Ok(())
    })?;
    // Remove only the private upload after the DB has revoked its authority.
    if let Ok(root) = root(db_path) { discard(&root.join(receipt.id)); }
    Ok(())
}

fn discard(dir: &Path) {
    if fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()) {
        let _ = fs::remove_file(dir.join("upload.db"));
        let _ = fs::remove_dir(dir);
    }
}

/// Recreate a fresh work copy on restart. The original upload remains untouched so a
/// failed migration, media publication or transaction is safe to retry.
fn prepare(original: &Path, work: &Path, target_media: &Path, expected: &[u8; 32]) -> AppResult<(Db, bool, (usize, usize))> {
    let path = original.join("upload.db");
    if !fs::symlink_metadata(original).map_err(storage_error)?.is_dir()
        || !fs::symlink_metadata(&path).map_err(storage_error)?.is_file() {
        return Err(invalid());
    }
    let copy = work.join("snapshot.db");
    let mut input = File::open(path).map_err(storage_error)?.take(MAX_BYTES + 1);
    let mut output = File::create_new(&copy).map_err(storage_error)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0; 128 * 1024];
    loop {
        use std::io::Write;
        let n = input.read(&mut buf).map_err(storage_error)?;
        if n == 0 { break; }
        hasher.update(&buf[..n]);
        output.write_all(&buf[..n]).map_err(storage_error)?;
    }
    drop(output);
    if input.limit() == 0 || hasher.finalize().as_slice() != expected { return Err(invalid()); }
    let media = work.join("media");
    let with_media = transfer_media::unpack(&copy, &media).map_err(|_| invalid())?;
    let db = restore::prepare(&copy)?;
    let counts = transfer_media::inspect(&db, &media, target_media).map_err(|err| match err {
        AppError::Conflict(_) => AppError::Conflict("已有不同内容的同名图片，不能覆盖".into()),
        _ => invalid(),
    })?;
    Ok((db, with_media, counts))
}

/// Export credentials/configuration for migration, never active sessions or a restore job.
pub(crate) fn snapshot(db: &Db, dest: &Path) -> AppResult<()> {
    db.backup_to_path(dest).map_err(storage_error)?;
    let copy = rusqlite::Connection::open(dest).map_err(storage_error)?;
    copy.pragma_update(None, "secure_delete", true).map_err(storage_error)?;
    copy.execute("DELETE FROM sessions", []).map_err(storage_error)?;
    copy.execute("DELETE FROM settings WHERE key IN (?1, 'last_restore_id')", [PENDING]).map_err(storage_error)?;
    drop(copy);
    fs::OpenOptions::new().write(true).open(dest).and_then(|file| file.sync_all()).map_err(storage_error)
}

fn apply(db: &Db, db_path: &Path, target_media: &Path, job: &Receipt) -> AppResult<()> {
    let _lease = MediaStore::directory_lease(target_media)?;
    let original = root(db_path)?.join(&job.id);
    let work = Scratch::new(db_path)?;
    let (source, _, _) = prepare(&original, &work.0, target_media, &job.digest)?;
    // Do not reuse a rollback snapshot on retry: the destination may have new messages.
    let restore_id = Uuid::new_v4().simple().to_string();
    let rollback = work.0.join("before.db");
    snapshot(db, &rollback)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&rollback, fs::Permissions::from_mode(0o600)).map_err(storage_error)?;
    }
    let mut publication = transfer_media::install(&work.0.join("media"), target_media).map_err(storage_error)?;
    publication.link(&rollback, parent(db_path).join(backup_name(&restore_id))).map_err(storage_error)?;
    // This transaction removes pending_restore_json together with the old business rows.
    restore::apply(db, &source, &restore_id)?;
    publication.commit();
    discard(&original);
    Ok(())
}

/// Called only before channels, timers, the media index or the web router are constructed.
pub(crate) fn on_startup(db: &Db, db_path: &Path, target_media: &Path) -> AppResult<()> {
    let Some(mut job) = pending(db)? else { return Ok(()) };
    if apply(db, db_path, target_media, &job).is_err() {
        job.failed = true;
        save(db, &job)?;
        tracing::warn!("restore not applied; original database retained; check system settings");
    } else {
        tracing::info!("confirmed backup restored with external channels and schedules paused");
    }
    Ok(())
}
