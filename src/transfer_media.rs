//! SQLite snapshot media envelope. The caller owns the independent work paths and validates
//! the stripped database before inspecting references or allowing cold-start installation.

use std::collections::HashSet;
use std::fmt::Write as _;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};

use rusqlite::{
    Connection, DatabaseName, OpenFlags, PrepFlags, config::DbConfig, limits::Limit, params,
};
use uuid::Uuid;

use crate::core::media::{MAX_IMAGE_BYTES, media_reference_name};
use crate::db::Db;
use crate::error::{AppError, AppResult};
use crate::transfer::MAX_BYTES;

const TABLE: &str = "_bebot_transfer_media_v1";
// Exact on-disk definition: ordinary rowid table, no implicit indexes, constraints that
// execute expressions, or foreign keys. A future format needs a separate version.
const CREATE_TABLE: &str =
    "CREATE TABLE _bebot_transfer_media_v1 (name TEXT NOT NULL, data BLOB NOT NULL)";
const MATERIALIZE: i32 = MAX_IMAGE_BYTES as i32 + 64 * 1024;
const MAX_IMAGES: usize = 16_384;
const BUFFER_SIZE: usize = 64 * 1024;

pub(crate) fn pack(snapshot: &Path, media_dir: &Path) -> AppResult<()> {
    check_db_file(snapshot)?;
    require_standalone_journal_mode(snapshot)?;
    require_dir_if_present(media_dir)?;
    let mut conn = open_write(snapshot)?;
    let mut references: Vec<_> = Db::message_media_names(&conn)?.into_iter().collect();
    references.sort_unstable();

    // Limit the complete output, including SQLite pages/overhead, before writing to disk.
    let page_size: u64 = conn.pragma_query_value(None, "page_size", |r| r.get(0))?;
    let page_limit = MAX_BYTES / page_size;
    let effective: u64 =
        conn.query_row(&format!("PRAGMA max_page_count={page_limit}"), [], |r| {
            r.get(0)
        })?;
    if effective != page_limit {
        return Err(limit_error());
    }

    let tx = conn.transaction()?;
    tx.execute(CREATE_TABLE, [])?;
    let mut names = HashSet::new();
    let mut total = 0;
    let mut buffer = [0; BUFFER_SIZE];
    {
        let mut insert = tx.prepare(
            "INSERT INTO main._bebot_transfer_media_v1 (name, data) VALUES (?1, zeroblob(?2))",
        )?;
        for name in references {
            let Some(format) = ImageFormat::from_name(&name) else {
                continue;
            };
            let Some((mut source, size)) = open_image(&media_dir.join(&name), format)? else {
                continue;
            };
            add_image(&mut names, &mut total, &name, size)?;
            let rowid = insert.insert(params![name, size])?;
            let mut blob = tx.blob_open(DatabaseName::Main, TABLE, "data", rowid, false)?;
            stream_image(
                &mut source,
                size as usize,
                format,
                &mut buffer,
                |chunk, offset| {
                    blob.write_at(chunk, offset)?;
                    Ok(())
                },
            )?;
            blob.close()?;
        }
    }
    tx.commit()?;
    Ok(())
}

