use argon2::Argon2;
use argon2::password_hash::rand_core::OsRng;
use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};
use chrono::{Duration, Utc};
use rand::Rng;

use crate::db::Db;
use crate::error::{AppError, AppResult};

pub const SESSION_COOKIE_NAME: &str = "bebot_session";
const ADMIN_HASH_SETTING: &str = "admin_password_hash";
const SESSION_TTL_DAYS: i64 = 30;

pub fn hash_password(password: &str) -> AppResult<String> {
    let salt = SaltString::generate(&mut OsRng);
    Argon2::default()
        .hash_password(password.as_bytes(), &salt)
        .map(|h| h.to_string())
        .map_err(|e| AppError::Internal(format!("密码加密失败: {e}")))
}

pub fn verify_password(password: &str, hash: &str) -> bool {
    let Ok(parsed) = PasswordHash::new(hash) else {
        return false;
    };
    Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok()
}

pub fn seed_admin_password_from_env(db: &Db) -> AppResult<()> {
    if db.get_setting(ADMIN_HASH_SETTING)?.is_some() {
        return Ok(());
    }
    if let Ok(env_pw) = std::env::var("BEBOT_ADMIN_PASSWORD") {
        let trimmed = env_pw.trim();
        if !trimmed.is_empty() {
            let hashed = hash_password(trimmed)?;
            db.set_setting(ADMIN_HASH_SETTING, &hashed)?;
            tracing::info!("seeded admin password from BEBOT_ADMIN_PASSWORD");
        }
    }
    Ok(())
}

pub fn needs_setup(db: &Db) -> AppResult<bool> {
    Ok(db.get_setting(ADMIN_HASH_SETTING)?.is_none())
}

pub fn setup_admin_password(db: &Db, password: &str) -> AppResult<()> {
    if !needs_setup(db)? {
        return Err(AppError::Conflict(
            "管理员密码已设置，请直接登录".to_string(),
        ));
    }
    if password.trim().len() < 4 {
        return Err(AppError::BadRequest("管理员密码至少需要 4 位".to_string()));
    }
    let hashed = hash_password(password.trim())?;
    db.set_setting(ADMIN_HASH_SETTING, &hashed)?;
    Ok(())
}

pub fn check_admin_password(db: &Db, password: &str) -> AppResult<bool> {
    let Some(stored) = db.get_setting(ADMIN_HASH_SETTING)? else {
        return Ok(false);
    };
    Ok(verify_password(password.trim(), &stored))
}

pub fn reset_admin_password(db: &Db, new_password: &str) -> AppResult<()> {
    let next = new_password.trim();
    if next.len() < 4 {
        return Err(AppError::BadRequest("新密码至少需要 4 位".to_string()));
    }
    let hashed = hash_password(next)?;
    db.set_setting(ADMIN_HASH_SETTING, &hashed)?;
    db.delete_all_sessions()?;
    Ok(())
}

pub fn change_admin_password(db: &Db, current_password: &str, new_password: &str) -> AppResult<()> {
    if !check_admin_password(db, current_password)? {
        return Err(AppError::BadRequest("当前密码不正确".to_string()));
    }
    let next = new_password.trim();
    if next.len() < 4 {
        return Err(AppError::BadRequest("新密码至少需要 4 位".to_string()));
    }
    reset_admin_password(db, next)
}

pub fn issue_session_cookie(db: &Db) -> AppResult<Cookie<'static>> {
    let mut bytes = [0u8; 32];
    rand::thread_rng().fill(&mut bytes);
    let token: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let expires_at = (Utc::now() + Duration::days(SESSION_TTL_DAYS)).to_rfc3339();
    db.create_session(&token, &expires_at)?;

    let mut cookie = Cookie::new(SESSION_COOKIE_NAME, token);
    cookie.set_http_only(true);
    cookie.set_same_site(SameSite::Lax);
    cookie.set_path("/");
    cookie.set_max_age(time::Duration::days(SESSION_TTL_DAYS));
    Ok(cookie)
}

pub fn clear_session_cookie() -> Cookie<'static> {
    let mut cookie = Cookie::new(SESSION_COOKIE_NAME, "");
    cookie.set_http_only(true);
    cookie.set_same_site(SameSite::Lax);
    cookie.set_path("/");
    cookie.set_max_age(time::Duration::seconds(0));
    cookie
}

pub fn is_authenticated_jar(db: &Db, jar: &CookieJar) -> AppResult<bool> {
    let Some(cookie) = jar.get(SESSION_COOKIE_NAME) else {
        return Ok(false);
    };
    db.validate_session(cookie.value())
}

/// Extractor requiring a valid admin session cookie.
pub struct AuthSession;

impl<S> FromRequestParts<S> for AuthSession
where
    S: Send + Sync,
    Db: FromRefDb<S>,
{
    type Rejection = AppError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let jar = CookieJar::from_headers(&parts.headers);
        let db = Db::from_ref_db(state);
        if is_authenticated_jar(&db, &jar)? {
            Ok(AuthSession)
        } else {
            Err(AppError::Unauthorized)
        }
    }
}

pub trait FromRefDb<S> {
    fn from_ref_db(state: &S) -> Db;
}
