use axum::Json;
use axum::extract::State;
use axum_extra::extract::CookieJar;
use serde_json::{Value, json};
#[cfg(test)]
use uuid::Uuid;

use crate::api::AppState;
use crate::auth::{self, AuthSession};
use crate::db::format_display_time;
use crate::error::AppResult;
use crate::log_store::format_uptime;
use crate::types::{
    ChangePasswordRequest, ChannelStatusSummaryDto, SystemStatusDto, UpdateApplyResponse,
    UpdateCheckDto,
};
use crate::updater;

pub async fn get_status(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<SystemStatusDto>> {
    let counts = state.db.collect_system_counts()?;
    let channels: Vec<ChannelStatusSummaryDto> = state
        .db
        .list_channels()?
        .into_iter()
        .map(|c| ChannelStatusSummaryDto {
            kind: c.kind,
            name: c.name,
            enabled: c.enabled,
            status: c.status,
            account_label: c.account_label,
        })
        .collect();

    let db_bytes = std::fs::metadata(&state.db_path)
        .map(|m| m.len())
        .unwrap_or(0);
    let media_count = std::fs::read_dir(&state.media_dir)
        .map(|it| it.filter_map(Result::ok).count())
        .unwrap_or(0);

    let started = state.log_store.started_at();
    let dto = SystemStatusDto {
        version: env!("CARGO_PKG_VERSION").to_string(),
        uptime_label: format_uptime(started),
        started_at: format_display_time(&started.to_rfc3339()),
        db_size_label: format_bytes(db_bytes),
        media_count: media_count as i32,
        conversations_count: counts.conversations,
        messages_count: counts.messages,
        people_count: counts.people,
        lore_count: counts.lore,
        episodes_count: counts.episodes,
        routines_count: counts.routines,
        channels,
        recent_logs: state.log_store.recent(80),
    };

    Ok(Json(dto))
}

pub async fn change_password(
    _auth: AuthSession,
    State(state): State<AppState>,
    jar: CookieJar,
    Json(req): Json<ChangePasswordRequest>,
) -> AppResult<(CookieJar, Json<Value>)> {
    auth::change_admin_password(&state.db, &req.current_password, &req.new_password)?;
    let fresh_cookie = auth::issue_session_cookie(&state.db)?;
    tracing::info!("admin password updated and previous sessions revoked");
    Ok((jar.add(fresh_cookie), Json(json!({ "ok": true }))))
}

pub async fn check_update(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<UpdateCheckDto>> {
    let dto = updater::check_for_update(&state.http_client).await?;
    Ok(Json(dto))
}

pub async fn apply_update(
    _auth: AuthSession,
    State(state): State<AppState>,
) -> AppResult<Json<UpdateApplyResponse>> {
    let resp = updater::apply_latest_update(&state.http_client).await?;
    Ok(Json(resp))
}

fn format_bytes(bytes: u64) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.1} KB", bytes as f64 / 1024.0)
    } else {
        format!("{:.2} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Db;

    #[test]
    fn backup_creates_valid_standalone_sqlite_snapshot() {
        let dir = std::env::temp_dir().join(format!("bebot-bak-test-{}", Uuid::new_v4().simple()));
        let src_path = dir.join("source.db");
        let bak_path = dir.join("snapshot.db");

        let db = Db::open(&src_path).unwrap();
        db.create_person("测试人", None, "朋友", "用于验证在线备份", &[])
            .unwrap();

        db.backup_to_path(&bak_path).unwrap();
        assert!(bak_path.exists());

        let restored = Db::open(&bak_path).unwrap();
        let people = restored.list_people().unwrap();
        assert!(people.iter().any(|p| p.name == "测试人"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn password_change_revokes_previous_sessions() {
        let db = Db::open_in_memory().unwrap();
        auth::setup_admin_password(&db, "oldpass").unwrap();
        let cookie = auth::issue_session_cookie(&db).unwrap();
        let old_token = cookie.value().to_string();
        assert!(db.validate_session(&old_token).unwrap());

        // Wrong current password rejected
        assert!(auth::change_admin_password(&db, "wrong", "newpass").is_err());

        // Valid change updates hash and revokes old session
        auth::change_admin_password(&db, "oldpass", "newpass").unwrap();
        assert!(!db.validate_session(&old_token).unwrap());
        assert!(auth::check_admin_password(&db, "newpass").unwrap());
        assert!(!auth::check_admin_password(&db, "oldpass").unwrap());
    }

    #[test]
    fn password_reset_replaces_hash_without_current_password() {
        let db = Db::open_in_memory().unwrap();
        auth::setup_admin_password(&db, "oldpass").unwrap();
        let cookie = auth::issue_session_cookie(&db).unwrap();

        auth::reset_admin_password(&db, "reset-pass").unwrap();

        assert!(auth::check_admin_password(&db, "reset-pass").unwrap());
        assert!(!auth::check_admin_password(&db, "oldpass").unwrap());
        assert!(!db.validate_session(cookie.value()).unwrap());
        assert!(auth::reset_admin_password(&db, "no").is_err());
    }
}