pub(crate) fn unpack(work_db: &Path, stage_media: &Path) -> AppResult<bool> {
    check_db_file(work_db)?;
    let conn = open_read(work_db)?;
    if !has_package_table(&conn)? {
        return Ok(false);
    }
    require_standalone_journal_mode(work_db)?;
    let images = package_images(&conn)?;
    let mut stage = Extraction::new(stage_media)?;
    let mut buffer = [0; BUFFER_SIZE];
    for image in images {
        let blob = conn
            .blob_open(DatabaseName::Main, TABLE, "data", image.rowid, true)
            .map_err(package_sql_error)?;
        if blob.len() != image.size {
            return Err(invalid_package());
        }
        let head = image.size.min(BUFFER_SIZE);
        blob.read_at_exact(&mut buffer[..head], 0)
            .map_err(package_sql_error)?;
        if !image.format.matches(&buffer[..head]) {
            return Err(invalid_image());
        }
        let mut output = stage.create(&image.name)?;
        output.write_all(&buffer[..head]).map_err(media_io)?;
        for offset in (head..image.size).step_by(BUFFER_SIZE) {
            let count = (image.size - offset).min(BUFFER_SIZE);
            blob.read_at_exact(&mut buffer[..count], offset)
                .map_err(package_sql_error)?;
            output.write_all(&buffer[..count]).map_err(media_io)?;
        }
        output.sync_all().map_err(media_io)?;
        blob.close().map_err(package_sql_error)?;
    }
    drop(conn);

    // Only now open the private work copy for writing. Do not use Db::open (which migrates
    // and seeds), VACUUM, or any SQL read from the upload. Secure-delete the freed BLOB pages.
    let mut conn = open_write(work_db).map_err(package_sql_error)?;
    conn.pragma_update(None, "secure_delete", true)
        .map_err(package_sql_error)?;
    let tx = conn.transaction().map_err(package_sql_error)?;
    if !has_package_table(&tx)? {
        return Err(invalid_package());
    }
    tx.prepare_with_flags(
        "DROP TABLE main._bebot_transfer_media_v1",
        PrepFlags::SQLITE_PREPARE_NO_VTAB,
    )
    .and_then(|mut stmt| stmt.execute([]))
    .map_err(package_sql_error)?;
    tx.commit().map_err(package_sql_error)?;
    stage.committed = true;
    Ok(true)
}

pub(crate) fn inspect(
    db: &Db,
    stage_media: &Path,
    target_media: &Path,
) -> AppResult<(usize, usize)> {
    let references: HashSet<_> = db
        .with_conn(Db::message_media_names)?
        .into_iter()
        .filter(|name| ImageFormat::from_name(name).is_some())
        .map(|name| media_reference_name(&name).into_owned())
        .collect();
    let images = stage_images(stage_media)?;
    require_dir_if_present(target_media)?;
    let mut supplied = HashSet::new();
    for image in &images {
        let key = media_reference_name(&image.name);
        if !references.contains(key.as_ref()) {
            return Err(AppError::BadRequest("迁移包包含未被消息引用的图片".into()));
        }
        existing_matches(stage_media, target_media, image)?;
        supplied.insert(key);
    }
    let mut missing = 0;
    for name in references
        .iter()
        .filter(|name| !supplied.contains(name.as_str()))
    {
        let format = ImageFormat::from_name(name).expect("validated media name");
        if open_image(&target_media.join(name), format)?.is_none() {
            missing += 1;
        }
    }
    Ok((references.len() - missing, missing))
}

// Only files successfully created by this attempt are eligible for rollback. The caller
// holds the exclusive media lease through installation and the database commit.
#[derive(Default)]
pub(crate) struct Publication(Vec<PathBuf>);

impl Publication {
    pub(crate) fn link(&mut self, source: &Path, dest: PathBuf) -> io::Result<()> {
        fs::hard_link(source, &dest)?;
        self.0.push(dest);
        Ok(())
    }

    pub(crate) fn commit(mut self) {
        self.0.clear();
    }
}

impl Drop for Publication {
    fn drop(&mut self) {
        for path in self.0.iter().rev() {
            if fs::remove_file(path).is_err() {
                tracing::warn!("could not remove an uncommitted restore file");
            }
        }
    }
}

/// The caller must pass the same private stage that successfully passed `inspect`.
pub(crate) fn install(stage_media: &Path, target_media: &Path) -> AppResult<Publication> {
    let mut created = Publication::default();
    let images = stage_images(stage_media)?;
    if images.is_empty() {
        return Ok(created);
    }
    require_dir_if_present(target_media)?;
    // Catch conflicts before creating anything, then recheck during publication.
    for image in &images {
        existing_matches(stage_media, target_media, image)?;
    }
    fs::create_dir_all(target_media).map_err(media_io)?;
    let mut buffer = [0; BUFFER_SIZE];
    for image in &images {
        if existing_matches(stage_media, target_media, image)? {
            continue;
        }
        let (mut source, size) =
            open_image(&stage_media.join(&image.name), image.format)?.ok_or_else(invalid_image)?;
        if size != image.size {
            return Err(invalid_image());
        }
        let temp_path = target_media.join(format!(".transfer-{}.tmp", Uuid::new_v4().simple()));
        let mut output = File::create_new(&temp_path).map_err(media_io)?;
        let temp = PendingFile(temp_path);
        let result = stream_image(
            &mut source,
            size as usize,
            image.format,
            &mut buffer,
            |chunk, _| output.write_all(chunk).map_err(media_io),
        )
        .and_then(|()| output.sync_all().map_err(media_io));
        drop(output);
        result?;
        // Same-directory hard link publishes a complete file atomically, without replacing
        // any existing entry (unlike rename). A filesystem without hard links fails closed.
        match created.link(&temp.0, target_media.join(&image.name)) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if !existing_matches(stage_media, target_media, image)? {
                    return Err(media_io(err));
                }
            }
            Err(err) => return Err(media_io(err)),
        }
    }
    Ok(created)
}

