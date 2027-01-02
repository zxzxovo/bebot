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

/// Distinguishes live chat turns from scheduled routine runs (which are narrower callers).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolInvocationSource { Chat, Routine }

#[derive(Debug, Clone)]
pub struct ToolContext {
    pub conversation_id: String,
    pub conversation_title: String,
    pub channel: ChannelKind,
    pub is_group: bool,
    pub speaker_name: String,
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

#[derive(Debug, Clone, PartialEq)]
pub enum ToolConfigValue { Toggle(bool), Number(i64), Text(String) }

impl ToolConfigValue {
    fn as_text(&self) -> String {
        match self {
            Self::Toggle(v) => v.to_string(),
            Self::Number(v) => v.to_string(),
            Self::Text(v) => v.clone(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ToolConfigOption { pub value: &'static str, pub label: &'static str }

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
    fn base(key: &'static str, label: &'static str, help: &'static str, kind: ToolConfigKind, default: ToolConfigValue) -> Self {
        Self { key, label, help, kind, default, unit: None, min: None, max: None, options: Vec::new(), validate_text: None }
    }

    pub fn toggle(key: &'static str, label: &'static str, default: bool, help: &'static str) -> Self {
        Self::base(key, label, help, ToolConfigKind::Toggle, ToolConfigValue::Toggle(default))
    }

    #[allow(clippy::too_many_arguments)]
    pub fn number(key: &'static str, label: &'static str, default: i64, min: i64, max: i64, unit: &'static str, help: &'static str) -> Self {
        Self { unit: Some(unit), min: Some(min), max: Some(max), ..Self::base(key, label, help, ToolConfigKind::Number, ToolConfigValue::Number(default)) }
    }

    pub fn select(key: &'static str, label: &'static str, default: &'static str, options: &[(&'static str, &'static str)], help: &'static str) -> Self {
        Self {
            options: options.iter().map(|&(value, label)| ToolConfigOption { value, label }).collect(),
            ..Self::base(key, label, help, ToolConfigKind::Select, ToolConfigValue::Text(default.to_string()))
        }
    }

    pub fn secret(key: &'static str, label: &'static str, help: &'static str) -> Self {
        Self::base(key, label, help, ToolConfigKind::Secret, ToolConfigValue::Text(String::new()))
    }

    pub fn text(key: &'static str, label: &'static str, help: &'static str, validate_text: fn(&str) -> bool) -> Self {
        Self { kind: ToolConfigKind::Text, validate_text: Some(validate_text), ..Self::secret(key, label, help) }
    }

    pub fn validated_secret(key: &'static str, label: &'static str, help: &'static str, validate_text: fn(&str) -> bool) -> Self {
        Self { validate_text: Some(validate_text), ..Self::secret(key, label, help) }
    }

    fn accepts_text(&self, value: &str) -> bool {
        match self.kind {
            ToolConfigKind::Select => self.options.iter().any(|o| o.value == value),
            _ => value.is_empty() || self.validate_text.is_none_or(|v| v(value)),
        }
    }

    fn accepts_stored(&self, raw: &Value) -> bool {
        match self.kind {
            ToolConfigKind::Toggle => raw.is_boolean(),
            ToolConfigKind::Number => raw.as_i64().is_some_and(|n| self.min.is_none_or(|m| n >= m) && self.max.is_none_or(|m| n <= m)),
            ToolConfigKind::Select | ToolConfigKind::Text | ToolConfigKind::Secret => raw.as_str().is_some_and(|s| self.accepts_text(s)),
        }
    }

    fn normalize(&self, raw: Option<&Value>) -> Value {
        match &self.default {
            ToolConfigValue::Toggle(fb) => json!(raw.and_then(Value::as_bool).unwrap_or(*fb)),
            ToolConfigValue::Number(fb) => {
                let (min, max) = (self.min.unwrap_or(i64::MIN), self.max.unwrap_or(i64::MAX));
                json!(raw.and_then(Value::as_i64).map(|n| n.clamp(min, max)).unwrap_or(*fb))
            }
            ToolConfigValue::Text(fb) => json!(raw.and_then(Value::as_str).filter(|s| self.accepts_text(s)).unwrap_or(fb.as_str())),
        }
    }

    fn parse_value(&self, raw: &str) -> AppResult<Value> {
        let text = raw.trim();
        match self.kind {
            ToolConfigKind::Toggle => match text {
                "true" | "1" => Ok(json!(true)),
                "false" | "0" => Ok(json!(false)),
                _ => Err(AppError::BadRequest(format!("「{}」只能填写 true 或 false", self.label))),
            },
            ToolConfigKind::Number => {
                let v: i64 = text.parse().map_err(|_| AppError::BadRequest(format!("「{}」需要填写整数", self.label)))?;
                let (min, max) = (self.min.unwrap_or(i64::MIN), self.max.unwrap_or(i64::MAX));
                if v < min || v > max { return Err(AppError::BadRequest(format!("「{}」需要在 {min}–{max} 之间", self.label))); }
                Ok(json!(v))
            }
            ToolConfigKind::Select | ToolConfigKind::Text | ToolConfigKind::Secret => {
                if self.accepts_text(text) { Ok(json!(text)) } else { Err(AppError::BadRequest(format!("「{}」取值无效", self.label))) }
            }
        }
    }

    fn dto(&self, current: Option<&Value>) -> ToolConfigFieldDto {
        let value = current.and_then(|v| match self.kind {
            ToolConfigKind::Toggle => v.as_bool().map(|b| b.to_string()),
            ToolConfigKind::Number => v.as_i64().map(|n| n.to_string()),
            ToolConfigKind::Select | ToolConfigKind::Text => v.as_str().map(str::to_owned),
            ToolConfigKind::Secret => None,
        }).unwrap_or_else(|| self.default.as_text());
        ToolConfigFieldDto {
            key: self.key.into(), label: self.label.into(), help: self.help.into(), kind: self.kind,
            value, default_value: self.default.as_text(),
            is_set: self.kind == ToolConfigKind::Secret && current.and_then(Value::as_str).is_some_and(|s| !s.is_empty()),
            options: self.options.iter().map(|o| ToolConfigOptionDto { value: o.value.into(), label: o.label.into() }).collect(),
            min: self.min.and_then(|v| i32::try_from(v).ok()),
            max: self.max.and_then(|v| i32::try_from(v).ok()),
            unit: self.unit.map(Into::into),
        }
    }
}

#[derive(Clone, Default)]
pub struct ToolConfig { values: serde_json::Map<String, Value> }

impl ToolConfig {
    pub fn from_value(value: &Value) -> Self { Self { values: value.as_object().cloned().unwrap_or_default() } }
    pub fn bool(&self, key: &str) -> Option<bool> { self.values.get(key).and_then(Value::as_bool) }
    pub fn int(&self, key: &str) -> Option<i64> { self.values.get(key).and_then(Value::as_i64) }
    pub fn text(&self, key: &str) -> Option<&str> { self.get(key).and_then(Value::as_str) }
    pub(crate) fn get(&self, key: &str) -> Option<&Value> { self.values.get(key) }
}

/// Thin Tool trait shared across Web, Telegram, QQ and Routines.
#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn label(&self) -> &'static str;
    fn setting_key(&self) -> &'static str;
    fn description(&self) -> &'static str;
    fn allowed_in_routine(&self) -> bool { true }
    fn config_fields(&self) -> Vec<ToolConfigField> { Vec::new() }
    fn validate_config(&self, _config: &ToolConfig) -> AppResult<()> { Ok(()) }
    fn config_prompt(&self, _config: &ToolConfig) -> Option<String> { None }
    fn parameters_schema(&self, config: &ToolConfig) -> Value;
    async fn execute(&self, ctx: &ToolContext, config: &ToolConfig, input: Value) -> AppResult<ToolOutput>;
}

#[derive(Clone, Default)]
pub struct ToolRegistry {
    tools: HashMap<&'static str, Arc<dyn Tool>>,
    order: Vec<&'static str>,
}

impl ToolRegistry {
    pub fn new() -> Self { Self::default() }

    pub fn register(&mut self, tool: Arc<dyn Tool>) {
        let name = tool.name();
        if !self.tools.contains_key(name) { self.order.push(name); }
        self.tools.insert(name, tool);
    }

    pub fn label_for(&self, name: &str) -> String {
        self.tools.get(name).map_or_else(|| name.to_string(), |t| t.label().to_string())
    }

    pub fn config_fields_for(&self, setting_key: &str) -> Vec<ToolConfigField> {
        let mut fields: Vec<ToolConfigField> = Vec::new();
        for tool in self.order.iter().filter_map(|n| self.tools.get(n)).filter(|t| t.setting_key() == setting_key) {
            for field in tool.config_fields() {
                if !fields.iter().any(|f| f.key == field.key) { fields.push(field); }
            }
        }
        fields
    }

    fn normalize_config(&self, setting_key: &str, stored: &Value) -> Value {
        Value::Object(self.config_fields_for(setting_key).iter().map(|f| (f.key.into(), f.normalize(stored.get(f.key)))).collect())
    }

    pub fn tool_config(&self, db: &Db, setting_key: &str) -> ToolConfig {
        self.effective_config(setting_key, db.get_tool_config(setting_key)).unwrap_or_default()
    }

    fn effective_config(&self, setting_key: &str, stored: AppResult<Value>) -> AppResult<ToolConfig> {
        if setting_key != TOOL_WEB_SEARCH {
            return Ok(ToolConfig::from_value(&self.normalize_config(setting_key, &stored.unwrap_or(Value::Null))));
        }
        // Search settings control request routing; reject invalid saved values instead of defaulting.
        let mut stored = stored.map_err(|_| AppError::Search("搜索配置无法读取，已拒绝搜索".into()))?;
        let object = stored.as_object_mut().ok_or_else(|| AppError::Search("搜索配置结构无效".into()))?;
        let mut values = serde_json::Map::new();
        for field in self.config_fields_for(setting_key) {
            let value = match object.remove(field.key) {
                Some(v) if field.accepts_stored(&v) => v,
                Some(_) => return Err(AppError::BadRequest(format!("「{}」配置无效", field.label))),
                None => field.normalize(None),
            };
            values.insert(field.key.into(), value);
        }
        if !object.is_empty() { return Err(AppError::BadRequest("搜索配置含有未知项".into())); }
        Ok(ToolConfig { values })
    }

    fn config_fields_dto(&self, setting_key: &str, stored: &Value) -> Vec<ToolConfigFieldDto> {
        self.config_fields_for(setting_key).iter().map(|field| {
            let raw = stored.get(field.key);
            let mut dto = field.dto(Some(&field.normalize(raw)));
            if setting_key == TOOL_WEB_SEARCH && raw.is_some_and(|v| !field.accepts_stored(v)) {
                dto.value.clear();
                dto.is_set = field.kind == ToolConfigKind::Secret;
            }
            dto
        }).collect()
    }

    pub fn apply_config_patch(&self, setting_key: &str, stored: &Value, patch: &BTreeMap<String, Option<String>>) -> AppResult<Value> {
        let fields = self.config_fields_for(setting_key);
        let mut merged = if setting_key == TOOL_WEB_SEARCH {
            stored.as_object().cloned().ok_or_else(|| AppError::BadRequest("搜索配置结构无效".into()))?
        } else {
            self.normalize_config(setting_key, stored).as_object().cloned().unwrap_or_default()
        };
        for (key, raw) in patch {
            let field = fields.iter().find(|f| f.key == key).ok_or_else(|| AppError::BadRequest("未知配置项".into()))?;
            let value = match (field.kind, raw.as_deref()) {
                (ToolConfigKind::Secret, None) => json!(""),
                (ToolConfigKind::Secret, Some(raw)) if raw.trim().is_empty() => continue,
                (_, Some(raw)) => field.parse_value(raw)?,
                (_, None) => return Err(AppError::BadRequest(format!("「{}」不能清除", field.label))),
            };
            merged.insert(key.clone(), value);
        }
        Ok(Value::Object(merged))
    }

    pub fn enabled_specs(&self, db: &Db) -> Vec<ToolSpec> { self.enabled_specs_for(db, ToolInvocationSource::Chat) }

    pub fn enabled_specs_for(&self, db: &Db, source: ToolInvocationSource) -> Vec<ToolSpec> {
        self.order.iter().filter_map(|n| self.tools.get(n)).filter_map(|tool| {
            if source == ToolInvocationSource::Routine && !tool.allowed_in_routine() { return None; }
            let stored = match db.get_tool_setting(tool.setting_key()) {
                Ok(s) if s.enabled => s.config,
                Err(_) if tool.setting_key() != TOOL_WEB_SEARCH => Ok(Value::Null),
                _ => return None,
            };
            let config = self.effective_config(tool.setting_key(), stored).ok()?;
            tool.validate_config(&config).ok()?;
            let mut description = tool.description().to_string();
            if let Some(line) = tool.config_prompt(&config) { description.push('\n'); description.push_str(&line); }
            Some(ToolSpec { name: tool.name().into(), description, parameters: tool.parameters_schema(&config) })
        }).collect()
    }

    pub async fn execute_call(&self, db: &Db, ctx: &ToolContext, name: &str, input: Value) -> (Value, ToolCallDto, Vec<String>) {
        let started = Instant::now();
        let Some(tool) = self.tools.get(name) else {
            return (json!({ "error": format!("unknown tool: {name}") }), call_dto(name, "未知工具调用", format!("未找到名为 {name} 的工具"), started), Vec::new());
        };
        let reject = |summary: String, snippet: &str, err: &str| {
            (json!({ "error": err }), call_dto(tool.name(), summary, snippet, started), Vec::new())
        };
        let stored = match db.get_tool_setting(tool.setting_key()) {
            Ok(s) if s.enabled => s.config,
            Err(_) if tool.setting_key() == TOOL_WEB_SEARCH => return failed_tool_call(tool.as_ref(), started, "搜索配置无法读取，已拒绝搜索"),
            _ => return reject(format!("{}（已禁用）", tool.label()), "该工具当前在「灵魂与能力」中被关闭", "该工具已在控制面板关闭，请直接用自然语言说明无法使用。"),
        };
        let denial = match tool_policy(db, ctx) {
            Ok(policy) => tool_denial(tool.as_ref(), policy.as_ref(), ctx.invocation_source),
            Err(_) => Some("无法确认当前会话权限，已拒绝工具调用"),
        };
        if let Some(reason) = denial {
            return reject(format!("{}（已拒绝）", tool.label()), reason, reason);
        }
        let output = match self.effective_config(tool.setting_key(), stored) {
            Ok(config) => tool.execute(ctx, &config, input).await,
            Err(err) => Err(err),
        };
        match output {
            Ok(out) => (out.content_for_llm, call_dto(tool.name(), out.summary, out.result_snippet, started), out.media_paths),
            Err(err) => failed_tool_call(tool.as_ref(), started, &err.to_string()),
        }
    }
}

pub(crate) fn call_dto(tool_name: impl Into<String>, summary: impl Into<String>, result_snippet: impl Into<String>, started: Instant) -> ToolCallDto {
    ToolCallDto {
        id: format!("tc-{}", Uuid::new_v4().simple()),
        tool_name: tool_name.into(),
        summary: summary.into(),
        result_snippet: result_snippet.into(),
        duration_label: format_duration(started.elapsed().as_millis()),
    }
}

fn failed_tool_call(tool: &dyn Tool, started: Instant, message: &str) -> (Value, ToolCallDto, Vec<String>) {
    (json!({ "error": message }), call_dto(tool.name(), format!("{}失败", tool.label()), truncate_chars(message, 120), started), Vec::new())
}

fn tool_policy(db: &Db, ctx: &ToolContext) -> AppResult<Option<ChatPolicyDto>> {
    if ctx.channel == ChannelKind::Web { return Ok(None); }
    let conv = db.get_conversation(&ctx.conversation_id)?.filter(|c| c.channel == ctx.channel)
        .ok_or_else(|| AppError::NotFound("来源会话不存在".into()))?;
    let ext = conv.external_id.as_deref().filter(|id| !id.trim().is_empty())
        .ok_or_else(|| AppError::NotFound("外部会话未关联".into()))?;
    db.get_chat_policy_for_conversation(&conv.id, conv.channel, ext, conv.is_group, &conv.title).map(Some)
}

fn tool_denial(tool: &dyn Tool, policy: Option<&ChatPolicyDto>, source: ToolInvocationSource) -> Option<&'static str> {
    if source == ToolInvocationSource::Routine && !tool.allowed_in_routine() {
        return Some("定时任务执行过程中不能创建或取消定时任务");
    }
    let policy = policy?;
    if !policy.allow_tools { return Some("当前会话已关闭全部工具能力"); }
    match tool.setting_key() {
        TOOL_GENERATE_IMAGE if !policy.allow_image_gen => Some("当前会话已关闭生图能力"),
        TOOL_ROUTINE_OPS if !policy.allow_routine_tools => Some("当前会话已关闭定时任务能力"),
        _ => None,
    }
}

pub fn list_tool_settings(db: &Db, registry: &ToolRegistry) -> AppResult<Vec<ToolSettingDto>> {
    db.list_tool_settings()?.into_iter().map(|(mut row, stored)| {
        if row.name == TOOL_WEB_SEARCH {
            match stored {
                Ok(stored) => {
                    row.config = registry.config_fields_dto(&row.name, &stored);
                    if let Some(tool) = registry.tools.get(TOOL_WEB_SEARCH)
                        && let Err(err) = registry.effective_config(&row.name, Ok(stored)).and_then(|c| tool.validate_config(&c))
                    {
                        row.available = false;
                        row.hint = Some(err.to_string());
                    }
                }
                Err(_) => { row.available = false; row.hint = Some("搜索配置无法读取".into()); }
            }
        } else {
            row.config = registry.config_fields_dto(&row.name, &stored?);
        }
        Ok(row)
    }).collect()
}

pub fn update_tool_setting(db: &Db, registry: &ToolRegistry, name: &str, req: &UpdateToolSettingRequest) -> AppResult<Vec<ToolSettingDto>> {
    db.update_tool_setting(name, req.enabled, req.config.as_ref().map(|p| move |s: &Value| registry.apply_config_patch(name, s, p)))?;
    list_tool_settings(db, registry)
}

pub fn format_duration(ms: u128) -> String {
    if ms < 1000 { format!("{ms}ms") } else { format!("{:.1}s", ms as f64 / 1000.0) }
}

pub fn truncate_chars(s: &str, max_chars: usize) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= max_chars { trimmed.to_string() } else { format!("{}…", trimmed.chars().take(max_chars).collect::<String>()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::UpdateChatPolicyRequest;

    struct ConfigProbeTool;
    #[async_trait]
    impl Tool for ConfigProbeTool {
        fn name(&self) -> &'static str { "probe_tool" }
        fn label(&self) -> &'static str { "探针" }
        fn setting_key(&self) -> &'static str { TOOL_GENERATE_IMAGE }
        fn description(&self) -> &'static str { "测试用工具。" }
        fn config_fields(&self) -> Vec<ToolConfigField> {
            vec![
                ToolConfigField::number("retries", "重试次数", 3, 0, 5, "次", "失败后的重试次数"),
                ToolConfigField::toggle("quote", "引用原消息", true, "是否引用原消息"),
                ToolConfigField::select("size", "默认尺寸", "1024x1024", &[("1024x1024", "方形"), ("1792x1024", "横版")], "默认图片尺寸"),
            ]
        }
        fn config_prompt(&self, cfg: &ToolConfig) -> Option<String> {
            Some(format!("当前默认配置：重试 {} 次；尺寸 {}。用户明确要求时以用户为准。", cfg.int("retries").unwrap_or(3), cfg.text("size").unwrap_or("1024x1024")))
        }
        fn parameters_schema(&self, cfg: &ToolConfig) -> Value {
            json!({ "type": "object", "properties": { "retries": { "type": "integer", "description": format!("默认 {}", cfg.int("retries").unwrap_or(3)) } } })
        }
        async fn execute(&self, _: &ToolContext, cfg: &ToolConfig, _: Value) -> AppResult<ToolOutput> {
            Ok(ToolOutput {
                content_for_llm: json!({ "retries": cfg.int("retries"), "quote": cfg.bool("quote"), "size": cfg.text("size") }),
                summary: "探针已执行".into(), result_snippet: "ok".into(), media_paths: Vec::new(),
            })
        }
    }

    struct RoutineProbeTool;
    #[async_trait]
    impl Tool for RoutineProbeTool {
        fn name(&self) -> &'static str { "routine_probe" }
        fn label(&self) -> &'static str { "定时任务探针" }
        fn setting_key(&self) -> &'static str { TOOL_ROUTINE_OPS }
        fn description(&self) -> &'static str { "测试用工具。" }
        fn allowed_in_routine(&self) -> bool { false }
        fn parameters_schema(&self, _: &ToolConfig) -> Value { json!({ "type": "object", "properties": {} }) }
        async fn execute(&self, _: &ToolContext, _: &ToolConfig, _: Value) -> AppResult<ToolOutput> {
            Ok(ToolOutput { content_for_llm: json!({ "ran": true }), summary: "定时任务探针已执行".into(), result_snippet: "ok".into(), media_paths: Vec::new() })
        }
    }

    fn probe_setup() -> (Db, ToolRegistry) {
        let (db, mut reg) = (Db::open_in_memory().unwrap(), ToolRegistry::new());
        reg.register(Arc::new(ConfigProbeTool));
        (db, reg)
    }

    fn store_tool_policy(db: &Db, allow_tools: bool, allow_routine_tools: bool) {
        let e = db.get_chat_policy(ChannelKind::Telegram, "group:-1001", true, "家庭群").unwrap();
        db.update_chat_policy(&UpdateChatPolicyRequest {
            channel: ChannelKind::Telegram, external_id: "group:-1001".into(), is_group: true,
            reply_mode: e.reply_mode, cooldown_seconds: e.cooldown_seconds, daily_proactive_limit: e.daily_proactive_limit,
            quiet_hours_start: e.quiet_hours_start, quiet_hours_end: e.quiet_hours_end,
            trigger_keywords: Some(e.trigger_keywords), context_history_limit: Some(e.context_history_limit),
            reply_length: Some(e.reply_length), custom_instruction: Some(e.custom_instruction),
            allow_tools: Some(allow_tools), allow_image_gen: Some(e.allow_image_gen),
            allow_routine_tools: Some(allow_routine_tools), enable_memory_digest: Some(e.enable_memory_digest),
            allow_cross_chat_memory: Some(e.allow_cross_chat_memory),
        }).unwrap();
    }

    fn field<'a>(dto: &'a [ToolConfigFieldDto], key: &str) -> &'a ToolConfigFieldDto {
        dto.iter().find(|f| f.key == key).expect("field declared")
    }

