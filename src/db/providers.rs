#[cfg(test)]
mod policy_tests;

use std::collections::HashSet;

use rusqlite::{Connection, OptionalExtension, params};
use uuid::Uuid;

use super::{Db, now_iso, query_vec};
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
            id: self.id.clone(), name: self.name.clone(), protocol: self.protocol,
            base_url: self.base_url.clone(), api_key_masked: mask_secret(&self.api_key),
            status: self.status.clone(), models: self.models.clone(), model_configs: self.model_configs.clone(),
        }
    }

    pub fn model_config(&self, model_id: &str) -> Option<&ModelConfigDto> {
        self.model_configs.iter().find(|m| m.id == model_id)
    }
}

fn reconcile_provider_models(models_json: &str, model_configs_json: &str) -> (Vec<String>, Vec<ModelConfigDto>) {
    let mut configs: Vec<ModelConfigDto> = serde_json::from_str(model_configs_json).unwrap_or_default();
    if configs.is_empty() {
        let legacy: Vec<String> = serde_json::from_str(models_json).unwrap_or_default();
        configs = legacy.iter().map(|id| ModelConfigDto::conservative_gpt56_sol(id, "gpt-5.6-sol")).collect();
    }
    (configs.iter().map(|c| c.id.clone()).collect(), configs)
}

pub fn validate_model_configs(model_configs: &[ModelConfigDto]) -> AppResult<()> {
    let mut seen = HashSet::new();
    for model in model_configs {
        let id = model.id.trim();
        if id.is_empty() { return Err(AppError::BadRequest("模型 ID 不能为空".into())); }
        if !seen.insert(id) { return Err(AppError::BadRequest(format!("模型 ID 重复：{id}"))); }
    }
    Ok(())
}

fn model_supports_role(role: ModelRole, cfg: &ModelConfigDto) -> bool {
    match role {
        ModelRole::Chat | ModelRole::Memory => cfg.category == ModelCategory::Chat && cfg.output_modalities.contains(&OutputModality::Text),
        ModelRole::Image => cfg.category == ModelCategory::Image || cfg.output_modalities.contains(&OutputModality::Image),
    }
}

fn supports_target(role: ModelRole, cfg: &ModelConfigDto, vision: bool) -> bool {
    if vision { cfg.input_modalities.contains(&InputModality::Image) && cfg.output_modalities.contains(&OutputModality::Text) }
    else { model_supports_role(role, cfg) }
}

fn provider_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<ProviderRecord> {
    let (models, model_configs) = reconcile_provider_models(&row.get::<_, String>(6)?, &row.get::<_, String>(7)?);
    Ok(ProviderRecord {
        id: row.get(0)?, name: row.get(1)?, protocol: ProviderProtocol::from_db(&row.get::<_, String>(2)?),
        base_url: row.get(3)?, api_key: row.get(4)?, status: row.get(5)?, models, model_configs,
    })
}

fn read_provider_row(conn: &Connection, id: &str) -> AppResult<Option<ProviderRecord>> {
    conn.query_row(
        "SELECT id, name, protocol, base_url, api_key, status, models_json, model_configs_json FROM providers WHERE id = ?1",
        params![id], provider_from_row,
    ).optional().map_err(Into::into)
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
                role, label: label.into(), hint: hint.into(), provider_id: row.get(1)?,
                model: row.get(2)?, policy: serde_json::from_str(&row.get::<_, String>(3)?)?,
            });
        }
    }
    Ok(roles)
}

fn read_role_policy(conn: &Connection, role: ModelRole) -> AppResult<ModelRolePolicyDto> {
    let json: String = conn.query_row("SELECT policy_json FROM model_roles WHERE role = ?1", [role.as_str()], |r| r.get(0))?;
    Ok(serde_json::from_str(&json)?)
}

fn validate_policy_limits(policy: &ModelRolePolicyDto) -> AppResult<()> {
    if policy.retry_count > 5 { return Err(AppError::BadRequest("重试次数须为 0–5 次".into())); }
    if !(1..=120).contains(&policy.attempt_timeout_secs) { return Err(AppError::BadRequest("单次时限须为 1–120 秒".into())); }
    if !(1..=600).contains(&policy.total_timeout_secs) { return Err(AppError::BadRequest("总时限须为 1–600 秒".into())); }
    if policy.retry_delay_ms > 10_000 { return Err(AppError::BadRequest("重试间隔须为 0–10000 毫秒".into())); }
    if policy.fallbacks.len() > 5 { return Err(AppError::BadRequest("最多可配置 5 个备选模型".into())); }
    Ok(())
}

