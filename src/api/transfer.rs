//! Admin-only migration routes. The request body is streamed to disk, not a JSON/base64
//! allocation. A single active preview belongs to this router, never to a process global.
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use chrono::Local;
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex;

use super::AppState;
use crate::auth::{self, AuthSession};
use crate::error::{AppError, AppResult};
use crate::transfer::{self, MAX_BYTES, Preview, Scratch, storage_error};
use crate::transfer_media;
use crate::types::{RestoreCancelRequest, RestoreConfirmRequest, RestoreStatusDto};

type Slot = Arc<Mutex<Option<Preview>>>;

#[cfg(test)]
#[path = "transfer_tests.rs"]
mod tests;

pub(super) fn routes() -> Router<AppState> {
    let slot: Slot = Default::default();
    Router::new()
        .route("/system/backup", get(download))
        .route("/system/backup/full", get(download_full))
        .route("/system/restore/status", get(status))
        .route("/system/restore/preview", post(preview))
        .route("/system/restore/confirm", post(confirm))
        .route("/system/restore/cancel", post(cancel))
        .layer(DefaultBodyLimit::max(16 * 1024)) // only the small JSON commands; preview uses Body
        .layer(Extension(slot))
}

fn require_write(headers: &HeaderMap) -> AppResult<()> {
    if headers.get("x-bebot-restore").is_some_and(|v| v == "1")
        && headers.get("sec-fetch-site").is_none_or(|site| site == "same-origin" || site == "none")
    {
        Ok(())
    } else {
        Err(AppError::BadRequest("请从当前管理面板执行恢复操作".into()))
    }
}

async fn download(_auth: AuthSession, State(state): State<AppState>) -> AppResult<Response> {
    export(state, false).await
}

async fn download_full(_auth: AuthSession, State(state): State<AppState>) -> AppResult<Response> {
    export(state, true).await
}

async fn export(state: AppState, full: bool) -> AppResult<Response> {
    let (scratch, path) = tokio::task::spawn_blocking(move || -> AppResult<_> {
        let work = Scratch::new(&state.db_path)?;
        let path = work.0.join("backup.db");
        transfer::snapshot(&state.db, &path)?;
        if full {
            transfer_media::pack(&path, &state.media_dir).map_err(|_| {
                AppError::BadRequest("无法生成迁移包，请检查图片、磁盘空间与 1 GiB 大小限制。可单独下载数据库。".into())
            })?;
        }
        Ok((work, path))
    }).await.map_err(storage_error)??;
    let file = tokio::fs::File::open(path).await.map_err(storage_error)?;
    let size = file.metadata().await.map_err(storage_error)?.len();
    let stream = async_stream::try_stream! {
        let _work = scratch;
        let mut reader = file;
        loop {
            let mut buf = bytes::BytesMut::with_capacity(128 * 1024);
            let read = reader.read_buf(&mut buf).await?;
            if read == 0 { break; }
            yield buf.freeze();
        }
    };
    fn body(s: impl futures_util::Stream<Item = std::io::Result<bytes::Bytes>> + Send + 'static) -> Body {
        Body::from_stream(s)
    }
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let extension = if full { "bebot" } else { "db" };
    Ok(([
        (header::CONTENT_TYPE, "application/octet-stream".to_string()),
        (header::CONTENT_DISPOSITION, format!("attachment; filename=\"bebot-backup-{stamp}.{extension}\"")),
        (header::CONTENT_LENGTH, size.to_string()),
        (header::CACHE_CONTROL, "private, no-store".to_string()),
    ], body(stream)).into_response())
}

fn busy() -> AppError {
    AppError::Conflict("另一项备份校验或恢复正在进行".into())
}

fn too_large() -> Response {
    (StatusCode::PAYLOAD_TOO_LARGE, Json(serde_json::json!({"error":"备份不能超过 1 GiB"}))).into_response()
}