    fn patch_req(pairs: &[(&str, &str)]) -> UpdateToolSettingRequest {
        UpdateToolSettingRequest { enabled: None, config: Some(pairs.iter().map(|(k, v)| ((*k).into(), Some((*v).into()))).collect()) }
    }

    #[test]
    fn defaults_are_reported_and_assembled_into_the_tool_prompt() {
        let (db, reg) = probe_setup();
        let rows = list_tool_settings(&db, &reg).unwrap();
        let row = rows.iter().find(|r| r.name == TOOL_GENERATE_IMAGE).unwrap();
        assert_eq!((field(&row.config, "retries").value.as_str(), field(&row.config, "retries").default_value.as_str()), ("3", "3"));
        assert_eq!((field(&row.config, "quote").value.as_str(), field(&row.config, "size").value.as_str(), field(&row.config, "size").options.len()), ("true", "1024x1024", 2));
        let specs = reg.enabled_specs(&db);
        let spec = specs.iter().find(|s| s.name == "probe_tool").unwrap();
        assert!(spec.description.starts_with("测试用工具。\n") && spec.description.contains("重试 3 次；尺寸 1024x1024"));
        assert_eq!(spec.parameters["properties"]["retries"]["description"], "默认 3");
    }

    #[test]
    fn config_patch_updates_values_and_rejects_invalid_input() {
        let (db, reg) = probe_setup();
        let rows = update_tool_setting(&db, &reg, TOOL_GENERATE_IMAGE, &patch_req(&[("retries", "5")])).unwrap();
        let row = rows.iter().find(|r| r.name == TOOL_GENERATE_IMAGE).unwrap();
        assert_eq!((field(&row.config, "retries").value.as_str(), field(&row.config, "quote").value.as_str()), ("5", "true"));
        let specs = reg.enabled_specs(&db);
        let spec = specs.iter().find(|s| s.name == "probe_tool").unwrap();
        assert!(spec.description.contains("重试 5 次") && spec.parameters["properties"]["retries"]["description"] == "默认 5");

        for (tool, pair, not_found) in [
            (TOOL_GENERATE_IMAGE, ("retries", "9"), false),
            (TOOL_GENERATE_IMAGE, ("nope", "1"), false),
            (TOOL_GENERATE_IMAGE, ("size", "1x1"), false),
            ("not_a_tool", ("retries", "1"), true),
        ] {
            let res = update_tool_setting(&db, &reg, tool, &patch_req(&[pair]));
            assert!(if not_found { matches!(res, Err(AppError::NotFound(_))) } else { matches!(res, Err(AppError::BadRequest(_))) });
        }
        assert_eq!(db.get_tool_config(TOOL_GENERATE_IMAGE).unwrap()["retries"], 5);

        update_tool_setting(&db, &reg, TOOL_GENERATE_IMAGE, &patch_req(&[("quote", "false"), ("size", "1792x1024")])).unwrap();
        let cfg = reg.tool_config(&db, TOOL_GENERATE_IMAGE);
        assert_eq!((cfg.bool("quote"), cfg.text("size")), (Some(false), Some("1792x1024")));
    }