fn resolve_target(conn: &Connection, role: ModelRole, target: &ModelTargetDto, vision: bool) -> AppResult<(ProviderRecord, String)> {
    let (pid, model) = (target.provider_id.trim(), target.model.trim());
    let label = if vision { "图片转述模型" } else { role_meta(role).0 };
    if pid.is_empty() || model.is_empty() { return Err(AppError::BadRequest(format!("{label}须同时选择提供商和模型"))); }
    let provider = read_provider_row(conn, pid)?.ok_or_else(|| AppError::BadRequest(format!("{label}未找到该模型提供商")))?;
    let cfg = provider.model_config(model).ok_or_else(|| AppError::BadRequest(format!("提供商「{}」中不存在模型：{model}", provider.name)))?;
    if !cfg.enabled { return Err(AppError::BadRequest(format!("模型 {model} 已禁用，无法绑定到{label}"))); }
    if !supports_target(role, cfg, vision) {
        return Err(AppError::BadRequest(if vision { format!("图片转述模型 {model} 须支持图片输入和文本输出") } else { format!("模型 {model} 的能力不适用于{label}") }));
    }
    Ok((provider, model.to_string()))
}

fn check_policy_references(conn: &Connection, provider_id: &str, replacement: &[ModelConfigDto]) -> AppResult<()> {
    for binding in read_model_roles(conn)? {
        if binding.policy == ModelRolePolicyDto::default() { continue; }
        let check = |model: &str, vision: bool| {
            if replacement.iter().any(|c| c.id == model && c.enabled && supports_target(binding.role, c, vision)) { Ok(()) }
            else { Err(AppError::BadRequest(format!("{}的策略正在使用模型 {model}，请先修改角色配置。", binding.label))) }
        };
        if binding.provider_id.as_deref() == Some(provider_id) && let Some(model) = binding.model.as_deref() { check(model, false)?; }
        for target in &binding.policy.fallbacks { if target.provider_id == provider_id { check(&target.model, false)?; } }
        if let Some(target) = &binding.policy.vision_model && target.provider_id == provider_id { check(&target.model, true)?; }
    }
    Ok(())
}

impl Db {
    pub fn list_providers(&self) -> AppResult<Vec<ProviderRecord>> {
        self.with_conn(|conn| query_vec(
            conn, "SELECT id, name, protocol, base_url, api_key, status, models_json, model_configs_json FROM providers ORDER BY created_at ASC",
            [], provider_from_row,
        ))
    }

    pub fn get_provider(&self, id: &str) -> AppResult<Option<ProviderRecord>> { self.with_conn(|c| read_provider_row(c, id)) }

