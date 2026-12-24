#[cfg(test)]
mod policy_tests;

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Db, now_iso};
use crate::error::{AppError, AppResult};
use crate::types::{
    InputModality, ModelCategory, ModelConfigDto, ModelRole, ModelRoleDto, ModelRolePolicyDto,
    ModelTargetDto, OutputModality, ProviderDto, ProviderProtocol, mask_secret,
};

#[derive(Debug, Clone)]
pub struct ProviderRecord {
    pub id: String,
    pub name: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub api_key: String,
    pub status: String,
    pub models: Vec<String>,
    pub model_configs: Vec<ModelConfigDto>,
}

impl ProviderRecord {
    pub fn to_dto(&self) -> ProviderDto {
        ProviderDto {
            id: self.id.clone(),
            name: self.name.clone(),
            protocol: self.protocol,
            base_url: self.base_url.clone(),
            api_key_masked: mask_secret(&self.api_key),
            status: self.status.clone(),
            models: self.models.clone(),
            model_configs: self.model_configs.clone(),
        }
    }

    pub fn model_config(&self, model_id: &str) -> Option<&ModelConfigDto> {
        self.model_configs.iter().find(|m| m.id == model_id)
    }
}

fn reconcile_provider_models(
    models_json: &str,
    model_configs_json: &str,
) -> (Vec<String>, Vec<ModelConfigDto>) {
    let mut configs: Vec<ModelConfigDto> =
        serde_json::from_str(model_configs_json).unwrap_or_default();
    let legacy_ids: Vec<String> = serde_json::from_str(models_json).unwrap_or_default();

    if configs.is_empty() && !legacy_ids.is_empty() {
        configs = legacy_ids
            .iter()
            .map(|id| ModelConfigDto::conservative_gpt56_sol(id, "gpt-5.6-sol"))
            .collect();
    }

    let ids: Vec<String> = configs.iter().map(|c| c.id.clone()).collect();
    (ids, configs)
}

/// Model ids must be unique inside one provider. Both create and update run this check, so a
/// rename that collides with an existing id is rejected instead of silently shadowing it.
pub fn validate_model_configs(model_configs: &[ModelConfigDto]) -> AppResult<()> {
    let mut seen: HashSet<&str> = HashSet::new();
    for model in model_configs {
        let id = model.id.trim();
        if id.is_empty() {
            return Err(AppError::BadRequest("模型 ID 不能为空".to_string()));
        }
        if !seen.insert(id) {
            return Err(AppError::BadRequest(format!("模型 ID 重复：{id}")));
        }
    }
    Ok(())
}

/// Capability rule shared by role binding validation and role resolution.
fn model_supports_role(role: ModelRole, cfg: &ModelConfigDto) -> bool {
    match role {
        ModelRole::Chat | ModelRole::Memory => {
            cfg.category == ModelCategory::Chat
                && cfg.output_modalities.contains(&OutputModality::Text)
        }
        ModelRole::Image => {
            cfg.category == ModelCategory::Image
                || cfg.output_modalities.contains(&OutputModality::Image)
        }
    }
}

fn provider_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderRecord> {
    let protocol_str: String = row.get(2)?;
    let models_json: String = row.get(6)?;
    let configs_json: String = row.get(7)?;
    let (models, model_configs) = reconcile_provider_models(&models_json, &configs_json);
    Ok(ProviderRecord {
        id: row.get(0)?,
        name: row.get(1)?,
        protocol: ProviderProtocol::from_db(&protocol_str),
        base_url: row.get(3)?,
        api_key: row.get(4)?,
        status: row.get(5)?,
        models,
        model_configs,
    })
}

fn read_provider_row(conn: &Connection, id: &str) -> AppResult<Option<ProviderRecord>> {
    conn.query_row(
        "SELECT id, name, protocol, base_url, api_key, status, models_json, model_configs_json
         FROM providers WHERE id = ?1",
        params![id],
        provider_from_row,
    )
    .optional()
    .map_err(Into::into)
}

fn read_model_roles(conn: &Connection) -> AppResult<Vec<ModelRoleDto>> {
    let mut stmt = conn.prepare(
        "SELECT role, provider_id, model, policy_json FROM model_roles
         ORDER BY CASE role WHEN 'chat' THEN 1 WHEN 'memory' THEN 2 ELSE 3 END",
    )?;
    let mut rows = stmt.query([])?;
    let mut roles = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(role) = ModelRole::from_db(&row.get::<_, String>(0)?) {
            let (label, hint) = role_meta(role);
            roles.push(ModelRoleDto {
                role,
                label: label.to_string(),
                hint: hint.to_string(),
                provider_id: row.get(1)?,
                model: row.get(2)?,
                policy: serde_json::from_str(&row.get::<_, String>(3)?)?,
            });
        }
    }
    Ok(roles)
}