    #[test]
    fn stored_config_is_normalized_against_declared_fields() {
        let (db, reg) = probe_setup();
        db.patch_tool_config(TOOL_GENERATE_IMAGE, |_| Ok(json!({ "retries": 99, "quote": "yes", "size": "1x1", "legacy": true }))).unwrap();
        let cfg = reg.tool_config(&db, TOOL_GENERATE_IMAGE);
        assert_eq!((cfg.int("retries"), cfg.bool("quote"), cfg.text("size"), cfg.text("legacy")), (Some(5), Some(true), Some("1024x1024"), None));
    }

    #[tokio::test]
    async fn execute_call_hands_the_effective_config_to_the_tool() {
        let (db, reg) = probe_setup();
        update_tool_setting(&db, &reg, TOOL_GENERATE_IMAGE, &patch_req(&[("retries", "4"), ("quote", "false")])).unwrap();
        let ctx = ToolContext {
            conversation_id: "c1".into(), conversation_title: "测试".into(), channel: ChannelKind::Web,
            is_group: false, speaker_name: "你".into(), speaker_handle: None, invocation_source: ToolInvocationSource::Chat,
        };
        let (result, dto, _) = reg.execute_call(&db, &ctx, "probe_tool", json!({})).await;
        assert_eq!(dto.summary, "探针已执行");
        assert_eq!((&result["retries"], &result["quote"], &result["size"]), (&json!(4), &json!(false), &json!("1024x1024")));
    }