    pub fn create_provider(
        &self, name: &str, protocol: ProviderProtocol, base_url: &str, api_key: &str, model_configs: &[ModelConfigDto],
    ) -> AppResult<ProviderRecord> {
        validate_model_configs(model_configs)?;
        let (id, now) = (format!("prov-{}", Uuid::new_v4().simple()), now_iso());
        let models: Vec<String> = model_configs.iter().map(|m| m.id.clone()).collect();
        let (models_json, configs_json) = (serde_json::to_string(&models)?, serde_json::to_string(model_configs)?);
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO providers (id, name, protocol, base_url, api_key, status, models_json, model_configs_json, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'unverified', ?6, ?7, ?8, ?8)",
                params![id, name, protocol.as_str(), base_url, api_key, models_json, configs_json, now],
            )?;
            if let Some(first) = model_configs.iter().find(|m| m.enabled && model_supports_role(ModelRole::Chat, m)) {
                conn.execute(
                    "UPDATE model_roles SET provider_id = ?1, model = ?2, updated_at = ?3
                     WHERE role = 'chat' AND provider_id IS NULL AND model IS NULL AND policy_json = '{}'",
                    params![id, first.id, now],
                )?;
            }
            Ok(ProviderRecord {
                id, name: name.into(), protocol, base_url: base_url.into(), api_key: api_key.into(),
                status: "unverified".into(), models, model_configs: model_configs.to_vec(),
            })
        })
    }

    pub fn update_provider(
        &self, id: &str, name: &str, protocol: ProviderProtocol, base_url: &str, api_key: Option<&str>, model_configs: &[ModelConfigDto],
    ) -> AppResult<ProviderRecord> {
        validate_model_configs(model_configs)?;
        let now = now_iso();
        let models: Vec<String> = model_configs.iter().map(|m| m.id.clone()).collect();
        let (models_json, configs_json) = (serde_json::to_string(&models)?, serde_json::to_string(model_configs)?);
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let existing = read_provider_row(&tx, id)?.ok_or_else(|| AppError::NotFound("未找到该模型提供商".into()))?;
            check_policy_references(&tx, id, model_configs)?;
            let final_key = api_key.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or(existing.api_key);
            tx.execute(
                "UPDATE providers SET name = ?2, protocol = ?3, base_url = ?4, api_key = ?5, models_json = ?6, model_configs_json = ?7, updated_at = ?8 WHERE id = ?1",
                params![id, name, protocol.as_str(), base_url, final_key, models_json, configs_json, now],
            )?;
            reconcile_role_bindings(&tx, id, &existing.model_configs, model_configs, &now)?;
            tx.commit()?;
            Ok(ProviderRecord {
                id: id.into(), name: name.into(), protocol, base_url: base_url.into(),
                api_key: final_key, status: existing.status, models, model_configs: model_configs.to_vec(),
            })
        })
    }

    pub fn set_provider_status(&self, id: &str, status: &str) -> AppResult<()> {
        self.with_conn(|conn| { conn.execute("UPDATE providers SET status = ?2, updated_at = ?3 WHERE id = ?1", params![id, status, now_iso()])?; Ok(()) })
    }

    pub fn delete_provider(&self, id: &str) -> AppResult<()> {
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            check_policy_references(&tx, id, &[])?;
            if tx.execute("DELETE FROM providers WHERE id = ?1", params![id])? == 0 {
                return Err(AppError::NotFound("未找到该模型提供商".into()));
            }
            tx.execute("UPDATE model_roles SET model = NULL WHERE provider_id IS NULL", [])?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn list_model_roles(&self) -> AppResult<Vec<ModelRoleDto>> { self.with_conn(read_model_roles) }
    pub fn role_policy(&self, role: ModelRole) -> AppResult<ModelRolePolicyDto> { self.with_conn(|c| read_role_policy(c, role)) }

    pub fn resolve_policy_target(&self, role: ModelRole, target: &ModelTargetDto, vision: bool) -> AppResult<(ProviderRecord, String)> {
        self.with_conn(|conn| resolve_target(conn, role, target, vision))
    }

    #[cfg(test)]
    pub fn update_model_role(&self, role: ModelRole, provider_id: Option<&str>, model: Option<&str>) -> AppResult<Vec<ModelRoleDto>> {
        self.update_model_role_with_policy(role, provider_id, model, None)
    }

    pub fn update_model_role_with_policy(
        &self, role: ModelRole, provider_id: Option<&str>, model: Option<&str>, policy: Option<&ModelRolePolicyDto>,
    ) -> AppResult<Vec<ModelRoleDto>> {
        let (provider_id, model) = (provider_id.map(str::trim).filter(|s| !s.is_empty()), model.map(str::trim).filter(|s| !s.is_empty()));
        let role_label = role_meta(role).0;
        let primary = match (provider_id, model) {
            (None, None) => None,
            (Some(_), None) => return Err(AppError::BadRequest(format!("{role_label}缺少模型，请同时选择提供商和模型"))),
            (None, Some(_)) => return Err(AppError::BadRequest(format!("{role_label}缺少提供商，请同时选择提供商和模型"))),
            (Some(pid), Some(id)) => Some(ModelTargetDto { provider_id: pid.into(), model: id.into() }),
        };
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let mut policy = match policy { Some(p) => p.clone(), None => read_role_policy(&tx, role)? };
            validate_policy_limits(&policy)?;
            let mut seen = HashSet::new();
            if let Some(target) = primary { resolve_target(&tx, role, &target, false)?; seen.insert(target); }
            for (target, vision) in policy.fallbacks.iter_mut().map(|t| (t, false)).chain(policy.vision_model.iter_mut().map(|t| (t, true))) {
                target.provider_id = target.provider_id.trim().to_string();
                target.model = target.model.trim().to_string();
                if !vision && !seen.insert(target.clone()) {
                    return Err(AppError::BadRequest(format!("{role_label}的模型重复：{}", target.model)));
                }
                resolve_target(&tx, role, target, vision)?;
            }
            tx.execute(
                "UPDATE model_roles SET provider_id = ?2, model = ?3, policy_json = ?4, updated_at = ?5 WHERE role = ?1",
                params![role.as_str(), provider_id, model, serde_json::to_string(&policy)?, now_iso()],
            )?;
            let roles = read_model_roles(&tx)?;
            tx.commit()?;
            Ok(roles)
        })
    }

    pub fn resolve_role_target(&self, role: ModelRole) -> AppResult<Option<(ProviderRecord, String)>> {
        let target: Option<(Option<String>, Option<String>)> = self.with_conn(|conn| {
            conn.query_row("SELECT provider_id, model FROM model_roles WHERE role = ?1", params![role.as_str()], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional().map_err(Into::into)
        })?;
        let role_label = role_meta(role).0;
        let trim = |o: Option<String>| o.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let Some((Some(pid), Some(model))) = target.map(|(p, m)| (trim(p), trim(m))) else { return Ok(None); };
        let provider = self.get_provider(&pid)?.ok_or_else(|| AppError::BadRequest(format!("{role_label}绑定的提供商已不存在，请重新指派{role_label}。")))?;
        let cfg = provider.model_config(&model).ok_or_else(|| AppError::BadRequest(format!("{role_label}绑定的模型已不存在：{model}，请重新指派{role_label}。")))?;
        if !cfg.enabled { return Err(AppError::BadRequest(format!("{role_label}绑定的模型 {model} 已被禁用，请启用该模型或重新指派{role_label}。"))); }
        if !model_supports_role(role, cfg) { return Err(AppError::BadRequest(format!("{role_label}绑定的模型 {model} 能力不匹配，请重新指派{role_label}。"))); }
        Ok(Some((provider, model)))
    }
}