fn read_role_policy(conn: &Connection, role: ModelRole) -> AppResult<ModelRolePolicyDto> {
    let json: String = conn.query_row(
        "SELECT policy_json FROM model_roles WHERE role = ?1",
        [role.as_str()],
        |row| row.get(0),
    )?;
    Ok(serde_json::from_str(&json)?)
}

fn validate_policy_limits(policy: &ModelRolePolicyDto) -> AppResult<()> {
    if policy.retry_count > 5 {
        return Err(AppError::BadRequest("重试次数须为 0–5 次".into()));
    }
    if !(1..=120).contains(&policy.attempt_timeout_secs) {
        return Err(AppError::BadRequest("单次时限须为 1–120 秒".into()));
    }
    if !(1..=600).contains(&policy.total_timeout_secs) {
        return Err(AppError::BadRequest("总时限须为 1–600 秒".into()));
    }
    if policy.retry_delay_ms > 10_000 {
        return Err(AppError::BadRequest("重试间隔须为 0–10000 毫秒".into()));
    }
    if policy.fallbacks.len() > 5 {
        return Err(AppError::BadRequest("最多可配置 5 个备选模型".into()));
    }
    Ok(())
}

fn supports_target(role: ModelRole, cfg: &ModelConfigDto, vision: bool) -> bool {
    if vision {
        cfg.input_modalities.contains(&InputModality::Image)
            && cfg.output_modalities.contains(&OutputModality::Text)
    } else {
        model_supports_role(role, cfg)
    }
}

fn resolve_target(
    conn: &Connection,
    role: ModelRole,
    target: &ModelTargetDto,
    vision: bool,
) -> AppResult<(ProviderRecord, String)> {
    let pid = target.provider_id.trim();
    let model = target.model.trim();
    let label = if vision {
        "图片转述模型"
    } else {
        role_meta(role).0
    };
    if pid.is_empty() || model.is_empty() {
        return Err(AppError::BadRequest(format!(
            "{label}须同时选择提供商和模型"
        )));
    }
    let provider = read_provider_row(conn, pid)?
        .ok_or_else(|| AppError::BadRequest(format!("{label}未找到该模型提供商")))?;
    let cfg = provider.model_config(model).ok_or_else(|| {
        AppError::BadRequest(format!("提供商「{}」中不存在模型：{model}", provider.name))
    })?;
    if !cfg.enabled {
        return Err(AppError::BadRequest(format!(
            "模型 {model} 已禁用，无法绑定到{label}"
        )));
    }
    if !supports_target(role, cfg, vision) {
        let message = if vision {
            format!("图片转述模型 {model} 须支持图片输入和文本输出")
        } else {
            format!("模型 {model} 的能力不适用于{label}")
        };
        return Err(AppError::BadRequest(message));
    }
    Ok((provider, model.to_string()))
}

/// Policy targets are explicit IDs. A provider edit must never retarget them by display name.
/// An empty replacement list represents deletion of the provider.
fn check_policy_references(
    conn: &Connection,
    provider_id: &str,
    replacement: &[ModelConfigDto],
) -> AppResult<()> {
    for binding in read_model_roles(conn)? {
        if binding.policy == ModelRolePolicyDto::default() {
            continue; // Legacy primary-only bindings retain their existing reconciliation rules.
        }
        let check = |model: &str, vision: bool| {
            if replacement.iter().any(|cfg| {
                cfg.id == model && cfg.enabled && supports_target(binding.role, cfg, vision)
            }) {
                Ok(())
            } else {
                Err(AppError::BadRequest(format!(
                    "{}的策略正在使用模型 {model}，请先修改角色配置。",
                    binding.label
                )))
            }
        };
        if binding.provider_id.as_deref() == Some(provider_id)
            && let Some(model) = binding.model.as_deref()
        {
            check(model, false)?;
        }
        for target in &binding.policy.fallbacks {
            if target.provider_id == provider_id {
                check(&target.model, false)?;
            }
        }
        if let Some(target) = &binding.policy.vision_model
            && target.provider_id == provider_id
        {
            check(&target.model, true)?;
        }
    }
    Ok(())
}

