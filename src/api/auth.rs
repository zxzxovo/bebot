use axum::Json;
use axum::extract::State;
use axum_extra::extract::CookieJar;

use crate::api::AppState;
use crate::auth;
use crate::error::{AppError, AppResult};
use crate::types::{AuthStatusDto, LoginRequest};

pub async fn me(State(state): State<AppState>, jar: CookieJar) -> AppResult<Json<AuthStatusDto>> {
    let needs_setup = auth::needs_setup(&state.db)?;
    let authenticated = if needs_setup {
        false
    } else {
        auth::is_authenticated_jar(&state.db, &jar)?
    };
    Ok(Json(AuthStatusDto {
        authenticated,
        needs_setup,
    }))
}

pub async fn setup(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(req): Json<LoginRequest>,
) -> AppResult<(CookieJar, Json<AuthStatusDto>)> {
    auth::setup_admin_password(&state.db, &req.password)?;
    let cookie = auth::issue_session_cookie(&state.db)?;
    Ok((
        jar.add(cookie),
        Json(AuthStatusDto {
            authenticated: true,
            needs_setup: false,
        }),
    ))
}

pub async fn login(
    State(state): State<AppState>,
    jar: CookieJar,
    Json(req): Json<LoginRequest>,
) -> AppResult<(CookieJar, Json<AuthStatusDto>)> {
    if auth::needs_setup(&state.db)? {
        return Err(AppError::BadRequest(
            "请先完成首次管理员密码设置".to_string(),
        ));
    }
    if !auth::check_admin_password(&state.db, &req.password)? {
        return Err(AppError::Unauthorized);
    }
    let cookie = auth::issue_session_cookie(&state.db)?;
    Ok((
        jar.add(cookie),
        Json(AuthStatusDto {
            authenticated: true,
            needs_setup: false,
        }),
    ))
}

pub async fn logout(
    State(state): State<AppState>,
    jar: CookieJar,
) -> AppResult<(CookieJar, Json<AuthStatusDto>)> {
    if let Some(cookie) = jar.get(auth::SESSION_COOKIE_NAME) {
        let _ = state.db.delete_session(cookie.value());
    }
    let needs_setup = auth::needs_setup(&state.db)?;
    Ok((
        jar.add(auth::clear_session_cookie()),
        Json(AuthStatusDto {
            authenticated: false,
            needs_setup,
        }),
    ))
}
