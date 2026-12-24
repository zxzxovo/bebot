use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;
use std::time::Instant;

use async_trait::async_trait;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::llm::ToolSpec;
use crate::db::Db;
use crate::db::soul::{TOOL_GENERATE_IMAGE, TOOL_ROUTINE_OPS, TOOL_WEB_SEARCH};
use crate::error::{AppError, AppResult};
use crate::types::{
    ChannelKind, ChatPolicyDto, ToolCallDto, ToolConfigFieldDto, ToolConfigKind,
    ToolConfigOptionDto, ToolSettingDto, UpdateToolSettingRequest,
};

/// What started the turn a tool call belongs to. A routine run speaks for the bot on a
/// schedule with no live user asking, so it is a narrower caller than a chat turn. The
/// distinction is a field on the call itself, never a guess from the speaker name text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolInvocationSource {
    /// A live chat turn (Web, Telegram, QQ).
    Chat,
    /// A scheduled routine firing on its own.
    Routine,
}

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub conversation_id: String,
    pub conversation_title: String,
    pub channel: ChannelKind,
    pub is_group: bool,
    pub speaker_name: String,
    /// Set by the channel adapter or authenticated Web turn, never by tool arguments.
    pub(crate) speaker_handle: Option<String>,
    pub invocation_source: ToolInvocationSource,
}

#[derive(Debug, Clone)]
pub struct ToolOutput {
    pub content_for_llm: Value,
    pub summary: String,
    pub result_snippet: String,
    pub media_paths: Vec<String>,
}

/// Typed default of one declared tool config field.
#[derive(Debug, Clone, PartialEq)]
pub enum ToolConfigValue {
    Toggle(bool),
    Number(i64),
    Text(String),
}