async fn preview(
    _auth: AuthSession,
    State(state): State<AppState>,
    Extension(slot): Extension<Slot>,
    headers: HeaderMap,
    body: Body,
) -> AppResult<Response> {
    require_write(&headers)?;
    if !headers.get(header::CONTENT_TYPE).is_some_and(|v| v == "application/octet-stream") {
        return Err(AppError::BadRequest("请选择数据库或迁移包文件".into()));
    }
    if headers.get(header::CONTENT_LENGTH).and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse::<u64>().ok()).is_some_and(|size| size > MAX_BYTES) {
        return Ok(too_large());
    }
    let mut guard = slot.try_lock().map_err(|_| busy())?;
    if transfer::status(&state.db)?.pending_id.is_some() { return Err(busy()); }
    let work = Scratch::new(&state.db_path)?;
    let mut file = tokio::fs::File::create_new(work.0.join("upload.db")).await.map_err(storage_error)?;
    let mut input = body.into_data_stream();
    let mut len = 0u64;
    let mut hasher = Sha256::new();
    while let Some(bytes) = tokio::time::timeout(Duration::from_secs(60), input.next()).await
        .map_err(|_| AppError::BadRequest("上传超时，请重试".into()))? {
        let chunk = bytes.map_err(|_| AppError::BadRequest("上传中断，请重试".into()))?;
        len += chunk.len() as u64;
        if len > MAX_BYTES { return Ok(too_large()); }
        hasher.update(&chunk);
        file.write_all(&chunk).await.map_err(storage_error)?;
    }
    if len == 0 { return Err(AppError::BadRequest("文件为空".into())); }
    file.flush().await.map_err(storage_error)?;
    file.sync_all().await.map_err(storage_error)?;
    drop(file);
    let digest = hasher.finalize().into();
    let checked = tokio::task::spawn_blocking(move || {
        Preview::new(&state.db_path, &state.media_dir, work, digest)
    }).await.map_err(storage_error)??;
    let summary = checked.summary.clone();
    let id = summary.id.clone();
    let deadline = checked.deadline;
    *guard = Some(checked);
    let weak = Arc::downgrade(&slot);
    tokio::spawn(async move {
        tokio::time::sleep_until(deadline).await;
        if let Some(slot) = weak.upgrade() {
            let mut preview = slot.lock().await;
            if preview.as_ref().is_some_and(|p| p.summary.id == id) { *preview = None; }
        }
    });
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(summary)).into_response())
}

async fn status(_auth: AuthSession, State(state): State<AppState>) -> AppResult<Response> {
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(transfer::status(&state.db)?)).into_response())
}

async fn confirm(
    _auth: AuthSession,
    State(state): State<AppState>,
    Extension(slot): Extension<Slot>,
    headers: HeaderMap,
    Json(req): Json<RestoreConfirmRequest>,
) -> AppResult<Json<RestoreStatusDto>> {
    require_write(&headers)?;
    let mut guard = slot.try_lock().map_err(|_| busy())?;
    if transfer::status(&state.db)?.pending_id.is_some() { return Err(busy()); }
    let item = guard.as_ref().filter(|p| p.summary.id == req.id).ok_or_else(transfer::expired)?;
    let db = state.db.clone();
    let correct = tokio::task::spawn_blocking(move || auth::check_admin_password(&db, &req.current_password))
        .await.map_err(storage_error)??;
    if !correct { return Err(AppError::BadRequest("当前管理员密码不正确".into())); }
    item.confirm(&state.db, &state.db_path)?;
    *guard = None;
    Ok(Json(transfer::status(&state.db)?))
}

async fn cancel(
    _auth: AuthSession,
    State(state): State<AppState>,
    Extension(slot): Extension<Slot>,
    headers: HeaderMap,
    Json(req): Json<RestoreCancelRequest>,
) -> AppResult<Json<RestoreStatusDto>> {
    require_write(&headers)?;
    let mut guard = slot.try_lock().map_err(|_| busy())?;
    if guard.as_ref().is_some_and(|p| p.summary.id == req.id) {
        *guard = None;
    } else {
        transfer::cancel(&state.db, &state.db_path, &req.id)?;
    }
    Ok(Json(transfer::status(&state.db)?))
}