fn open_read(path: &Path) -> AppResult<Connection> {
    let path = path
        .to_str()
        .filter(|path| !path.contains('\0'))
        .ok_or_else(invalid_package)?;
    // Encode even slashes, so SQLite cannot misread a Windows path as an authority or
    // user-controlled path characters as URI options. Immutable reads ignore all sidecars.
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
    )
    .map_err(package_sql_error)?;
    restrict_connection(&conn).map_err(package_sql_error)?;
    conn.pragma_update(None, "query_only", true)
        .map_err(package_sql_error)?;
    Ok(conn)
}

fn open_write(path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    restrict_connection(&conn)?;
    Ok(conn)
}

fn restrict_connection(conn: &Connection) -> rusqlite::Result<()> {
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_VIEW, false)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_FKEY, false)?;
    conn.set_limit(Limit::SQLITE_LIMIT_LENGTH, MATERIALIZE)?;
    conn.set_limit(Limit::SQLITE_LIMIT_ATTACHED, 0)?;
    conn.pragma_update(None, "cell_size_check", true)?;
    Ok(())
}

fn has_package_table(conn: &Connection) -> AppResult<bool> {
    let mut stmt = conn
        .prepare_with_flags(
            "SELECT type = 'table' AND name = ?1 AND tbl_name = ?1 AND sql = ?2 AND rootpage > 1,
                rootpage
         FROM main.sqlite_schema WHERE name = ?1 COLLATE NOCASE OR tbl_name = ?1 COLLATE NOCASE",
            PrepFlags::SQLITE_PREPARE_NO_VTAB,
        )
        .map_err(package_sql_error)?;
    let mut rows = stmt
        .query(params![TABLE, CREATE_TABLE])
        .map_err(package_sql_error)?;
    let Some(row) = rows.next().map_err(package_sql_error)? else {
        return Ok(false);
    };
    let exact: Option<bool> = row.get(0).map_err(package_sql_error)?;
    let root_page: i64 = row.get(1).map_err(package_sql_error)?;
    if exact != Some(true) || rows.next().map_err(package_sql_error)?.is_some() {
        return Err(invalid_package());
    }
    // A forged schema must not alias the root of another table or index.
    let aliases: i64 = conn
        .query_row(
            "SELECT count(*) FROM main.sqlite_schema WHERE rootpage = ?1",
            [root_page],
            |row| row.get(0),
        )
        .map_err(package_sql_error)?;
    if aliases != 1 {
        return Err(invalid_package());
    }
    Ok(true)
}

fn check_db_file(path: &Path) -> AppResult<()> {
    let meta = fs::symlink_metadata(path).map_err(media_io)?;
    if !meta.is_file() || is_link(&meta) {
        return Err(invalid_package());
    }
    if meta.len() > MAX_BYTES {
        return Err(limit_error());
    }
    // The interface takes a standalone file. Never recover a journal or read a WAL supplied
    // beside it, nor let a later database validator accidentally open one.
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut sidecar = path.as_os_str().to_os_string();
        sidecar.push(suffix);
        if metadata_if_present(Path::new(&sidecar))?.is_some() {
            return Err(invalid_package());
        }
    }
    Ok(())
}

fn require_standalone_journal_mode(path: &Path) -> AppResult<()> {
    let mut header = [0; 20];
    File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .map_err(media_io)?;
    if &header[..16] != b"SQLite format 3\0" || header[18..20] != [1, 1] {
        return Err(invalid_package());
    }
    Ok(())
}

struct PackageImage {
    rowid: i64,
    name: String,
    size: usize,
    format: ImageFormat,
}

