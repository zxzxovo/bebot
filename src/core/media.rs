use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, SystemTime};

use base64::Engine;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::core::llm::TurnImage;
use crate::db::{Db, ProviderRecord};
use crate::error::{AppError, AppResult};
use crate::types::{AttachmentDto, InputModality, ModelRole};

pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
pub const MAX_ATTACHMENTS_PER_MESSAGE: usize = 4;
pub(crate) const MEDIA_URL_PREFIX: &str = "/api/media/";
const ORPHAN_GRACE: Duration = Duration::from_secs(3600);

/// Image formats the chat pipeline accepts end to end (upload, model vision input, UI preview).
const ALLOWED_IMAGE_MIMES: &[(&str, &str)] = &[
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
    ("image/gif", "gif"),
];

fn normalize_mime(raw: &str) -> String {
    let lower = raw
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    match lower.as_str() {
        "image/jpg" | "image/pjpeg" => "image/jpeg".to_string(),
        other => other.to_string(),
    }
}

fn ext_for_mime(mime: &str) -> Option<&'static str> {
    ALLOWED_IMAGE_MIMES
        .iter()
        .find(|(candidate, _)| *candidate == mime)
        .map(|(_, ext)| *ext)
}

fn mime_for_filename(filename: &str) -> Option<String> {
    let ext = Path::new(filename)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let mime = match ext.as_str() {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        _ => return None,
    };
    Some(mime.to_string())
}

fn sanitize_display_name(raw: Option<&str>, fallback: &str) -> String {
    let base = raw
        .map(|s| s.rsplit(['/', '\\']).next().unwrap_or(s).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| fallback.to_string());
    base.chars().take(80).collect()
}

/// Only the primary is inherited. Fallbacks and vision always belong to the requesting role.
pub(super) fn role_uses_images(db: &Db, role: ModelRole) -> bool {
    fn accepts_images((provider, model): (ProviderRecord, String)) -> bool {
        provider
            .model_config(&model)
            .is_some_and(|cfg| cfg.input_modalities.contains(&InputModality::Image))
    }
    let primary = match db.resolve_role_target(role) {
        Ok(None) if role == ModelRole::Memory => db.resolve_role_target(ModelRole::Chat),
        target => target,
    };
    if primary.ok().flatten().is_some_and(accepts_images) {
        return true;
    }
    let Ok(policy) = db.role_policy(role) else {
        return false;
    };
    policy.vision_model.as_ref().is_some_and(|target| {
        db.resolve_policy_target(role, target, true)
            .is_ok_and(accepts_images)
    }) || policy.fallbacks.iter().any(|target| {
        db.resolve_policy_target(role, target, false)
            .is_ok_and(accepts_images)
    })
}

// Raw bytes, before base64 and tool-round request clones. Bound failed lookups too:
// a digest page may contain a thousand messages with expired attachments.
const MAX_REQUEST_IMAGES: usize = 6;
const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
const MAX_PART_BYTES: usize = 4 * 1024 * 1024;

pub(super) struct ImageBudget {
    remaining: usize,
    bytes: usize,
    attempts: usize,
}

impl ImageBudget {
    pub(super) fn new(enabled: bool) -> Self {
        Self {
            remaining: if enabled { MAX_REQUEST_IMAGES } else { 0 },
            bytes: MAX_REQUEST_BYTES,
            attempts: MAX_REQUEST_IMAGES * 4,
        }
    }

    pub(super) fn load(
        &mut self,
        media: &MediaStore,
        attachment: &AttachmentDto,
    ) -> Option<TurnImage> {
        if self.remaining == 0 || self.bytes == 0 || self.attempts == 0 {
            return None;
        }
        self.attempts -= 1;
        let (image, size) = media.turn_image(attachment, self.bytes.min(MAX_PART_BYTES))?;
        self.remaining -= 1;
        self.bytes -= size;
        Some(image)
    }
}

fn managed_stem(name: &str) -> Option<&str> {
    let (stem, ext) = name.rsplit_once('.')?;
    ALLOWED_IMAGE_MIMES.iter().any(|&(_, allowed)| allowed == ext).then_some(stem)
}