impl Db {
    // ── Providers & Model Roles ──────────────────────────────────────────────

    pub fn list_providers(&self) -> AppResult<Vec<ProviderRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, name, protocol, base_url, api_key, status, models_json, model_configs_json
                 FROM providers ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map([], provider_from_row)?;
            let mut result = Vec::new();
            for item in rows {
                result.push(item?);
            }
            Ok(result)
        })
    }

    pub fn get_provider(&self, id: &str) -> AppResult<Option<ProviderRecord>> {
        self.with_conn(|conn| read_provider_row(conn, id))
    }

    pub fn create_provider(
        &self,
        name: &str,
        protocol: ProviderProtocol,
        base_url: &str,
        api_key: &str,
        model_configs: &[ModelConfigDto],
    ) -> AppResult<ProviderRecord> {
        validate_model_configs(model_configs)?;
        let id = format!("prov-{}", Uuid::new_v4().simple());
        let now = now_iso();
        let models: Vec<String> = model_configs.iter().map(|m| m.id.clone()).collect();
        let models_json = serde_json::to_string(&models)?;
        let configs_json = serde_json::to_string(model_configs)?;
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO providers (id, name, protocol, base_url, api_key, status, models_json, model_configs_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'unverified', ?6, ?7, ?8, ?8)",
                params![id, name, protocol.as_str(), base_url, api_key, models_json, configs_json, now],
            )?;

            // Only seed an untouched chat role. An explicit clear stores the full policy,
            // even with default values, and must survive later provider additions.
            let preferred_chat = model_configs
                .iter()
                .find(|m| m.enabled && model_supports_role(ModelRole::Chat, m));
            if let Some(first_model) = preferred_chat {
                conn.execute(
                    "UPDATE model_roles SET provider_id = ?1, model = ?2, updated_at = ?3
                     WHERE role = 'chat' AND provider_id IS NULL AND model IS NULL AND policy_json = '{}'",
                    params![id, first_model.id, now],
                )?;
            }

            Ok(ProviderRecord {
                id,
                name: name.to_string(),
                protocol,
                base_url: base_url.to_string(),
                api_key: api_key.to_string(),
                status: "unverified".to_string(),
                models,
                model_configs: model_configs.to_vec(),
            })
        })
    }

    pub fn update_provider(
        &self,
        id: &str,
        name: &str,
        protocol: ProviderProtocol,
        base_url: &str,
        api_key: Option<&str>,
        model_configs: &[ModelConfigDto],
    ) -> AppResult<ProviderRecord> {
        validate_model_configs(model_configs)?;
        let now = now_iso();
        let models: Vec<String> = model_configs.iter().map(|m| m.id.clone()).collect();
        let models_json = serde_json::to_string(&models)?;
        let configs_json = serde_json::to_string(model_configs)?;
        self.with_conn(|conn| {
            // The provider row and every role bound to it move together: a crash between the two
            // would otherwise leave a role pointing at a model id this provider no longer lists.
            let tx = conn.unchecked_transaction()?;
            let existing = read_provider_row(&tx, id)?
                .ok_or_else(|| AppError::NotFound("未找到该模型提供商".to_string()))?;
            check_policy_references(&tx, id, model_configs)?;
            let final_key = match api_key.map(str::trim).filter(|s| !s.is_empty()) {
                Some(new_key) => new_key.to_string(),
                None => existing.api_key.clone(),
            };
            tx.execute(
                "UPDATE providers
                 SET name = ?2, protocol = ?3, base_url = ?4, api_key = ?5, models_json = ?6, model_configs_json = ?7, updated_at = ?8
                 WHERE id = ?1",
                params![
                    id,
                    name,
                    protocol.as_str(),
                    base_url,
                    final_key,
                    models_json,
                    configs_json,
                    now
                ],
            )?;
            reconcile_role_bindings(&tx, id, &existing.model_configs, model_configs, &now)?;
            tx.commit()?;
            Ok(ProviderRecord {
                id: id.to_string(),
                name: name.to_string(),
                protocol,
                base_url: base_url.to_string(),
                api_key: final_key,
                status: existing.status,
                models,
                model_configs: model_configs.to_vec(),
            })
        })
    }

    pub fn set_provider_status(&self, id: &str, status: &str) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE providers SET status = ?2, updated_at = ?3 WHERE id = ?1",
                params![id, status, now],
            )?;
            Ok(())
        })
    }

    pub fn delete_provider(&self, id: &str) -> AppResult<()> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            check_policy_references(&tx, id, &[])?;
            let changed = tx.execute("DELETE FROM providers WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(AppError::NotFound("未找到该模型提供商".to_string()));
            }
            // Clear stale model strings for roles whose provider was set to NULL.
            tx.execute(
                "UPDATE model_roles SET model = NULL WHERE provider_id IS NULL",
                [],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn list_model_roles(&self) -> AppResult<Vec<ModelRoleDto>> {
        self.with_conn(read_model_roles)
    }

    pub fn role_policy(&self, role: ModelRole) -> AppResult<ModelRolePolicyDto> {
        self.with_conn(|conn| read_role_policy(conn, role))
    }

    pub fn resolve_policy_target(
        &self,
        role: ModelRole,
        target: &ModelTargetDto,
        vision: bool,
    ) -> AppResult<(ProviderRecord, String)> {
        self.with_conn(|conn| resolve_target(conn, role, target, vision))
    }

    #[cfg(test)]
    pub fn update_model_role(
        &self,
        role: ModelRole,
        provider_id: Option<&str>,
        model: Option<&str>,
    ) -> AppResult<Vec<ModelRoleDto>> {
        self.update_model_role_with_policy(role, provider_id, model, None)
    }

    pub fn update_model_role_with_policy(
        &self,
        role: ModelRole,
        provider_id: Option<&str>,
        model: Option<&str>,
        policy: Option<&ModelRolePolicyDto>,
    ) -> AppResult<Vec<ModelRoleDto>> {
        let provider_id = provider_id.map(str::trim).filter(|s| !s.is_empty());
        let model = model.map(str::trim).filter(|s| !s.is_empty());
        let (role_label, _) = role_meta(role);
        let primary = match (provider_id, model) {
            // Clearing is legal: the role becomes unconfigured again.
            (None, None) => None,
            (Some(_), None) => {
                return Err(AppError::BadRequest(format!(
                    "{role_label}缺少模型，请同时选择提供商和模型"
                )));
            }
            (None, Some(_)) => {
                return Err(AppError::BadRequest(format!(
                    "{role_label}缺少提供商，请同时选择提供商和模型"
                )));
            }
            (Some(pid), Some(id)) => Some(ModelTargetDto {
                provider_id: pid.to_string(),
                model: id.to_string(),
            }),
        };
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let mut policy = match policy {
                Some(policy) => policy.clone(),
                None => read_role_policy(&tx, role)?,
            };
            validate_policy_limits(&policy)?;
            let mut seen = HashSet::new();
            if let Some(target) = primary {
                resolve_target(&tx, role, &target, false)?;
                seen.insert(target);
            }
            for (target, vision) in policy.fallbacks.iter_mut().map(|t| (t, false))
                .chain(policy.vision_model.iter_mut().map(|t| (t, true)))
            {
                target.provider_id = target.provider_id.trim().to_string();
                target.model = target.model.trim().to_string();
                // A vision helper can also answer directly in the retry chain.
                if !vision && !seen.insert(target.clone()) {
                    return Err(AppError::BadRequest(format!("{role_label}的模型重复：{}", target.model)));
                }
                resolve_target(&tx, role, target, vision)?;
            }
            tx.execute(
                "UPDATE model_roles SET provider_id = ?2, model = ?3, policy_json = ?4, updated_at = ?5
                 WHERE role = ?1",
                params![role.as_str(), provider_id, model, serde_json::to_string(&policy)?, now_iso()],
            )?;
            let roles = read_model_roles(&tx)?;
            tx.commit()?;
            Ok(roles)
        })
    }

    /// Resolve a role to a concrete provider + model.
    ///
    /// `Ok(None)` means the role is genuinely unconfigured (no provider or no model recorded).
    /// A binding that names a provider/model which is gone, disabled, or incapable is an error,
    /// so callers never silently fall back to a model the operator did not choose.
    pub fn resolve_role_target(
        &self,
        role: ModelRole,
    ) -> AppResult<Option<(ProviderRecord, String)>> {
        let target: Option<(Option<String>, Option<String>)> = self.with_conn(|conn| {
            conn.query_row(
                "SELECT provider_id, model FROM model_roles WHERE role = ?1",
                params![role.as_str()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(Into::into)
        })?;

        let (role_label, _) = role_meta(role);
        let (provider_id, model) = match target {
            Some((provider_id, model)) => (
                provider_id
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
                model
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty()),
            ),
            None => (None, None),
        };
        let (Some(pid), Some(model)) = (provider_id, model) else {
            return Ok(None);
        };

        let provider = self.get_provider(&pid)?.ok_or_else(|| {
            AppError::BadRequest(format!(
                "{role_label}绑定的提供商已不存在，请重新指派{role_label}。"
            ))
        })?;
        let cfg = provider.model_config(&model).ok_or_else(|| {
            AppError::BadRequest(format!(
                "{role_label}绑定的模型已不存在：{model}，请重新指派{role_label}。"
            ))
        })?;
        if !cfg.enabled {
            return Err(AppError::BadRequest(format!(
                "{role_label}绑定的模型 {model} 已被禁用，请启用该模型或重新指派{role_label}。"
            )));
        }
        if !model_supports_role(role, cfg) {
            return Err(AppError::BadRequest(format!(
                "{role_label}绑定的模型 {model} 能力不匹配，请重新指派{role_label}。"
            )));
        }
        Ok(Some((provider, model)))
    }
}