fn package_images(conn: &Connection) -> AppResult<Vec<PackageImage>> {
    // SQLite gets length(blob) directly from the record header, not from the payload. No
    // BLOB is returned by this statement. Only validated lengths are opened incrementally.
    let mut stmt = conn
        .prepare_with_flags(
            "SELECT rowid, name, CASE WHEN typeof(data) = 'blob' THEN length(data) END
         FROM main._bebot_transfer_media_v1 NOT INDEXED LIMIT ?1",
            PrepFlags::SQLITE_PREPARE_NO_VTAB,
        )
        .map_err(package_sql_error)?;
    let mut rows = stmt
        .query([MAX_IMAGES as i64 + 1])
        .map_err(package_sql_error)?;
    let mut images = Vec::new();
    let mut names = HashSet::new();
    let mut total = 0;
    while let Some(row) = rows.next().map_err(package_sql_error)? {
        let name = row
            .get_ref(1)
            .map_err(package_sql_error)?
            .as_str()
            .map_err(|_| invalid_package())?;
        let format = ImageFormat::from_name(name).ok_or_else(invalid_image)?;
        let size: Option<u64> = row.get(2).map_err(package_sql_error)?;
        let size = size.ok_or_else(invalid_package)?;
        add_image(&mut names, &mut total, name, size)?;
        images.push(PackageImage {
            rowid: row.get(0).map_err(package_sql_error)?,
            name: name.to_owned(),
            size: size as usize,
            format,
        });
    }
    Ok(images)
}

fn add_image(names: &mut HashSet<String>, total: &mut u64, name: &str, size: u64) -> AppResult<()> {
    if size == 0
        || size > MAX_IMAGE_BYTES as u64
        || *total + size > MAX_BYTES
        || names.len() >= MAX_IMAGES
    {
        return Err(limit_error());
    }
    if !names.insert(name.to_ascii_lowercase()) {
        return Err(AppError::BadRequest(
            "迁移包包含同名图片（不区分大小写）".into(),
        ));
    }
    *total += size;
    Ok(())
}

fn stream_image(
    source: &mut File,
    size: usize,
    format: ImageFormat,
    buffer: &mut [u8; BUFFER_SIZE],
    mut write: impl FnMut(&[u8], usize) -> AppResult<()>,
) -> AppResult<()> {
    for offset in (0..size).step_by(BUFFER_SIZE) {
        let count = (size - offset).min(BUFFER_SIZE);
        let chunk = &mut buffer[..count];
        source.read_exact(chunk).map_err(media_io)?;
        if offset == 0 && !format.matches(chunk) {
            return Err(invalid_image());
        }
        write(chunk, offset)?;
    }
    if source.read(&mut buffer[..1]).map_err(media_io)? != 0 {
        return Err(invalid_image());
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum ImageFormat {
    Png,
    Jpeg,
    Webp,
    Gif,
}

impl ImageFormat {
    fn from_name(name: &str) -> Option<Self> {
        if name.len() > 128
            || !name.as_bytes().first()?.is_ascii_alphanumeric()
            || name.contains("..")
            || !name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        {
            return None;
        }
        let (stem, ext) = name.rsplit_once('.')?;
        let device = stem.split('.').next()?.to_ascii_uppercase();
        if matches!(device.as_str(), "CON" | "PRN" | "NUL" | "AUX")
            || device.len() == 4
                && (device.starts_with("COM") || device.starts_with("LPT"))
                && device.as_bytes()[3].is_ascii_digit()
        {
            return None;
        }
        match ext.to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "webp" => Some(Self::Webp),
            "gif" => Some(Self::Gif),
            _ => None,
        }
    }

    fn matches(self, bytes: &[u8]) -> bool {
        match self {
            Self::Png => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
            Self::Jpeg => bytes.starts_with(b"\xff\xd8\xff"),
            Self::Webp => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"),
            Self::Gif => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        }
    }
}

fn metadata_if_present(path: &Path) -> AppResult<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(media_io(err)),
    }
}

fn is_link(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // Include junctions and other reparse points, not only symbolic links.
        meta.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    meta.file_type().is_symlink()
}

fn require_dir_if_present(path: &Path) -> AppResult<bool> {
    match metadata_if_present(path)? {
        None => Ok(false),
        Some(meta) if meta.is_dir() && !is_link(&meta) => Ok(true),
        Some(_) => Err(AppError::BadRequest("迁移媒体路径不是普通目录".into())),
    }
}