impl ToolConfigValue {
    fn as_text(&self) -> String {
        match self {
            ToolConfigValue::Toggle(v) => v.to_string(),
            ToolConfigValue::Number(v) => v.to_string(),
            ToolConfigValue::Text(v) => v.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolConfigOption {
    pub value: &'static str,
    pub label: &'static str,
}

/// One configurable default of a built-in tool. The same declaration drives the settings UI,
/// value validation (`normalize` / `parse_value`) and the defaults a tool reads at runtime.
#[derive(Debug, Clone)]
pub struct ToolConfigField {
    pub key: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub kind: ToolConfigKind,
    pub default: ToolConfigValue,
    pub unit: Option<&'static str>,
    pub min: Option<i64>,
    pub max: Option<i64>,
    pub options: Vec<ToolConfigOption>,
    validate_text: Option<fn(&str) -> bool>,
}

impl ToolConfigField {
    pub fn toggle(key: &'static str, label: &'static str, default: bool, help: &'static str) -> Self {
        Self {
            key,
            label,
            help,
            kind: ToolConfigKind::Toggle,
            default: ToolConfigValue::Toggle(default),
            unit: None,
            min: None,
            max: None,
            options: Vec::new(),
            validate_text: None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn number(
        key: &'static str,
        label: &'static str,
        default: i64,
        min: i64,
        max: i64,
        unit: &'static str,
        help: &'static str,
    ) -> Self {
        Self {
            key,
            label,
            help,
            kind: ToolConfigKind::Number,
            default: ToolConfigValue::Number(default),
            unit: Some(unit),
            min: Some(min),
            max: Some(max),
            options: Vec::new(),
            validate_text: None,
        }
    }

    pub fn select(
        key: &'static str,
        label: &'static str,
        default: &'static str,
        options: &[(&'static str, &'static str)],
        help: &'static str,
    ) -> Self {
        Self {
            key,
            label,
            help,
            kind: ToolConfigKind::Select,
            default: ToolConfigValue::Text(default.to_string()),
            unit: None,
            min: None,
            max: None,
            options: options
                .iter()
                .map(|&(value, label)| ToolConfigOption { value, label })
                .collect(),
            validate_text: None,
        }
    }

    pub fn text(
        key: &'static str,
        label: &'static str,
        help: &'static str,
        validate_text: fn(&str) -> bool,
    ) -> Self {
        Self {
            kind: ToolConfigKind::Text,
            validate_text: Some(validate_text),
            ..Self::secret(key, label, help)
        }
    }

    pub fn secret(key: &'static str, label: &'static str, help: &'static str) -> Self {
        Self {
            key,
            label,
            help,
            kind: ToolConfigKind::Secret,
            default: ToolConfigValue::Text(String::new()),
            unit: None,
            min: None,
            max: None,
            options: Vec::new(),
            validate_text: None,
        }
    }

    pub fn validated_secret(
        key: &'static str,
        label: &'static str,
        help: &'static str,
        validate_text: fn(&str) -> bool,
    ) -> Self {
        Self {
            validate_text: Some(validate_text),
            ..Self::secret(key, label, help)
        }
    }

    fn accepts_text(&self, value: &str) -> bool {
        match self.kind {
            ToolConfigKind::Select => self.options.iter().any(|o| o.value == value),
            _ => value.is_empty() || self.validate_text.is_none_or(|validate| validate(value)),
        }
    }

    fn accepts_stored(&self, raw: &Value) -> bool {
        match self.kind {
            ToolConfigKind::Toggle => raw.is_boolean(),
            ToolConfigKind::Number => raw.as_i64().is_some_and(|n| {
                self.min.is_none_or(|min| n >= min) && self.max.is_none_or(|max| n <= max)
            }),
            ToolConfigKind::Select | ToolConfigKind::Text | ToolConfigKind::Secret => {
                raw.as_str().is_some_and(|s| self.accepts_text(s))
            }
        }
    }

    /// Value fed to the tool: a stored value of the right kind and range survives, anything
    /// else (missing, wrong type, out of range, removed option) falls back to the default.
    fn normalize(&self, raw: Option<&Value>) -> Value {
        match &self.default {
            ToolConfigValue::Toggle(fallback) => {
                json!(raw.and_then(Value::as_bool).unwrap_or(*fallback))
            }
            ToolConfigValue::Number(fallback) => {
                let min = self.min.unwrap_or(i64::MIN);
                let max = self.max.unwrap_or(i64::MAX);
                let value = raw
                    .and_then(Value::as_i64)
                    .map(|n| n.clamp(min, max))
                    .unwrap_or(*fallback);
                json!(value)
            }
            ToolConfigValue::Text(fallback) => {
                let value = raw
                    .and_then(Value::as_str)
                    .filter(|s| self.accepts_text(s))
                    .unwrap_or(fallback.as_str());
                json!(value)
            }
        }
    }

    /// Parse one API-provided value (always a string in the update request) into its stored
    /// JSON form, rejecting values the field's kind or bounds do not allow.
    fn parse_value(&self, raw: &str) -> AppResult<Value> {
        let text = raw.trim();
        match self.kind {
            ToolConfigKind::Toggle => match text {
                "true" | "1" => Ok(json!(true)),
                "false" | "0" => Ok(json!(false)),
                _ => Err(AppError::BadRequest(format!(
                    "「{}」只能填写 true 或 false",
                    self.label
                ))),
            },
            ToolConfigKind::Number => {
                let value: i64 = text.parse().map_err(|_| {
                    AppError::BadRequest(format!("「{}」需要填写整数", self.label))
                })?;
                let min = self.min.unwrap_or(i64::MIN);
                let max = self.max.unwrap_or(i64::MAX);
                if value < min || value > max {
                    return Err(AppError::BadRequest(format!(
                        "「{}」需要在 {min}–{max} 之间",
                        self.label
                    )));
                }
                Ok(json!(value))
            }
            ToolConfigKind::Select | ToolConfigKind::Text | ToolConfigKind::Secret => {
                if self.accepts_text(text) {
                    Ok(json!(text))
                } else {
                    Err(AppError::BadRequest(format!("「{}」取值无效", self.label)))
                }
            }
        }
    }

    fn dto(&self, current: Option<&Value>) -> ToolConfigFieldDto {
        let value = current
            .and_then(|v| match self.kind {
                ToolConfigKind::Toggle => v.as_bool().map(|b| b.to_string()),
                ToolConfigKind::Number => v.as_i64().map(|n| n.to_string()),
                ToolConfigKind::Select | ToolConfigKind::Text => v.as_str().map(str::to_owned),
                ToolConfigKind::Secret => None,
            })
            .unwrap_or_else(|| self.default.as_text());
        ToolConfigFieldDto {
            key: self.key.to_string(),
            label: self.label.to_string(),
            help: self.help.to_string(),
            kind: self.kind,
            value,
            default_value: self.default.as_text(),
            is_set: self.kind == ToolConfigKind::Secret
                && current.and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
            options: self
                .options
                .iter()
                .map(|o| ToolConfigOptionDto {
                    value: o.value.to_string(),
                    label: o.label.to_string(),
                })
                .collect(),
            min: self.min.and_then(|v| i32::try_from(v).ok()),
            max: self.max.and_then(|v| i32::try_from(v).ok()),
            unit: self.unit.map(ToString::to_string),
        }
    }
}

/// Effective, normalized config of one tool setting, handed to tools on every call.
#[derive(Clone, Default)]
pub struct ToolConfig {
    values: serde_json::Map<String, Value>,
}

impl ToolConfig {
    pub fn from_value(value: &Value) -> Self {
        Self {
            values: value.as_object().cloned().unwrap_or_default(),
        }
    }

    pub fn bool(&self, key: &str) -> Option<bool> {
        self.values.get(key).and_then(Value::as_bool)
    }

    pub fn int(&self, key: &str) -> Option<i64> {
        self.values.get(key).and_then(Value::as_i64)
    }

    pub fn text(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Value::as_str)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        self.values.get(key)
    }
}

/// Thin Tool trait shared across Web, Telegram, QQ and Routines.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn setting_key(&self) -> &'static str;
    fn description(&self) -> &'static str;
    /// Whether a scheduled routine run may call this tool. Tools that create or cancel
    /// routines stay chat-only, so a routine can never schedule or delete another routine.
    fn allowed_in_routine(&self) -> bool {
        true
    }
    /// Defaults this tool exposes on the tools page. Most tools declare none.
    fn config_fields(&self) -> Vec<ToolConfigField> {
        Vec::new()
    }
    /// Validate requirements that depend on the effective settings (for example, a selected provider).
    fn validate_config(&self, _config: &ToolConfig) -> AppResult<()> {
        Ok(())
    }
    /// Line appended to the model-facing tool description for the effective config. It must
    /// state that an explicit request in the user's current message overrides these defaults.
    fn config_prompt(&self, _config: &ToolConfig) -> Option<String> {
        None
    }
    fn parameters_schema(&self, config: &ToolConfig) -> Value;
    async fn execute(
        &self,
        ctx: &ToolContext,
        config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput>;
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: HashMap<&'static str, Arc<dyn Tool>>,
    order: Vec<&'static str>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.name();
        if !self.tools.contains_key(name) {
            self.order.push(name);
        }
        self.tools.insert(name, tool);
    }

    pub fn label_for(&self, name: &str) -> String {
        self.tools
            .get(name)
            .map(|t| t.label().to_string())
            .unwrap_or_else(|| name.to_string())
    }

    /// Config fields declared by the tool(s) of one built-in setting row, in registration order.
    pub fn config_fields_for(&self, setting_key: &str) -> Vec<ToolConfigField> {
        let mut fields: Vec<ToolConfigField> = Vec::new();
        for &name in &self.order {
            let Some(tool) = self.tools.get(name) else {
                continue;
            };
            if tool.setting_key() != setting_key {
                continue;
            }
            for field in tool.config_fields() {
                if !fields.iter().any(|f| f.key == field.key) {
                    fields.push(field);
                }
            }
        }
        fields
    }

    /// Merge stored JSON with declared defaults; unknown keys are dropped and invalid values
    /// fall back to their defaults.
    fn normalize_config(&self, setting_key: &str, stored: &Value) -> Value {
        Value::Object(
            self.config_fields_for(setting_key).iter().map(|field| {
                (field.key.to_string(), field.normalize(stored.get(field.key)))
            }).collect(),
        )
    }

    /// Effective config for a tool setting row, read fresh from the database.
    pub fn tool_config(&self, db: &Db, setting_key: &str) -> ToolConfig {
        self.effective_config(setting_key, db.get_tool_config(setting_key))
            .unwrap_or_default()
    }

    fn effective_config(&self, setting_key: &str, stored: AppResult<Value>) -> AppResult<ToolConfig> {
        if setting_key != TOOL_WEB_SEARCH {
            return Ok(ToolConfig::from_value(&self.normalize_config(
                setting_key,
                &stored.unwrap_or(Value::Null),
            )));
        }

        // Search settings determine where requests go. Never normalize a bad saved route
        // into a valid default; only genuinely absent fields may take their defaults.
        let mut stored = stored.map_err(|_| AppError::Search("搜索配置无法读取，已拒绝搜索".into()))?;
        let object = stored.as_object_mut()
            .ok_or_else(|| AppError::Search("搜索配置结构无效".into()))?;
        let mut values = serde_json::Map::new();
        for field in self.config_fields_for(setting_key) {
            let value = match object.remove(field.key) {
                Some(value) if field.accepts_stored(&value) => value,
                Some(_) => return Err(AppError::BadRequest(format!("「{}」配置无效", field.label))),
                None => field.normalize(None),
            };
            values.insert(field.key.to_string(), value);
        }
        if !object.is_empty() {
            return Err(AppError::BadRequest("搜索配置含有未知项".into()));
        }
        Ok(ToolConfig { values })
    }

    fn config_fields_dto(&self, setting_key: &str, stored: &Value) -> Vec<ToolConfigFieldDto> {
        self.config_fields_for(setting_key)
            .iter()
            .map(|field| {
                let raw = stored.get(field.key);
                let mut dto = field.dto(Some(&field.normalize(raw)));
                if setting_key == TOOL_WEB_SEARCH && raw.is_some_and(|value| !field.accepts_stored(value)) {
                    // An invalid value is not an absent/default value. Keep it editable and
                    // redact it (even a non-secret URL could contain embedded credentials).
                    dto.value.clear();
                    dto.is_set = field.kind == ToolConfigKind::Secret;
                }
                dto
            })
            .collect()
    }

    /// Apply a partial update from the settings page over the stored config and return the
    /// normalized result. Unknown keys and invalid values are rejected.
    pub fn apply_config_patch(
        &self,
        setting_key: &str,
        stored: &Value,
        patch: &BTreeMap<String, Option<String>>,
    ) -> AppResult<Value> {
        let fields = self.config_fields_for(setting_key);
        // Patching an unrelated search field must not "repair" a bad provider or proxy
        // by replacing it with the public/default route. Only replace explicitly set keys.
        let mut merged = if setting_key == TOOL_WEB_SEARCH {
            stored.as_object().cloned()
                .ok_or_else(|| AppError::BadRequest("搜索配置结构无效".into()))?
        } else {
            self.normalize_config(setting_key, stored).as_object().cloned().unwrap_or_default()
        };
        for (key, raw) in patch {
            let field = fields
                .iter()
                .find(|f| f.key == key)
                .ok_or_else(|| AppError::BadRequest("未知配置项".into()))?;
            let value = match (field.kind, raw.as_deref()) {
                (ToolConfigKind::Secret, None) => json!(""),
                (ToolConfigKind::Secret, Some(raw)) if raw.trim().is_empty() => continue,
                (_, Some(raw)) => field.parse_value(raw)?,
                (_, None) => {
                    return Err(AppError::BadRequest(format!("「{}」不能清除", field.label)));
                }
            };
            merged.insert(key.clone(), value);
        }
        Ok(Value::Object(merged))
    }

    pub fn enabled_specs(&self, db: &Db) -> Vec<ToolSpec> {
        self.enabled_specs_for(db, ToolInvocationSource::Chat)
    }

    /// Tool specs offered to the model for one turn. A routine run is handed only the tools
    /// that may run inside a routine, so the model is never even shown `create_routine` or
    /// `delete_routine` there.
    pub fn enabled_specs_for(&self, db: &Db, source: ToolInvocationSource) -> Vec<ToolSpec> {
        let mut specs = Vec::new();
        for &name in &self.order {
            let Some(tool) = self.tools.get(name) else {
                continue;
            };
            if source == ToolInvocationSource::Routine && !tool.allowed_in_routine() {
                continue;
            }
            let stored = match db.get_tool_setting(tool.setting_key()) {
                Ok(setting) if setting.enabled => setting.config,
                Err(_) if tool.setting_key() != TOOL_WEB_SEARCH => Ok(Value::Null),
                _ => continue,
            };
            let Ok(config) = self.effective_config(tool.setting_key(), stored) else {
                continue;
            };
            if tool.validate_config(&config).is_err() {
                continue;
            }
            let mut description = tool.description().to_string();
            if let Some(line) = tool.config_prompt(&config) {
                description.push('\n');
                description.push_str(&line);
            }
            specs.push(ToolSpec {
                name: tool.name().to_string(),
                description,
                parameters: tool.parameters_schema(&config),
            });
        }
        specs
    }

    pub async fn execute_call(
        &self,
        db: &Db,
        ctx: &ToolContext,
        name: &str,
        input: Value,
    ) -> (Value, ToolCallDto, Vec<String>) {
        let started = Instant::now();
        let Some(tool) = self.tools.get(name) else {
            let dto = ToolCallDto {
                id: format!("tc-{}", Uuid::new_v4().simple()),
                tool_name: name.to_string(),
                summary: "未知工具调用".to_string(),
                result_snippet: format!("未找到名为 {name} 的工具"),
                duration_label: format_duration(started.elapsed().as_millis()),
            };
            return (
                json!({ "error": format!("unknown tool: {name}") }),
                dto,
                Vec::new(),
            );
        };

        let stored = match db.get_tool_setting(tool.setting_key()) {
            Ok(setting) if setting.enabled => setting.config,
            Err(_) if tool.setting_key() == TOOL_WEB_SEARCH => {
                return failed_tool_call(tool.as_ref(), started, "搜索配置无法读取，已拒绝搜索");
            }
            _ => {
                let dto = ToolCallDto {
                    id: format!("tc-{}", Uuid::new_v4().simple()),
                    tool_name: tool.name().to_string(),
                    summary: format!("{}（已禁用）", tool.label()),
                    result_snippet: "该工具当前在「灵魂与能力」中被关闭".to_string(),
                    duration_label: format_duration(started.elapsed().as_millis()),
                };
                return (
                    json!({ "error": "该工具已在控制面板关闭，请直接用自然语言说明无法使用。" }),
                    dto,
                    Vec::new(),
                );
            }
        };

        // Permissions are enforced here, at the one place every caller passes through, so a
        // model that names a tool it was never offered still cannot run it.
        let denial = match tool_policy(db, ctx) {
            Ok(policy) => tool_denial(tool.as_ref(), policy.as_ref(), ctx.invocation_source),
            Err(_) => Some("无法确认当前会话权限，已拒绝工具调用"),
        };
        if let Some(reason) = denial {
            let dto = ToolCallDto {
                id: format!("tc-{}", Uuid::new_v4().simple()),
                tool_name: tool.name().to_string(),
                summary: format!("{}（已拒绝）", tool.label()),
                result_snippet: reason.to_string(),
                duration_label: format_duration(started.elapsed().as_millis()),
            };
            return (json!({ "error": reason }), dto, Vec::new());
        }

        let output = match self.effective_config(tool.setting_key(), stored) {
            Ok(config) => tool.execute(ctx, &config, input).await,
            Err(err) => Err(err),
        };
        match output {
            Ok(out) => {
                let dto = ToolCallDto {
                    id: format!("tc-{}", Uuid::new_v4().simple()),
                    tool_name: tool.name().to_string(),
                    summary: out.summary,
                    result_snippet: out.result_snippet,
                    duration_label: format_duration(started.elapsed().as_millis()),
                };
                (out.content_for_llm, dto, out.media_paths)
            }
            Err(err) => failed_tool_call(tool.as_ref(), started, &err.to_string()),
        }
    }
}

fn failed_tool_call(tool: &dyn Tool, started: Instant, message: &str) -> (Value, ToolCallDto, Vec<String>) {
    let dto = ToolCallDto {
        id: format!("tc-{}", Uuid::new_v4().simple()),
        tool_name: tool.name().to_string(),
        summary: format!("{}失败", tool.label()),
        result_snippet: truncate_chars(message, 120),
        duration_label: format_duration(started.elapsed().as_millis()),
    };
    (json!({ "error": message }), dto, Vec::new())
}

fn tool_policy(db: &Db, ctx: &ToolContext) -> AppResult<Option<ChatPolicyDto>> {
    if ctx.channel == ChannelKind::Web {
        return Ok(None);
    }
    let conv = db
        .get_conversation(&ctx.conversation_id)?
        .filter(|conv| conv.channel == ctx.channel)
        .ok_or_else(|| AppError::NotFound("来源会话不存在".into()))?;
    let external_id = conv
        .external_id
        .as_deref()
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| AppError::NotFound("外部会话未关联".into()))?;
    db.get_chat_policy_for_conversation(&conv.id, conv.channel, external_id, conv.is_group, &conv.title)
        .map(Some)
}

/// Why this call must not run, in the user-facing words handed back to the model.
fn tool_denial(
    tool: &dyn Tool,
    policy: Option<&ChatPolicyDto>,
    source: ToolInvocationSource,
) -> Option<&'static str> {
    if source == ToolInvocationSource::Routine && !tool.allowed_in_routine() {
        return Some("定时任务执行过程中不能创建或取消定时任务");
    }
    let policy = policy?;
    if !policy.allow_tools {
        return Some("当前会话已关闭全部工具能力");
    }
    match tool.setting_key() {
        TOOL_GENERATE_IMAGE if !policy.allow_image_gen => Some("当前会话已关闭生图能力"),
        TOOL_ROUTINE_OPS if !policy.allow_routine_tools => Some("当前会话已关闭定时任务能力"),
        _ => None,
    }
}

/// List the tool settings page rows: stored switches plus the config fields declared by the
/// registry, filled with each tool's effective values.
pub fn list_tool_settings(db: &Db, registry: &ToolRegistry) -> AppResult<Vec<ToolSettingDto>> {
    db.list_tool_settings()?.into_iter().map(|(mut row, stored)| {
        if row.name == TOOL_WEB_SEARCH {
            match stored {
                Ok(stored) => {
                    row.config = registry.config_fields_dto(&row.name, &stored);
                    if let Some(tool) = registry.tools.get(TOOL_WEB_SEARCH)
                        && let Err(err) = registry.effective_config(&row.name, Ok(stored))
                            .and_then(|config| tool.validate_config(&config))
                    {
                        row.available = false;
                        row.hint = Some(err.to_string());
                    }
                }
                Err(_) => {
                    row.available = false;
                    row.hint = Some("搜索配置无法读取".into());
                }
            }
        } else {
            row.config = registry.config_fields_dto(&row.name, &stored?);
        }
        Ok(row)
    }).collect()
}

/// Apply a settings page update (switch and/or config) and return the refreshed rows.
pub fn update_tool_setting(
    db: &Db,
    registry: &ToolRegistry,
    name: &str,
    req: &UpdateToolSettingRequest,
) -> AppResult<Vec<ToolSettingDto>> {
    db.update_tool_setting(name, req.enabled, req.config.as_ref().map(|patch| {
        move |stored: &Value| registry.apply_config_patch(name, stored, patch)
    }))?;
    list_tool_settings(db, registry)
}

pub fn format_duration(ms: u128) -> String {
    if ms < 1000 {
        format!("{ms}ms")
    } else {
        format!("{:.1}s", ms as f64 / 1000.0)
    }
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(max_chars).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::soul::TOOL_GENERATE_IMAGE;
    use crate::types::UpdateChatPolicyRequest;

    /// Minimal tool declaring all three config field kinds under a real built-in setting key.
    struct ConfigProbeTool;

    #[async_trait]
    impl Tool for ConfigProbeTool {
        fn name(&self) -> &'static str {
            "probe_tool"
        }

        fn label(&self) -> &'static str {
            "探针"
        }