/// Keep the model roles that point at `provider_id` consistent with that provider's new model
/// list, inside the caller's transaction.
///
/// A role whose model id is still listed keeps its binding, including when the model was
/// disabled: resolution then reports the disabled state instead of quietly picking something
/// else. A role whose model id disappeared is rebound only under a deterministic rule: the old
/// bound model had a non-empty display name, exactly one model in the new list carries that same
/// display name, and that new id was not already a known id before the edit. Anything else
/// clears the binding (`provider_id = NULL, model = NULL`) so the UI asks for a fresh choice.
fn reconcile_role_bindings(
    conn: &Connection,
    provider_id: &str,
    old_configs: &[ModelConfigDto],
    new_configs: &[ModelConfigDto],
    now: &str,
) -> AppResult<()> {
    let bound: Vec<(String, Option<String>)> = {
        let mut stmt =
            conn.prepare("SELECT role, model FROM model_roles WHERE provider_id = ?1")?;
        let rows = stmt.query_map(params![provider_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        out
    };

    for (role, model) in bound {
        let Some(old_model) = model
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
        else {
            continue;
        };
        if new_configs.iter().any(|m| m.id == old_model) {
            continue;
        }

        let renamed = old_configs
            .iter()
            .find(|m| m.id == old_model)
            .map(|m| m.display_name.trim().to_string())
            .filter(|display| !display.is_empty())
            .and_then(|display| {
                let mut candidates = new_configs
                    .iter()
                    .filter(|m| m.display_name.trim() == display)
                    .filter(|m| !old_configs.iter().any(|old| old.id == m.id));
                match (candidates.next(), candidates.next()) {
                    (Some(only), None) => Some(only.id.clone()),
                    _ => None,
                }
            });

        match renamed {
            Some(new_model) => {
                let can_bind = ModelRole::from_db(&role).is_some_and(|role_kind| {
                    new_configs
                        .iter()
                        .find(|model| model.id == new_model)
                        .is_some_and(|config| {
                            config.enabled && model_supports_role(role_kind, config)
                        })
                });
                if can_bind {
                    conn.execute(
                        "UPDATE model_roles SET model = ?2, updated_at = ?3 WHERE role = ?1",
                        params![role, new_model, now],
                    )?;
                } else {
                    conn.execute(
                        "UPDATE model_roles SET provider_id = NULL, model = NULL, updated_at = ?2
                         WHERE role = ?1",
                        params![role, now],
                    )?;
                }
            }
            None => {
                conn.execute(
                    "UPDATE model_roles SET provider_id = NULL, model = NULL, updated_at = ?2
                     WHERE role = ?1",
                    params![role, now],
                )?;
            }
        }
    }
    Ok(())
}

fn role_meta(role: ModelRole) -> (&'static str, &'static str) {
    match role {
        ModelRole::Chat => (
            "主聊天模型",
            "负责私聊与群聊实时回复，决定说话人感、语境理解与工具调用质量。",
        ),
        ModelRole::Memory => (
            "后台记忆整理",
            "冷路径异步运行，提炼人物档案、群梗与话题线索，建议选便宜快速的模型。",
        ),
        ModelRole::Image => (
            "生图模型",
            "当对话中自然需要画图或配图时按需调用，不开启也可留空。",
        ),
    }
}