fn open_image(path: &Path, format: ImageFormat) -> AppResult<Option<(File, u64)>> {
    let Some(meta) = metadata_if_present(path)? else {
        return Ok(None);
    };
    if !meta.is_file() || is_link(&meta) || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES as u64 {
        return Ok(None);
    }
    let mut file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(media_io(err)),
    };
    let meta = file.metadata().map_err(media_io)?;
    if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_IMAGE_BYTES as u64 {
        return Ok(None);
    }
    let mut header = [0; 12];
    let count = meta.len().min(header.len() as u64) as usize;
    file.read_exact(&mut header[..count]).map_err(media_io)?;
    if !format.matches(&header[..count]) {
        return Ok(None);
    }
    file.rewind().map_err(media_io)?;
    Ok(Some((file, meta.len())))
}

struct StagedImage {
    name: String,
    size: u64,
    format: ImageFormat,
}

fn stage_images(dir: &Path) -> AppResult<Vec<StagedImage>> {
    let mut images = Vec::new();
    if !require_dir_if_present(dir)? {
        return Ok(images);
    }
    let mut names = HashSet::new();
    let mut total = 0;
    for entry in fs::read_dir(dir).map_err(media_io)? {
        let entry = entry.map_err(media_io)?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| invalid_image())?;
        let format = ImageFormat::from_name(&name).ok_or_else(invalid_image)?;
        let (_, size) = open_image(&entry.path(), format)?.ok_or_else(invalid_image)?;
        add_image(&mut names, &mut total, &name, size)?;
        images.push(StagedImage { name, size, format });
    }
    Ok(images)
}

fn existing_matches(stage: &Path, target: &Path, image: &StagedImage) -> AppResult<bool> {
    let destination = target.join(&image.name);
    if metadata_if_present(&destination)?.is_none() {
        return Ok(false);
    }
    let conflict = || AppError::Conflict(format!("目标已有不同内容的同名图片：{}", image.name));
    let (mut dest, size) = open_image(&destination, image.format)?.ok_or_else(conflict)?;
    if size != image.size {
        return Err(conflict());
    }
    let (mut source, source_size) =
        open_image(&stage.join(&image.name), image.format)?.ok_or_else(invalid_image)?;
    if source_size != size {
        return Err(invalid_image());
    }
    let mut left = [0; BUFFER_SIZE];
    let mut right = [0; BUFFER_SIZE];
    let mut remaining = size as usize;
    while remaining != 0 {
        let count = remaining.min(BUFFER_SIZE);
        source.read_exact(&mut left[..count]).map_err(media_io)?;
        dest.read_exact(&mut right[..count]).map_err(media_io)?;
        if left[..count] != right[..count] {
            return Err(conflict());
        }
        remaining -= count;
    }
    if source.read(&mut left[..1]).map_err(media_io)? != 0
        || dest.read(&mut right[..1]).map_err(media_io)? != 0
    {
        return Err(conflict());
    }
    Ok(true)
}

struct Extraction<'a> {
    dir: &'a Path,
    created_dir: bool,
    files: Vec<PathBuf>,
    committed: bool,
}

impl<'a> Extraction<'a> {
    fn new(dir: &'a Path) -> AppResult<Self> {
        let created_dir = !require_dir_if_present(dir)?;
        if created_dir {
            fs::create_dir(dir).map_err(media_io)?;
        } else if fs::read_dir(dir)
            .map_err(media_io)?
            .next()
            .transpose()
            .map_err(media_io)?
            .is_some()
        {
            return Err(AppError::BadRequest("迁移图片暂存目录必须为空".into()));
        }
        Ok(Self {
            dir,
            created_dir,
            files: Vec::new(),
            committed: false,
        })
    }

    fn create(&mut self, name: &str) -> AppResult<File> {
        let path = self.dir.join(name);
        let file = File::create_new(&path).map_err(media_io)?;
        self.files.push(path);
        Ok(file)
    }
}

impl Drop for Extraction<'_> {
    fn drop(&mut self) {
        if !self.committed {
            for path in &self.files {
                let _ = fs::remove_file(path);
            }
            if self.created_dir {
                let _ = fs::remove_dir(self.dir);
            }
        }
    }
}

struct PendingFile(PathBuf);