    #[tokio::test]
    async fn the_execution_entry_refuses_forbidden_tools_and_sources() {
        let (db, mut reg) = (Db::open_in_memory().unwrap(), ToolRegistry::new());
        reg.register(Arc::new(RoutineProbeTool));
        let conv = db.upsert_external_conversation_for_account(ChannelKind::Telegram, None, "group:-1001", "家庭群", true, "小满").unwrap();
        let ctx = |source| ToolContext {
            conversation_id: conv.id.clone(), conversation_title: conv.title.clone(), channel: ChannelKind::Telegram,
            is_group: true, speaker_name: "小满".into(), speaker_handle: None, invocation_source: source,
        };
        for (allow_tools, allow_routine, source, err, check_summary) in [
            (true, false, ToolInvocationSource::Chat, "当前会话已关闭定时任务能力", true),
            (true, true, ToolInvocationSource::Routine, "定时任务执行过程中不能创建或取消定时任务", false),
            (false, true, ToolInvocationSource::Chat, "当前会话已关闭全部工具能力", false),
        ] {
            store_tool_policy(&db, allow_tools, allow_routine);
            let (res, dto, _) = reg.execute_call(&db, &ctx(source), "routine_probe", json!({})).await;
            assert!(res["error"] == err && res.get("ran").is_none());
            if check_summary { assert!(dto.summary.contains("已拒绝")); }
        }
        store_tool_policy(&db, true, true);
        let (res, dto, _) = reg.execute_call(&db, &ctx(ToolInvocationSource::Chat), "routine_probe", json!({})).await;
        assert_eq!((&res["ran"], dto.summary.as_str()), (&json!(true), "定时任务探针已执行"));
        let offered = |src| reg.enabled_specs_for(&db, src).into_iter().any(|s| s.name == "routine_probe");
        assert!(offered(ToolInvocationSource::Chat) && !offered(ToolInvocationSource::Routine));
        db.delete_conversations(std::slice::from_ref(&conv.id), false).unwrap();
        assert!(reg.execute_call(&db, &ctx(ToolInvocationSource::Chat), "routine_probe", json!({})).await.0.get("error").is_some());
    }
}