fn content_key(name: &str) -> Option<&str> {
    let (key, nonce) = managed_stem(name)?.rsplit_once('-')?;
    let is_hex = |part: &str| part.len() == 32 && part.bytes().all(|b| b.is_ascii_hexdigit());
    (is_hex(key.strip_prefix("img-")?) && is_hex(nonce)).then_some(key)
}

pub(crate) fn local_media_names(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices(MEDIA_URL_PREFIX).filter_map(|(start, _)| {
        let name = text[start + MEDIA_URL_PREFIX.len()..]
            .split(|c: char| c.is_whitespace() || "()[]<>\"'`/?#。，“”！；：）】".contains(c))
            .next()?
            .trim_end_matches(['.', ',', '!', ';', ':']);
        (!name.is_empty()).then_some(name)
    })
}

pub(crate) fn media_reference_name(name: &str) -> std::borrow::Cow<'_, str> {
    // Windows accepts differently cased URLs for the same file.
    if cfg!(windows) {
        std::borrow::Cow::Owned(name.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(name)
    }
}

fn image_attachment(
    name: &str,
    mime: &str,
    original_name: Option<&str>,
    len: usize,
) -> AttachmentDto {
    AttachmentDto {
        url: format!("{MEDIA_URL_PREFIX}{name}"),
        mime_type: mime.to_string(),
        filename: sanitize_display_name(original_name, name),
        size_bytes: len as i32,
    }
}

fn media_io_error(err: io::Error) -> AppError {
    AppError::Internal(format!("媒体文件操作失败: {err}"))
}

#[derive(Debug)]
struct StoredImage {
    name: String,
    reclaimable: bool,
}

struct CleanupSession {
    db: Db,
    // Only one running server may publish into this directory. The lease coordinates live
    // writers; it does NOT establish ownership of any media left by an earlier run or a backup.
    _directory_lease: fs::File,
}

/// A shared local media directory. Only files created and not published by this live session
/// can be reclaimed; older files and published URLs may be referenced by other database copies.
#[derive(Clone)]
pub struct MediaStore {
    dir: PathBuf,
    mutation: Arc<Mutex<HashMap<String, StoredImage>>>,
    cleanup: Option<Arc<CleanupSession>>,
    read_only: bool,
    #[cfg(test)]
    pub(super) image_reads: Arc<std::sync::atomic::AtomicU64>,
}

impl MediaStore {
    pub fn open(dir: PathBuf, db: Db) -> Self {
        match Self::open_writable(&dir, db) {
            Ok(store) => store,
            Err(err) => {
                tracing::warn!(error = %err, "media directory is read-only for this instance");
                Self::without_cleanup(dir, true)
            }
        }
    }

    pub(crate) fn directory_lease(dir: &Path) -> AppResult<fs::File> {
        fs::create_dir_all(dir).map_err(media_io_error)?;
        let lease = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(dir.join(".bebot-media.lock"))
            .map_err(media_io_error)?;
        lease.try_lock().map_err(|err| {
            AppError::Internal(format!("无法独占媒体目录（可能被另一 BeBot 实例使用）: {err}"))
        })?;
        Ok(lease)
    }

    fn open_writable(dir: &Path, db: Db) -> AppResult<Self> {
        let lease = Self::directory_lease(dir)?;

        let mut images = HashMap::new();
        for entry in fs::read_dir(dir).map_err(media_io_error)? {
            let entry = entry.map_err(media_io_error)?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if let Some(key) = content_key(&name)
                && entry.file_type().map_err(media_io_error)?.is_file()
            {
                images.entry(key.to_string()).or_insert(StoredImage {
                    name,
                    reclaimable: false,
                });
            }
        }
        Ok(Self {
            dir: dir.to_owned(),
            mutation: Arc::new(Mutex::new(images)),
            cleanup: Some(Arc::new(CleanupSession {
                db,
                _directory_lease: lease,
            })),
            read_only: false,
            #[cfg(test)]
            image_reads: Default::default(),
        })
    }