        fn setting_key(&self) -> &'static str {
            TOOL_GENERATE_IMAGE
        }

        fn description(&self) -> &'static str {
            "测试用工具。"
        }

        fn config_fields(&self) -> Vec<ToolConfigField> {
            vec![
                ToolConfigField::number("retries", "重试次数", 3, 0, 5, "次", "失败后的重试次数"),
                ToolConfigField::toggle("quote", "引用原消息", true, "是否引用原消息"),
                ToolConfigField::select(
                    "size",
                    "默认尺寸",
                    "1024x1024",
                    &[("1024x1024", "方形"), ("1792x1024", "横版")],
                    "默认图片尺寸",
                ),
            ]
        }

        fn config_prompt(&self, config: &ToolConfig) -> Option<String> {
            Some(format!(
                "当前默认配置：重试 {} 次；尺寸 {}。用户明确要求时以用户为准。",
                config.int("retries").unwrap_or(3),
                config.text("size").unwrap_or("1024x1024")
            ))
        }

        fn parameters_schema(&self, config: &ToolConfig) -> Value {
            json!({
                "type": "object",
                "properties": {
                    "retries": {
                        "type": "integer",
                        "description": format!("默认 {}", config.int("retries").unwrap_or(3))
                    }
                }
            })
        }

        async fn execute(
            &self,
            _ctx: &ToolContext,
            config: &ToolConfig,
            _input: Value,
        ) -> AppResult<ToolOutput> {
            Ok(ToolOutput {
                content_for_llm: json!({
                    "retries": config.int("retries"),
                    "quote": config.bool("quote"),
                    "size": config.text("size"),
                }),
                summary: "探针已执行".to_string(),
                result_snippet: "ok".to_string(),
                media_paths: Vec::new(),
            })
        }
    }

    fn probe_setup() -> (Db, ToolRegistry) {
        let db = Db::open_in_memory().unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(ConfigProbeTool));
        (db, registry)
    }

    /// Tool on the routine setting row that only a chat turn may run, the same shape as the
    /// real `create_routine` / `delete_routine`.
    struct RoutineProbeTool;

    #[async_trait]
    impl Tool for RoutineProbeTool {
        fn name(&self) -> &'static str {
            "routine_probe"
        }

        fn label(&self) -> &'static str {
            "定时任务探针"
        }

        fn setting_key(&self) -> &'static str {
            TOOL_ROUTINE_OPS
        }

        fn description(&self) -> &'static str {
            "测试用工具。"
        }

        fn allowed_in_routine(&self) -> bool {
            false
        }

        fn parameters_schema(&self, _config: &ToolConfig) -> Value {
            json!({ "type": "object", "properties": {} })
        }

        async fn execute(
            &self,
            _ctx: &ToolContext,
            _config: &ToolConfig,
            _input: Value,
        ) -> AppResult<ToolOutput> {
            Ok(ToolOutput {
                content_for_llm: json!({ "ran": true }),
                summary: "定时任务探针已执行".to_string(),
                result_snippet: "ok".to_string(),
                media_paths: Vec::new(),
            })
        }
    }

    /// Store the two switches under test on the conversation's Telegram policy row.
    fn store_tool_policy(db: &Db, allow_tools: bool, allow_routine_tools: bool) {
        let existing = db
            .get_chat_policy(ChannelKind::Telegram, "group:-1001", true, "家庭群")
            .unwrap();
        db.update_chat_policy(&UpdateChatPolicyRequest {
            channel: ChannelKind::Telegram,
            external_id: "group:-1001".to_string(),
            is_group: true,
            reply_mode: existing.reply_mode,
            cooldown_seconds: existing.cooldown_seconds,
            daily_proactive_limit: existing.daily_proactive_limit,
            quiet_hours_start: existing.quiet_hours_start,
            quiet_hours_end: existing.quiet_hours_end,
            trigger_keywords: Some(existing.trigger_keywords),
            context_history_limit: Some(existing.context_history_limit),
            reply_length: Some(existing.reply_length),
            custom_instruction: Some(existing.custom_instruction),
            allow_tools: Some(allow_tools),
            allow_image_gen: Some(existing.allow_image_gen),
            allow_routine_tools: Some(allow_routine_tools),
            enable_memory_digest: Some(existing.enable_memory_digest),
            allow_cross_chat_memory: Some(existing.allow_cross_chat_memory),
        })
        .unwrap();
    }

    fn field<'a>(dto: &'a [ToolConfigFieldDto], key: &str) -> &'a ToolConfigFieldDto {
        dto.iter().find(|f| f.key == key).expect("field declared")
    }

    fn patch(pairs: &[(&str, &str)]) -> BTreeMap<String, Option<String>> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), Some(v.to_string())))
            .collect()
    }

    #[test]
    fn defaults_are_reported_and_assembled_into_the_tool_prompt() {
        let (db, registry) = probe_setup();
        let rows = list_tool_settings(&db, &registry).unwrap();
        let row = rows.iter().find(|r| r.name == TOOL_GENERATE_IMAGE).unwrap();
        assert_eq!(field(&row.config, "retries").value, "3");
        assert_eq!(field(&row.config, "retries").default_value, "3");
        assert_eq!(field(&row.config, "quote").value, "true");
        assert_eq!(field(&row.config, "size").value, "1024x1024");
        assert_eq!(field(&row.config, "size").options.len(), 2);

        let specs = registry.enabled_specs(&db);
        let spec = specs.iter().find(|s| s.name == "probe_tool").unwrap();
        assert!(spec.description.starts_with("测试用工具。\n"));
        assert!(spec.description.contains("重试 3 次；尺寸 1024x1024"));
        assert_eq!(spec.parameters["properties"]["retries"]["description"], "默认 3");
    }

    #[test]
    fn config_patch_updates_values_and_rejects_invalid_input() {
        let (db, registry) = probe_setup();
        let request = |pairs: &[(&str, &str)]| UpdateToolSettingRequest {
            enabled: None,
            config: Some(patch(pairs)),
        };

        let rows =
            update_tool_setting(&db, &registry, TOOL_GENERATE_IMAGE, &request(&[("retries", "5")]))
                .unwrap();
        let row = rows.iter().find(|r| r.name == TOOL_GENERATE_IMAGE).unwrap();
        assert_eq!(field(&row.config, "retries").value, "5");
        // Other fields keep their defaults when only one key is patched.
        assert_eq!(field(&row.config, "quote").value, "true");
        let specs = registry.enabled_specs(&db);
        let spec = specs.iter().find(|s| s.name == "probe_tool").unwrap();
        assert!(spec.description.contains("重试 5 次"));
        assert_eq!(spec.parameters["properties"]["retries"]["description"], "默认 5");

        // Out-of-range, unknown-key and wrong-type patches are rejected and leave the row intact.
        assert!(matches!(
            update_tool_setting(&db, &registry, TOOL_GENERATE_IMAGE, &request(&[("retries", "9")])),
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            update_tool_setting(&db, &registry, TOOL_GENERATE_IMAGE, &request(&[("nope", "1")])),
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            update_tool_setting(&db, &registry, TOOL_GENERATE_IMAGE, &request(&[("size", "1x1")])),
            Err(AppError::BadRequest(_))
        ));
        assert!(matches!(
            update_tool_setting(&db, &registry, "not_a_tool", &request(&[("retries", "1")])),
            Err(AppError::NotFound(_))
        ));
        let stored = db.get_tool_config(TOOL_GENERATE_IMAGE).unwrap();
        assert_eq!(stored["retries"], 5);

        // Valid toggle and select values persist and reach the tool on the next call.
        update_tool_setting(
            &db,
            &registry,
            TOOL_GENERATE_IMAGE,
            &request(&[("quote", "false"), ("size", "1792x1024")]),
        )
        .unwrap();
        let config = registry.tool_config(&db, TOOL_GENERATE_IMAGE);
        assert_eq!(config.bool("quote"), Some(false));
        assert_eq!(config.text("size"), Some("1792x1024"));
    }

    #[test]
    fn stored_config_is_normalized_against_declared_fields() {
        let (db, registry) = probe_setup();
        db.patch_tool_config(TOOL_GENERATE_IMAGE, |_| {
            Ok(json!({ "retries": 99, "quote": "yes", "size": "1x1", "legacy": true }))
        })
        .unwrap();
        let config = registry.tool_config(&db, TOOL_GENERATE_IMAGE);
        assert_eq!(config.int("retries"), Some(5));
        assert_eq!(config.bool("quote"), Some(true));
        assert_eq!(config.text("size"), Some("1024x1024"));
        assert_eq!(config.text("legacy"), None);
    }

    #[tokio::test]
    async fn execute_call_hands_the_effective_config_to_the_tool() {
        let (db, registry) = probe_setup();
        update_tool_setting(
            &db,
            &registry,
            TOOL_GENERATE_IMAGE,
            &UpdateToolSettingRequest {
                enabled: None,
                config: Some(patch(&[("retries", "4"), ("quote", "false")])),
            },
        )
        .unwrap();
        let ctx = ToolContext {
            conversation_id: "c1".to_string(),
            conversation_title: "测试".to_string(),
            channel: ChannelKind::Web,
            is_group: false,
            speaker_name: "你".to_string(),
            speaker_handle: None,
            invocation_source: ToolInvocationSource::Chat,
        };
        let (result, dto, _) = registry
            .execute_call(&db, &ctx, "probe_tool", json!({}))
            .await;
        assert_eq!(dto.summary, "探针已执行");
        assert_eq!(result["retries"], 4);
        assert_eq!(result["quote"], false);
        assert_eq!(result["size"], "1024x1024");
    }

    /// The conversation's switches and the invocation source are enforced where the call
    /// actually executes, so a tool the model was never offered still cannot run.
    #[tokio::test]
    async fn the_execution_entry_refuses_forbidden_tools_and_sources() {
        let db = Db::open_in_memory().unwrap();
        let mut registry = ToolRegistry::new();
        registry.register(Arc::new(RoutineProbeTool));
        let conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "group:-1001",
                "家庭群",
                true,
                "小满",
            )
            .unwrap();
        let ctx = |source| ToolContext {
            conversation_id: conv.id.clone(),
            conversation_title: conv.title.clone(),
            channel: ChannelKind::Telegram,
            is_group: true,
            speaker_name: "小满".to_string(),
            speaker_handle: None,
            invocation_source: source,
        };

        // Conversation switch off: refused even in a chat turn.
        store_tool_policy(&db, true, false);
        let (result, dto, _) = registry
            .execute_call(
                &db,
                &ctx(ToolInvocationSource::Chat),
                "routine_probe",
                json!({}),
            )
            .await;
        assert_eq!(result["error"], "当前会话已关闭定时任务能力");
        assert!(result.get("ran").is_none());
        assert!(dto.summary.contains("已拒绝"));

        // Everything else on: a routine run is refused on the source alone.
        store_tool_policy(&db, true, true);
        let (result, _, _) = registry
            .execute_call(
                &db,
                &ctx(ToolInvocationSource::Routine),
                "routine_probe",
                json!({}),
            )
            .await;
        assert_eq!(result["error"], "定时任务执行过程中不能创建或取消定时任务");
        assert!(result.get("ran").is_none());

        // All tools off: refused regardless of the tool's own switch.
        store_tool_policy(&db, false, true);
        let (result, _, _) = registry
            .execute_call(
                &db,
                &ctx(ToolInvocationSource::Chat),
                "routine_probe",
                json!({}),
            )
            .await;
        assert_eq!(result["error"], "当前会话已关闭全部工具能力");
        assert!(result.get("ran").is_none());

        // The same call runs once the conversation allows tools again.
        store_tool_policy(&db, true, true);
        let (result, dto, _) = registry
            .execute_call(
                &db,
                &ctx(ToolInvocationSource::Chat),
                "routine_probe",
                json!({}),
            )
            .await;
        assert_eq!(result["ran"], true);
        assert_eq!(dto.summary, "定时任务探针已执行");

        // And the model is never even shown the tool inside a routine run.
        let offered = |source| {
            registry
                .enabled_specs_for(&db, source)
                .into_iter()
                .any(|s| s.name == "routine_probe")
        };
        assert!(offered(ToolInvocationSource::Chat));
        assert!(!offered(ToolInvocationSource::Routine));

        db.delete_conversations(std::slice::from_ref(&conv.id), false).unwrap();
        let (output, _, _) = registry.execute_call(
            &db, &ctx(ToolInvocationSource::Chat), "routine_probe", json!({}),
        ).await;
        assert!(output.get("error").is_some());
    }
}