impl Drop for PendingFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn media_io(err: io::Error) -> AppError {
    AppError::Internal(format!("迁移媒体文件操作失败: {err}"))
}

fn invalid_package() -> AppError {
    AppError::BadRequest("无效的媒体迁移包".into())
}

fn package_sql_error(_: rusqlite::Error) -> AppError {
    invalid_package()
}

fn invalid_image() -> AppError {
    AppError::BadRequest("迁移图片名称、类型或内容无效".into())
}

fn limit_error() -> AppError {
    AppError::BadRequest("迁移包大小、图片数量或单张图片大小超限".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{AttachmentDto, ToolCallDto};

    const GIF: &[u8] = b"GIF89a\x01\0\x01\0\x80\0\0\0\0\0\xff\xff\xff\x21\xf9\x04\x01\0\0\0\0\x2c\0\0\0\0\x01\0\x01\0\0\x02\x01\x44\0\x3b";
    const LEGACY: &str = "img-e23b72535a114fafb658516fd8ad83cc.gif";

    struct Temp(PathBuf);

    impl Temp {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!("bebot-transfer-%#-{}", Uuid::new_v4()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn path(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).unwrap();
        }
    }

    fn put(conn: &Connection, name: &str, data: &[u8]) {
        conn.execute(
            "INSERT INTO _bebot_transfer_media_v1 (name, data) VALUES (?1, ?2)",
            params![name, data],
        )
        .unwrap();
    }

    #[test]
    fn transfer_media_round_trips_real_files_and_only_snapshot_references() {
        let root = Temp::new();
        let media = root.path("images");
        let stage = root.path("stage");
        let dest = root.path("restored-images");
        let package = root.path("package.bebot");
        fs::create_dir(&media).unwrap();
        fs::create_dir(&dest).unwrap();

        // A genuine 1x1 GIF, with a real GIF comment extension spanning multiple chunks.
        let mut large = GIF[..19].to_vec();
        large.extend_from_slice(b"\x21\xfe");
        for _ in 0..300 {
            large.push(255);
            large.extend_from_slice(&[b'x'; 255]);
        }
        large.push(0);
        large.extend_from_slice(&GIF[19..]);
        fs::write(media.join(LEGACY), &large).unwrap();
        for name in [
            "markdown.gif",
            "tool.gif",
            "external.gif",
            "not-local.gif",
            "unreferenced.gif",
            "snapshot-late.gif",
        ] {
            fs::write(media.join(name), GIF).unwrap();
        }
        fs::write(media.join("bad.gif"), b"not a gif").unwrap();
        fs::write(media.join(".bebot-media.lock"), GIF).unwrap();
        fs::write(media.join("server.log"), GIF).unwrap();
        fs::write(dest.join("unreferenced.gif"), b"destination owns this").unwrap();
        fs::write(dest.join("markdown.gif"), GIF).unwrap();
        fs::write(dest.join("target-only.gif"), GIF).unwrap();

        let source = Db::open(&root.path("source.db")).unwrap();
        assert_eq!(
            source
                .with_conn(|conn| {
                    Ok(conn
                        .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))?)
                })
                .unwrap(),
            "wal"
        );
        let conversation = source.create_web_conversation(None).unwrap();
        source.append_message_with_attachments(
            &conversation.id, None, "user", "test", None,
            "![local](/api/media/markdown.gif?preview=1)；/api/media/bad.gif /api/media/missing.gif /api/media/missing.gif /api/media/target-only.gif \
             ![external](https://example.invalid/api/media/external.gif) /api/media/not-local.gif/extra ![other](/api/media/unreferenced.gif。suffix) \
             /api/media/server.log /api/media/.bebot-media.lock",
            &[AttachmentDto {
                url: format!("/api/media/{LEGACY}?preview=1"), filename: "display.gif".into(),
                mime_type: "image/gif".into(), size_bytes: 0,
            }], None,
        ).unwrap();
        source
            .append_message_with_refs(
                &conversation.id,
                None,
                "assistant",
                "test",
                "done",
                &[],
                &[ToolCallDto {
                    id: "tool-test".into(),
                    tool_name: "generate_image".into(),
                    summary: String::new(),
                    result_snippet: "已保存 tool.gif（0 KB）".into(),
                    duration_label: String::new(),
                }],
                None,
            )
            .unwrap();
        source.backup_to_path(&package).unwrap();
        source
            .append_message(
                &conversation.id,
                None,
                "user",
                "test",
                "/api/media/snapshot-late.gif",
            )
            .unwrap();
        pack(&package, &media).unwrap();
        assert!(unpack(&package, &stage).unwrap());
        assert!(!unpack(&package, &root.path("second-stage")).unwrap());
        assert!(!root.path("second-stage").exists());
        assert_eq!(fs::read(stage.join(LEGACY)).unwrap(), large);
        assert_eq!(fs::read(stage.join("tool.gif")).unwrap(), GIF);
        // Dropping the table must also clear the media payload from the work DB's free pages.
        assert!(
            !fs::read(&package)
                .unwrap()
                .windows(32)
                .any(|w| w == [b'x'; 32])
        );
        let prepared = crate::db::restore::prepare(&package).unwrap();
        assert_eq!(
            prepared.list_messages(&conversation.id, 10).unwrap().len(),
            2
        );
        assert_eq!(source.list_messages(&conversation.id, 10).unwrap().len(), 3);
        // Three images in the package plus one existing target-only image are available.
        assert_eq!(inspect(&prepared, &stage, &dest).unwrap(), (4, 2));
        drop(install(&stage, &dest).unwrap());
        assert!(!dest.join(LEGACY).exists());
        assert!(!dest.join("tool.gif").exists());
        assert_eq!(fs::read(dest.join("markdown.gif")).unwrap(), GIF);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 3);
        install(&stage, &dest).unwrap().commit();
        install(&stage, &dest).unwrap().commit();
        assert_eq!(fs::read(dest.join(LEGACY)).unwrap(), large);
        assert_eq!(fs::read(dest.join("markdown.gif")).unwrap(), GIF);
        assert_eq!(fs::read(dest.join("target-only.gif")).unwrap(), GIF);
        assert_eq!(
            fs::read(dest.join("unreferenced.gif")).unwrap(),
            b"destination owns this"
        );
        assert_eq!(fs::read_dir(dest).unwrap().count(), 5);
    }

    #[test]
    fn transfer_media_rejects_unreferenced_and_same_size_different_content() {
        let root = Temp::new();
        let candidate = root.path("candidate.db");
        let stage = root.path("stage");
        let dest = root.path("dest");
        let source = Db::open_in_memory().unwrap();
        let chat = source.create_web_conversation(None).unwrap();
        source
            .append_message(&chat.id, None, "user", "test", "/api/media/a.gif")
            .unwrap();
        source.backup_to_path(&candidate).unwrap();
        let db = crate::db::restore::prepare(&candidate).unwrap();
        fs::create_dir(&stage).unwrap();
        fs::create_dir(&dest).unwrap();
        fs::write(stage.join("unreferenced.gif"), GIF).unwrap();
        assert!(matches!(
            inspect(&db, &stage, &dest),
            Err(AppError::BadRequest(_))
        ));
        fs::remove_file(stage.join("unreferenced.gif")).unwrap();
        fs::write(stage.join("a.gif"), GIF).unwrap();
        let mut other = GIF.to_vec();
        other[13] = 1;
        fs::write(dest.join("a.gif"), &other).unwrap();
        fs::write(stage.join("other.gif"), GIF).unwrap();
        assert!(matches!(install(&stage, &dest), Err(AppError::Conflict(_))));
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 1);
        fs::remove_file(stage.join("other.gif")).unwrap();
        assert!(matches!(
            inspect(&db, &stage, &dest),
            Err(AppError::Conflict(_))
        ));
        assert_eq!(fs::read(dest.join("a.gif")).unwrap(), other);
    }

    #[test]
    fn transfer_media_rejects_bad_rows_without_mutating_the_work_copy() {
        for (bad_name, bad_data) in [
            ("../escape.gif", GIF),
            ("/escape.gif", GIF),
            ("C:\\escape.gif", GIF),
            ("a.gif:stream", GIF),
            ("nul.alias.gif", GIF),
            ("encoded%2fgif.gif", GIF),
            ("case.GIF", GIF),
            ("fake.gif", b"not an image"),
            ("suffix.png", GIF),
        ] {
            let root = Temp::new();
            let work = root.path("bad.db");
            let stage = root.path("stage");
            fs::create_dir(&stage).unwrap();
            let conn = Connection::open(&work).unwrap();
            conn.execute(CREATE_TABLE, []).unwrap();
            put(&conn, "case.gif", GIF);
            put(&conn, bad_name, bad_data);
            drop(conn);
            let before = fs::read(&work).unwrap();
            assert!(
                matches!(unpack(&work, &stage), Err(AppError::BadRequest(_))),
                "{bad_name}"
            );
            assert_eq!(fs::read_dir(&stage).unwrap().count(), 0);
            assert_eq!(fs::read(&work).unwrap(), before);
        }
    }

    #[test]
    fn transfer_media_rejects_forged_schema_and_keeps_pure_db_read_only() {
        for sql in [
            "CREATE VIEW _bebot_transfer_media_v1 AS SELECT 'foreign.gif' AS name, X'676966' AS data",
            "CREATE VIRTUAL TABLE _bebot_transfer_media_v1 USING fts5(name, data)",
            "CREATE TABLE _bebot_transfer_media_v1 (name TEXT, data BLOB, extra INT)",
            "CREATE TABLE _bebot_transfer_media_v1 (name TEXT NOT NULL, data BLOB NOT NULL);
             CREATE INDEX forged ON _bebot_transfer_media_v1(name)",
            "CREATE TABLE _bebot_transfer_media_v1 (name TEXT NOT NULL, data BLOB NOT NULL);
             CREATE TRIGGER forged AFTER DELETE ON _bebot_transfer_media_v1 BEGIN SELECT 1; END",
        ] {
            let root = Temp::new();
            let work = root.path("forged.db");
            let stage = root.path("stage");
            let conn = Connection::open(&work).unwrap();
            conn.execute_batch(sql).unwrap();
            drop(conn);
            let before = fs::read(&work).unwrap();
            assert!(unpack(&work, &stage).is_err(), "{sql}");
            assert!(!stage.exists());
            assert_eq!(fs::read(&work).unwrap(), before);
        }

        // A plain SQLite file can contain unrelated schema text; it is not executed here and
        // the independent database validator still decides whether it is a valid BeBot DB.
        let root = Temp::new();
        let work = root.path("plain.db");
        let conn = Connection::open(&work).unwrap();
        conn.execute_batch("PRAGMA journal_mode=WAL; CREATE VIEW ignored AS SELECT absent();")
            .unwrap();
        drop(conn);
        let before = fs::read(&work).unwrap();
        assert!(!unpack(&work, &root.path("stage")).unwrap());
        assert_eq!(fs::read_dir(&root.0).unwrap().count(), 1);
        assert_eq!(fs::read(&work).unwrap(), before);
    }

    #[test]
    fn transfer_media_checks_blob_and_aggregate_limits_and_stage_emptiness() {
        let root = Temp::new();
        let work = root.path("limits.db");
        let stage = root.path("stage");
        let conn = Connection::open(&work).unwrap();
        conn.execute(CREATE_TABLE, []).unwrap();
        conn.execute(
            "INSERT INTO _bebot_transfer_media_v1 VALUES ('large.gif', zeroblob(?1))",
            [MAX_IMAGE_BYTES + 1],
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            unpack(&work, &stage),
            Err(AppError::BadRequest(_))
        ));
        assert!(!stage.exists());
        let conn = Connection::open(&work).unwrap();
        conn.execute(
            "UPDATE _bebot_transfer_media_v1 SET data = 'not a blob'",
            [],
        )
        .unwrap();
        drop(conn);
        assert!(matches!(
            unpack(&work, &stage),
            Err(AppError::BadRequest(_))
        ));
        assert!(!stage.exists());
        let conn = Connection::open(&work).unwrap();
        conn.execute("UPDATE _bebot_transfer_media_v1 SET data = ?1", [GIF])
            .unwrap();
        drop(conn);
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("existing.gif"), GIF).unwrap();
        assert!(matches!(
            unpack(&work, &stage),
            Err(AppError::BadRequest(_))
        ));
        assert_eq!(fs::read(stage.join("existing.gif")).unwrap(), GIF);
        assert!(has_package_table(&open_read(&work).unwrap()).unwrap());
        assert!(add_image(&mut HashSet::new(), &mut (MAX_BYTES - 1), "limit.gif", 2).is_err());
    }
}