    #[cfg(test)]
    pub fn new(dir: PathBuf) -> Self {
        Self::without_cleanup(dir, false)
    }

    fn without_cleanup(dir: PathBuf, read_only: bool) -> Self {
        Self {
            dir,
            mutation: Default::default(),
            cleanup: None,
            read_only,
            #[cfg(test)]
            image_reads: Default::default(),
        }
    }

    fn require_writable(&self) -> AppResult<()> {
        if self.read_only {
            return Err(AppError::Internal("当前实例的媒体目录为只读".to_string()));
        }
        Ok(())
    }

    fn lock_mutation(&self) -> AppResult<MutexGuard<'_, HashMap<String, StoredImage>>> {
        self.mutation
            .lock()
            .map_err(|_| AppError::Internal("媒体仓库锁损坏".to_string()))
    }

    /// The media directory. Only tests inspect it (to clean up temp folders); production code
    /// reaches files through attachment URLs.
    #[cfg(test)]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Persist an upload. A fresh, unused upload may expire in this server session.
    pub fn save_image(
        &self,
        bytes: &[u8],
        mime_hint: Option<&str>,
        original_name: Option<&str>,
    ) -> AppResult<AttachmentDto> {
        self.save_image_inner(bytes, mime_hint, original_name, true)
    }

    /// A generated image is already in use by the tool loop, even if later model rounds fail.
    pub fn save_generated_image(&self, bytes: &[u8], mime_type: &str) -> AppResult<AttachmentDto> {
        self.save_image_inner(bytes, Some(mime_type), None, false)
    }

    fn save_image_inner(
        &self,
        bytes: &[u8],
        mime_hint: Option<&str>,
        original_name: Option<&str>,
        reclaimable: bool,
    ) -> AppResult<AttachmentDto> {
        self.require_writable()?;
        if bytes.is_empty() {
            return Err(AppError::BadRequest("图片内容为空".to_string()));
        }
        if bytes.len() > MAX_IMAGE_BYTES {
            return Err(AppError::BadRequest(format!(
                "图片过大（上限 {} MB）",
                MAX_IMAGE_BYTES / 1024 / 1024
            )));
        }
        let mime = normalize_mime(mime_hint.unwrap_or_default());
        let mime = if ext_for_mime(&mime).is_some() {
            mime
        } else if let Some(inferred) = original_name.and_then(mime_for_filename) {
            inferred
        } else {
            return Err(AppError::BadRequest(
                "仅支持 PNG、JPEG、WebP、GIF 格式的图片".to_string(),
            ));
        };
        let mut stem = String::from("img-");
        for byte in &Sha256::digest(bytes)[..16] {
            write!(stem, "{byte:02x}").expect("writing to a String cannot fail");
        }
        let mut images = self.lock_mutation()?;
        fs::create_dir_all(&self.dir).map_err(media_io_error)?;

        // Keep reusing pre-upgrade content-addressed files and honor the first stored MIME.
        let names = ALLOWED_IMAGE_MIMES.iter().map(|&(_, ext)| format!("{stem}.{ext}"));
        let indexed = images.get(&stem).map(|image| image.name.clone());
        for name in names.chain(indexed) {
            let path = self.dir.join(&name);
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_file() && meta.len() == bytes.len() as u64 => {
                    fs::OpenOptions::new()
                        .write(true)
                        .open(path)
                        .and_then(|file| file.set_modified(SystemTime::now()))
                        .map_err(media_io_error)?;
                    if !reclaimable
                        && let Some(image) = images.get_mut(&stem)
                        && image.name == name
                    {
                        image.reclaimable = false;
                    }
                    let stored_mime = mime_for_filename(&name).expect("supported extension");
                    return Ok(image_attachment(&name, &stored_mime, original_name, bytes.len()));
                }
                Ok(_) => return Err(AppError::Internal("媒体文件与预期不符".to_string())),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(err) => return Err(media_io_error(err)),
            }
        }

        let ext = ext_for_mime(&mime).expect("validated above");
        // A newly saved file must not revive an old URL from a backup, even when saving
        // identical bytes after the original file went missing. The hash is only a dedup key.
        let nonce = Uuid::new_v4().simple();
        let name = format!("{stem}-{nonce}.{ext}");
        let temp = self.dir.join(format!(".upload-{nonce}.tmp"));
        let mut file = fs::File::create_new(&temp).map_err(media_io_error)?;
        let written = file.write_all(bytes);
        drop(file);
        if let Err(err) = written.and_then(|()| fs::rename(&temp, self.dir.join(&name))) {
            let _ = fs::remove_file(temp);
            return Err(media_io_error(err));
        }
        images.insert(stem, StoredImage {
            name: name.clone(),
            reclaimable: reclaimable && self.cleanup.is_some(),
        });
        Ok(image_attachment(&name, &mime, original_name, bytes.len()))
    }

    pub fn spawn_orphan_cleanup(&self) {
        if self.cleanup.is_none() {
            return;
        }
        let store = self.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(ORPHAN_GRACE).await;
                let store = store.clone();
                match tokio::task::spawn_blocking(move || store.cleanup_orphans(SystemTime::now())).await {
                    Ok(Ok(_)) => {}
                    Ok(Err(err)) => tracing::warn!(error = %err, "media orphan cleanup failed"),
                    Err(err) => tracing::warn!(error = %err, "media orphan cleanup task failed"),
                }
            }
        });
    }

    pub(crate) fn cleanup_orphans(&self, now: SystemTime) -> AppResult<usize> {
        let Some(session) = &self.cleanup else {
            return Ok(0);
        };
        // Always acquire media before DB. Ownership is established by the live save, not
        // by the DB scan. The scan can only veto deletion, including for legacy references.
        let mut images = self.lock_mutation()?;
        if !images.values().any(|image| image.reclaimable) {
            return Ok(0);
        }
        session.db.with_message_media_references(|is_referenced| {
            let mut removed = 0;
            let mut result = Ok(());
            images.retain(|_, image| {
                if !image.reclaimable || result.is_err() {
                    return true;
                }
                if is_referenced(&image.name) {
                    image.reclaimable = false;
                    return true;
                }
                match self.unlink_if_expired(&image.name, now) {
                    Ok(unlinked) => {
                        removed += usize::from(unlinked);
                        !unlinked
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => false,
                    Err(err) => {
                        result = Err(media_io_error(err));
                        true
                    }
                }
            });
            result.map(|()| removed)
        })
    }

    fn unlink_if_expired(&self, name: &str, now: SystemTime) -> io::Result<bool> {
        let path = self.dir.join(name);
        let meta = fs::symlink_metadata(&path)?;
        let expired = meta.is_file()
            && now.duration_since(meta.modified()?).is_ok_and(|age| age > ORPHAN_GRACE);
        if expired {
            fs::remove_file(path)?;
        }
        Ok(expired)
    }

    /// Hold the media lock from validation through publication and the DB write. Once a URL
    /// has been published it may exist in a snapshot, even if this DB later removes the message.
    pub fn with_validated_attachments<T>(
        &self,
        content: &str,
        attachments: &[AttachmentDto],
        persist: impl FnOnce(&[AttachmentDto]) -> AppResult<T>,
    ) -> AppResult<T> {
        if attachments.is_empty() && !content.contains(MEDIA_URL_PREFIX) {
            return persist(&[]);
        }
        self.require_writable()?;
        let mut images = self.lock_mutation()?;
        let canonical = attachments
            .iter()
            .map(|attachment| self.validate(attachment))
            .collect::<AppResult<Vec<_>>>()?;
        let result = persist(&canonical)?;
        for name in canonical.iter().filter_map(|image| image.url.strip_prefix(MEDIA_URL_PREFIX))
            .chain(local_media_names(content))
        {
            let name = media_reference_name(name);
            if let Some(key) = content_key(&name)
                && let Some(image) = images.get_mut(key)
                && image.name == name
            {
                image.reclaimable = false;
            }
        }
        Ok(result)
    }

    pub(super) fn generated_attachments(&self, paths: &[String]) -> AppResult<Vec<AttachmentDto>> {
        let mut seen = HashSet::new();
        let mut attachments = Vec::new();
        for path in paths.iter().map(Path::new) {
            let name = path.file_name().and_then(|name| name.to_str())
                .filter(|_| path.parent() == Some(self.dir.as_path()))
                .ok_or_else(|| AppError::Internal("生成的图片不在媒体目录内".to_string()))?;
            if seen.insert(media_reference_name(name)) {
                // with_validated_attachments replaces these placeholders with file metadata.
                attachments.push(image_attachment(name, "", None, 0));
            }
        }
        Ok(attachments)
    }

    /// Re-validate a client-supplied attachment reference against files actually on disk.
    /// Returns the canonical descriptor (server-derived mime/size/filename) so callers can trust it.
    pub fn validate(&self, candidate: &AttachmentDto) -> AppResult<AttachmentDto> {
        let filename = candidate
            .url
            .strip_prefix(MEDIA_URL_PREFIX)
            .filter(|name| {
                !name.is_empty()
                    && !name.contains('/')
                    && !name.contains('\\')
                    && !name.contains("..")
            })
            .ok_or_else(|| AppError::BadRequest("附件地址无效".to_string()))?;
        let path = self.dir.join(filename);
        let meta = std::fs::metadata(&path)
            .map_err(|_| AppError::BadRequest("附件不存在或已失效".to_string()))?;
        if !meta.is_file() {
            return Err(AppError::BadRequest("附件不存在或已失效".to_string()));
        }
        let mime = mime_for_filename(filename)
            .ok_or_else(|| AppError::BadRequest("不支持的附件格式".to_string()))?;
        Ok(AttachmentDto {
            url: format!("{MEDIA_URL_PREFIX}{filename}"),
            mime_type: mime,
            filename: sanitize_display_name(Some(&candidate.filename), filename),
            size_bytes: meta.len() as i32,
        })
    }

    pub(super) fn paths_for(&self, attachments: &[AttachmentDto]) -> Vec<String> {
        attachments.iter().filter_map(|attachment| self.path_for(attachment))
            .map(|path| path.to_string_lossy().into_owned())
            .collect()
    }

    pub fn path_for(&self, attachment: &AttachmentDto) -> Option<PathBuf> {
        let filename = attachment.url.strip_prefix(MEDIA_URL_PREFIX)?;
        if filename.is_empty()
            || filename.contains('/')
            || filename.contains('\\')
            || filename.contains("..")
        {
            return None;
        }
        let path = self.dir.join(filename);
        path.is_file().then_some(path)
    }

    /// Load an attachment as a base64 vision input part. Returns `None` when the file is missing
    /// or no longer readable, so callers can fall back to a text placeholder.
    fn turn_image(&self, attachment: &AttachmentDto, limit: usize) -> Option<(TurnImage, usize)> {
        #[cfg(test)]
        self.image_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = self.path_for(attachment)?;
        let mime_type = mime_for_filename(path.file_name()?.to_str()?)?;
        let file = std::fs::File::open(path).ok()?;
        let size = file.metadata().ok()?.len();
        if size == 0 || size > limit as u64 {
            return None;
        }
        // Never trust stored size_bytes, and reject files changed during the read.
        let mut bytes = Vec::with_capacity(size as usize);
        file.take(size + 1).read_to_end(&mut bytes).ok()?;
        if bytes.len() != size as usize {
            return None;
        }
        let image = TurnImage {
            mime_type,
            data_base64: base64::engine::general_purpose::STANDARD.encode(&bytes),
        };
        Some((image, bytes.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_store(tag: &str) -> MediaStore {
        let dir =
            std::env::temp_dir().join(format!("bebot-media-{tag}-{}", Uuid::new_v4().simple()));
        MediaStore::new(dir)
    }

    #[test]
    fn save_then_validate_and_load_as_vision_input() {
        let store = temp_store("roundtrip");
        let bytes = vec![0x89, 0x50, 0x4e, 0x47, 1, 2, 3];
        let saved = store
            .save_image(&bytes, Some("image/png"), Some("screen.png"))
            .unwrap();
        assert!(saved.url.starts_with("/api/media/img-"));
        assert_eq!(saved.mime_type, "image/png");
        assert_eq!(saved.filename, "screen.png");
        assert_eq!(saved.size_bytes, 7);

        let canonical = store
            .validate(&AttachmentDto {
                url: saved.url.clone(),
                mime_type: "application/octet-stream".to_string(),
                filename: "forged.exe".to_string(),
                size_bytes: 0,
            })
            .unwrap();
        assert_eq!(canonical.mime_type, "image/png");
        assert_eq!(canonical.size_bytes, 7);

        let turn = ImageBudget::new(true).load(&store, &canonical).unwrap();
        assert_eq!(turn.mime_type, "image/png");
        assert_eq!(
            turn.data_base64,
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        );
        let _ = std::fs::remove_dir_all(store.dir());
    }

    #[test]
    fn rejects_unsupported_mime_and_path_traversal() {
        let store = temp_store("reject");
        let err = store
            .save_image(b"abc", Some("application/pdf"), None)
            .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));

        let err = store
            .validate(&AttachmentDto {
                url: "/api/media/../bebot.db".to_string(),
                mime_type: "image/png".to_string(),
                filename: "x.png".to_string(),
                size_bytes: 1,
            })
            .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
        let _ = std::fs::remove_dir_all(store.dir());
    }

    #[test]
    fn image_budget_checks_actual_part_and_batch_sizes_and_caps_missing_lookups() {
        let store = temp_store("limits");
        let mut part = store.save_image(b"a", Some("image/png"), None).unwrap();
        let path = store.path_for(&part).unwrap();
        let mut budget = ImageBudget::new(true);
        std::fs::write(&path, vec![0; MAX_PART_BYTES + 1]).unwrap();
        assert!(budget.load(&store, &part).is_none());
        std::fs::write(&path, vec![0; MAX_PART_BYTES]).unwrap();
        for _ in 0..2 {
            assert!(budget.load(&store, &part).is_some());
        }
        assert_eq!(budget.bytes, 0);
        assert!(budget.load(&store, &part).is_none());
        assert_eq!(
            store.image_reads.load(std::sync::atomic::Ordering::Relaxed),
            3
        );
        part.url = "https://invalid.example/ignored.png".to_string();
        let mut budget = ImageBudget::new(true);
        for _ in 0..100 {
            assert!(budget.load(&store, &part).is_none());
        }
        assert_eq!(
            store.image_reads.load(std::sync::atomic::Ordering::Relaxed),
            27
        );
        let _ = std::fs::remove_dir_all(store.dir());
    }

    fn set_modified(path: &Path, modified: SystemTime) {
        fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified)
            .unwrap();
    }

    fn save_expired(store: &MediaStore, bytes: &[u8], now: SystemTime) -> AttachmentDto {
        let image = store.save_image(bytes, Some("image/png"), None).unwrap();
        set_modified(
            &store.path_for(&image).unwrap(),
            now - ORPHAN_GRACE - Duration::from_secs(1),
        );
        image
    }

    fn database_store(tag: &str) -> (PathBuf, Db, MediaStore) {
        let root = std::env::temp_dir().join(format!("bebot-media-{tag}-{}", Uuid::new_v4()));
        let db = Db::open(&root.join("primary.db")).unwrap();
        let store = MediaStore::open(root.join("media"), db.clone());
        assert!(!store.read_only);
        (root, db, store)
    }

    fn publish(db: &Db, store: &MediaStore, id: &str, text: &str, attachments: &[AttachmentDto]) {
        store.with_validated_attachments(text, attachments, |attachments| {
            db.append_message_with_attachments(id, None, "user", "Test", None, text, attachments, None)
        }).unwrap();
    }

    #[test]
    fn reupload_refreshes_protection_for_an_expired_orphan() {
        let (root, db, store) = database_store("refresh");
        let original = save_expired(&store, b"abc", SystemTime::now());
        let reused = store.clone().save_image(b"abc", Some("image/jpeg"), Some("copy.jpg")).unwrap();
        assert_eq!(reused.url, original.url);
        assert_eq!(reused.mime_type, "image/png");
        assert_eq!(store.cleanup_orphans(SystemTime::now()).unwrap(), 0);
        assert_eq!(fs::read(store.path_for(&reused).unwrap()).unwrap(), b"abc");
        drop(store);
        let store = MediaStore::open(root.join("media"), db.clone());
        let reused_after_open = store.save_image(b"abc", Some("image/gif"), None).unwrap();
        assert_eq!(reused_after_open.url, original.url);
        assert_eq!(reused_after_open.mime_type, "image/png");
        let legacy = store.dir().join("img-cba06b5736faf67e54b07b561eae9439.jpg");
        fs::write(&legacy, b"old").unwrap();
        let reused_legacy = store.save_image(b"old", Some("image/png"), None).unwrap();
        assert_eq!(store.path_for(&reused_legacy).as_deref(), Some(legacy.as_path()));
        assert_eq!(reused_legacy.mime_type, "image/jpeg");
        drop((store, db));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_reclaims_only_expired_drafts_and_protects_published_and_legacy_media() {
        let (root, db, store) = database_store("sweep");
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000);
        let deleted = db.create_web_conversation(None).unwrap();
        let retained = db.create_web_conversation(None).unwrap();
        let orphan = save_expired(&store, b"unused upload", now);
        let attachment = save_expired(&store, b"published attachment", now);
        let markdown = save_expired(&store, b"published markdown", now);
        let legacy = store.dir().join("img-01f5d897be5b43fdba64df089affbd80.jpg");
        fs::write(&legacy, b"legacy").unwrap();
        set_modified(&legacy, now - ORPHAN_GRACE - Duration::from_secs(1));
        let exact = save_expired(&store, b"exact grace", now);
        set_modified(&store.path_for(&exact).unwrap(), now - ORPHAN_GRACE);
        let fresh_generated = store.save_generated_image(b"fresh generation", "image/png").unwrap();
        let reused_generated = save_expired(&store, b"reused by generation", now);
        assert_eq!(store.save_generated_image(b"reused by generation", "image/png").unwrap(), reused_generated);
        for generated in [&fresh_generated, &reused_generated] {
            set_modified(&store.path_for(generated).unwrap(), now - ORPHAN_GRACE - Duration::from_secs(1));
        }
        publish(&db, &store, &deleted.id, "", std::slice::from_ref(&attachment));
        let markdown_url = if cfg!(windows) {
            let name = markdown.url.strip_prefix(MEDIA_URL_PREFIX).unwrap();
            format!("{MEDIA_URL_PREFIX}{}", name.to_ascii_uppercase())
        } else {
            markdown.url.clone()
        };
        publish(&db, &store, &deleted.id, &format!("![cat]({markdown_url}?preview=1)"), &[]);
        db.delete_conversations(&[deleted.id], false).unwrap();

        // Exercise the backwards-compatible scanner separately from save/publish protection:
        // this file only appears in a tool result in the old format.
        let old_tool_image = save_expired(&store, b"tool record without URL", now);
        db.append_message_with_refs(&retained.id, None, "assistant", "Test", "画好啦", &[], &[
            crate::types::ToolCallDto {
                id: "old-tool".into(),
                tool_name: "generate_image".into(),
                summary: "生成图片".into(),
                result_snippet: format!("已保存 {}（0 KB）", old_tool_image.filename),
                duration_label: "1ms".into(),
            },
        ], None).unwrap();

        assert_eq!(store.cleanup_orphans(now).unwrap(), 1);
        assert!(store.path_for(&orphan).is_none());
        assert!(legacy.is_file());
        for kept in [attachment, markdown, old_tool_image, exact, fresh_generated, reused_generated] {
            assert!(store.path_for(&kept).is_some(), "{} was removed", kept.url);
        }
        drop((store, db));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn switching_and_restoring_real_databases_never_adopts_historical_media_for_cleanup() {
        let (root, db, store) = database_store("switch");
        let now = SystemTime::now();
        let backup_path = root.join("restored.db");
        let conv = db.create_web_conversation(None).unwrap();
        db.backup_to_path(&backup_path).unwrap();
        let published_after_backup = save_expired(&store, b"published after backup", now);
        let old_draft = save_expired(&store, b"unpublished previous session", now);
        publish(&db, &store, &conv.id, "", std::slice::from_ref(&published_after_backup));

        let wrong_db = Db::open(&root.join("wrong.db")).unwrap();
        let concurrent = MediaStore::open(store.dir().to_owned(), wrong_db.clone());
        assert!(concurrent.read_only);
        assert_eq!(concurrent.cleanup_orphans(now).unwrap(), 0);
        assert!(concurrent.save_image(b"second writer", Some("image/png"), None).is_err());
        assert!(concurrent.path_for(&published_after_backup).is_some());
        drop((concurrent, store, db));

        fs::copy(&backup_path, root.join("primary.db")).unwrap();
        for foreign_db in [wrong_db, Db::open(&root.join("primary.db")).unwrap()] {
            let store = MediaStore::open(root.join("media"), foreign_db);
            assert!(!store.read_only);
            let orphan = save_expired(&store, b"unused in collecting session", now);
            assert_eq!(store.cleanup_orphans(now).unwrap(), 1);
            assert!(store.path_for(&orphan).is_none());
            assert!(store.path_for(&published_after_backup).is_some());
            assert!(store.path_for(&old_draft).is_some());
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn database_scan_failure_leaves_all_files_in_place() {
        let (root, db, store) = database_store("failed-scan");
        let now = SystemTime::now();
        let a = save_expired(&store, b"orphan a", now);
        let b = save_expired(&store, b"orphan b", now);
        db.with_conn(|conn| {
            conn.execute_batch("ALTER TABLE messages RENAME COLUMN attachments_json TO broken")?;
            Ok(())
        })
        .unwrap();

        assert!(matches!(
            store.cleanup_orphans(now),
            Err(AppError::Internal(_))
        ));
        assert!(store.path_for(&a).is_some());
        assert!(store.path_for(&b).is_some());
        drop((store, db));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cleanup_cannot_unlink_between_attachment_validation_and_commit() {
        let (root, db, store) = database_store("commit-race");
        let now = SystemTime::now();
        let image = save_expired(&store, b"becoming referenced", now);
        let orphan = save_expired(&store, b"remaining orphan", now);
        let conv = db.create_web_conversation(None).unwrap();
        let persist = |attachments: &[AttachmentDto]| {
            db.append_message_with_attachments(
                &conv.id,
                None,
                "user",
                "Test",
                None,
                "",
                attachments,
                None,
            )
        };
        std::thread::scope(|scope| {
            let (start, start_rx) = std::sync::mpsc::channel();
            let (done, done_rx) = std::sync::mpsc::channel();
            let cleaner = store.clone();
            scope.spawn(move || {
                start_rx.recv().unwrap();
                done.send(cleaner.cleanup_orphans(now)).unwrap();
            });
            store
                .with_validated_attachments("", std::slice::from_ref(&image), |attachments| {
                    start.send(()).unwrap();
                    assert!(matches!(
                        done_rx.recv_timeout(Duration::from_millis(100)),
                        Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                    ));
                    persist(attachments)
                })
                .unwrap();
            assert_eq!(
                done_rx
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap()
                    .unwrap(),
                1
            );
        });
        assert!(store.path_for(&image).is_some());
        assert!(store.path_for(&orphan).is_none());
        assert!(matches!(
            store.with_validated_attachments("", &[orphan], persist),
            Err(AppError::BadRequest(_))
        ));
        assert_eq!(
            db.list_messages(&conv.id, 10).unwrap()[0].attachments,
            [image]
        );
        assert_eq!(db.list_messages(&conv.id, 10).unwrap().len(), 1);
        drop((store, db));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn infers_mime_from_filename_when_hint_missing() {
        let store = temp_store("infer");
        let saved = store
            .save_image(b"jpegbytes", None, Some("photo.JPG"))
            .unwrap();
        assert_eq!(saved.mime_type, "image/jpeg");
        assert!(saved.url.ends_with(".jpg"));
        let _ = std::fs::remove_dir_all(store.dir());
    }
}