fn reconcile_role_bindings(conn: &Connection, provider_id: &str, old_configs: &[ModelConfigDto], new_configs: &[ModelConfigDto], now: &str) -> AppResult<()> {
    let bound = query_vec(conn, "SELECT role, model FROM model_roles WHERE provider_id = ?1", params![provider_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
    })?;
    for (role, model) in bound {
        let Some(old_model) = model.map(|m| m.trim().to_string()).filter(|m| !m.is_empty()) else { continue; };
        if new_configs.iter().any(|m| m.id == old_model) { continue; }
        let renamed = old_configs.iter().find(|m| m.id == old_model)
            .map(|m| m.display_name.trim().to_string()).filter(|d| !d.is_empty())
            .and_then(|display| {
                let mut cand = new_configs.iter().filter(|m| m.display_name.trim() == display && !old_configs.iter().any(|o| o.id == m.id));
                match (cand.next(), cand.next()) { (Some(only), None) => Some(only.id.clone()), _ => None }
            });
        let can_rebind = renamed.as_ref().is_some_and(|new_id| {
            ModelRole::from_db(&role).is_some_and(|rk| new_configs.iter().find(|m| &m.id == new_id).is_some_and(|c| c.enabled && model_supports_role(rk, c)))
        });
        if let (Some(new_model), true) = (renamed, can_rebind) {
            conn.execute("UPDATE model_roles SET model = ?2, updated_at = ?3 WHERE role = ?1", params![role, new_model, now])?;
        } else {
            conn.execute("UPDATE model_roles SET provider_id = NULL, model = NULL, updated_at = ?2 WHERE role = ?1", params![role, now])?;
        }
    }
    Ok(())
}

fn role_meta(role: ModelRole) -> (&'static str, &'static str) {
    match role {
        ModelRole::Chat => ("主聊天模型", "负责私聊与群聊实时回复，决定说话人感、语境理解与工具调用质量。"),
        ModelRole::Memory => ("后台记忆整理", "冷路径异步运行，提炼人物档案、群梗与话题线索，建议选便宜快速的模型。"),
        ModelRole::Image => ("生图模型", "当对话中自然需要画图或配图时按需调用，不开启也可留空。"),
    }
}
