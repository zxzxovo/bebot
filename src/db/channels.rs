use rusqlite::params;
use uuid::Uuid;

use super::{Db, now_iso};
use crate::error::{AppError, AppResult};
use crate::types::{ChannelDto, ChannelKind, mask_secret};

#[derive(Debug, Clone)]
pub struct ChannelRecord {
    pub id: String,
    pub kind: ChannelKind,
    pub name: String,
    pub enabled: bool,
    pub status: String,
    pub account_label: String,
    pub summary: String,
    pub secret_or_endpoint: String,
    pub secondary_label: Option<String>,
    pub secondary_value: Option<String>,
    pub proxy_url: Option<String>,
    pub last_error: Option<String>,
}

impl ChannelRecord {
    pub fn to_dto(&self) -> ChannelDto {
        let masked = match self.kind {
            ChannelKind::Telegram => mask_secret(&self.secret_or_endpoint),
            _ => self.secret_or_endpoint.clone(),
        };
        ChannelDto {
            id: self.id.clone(),
            kind: self.kind,
            name: self.name.clone(),
            status: self.status.clone(),
            enabled: self.enabled,
            account_label: self.account_label.clone(),
            summary: self.summary.clone(),
            endpoint_or_token_masked: masked,
            has_secret: !self.secret_or_endpoint.trim().is_empty(),
            secondary_label: self.secondary_label.clone(),
            secondary_value: self.secondary_value.clone(),
            proxy_url: self.proxy_url.clone(),
            last_error: self.last_error.clone(),
        }
    }
}

impl Db {
    // ── Channels (Multi-Account) ─────────────────────────────────────────────

    pub fn list_channels(&self) -> AppResult<Vec<ChannelRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, kind, name, enabled, status, account_label, summary,
                        secret_or_endpoint, secondary_label, secondary_value, proxy_url, last_error
                 FROM channels
                 ORDER BY CASE kind WHEN 'web' THEN 1 WHEN 'telegram' THEN 2 ELSE 3 END, id ASC",
            )?;
            let rows = stmt.query_map([], |row| {
                let kind_str: String = row.get(1)?;
                let enabled_int: i64 = row.get(3)?;
                Ok(ChannelRecord {
                    id: row.get(0)?,
                    kind: ChannelKind::from_db(&kind_str),
                    name: row.get(2)?,
                    enabled: enabled_int != 0,
                    status: row.get(4)?,
                    account_label: row.get(5)?,
                    summary: row.get(6)?,
                    secret_or_endpoint: row.get(7)?,
                    secondary_label: row.get(8)?,
                    secondary_value: row.get(9)?,
                    proxy_url: row.get(10)?,
                    last_error: row.get(11)?,
                })
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    pub fn get_channel(&self, id: &str) -> AppResult<Option<ChannelRecord>> {
        let all = self.list_channels()?;
        Ok(all.into_iter().find(|c| c.id == id))
    }

    pub fn list_channels_by_kind(&self, kind: ChannelKind) -> AppResult<Vec<ChannelRecord>> {
        let all = self.list_channels()?;
        Ok(all.into_iter().filter(|c| c.kind == kind).collect())
    }

    pub fn get_channel_by_kind(&self, kind: ChannelKind) -> AppResult<Option<ChannelRecord>> {
        let all = self.list_channels()?;
        Ok(all.into_iter().find(|c| c.kind == kind))
    }

    pub fn create_channel(
        &self,
        kind: ChannelKind,
        name: &str,
        enabled: bool,
        secret_or_endpoint: &str,
        secondary_value: Option<&str>,
        proxy_url: Option<&str>,
    ) -> AppResult<ChannelRecord> {
        if kind == ChannelKind::Web {
            return Err(AppError::BadRequest(
                "不能重复创建 Web 内置渠道".to_string(),
            ));
        }
        let clean_name = name.trim();
        if clean_name.is_empty() {
            return Err(AppError::BadRequest("请填写账号备注名称".to_string()));
        }
        let id = format!("ch-{}-{}", kind.as_str(), Uuid::new_v4().simple());
        let now = now_iso();
        let clean_secret = secret_or_endpoint.trim().to_string();
        let clean_secondary = secondary_value
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let clean_proxy = proxy_url
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let secondary_label = match kind {
            ChannelKind::Qq => Some("Access Token".to_string()),
            _ => None,
        };
        let account_label = match kind {
            ChannelKind::Telegram => "未配置 Bot".to_string(),
            ChannelKind::Qq if clean_secret.is_empty() => "反向 WebSocket".to_string(),
            ChannelKind::Qq => clean_secret.clone(),
            ChannelKind::Web => "内置".to_string(),
        };

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO channels
                 (id, kind, name, enabled, status, account_label, summary, secret_or_endpoint,
                  secondary_label, secondary_value, proxy_url, last_error, updated_at)
                 VALUES (?1, ?2, ?3, ?4, 'disconnected', ?5, '', ?6, ?7, ?8, ?9, NULL, ?10)",
                params![
                    id,
                    kind.as_str(),
                    clean_name,
                    if enabled { 1 } else { 0 },
                    account_label,
                    clean_secret,
                    secondary_label,
                    clean_secondary,
                    clean_proxy,
                    now
                ],
            )?;
            Ok(())
        })?;

        self.get_channel(&id)?
            .ok_or_else(|| AppError::Internal("创建渠道账号失败".to_string()))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_channel(
        &self,
        id: &str,
        name: Option<&str>,
        enabled: Option<bool>,
        account_label: Option<&str>,
        secret_or_endpoint: Option<&str>,
        clear_endpoint: bool,
        secondary_value: Option<&str>,
        proxy_url: Option<&str>,
    ) -> AppResult<ChannelRecord> {
        let existing = self
            .get_channel(id)?
            .ok_or_else(|| AppError::NotFound("未找到该平台渠道账号".to_string()))?;

        let final_secret = if clear_endpoint {
            String::new()
        } else {
            secret_or_endpoint
                .map(str::trim)
                .filter(|value| !value.is_empty() && !value.contains("••••"))
                .unwrap_or(&existing.secret_or_endpoint)
                .to_owned()
        };
        let replaced_telegram_token =
            existing.kind == ChannelKind::Telegram && final_secret != existing.secret_or_endpoint;
        let final_name = name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or(existing.name);
        let final_enabled = if existing.kind == ChannelKind::Web {
            true
        } else {
            enabled.unwrap_or(existing.enabled)
        };
        let final_account = if replaced_telegram_token {
            "未配置 Bot".to_string()
        } else {
            account_label
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .unwrap_or(existing.account_label)
        };
        // secondary_value contract (load-bearing for account-level legacy Telegram
        // group whitelists and for the QQ access token):
        //   None        → keep the stored value untouched;
        //   Some("")    → clear the stored value (an empty whitelist means "no
        //                 account-level filter", the global list then decides);
        //   Some(other) → replace the stored value.
        let final_secondary = match secondary_value {
            Some(s) => {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            }
            None => existing.secondary_value,
        };
        let final_proxy = match proxy_url {
            Some(s) => {
                let t = s.trim();
                if t.is_empty() {
                    None
                } else {
                    Some(t.to_string())
                }
            }
            None => existing.proxy_url,
        };

        let final_status = if existing.kind == ChannelKind::Web {
            "connected".to_string()
        } else if !final_enabled || replaced_telegram_token {
            "disconnected".to_string()
        } else {
            existing.status
        };
        let final_error = if !final_enabled || replaced_telegram_token {
            None
        } else {
            existing.last_error
        };

        // A Telegram credential change creates a new routing identity. Keep the old conversations
        // under their original (now missing) owner; even a stale cached conversation cannot send
        // through the replacement bot. An unknown/NULL owner would allow cross-account fallback.
        let updated_id = if replaced_telegram_token {
            format!("ch-telegram-{}", Uuid::new_v4().simple())
        } else {
            id.to_owned()
        };
        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE channels
                 SET name = ?2, enabled = ?3, status = ?4, account_label = ?5,
                     secret_or_endpoint = ?6, secondary_value = ?7, proxy_url = ?8,
                     last_error = ?9, updated_at = ?10, id = ?11
                 WHERE id = ?1",
                params![
                    id,
                    final_name,
                    if final_enabled { 1 } else { 0 },
                    final_status,
                    final_account,
                    final_secret,
                    final_secondary,
                    final_proxy,
                    final_error,
                    now,
                    updated_id
                ],
            )?;
            Ok(())
        })?;

        self.get_channel(&updated_id)?
            .ok_or_else(|| AppError::NotFound("未找到该平台渠道账号".to_string()))
    }

    pub fn delete_channel(&self, id: &str) -> AppResult<ChannelRecord> {
        let existing = self
            .get_channel(id)?
            .ok_or_else(|| AppError::NotFound("未找到该平台渠道账号".to_string()))?;
        if existing.kind == ChannelKind::Web {
            return Err(AppError::BadRequest("不能删除 Web 内置渠道".to_string()));
        }
        self.with_conn(|conn| {
            conn.execute("DELETE FROM channels WHERE id = ?1", params![id])?;
            Ok(())
        })?;
        Ok(existing)
    }

    pub fn set_channel_runtime_state_by_id(
        &self,
        id: &str,
        status: &str,
        account_label: Option<&str>,
        last_error: Option<&str>,
    ) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE channels
                 SET status = ?2,
                     account_label = COALESCE(?3, account_label),
                     last_error = ?4,
                     updated_at = ?5
                 WHERE id = ?1",
                params![id, status, account_label, last_error, now],
            )?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn legacy_telegram(db: &Db, name: &str, allowed_groups: &str) -> ChannelRecord {
        db.create_channel(
            ChannelKind::Telegram,
            name,
            true,
            "123456:ABC-DEF",
            Some(allowed_groups),
            None,
        )
        .unwrap()
    }

    #[test]
    fn editing_other_fields_keeps_legacy_telegram_allowed_groups() {
        let db = Db::open_in_memory().unwrap();
        let legacy = legacy_telegram(&db, "Telegram 旧白名单号", "-1001,-1002");
        let fresh = db
            .create_channel(
                ChannelKind::Telegram,
                "Telegram 新号",
                true,
                "654321:FED-CBA",
                None,
                None,
            )
            .unwrap();
        assert_eq!(legacy.secondary_value.as_deref(), Some("-1001,-1002"));
        assert_eq!(fresh.secondary_value, None);

        // secondary_value = None keeps the stored whitelist while other fields change.
        let updated = db
            .update_channel(
                &legacy.id,
                Some("Telegram 旧白名单号-改"),
                Some(false),
                None,
                Some(""),
                false,
                None,
                Some("http://127.0.0.1:7890"),
            )
            .unwrap();
        assert_eq!(updated.name, "Telegram 旧白名单号-改");
        assert!(!updated.enabled);
        assert_eq!(updated.proxy_url.as_deref(), Some("http://127.0.0.1:7890"));
        assert_eq!(updated.secondary_value.as_deref(), Some("-1001,-1002"));

        // Editing one account never touches the other account's whitelist.
        db.update_channel(
            &fresh.id,
            Some("Telegram 新号-改"),
            Some(false),
            None,
            None,
            false,
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            db.get_channel(&legacy.id)
                .unwrap()
                .unwrap()
                .secondary_value
                .as_deref(),
            Some("-1001,-1002")
        );
        assert_eq!(
            db.get_channel(&fresh.id).unwrap().unwrap().secondary_value,
            None
        );
    }

    #[test]
    fn empty_secondary_value_clears_only_that_account_whitelist() {
        let db = Db::open_in_memory().unwrap();
        let legacy = legacy_telegram(&db, "Telegram 旧白名单号", "-1001");
        let other = legacy_telegram(&db, "Telegram 另一个旧白名单号", "-2002");

        let cleared = db
            .update_channel(&legacy.id, None, None, None, None, false, Some(""), None)
            .unwrap();
        assert_eq!(cleared.secondary_value, None);
        assert_eq!(
            db.get_channel(&other.id)
                .unwrap()
                .unwrap()
                .secondary_value
                .as_deref(),
            Some("-2002")
        );

        // Once cleared, a later save that omits the field does not resurrect it.
        let again = db
            .update_channel(
                &legacy.id,
                Some("Telegram 旧白名单号"),
                None,
                None,
                None,
                false,
                None,
                None,
            )
            .unwrap();
        assert_eq!(again.secondary_value, None);
    }
}
