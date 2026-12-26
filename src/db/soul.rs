use std::collections::HashMap;
use std::sync::atomic::Ordering;

use chrono::{
    DateTime, Datelike, Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday,
};
use rusqlite::{Connection, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::db::cache::ChatPolicyCacheKey;
use crate::db::{Db, format_display_time, now_iso, query_opt, query_vec};
use crate::error::{AppError, AppResult};
use crate::types::{
    AddChatAccessEntryRequest, AttachmentDto, ChannelKind, ChatAccessEntryDto, ChatAccessMode,
    ChatListMode, ChatPolicyDto, ChatPolicyOverviewDto, ChatReplyLengthPreference, ChatReplyMode,
    MemoryDigestConfigDto, ModelRole, RoutineDto, RoutineScheduleKind, SoulConfigDto,
    ToolSettingDto, UpdateChatAccessConfigRequest, UpdateChatPolicyRequest,
    UpdateSoulConfigRequest, UpsertRoutineRequest,
};

const SETTING_CHAT_ACCESS_MODE: &str = "chat_access_mode";
const SETTING_CHAT_MANUAL_LIST_MODE: &str = "chat_manual_list_mode";
const SETTING_MEMORY_DIGEST_CONFIG: &str = "memory_digest_config_json";
const SETTING_MEMORY_DIGEST_LAST_TIMER_AT: &str = "memory_digest_last_timer_at";
const SETTING_MAX_TOOL_ROUNDS: &str = "max_tool_rounds";

pub const DEFAULT_MAX_TOOL_ROUNDS: i32 = 8;
pub const MAX_TOOL_ROUNDS_MIN: i32 = 1;
pub const MAX_TOOL_ROUNDS_MAX: i32 = 20;

pub fn normalize_max_tool_rounds(value: i32) -> i32 {
    value.clamp(MAX_TOOL_ROUNDS_MIN, MAX_TOOL_ROUNDS_MAX)
}

#[derive(Debug, Clone)]
pub struct DigestMessageRow {
    pub seq: i64,
    pub sender_role: String,
    pub sender_name: String,
    pub sender_handle: Option<String>,
    pub content: String,
    pub attachments: Vec<Option<AttachmentDto>>,
    pub created_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DigestCursorState {
    pub last_digest_at: Option<String>,
    pub last_msg_seq: i64,
}

pub fn memory_dedupe_key(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

pub const DEFAULT_BOT_NAME: &str = "BeBot";
pub const DEFAULT_PERSONA: &str = "你是 BeBot，一个自然、真诚、有性格的陪伴型智能伙伴，而不是冷冰冰的客服或指令机器人。你有记忆、有观点、懂分寸，会像熟悉的朋友一样记住大家聊过的话题和群里的梗。";
pub const DEFAULT_SPEAKING_STYLE: &str = "说话像熟人日常发消息，简短利落，不写长篇大论，不用「当然」「很高兴为您服务」「请问有什么可以帮您」这类机械开场白。用用户使用的语言回复。";
pub const DEFAULT_BOUNDARIES: &str = "不编造未核实的事实，拿不准的时效信息先用联网工具查证；在群聊里注意看发言人名字，不刷屏、不抢话、不泄露私聊隐私。";

pub const CONTEXT_HISTORY_LIMIT_MIN: i32 = 4;
pub const CONTEXT_HISTORY_LIMIT_MAX: i32 = 80;
pub const CONTEXT_HISTORY_LIMIT_INHERIT: i32 = 0;

pub fn normalize_context_history_limit(value: i32) -> i32 {
    if value == CONTEXT_HISTORY_LIMIT_INHERIT {
        CONTEXT_HISTORY_LIMIT_INHERIT
    } else {
        value.clamp(CONTEXT_HISTORY_LIMIT_MIN, CONTEXT_HISTORY_LIMIT_MAX)
    }
}

pub const TOOL_WEB_SEARCH: &str = "web_search";
pub const TOOL_WEB_FETCH: &str = "web_fetch";
pub const TOOL_GENERATE_IMAGE: &str = "generate_image";
pub const TOOL_MEMORY_OPS: &str = "memory_ops";
pub const TOOL_ROUTINE_OPS: &str = "routine_ops";

pub const BUILTIN_TOOL_KEYS: &[&str] = &[
    TOOL_WEB_SEARCH,
    TOOL_WEB_FETCH,
    TOOL_GENERATE_IMAGE,
    TOOL_MEMORY_OPS,
    TOOL_ROUTINE_OPS,
];

const CHAT_POLICY_COALESCE_COLS: &str = "cp.reply_mode, COALESCE(cp.cooldown_seconds, 120),
        COALESCE(cp.daily_proactive_limit, 20), cp.quiet_hours_start,
        cp.quiet_hours_end, COALESCE(cp.trigger_keywords, ''),
        COALESCE(cp.context_history_limit, 0),
        COALESCE(cp.reply_length, 'global'), COALESCE(cp.custom_instruction, ''),
        COALESCE(cp.allow_tools, 1), COALESCE(cp.allow_image_gen, 1),
        COALESCE(cp.allow_routine_tools, 1), COALESCE(cp.enable_memory_digest, 1),
        COALESCE(cp.allow_cross_chat_memory, 1)";

const ROUTINE_SELECT: &str = "SELECT r.id, r.name, r.conversation_id, c.title, c.channel,
        r.schedule_kind, r.schedule_spec, r.prompt, r.enabled,
        r.last_run_at, r.next_run_at, r.last_status, r.last_error,
        r.run_version, r.claim_token, r.claimed_at
 FROM routines r
 JOIN conversations c ON c.id = r.conversation_id";

const ROUTINE_ORDER: &str =
    "ORDER BY r.enabled DESC, COALESCE(r.next_run_at, '9999') ASC, r.created_at DESC";

pub(crate) struct StoredToolSetting {
    pub enabled: bool,
    pub config: AppResult<serde_json::Value>,
}

fn default_tool_setting() -> StoredToolSetting {
    StoredToolSetting { enabled: true, config: Ok(serde_json::json!({})) }
}

fn map_stored_tool_setting(
    row: &rusqlite::Row<'_>,
    name: &str,
    enabled_col: usize,
    config_col: usize,
) -> rusqlite::Result<StoredToolSetting> {
    let enabled = row.get::<_, i64>(enabled_col)? != 0;
    let raw = row.get::<_, String>(config_col);
    let config = if name == TOOL_WEB_SEARCH {
        raw.ok()
            .and_then(|raw| parse_search_config(&raw).ok())
            .ok_or_else(|| AppError::Internal("搜索配置无法读取".into()))
    } else {
        raw.map(|raw| {
            serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .filter(serde_json::Value::is_object)
                .unwrap_or_else(|| serde_json::json!({}))
        })
        .map_err(AppError::from)
    };
    Ok(StoredToolSetting { enabled, config })
}

fn parse_search_config(raw: &str) -> Result<serde_json::Value, serde_json::Error> {
    use serde::de::{Error as _, MapAccess, Visitor};

    struct UniqueFields;
    impl<'de> Visitor<'de> for UniqueFields {
        type Value = serde_json::Value;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a search config object with unique fields")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
            let mut fields = serde_json::Map::new();
            while let Some((key, value)) = map.next_entry()? {
                if fields.insert(key, value).is_some() {
                    return Err(M::Error::custom("duplicate search config field"));
                }
            }
            Ok(serde_json::Value::Object(fields))
        }
    }

    let mut de = serde_json::Deserializer::from_str(raw);
    let parsed = serde::Deserializer::deserialize_map(&mut de, UniqueFields)?;
    de.end()?;
    Ok(parsed)
}

#[derive(Debug, Clone)]
pub struct RoutineRecord {
    pub id: String,
    pub name: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub channel: ChannelKind,
    pub schedule_kind: RoutineScheduleKind,
    pub schedule_spec: String,
    pub prompt: String,
    pub enabled: bool,
    pub last_run_at: Option<String>,
    pub next_run_at: Option<String>,
    pub last_status: String,
    pub last_error: Option<String>,
    pub run_version: i64,
    pub claim_token: Option<String>,
    pub claimed_at: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineRunResult {
    Ok,
    Error,
    Unknown,
}

impl RoutineRunResult {
    pub fn as_str(&self) -> &'static str {
        match self {
            RoutineRunResult::Ok => "ok",
            RoutineRunResult::Error => "error",
            RoutineRunResult::Unknown => "unknown",
        }
    }
}

impl RoutineRecord {
    pub fn to_dto(&self) -> RoutineDto {
        RoutineDto {
            id: self.id.clone(),
            name: self.name.clone(),
            conversation_id: self.conversation_id.clone(),
            conversation_title: self.conversation_title.clone(),
            channel: self.channel,
            schedule_kind: self.schedule_kind,
            schedule_spec: self.schedule_spec.clone(),
            schedule_label: format_schedule_label(self.schedule_kind, &self.schedule_spec),
            prompt: self.prompt.clone(),
            enabled: self.enabled,
            last_run_at: self.last_run_at.as_deref().map(format_display_time),
            next_run_at: self.next_run_at.as_deref().map(format_display_time),
            last_status: self.last_status.clone(),
            last_error: self.last_error.clone(),
        }
    }
}

fn normalize_quiet_hours(start: Option<&str>, end: Option<&str>) -> AppResult<(Option<String>, Option<String>)> {
    let quiet_start = normalize_hhmm(start)?;
    let quiet_end = normalize_hhmm(end)?;
    if quiet_start.is_some() != quiet_end.is_some() {
        return Err(AppError::BadRequest("免打扰开始与结束时间需成对填写（格式 HH:MM）".to_string()));
    }
    Ok((quiet_start, quiet_end))
}

fn validate_routine_text(req: &UpsertRoutineRequest) -> AppResult<(&str, &str)> {
    let (name, prompt) = (req.name.trim(), req.prompt.trim());
    if name.is_empty() {
        return Err(AppError::BadRequest("任务名称不能为空".to_string()));
    }
    if prompt.is_empty() {
        return Err(AppError::BadRequest("任务执行说明不能为空".to_string()));
    }
    Ok((name, prompt))
}

fn get_routine_conn(conn: &Connection, id: &str) -> AppResult<Option<RoutineRecord>> {
    query_opt(conn, &format!("{ROUTINE_SELECT} WHERE r.id = ?1"), params![id], map_routine_row)
}

impl Db {
    pub(crate) fn seed_soul_and_tools(&self) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO soul_config
                 (id, bot_name, persona, speaking_style, boundaries, quiet_hours_start, quiet_hours_end, updated_at)
                 VALUES ('default', ?1, ?2, ?3, ?4, NULL, NULL, ?5)",
                params![DEFAULT_BOT_NAME, DEFAULT_PERSONA, DEFAULT_SPEAKING_STYLE, DEFAULT_BOUNDARIES, now],
            )?;
            for name in BUILTIN_TOOL_KEYS {
                conn.execute(
                    "INSERT OR IGNORE INTO tool_settings (name, enabled, updated_at) VALUES (?1, 1, ?2)",
                    params![name, now],
                )?;
            }
            Ok(())
        })
    }

    // ── Soul Config ──────────────────────────────────────────────────────────

    pub fn get_soul_config(&self) -> AppResult<SoulConfigDto> {
        let ver = self.versions.soul.load(Ordering::Acquire);
        let today = Local::now().date_naive();
        if let Ok(guard) = self.cache.read()
            && guard.soul.0 == ver
            && let Some((dto, day)) = &guard.soul.1
            && *day == today
        {
            return Ok(dto.clone());
        }

        let max_tool_rounds = self
            .get_setting(SETTING_MAX_TOOL_ROUNDS)?
            .and_then(|raw| raw.trim().parse::<i32>().ok())
            .map(normalize_max_tool_rounds)
            .unwrap_or(DEFAULT_MAX_TOOL_ROUNDS);

        let (loaded_ver, dto) = self.with_conn(|conn| {
            let v = self.versions.soul.load(Ordering::Acquire);
            let row = query_opt(
                conn,
                "SELECT bot_name, persona, speaking_style, boundaries, quiet_hours_start, quiet_hours_end, updated_at
                 FROM soul_config WHERE id = 'default'",
                [],
                |r| {
                    let updated: String = r.get(6)?;
                    Ok(SoulConfigDto {
                        bot_name: r.get(0)?,
                        persona: r.get(1)?,
                        speaking_style: r.get(2)?,
                        boundaries: r.get(3)?,
                        quiet_hours_start: r.get(4)?,
                        quiet_hours_end: r.get(5)?,
                        max_tool_rounds,
                        updated_at: format_display_time(&updated),
                    })
                },
            )?;
            Ok((
                v,
                row.unwrap_or_else(|| SoulConfigDto {
                    bot_name: DEFAULT_BOT_NAME.to_string(),
                    persona: DEFAULT_PERSONA.to_string(),
                    speaking_style: DEFAULT_SPEAKING_STYLE.to_string(),
                    boundaries: DEFAULT_BOUNDARIES.to_string(),
                    quiet_hours_start: None,
                    quiet_hours_end: None,
                    max_tool_rounds,
                    updated_at: "刚刚".to_string(),
                }),
            ))
        })?;
        if let Ok(mut guard) = self.cache.write()
            && self.versions.soul.load(Ordering::Acquire) == loaded_ver
        {
            guard.soul = (loaded_ver, Some((dto.clone(), today)));
        }
        Ok(dto)
    }

    pub fn update_soul_config(&self, req: &UpdateSoulConfigRequest) -> AppResult<SoulConfigDto> {
        let (bot_name, persona) = (req.bot_name.trim(), req.persona.trim());
        if bot_name.is_empty() {
            return Err(AppError::BadRequest("伙伴名称不能为空".to_string()));
        }
        if persona.is_empty() {
            return Err(AppError::BadRequest("人设描述不能为空".to_string()));
        }
        let (quiet_start, quiet_end) =
            normalize_quiet_hours(req.quiet_hours_start.as_deref(), req.quiet_hours_end.as_deref())?;

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO soul_config
                 (id, bot_name, persona, speaking_style, boundaries, quiet_hours_start, quiet_hours_end, updated_at)
                 VALUES ('default', ?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                   bot_name = excluded.bot_name, persona = excluded.persona,
                   speaking_style = excluded.speaking_style, boundaries = excluded.boundaries,
                   quiet_hours_start = excluded.quiet_hours_start, quiet_hours_end = excluded.quiet_hours_end,
                   updated_at = excluded.updated_at",
                params![bot_name, persona, req.speaking_style.trim(), req.boundaries.trim(), quiet_start, quiet_end, now_iso()],
            )?;
            Ok(())
        })?;

        if let Some(rounds) = req.max_tool_rounds {
            if !(MAX_TOOL_ROUNDS_MIN..=MAX_TOOL_ROUNDS_MAX).contains(&rounds) {
                return Err(AppError::BadRequest(format!(
                    "单次最大工具调用轮次需在 {MAX_TOOL_ROUNDS_MIN}–{MAX_TOOL_ROUNDS_MAX} 之间"
                )));
            }
            self.set_setting(SETTING_MAX_TOOL_ROUNDS, &rounds.to_string())?;
        }
        self.get_soul_config()
    }

    // ── Chat Policies & Access Control ───────────────────────────────────────

    pub fn get_chat_access_config(&self) -> AppResult<(ChatAccessMode, ChatListMode)> {
        let access_mode = self
            .get_setting(SETTING_CHAT_ACCESS_MODE)?
            .as_deref()
            .map(ChatAccessMode::from_db)
            .unwrap_or(ChatAccessMode::Auto);
        let manual_list_mode = self
            .get_setting(SETTING_CHAT_MANUAL_LIST_MODE)?
            .as_deref()
            .map(ChatListMode::from_db)
            .unwrap_or(ChatListMode::Whitelist);
        Ok((access_mode, manual_list_mode))
    }

    pub fn is_chat_allowed(&self, channel: ChannelKind, external_id: &str) -> AppResult<bool> {
        if channel == ChannelKind::Web {
            return Ok(true);
        }
        let (access_mode, manual_list_mode) = self.get_chat_access_config()?;
        if access_mode == ChatAccessMode::Auto {
            return Ok(true);
        }
        let in_list: bool = self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM chat_access_lists
                    WHERE list_mode = ?1 AND channel = ?2 AND lower(external_id) = lower(?3)
                )",
                params![manual_list_mode.as_str(), channel.as_str(), external_id.trim()],
                |r| r.get(0),
            )?)
        })?;
        Ok(match manual_list_mode {
            ChatListMode::Whitelist => in_list,
            ChatListMode::Blacklist => !in_list,
        })
    }

    pub fn update_chat_access_config(&self, req: &UpdateChatAccessConfigRequest) -> AppResult<ChatPolicyOverviewDto> {
        let (prev_access_mode, _) = self.get_chat_access_config()?;
        if prev_access_mode == ChatAccessMode::Auto && req.access_mode == ChatAccessMode::Manual {
            let now = now_iso();
            self.with_conn(|conn| {
                let existing = query_vec(
                    conn,
                    "SELECT channel, external_id, is_group, title FROM conversations
                     WHERE channel IN ('telegram', 'qq') AND external_id IS NOT NULL AND trim(external_id) <> ''",
                    [],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?, r.get::<_, String>(3)?)),
                )?;
                for (ch, ext_id, is_group, title) in existing {
                    conn.execute(
                        "INSERT OR IGNORE INTO chat_access_lists
                         (id, list_mode, channel, external_id, is_group, label, created_at)
                         VALUES (?1, 'whitelist', ?2, ?3, ?4, ?5, ?6)",
                        params![format!("acl-{}", Uuid::new_v4().simple()), ch, ext_id.trim(), is_group, title.trim(), now],
                    )?;
                }
                Ok(())
            })?;
        }
        self.set_setting(SETTING_CHAT_ACCESS_MODE, req.access_mode.as_str())?;
        self.set_setting(SETTING_CHAT_MANUAL_LIST_MODE, req.manual_list_mode.as_str())?;
        self.get_chat_policy_overview()
    }

    pub fn list_chat_access_entries(&self, list_mode: ChatListMode) -> AppResult<Vec<ChatAccessEntryDto>> {
        self.with_conn(|conn| {
            query_vec(
                conn,
                "SELECT a.id, a.list_mode, a.channel, a.external_id, a.is_group,
                        COALESCE(NULLIF(trim(a.label), ''), c.title, a.external_id), a.created_at
                 FROM chat_access_lists a
                 LEFT JOIN conversations c
                   ON c.channel = a.channel AND lower(c.external_id) = lower(a.external_id)
                 WHERE a.list_mode = ?1
                 ORDER BY a.created_at DESC",
                params![list_mode.as_str()],
                |r| {
                    Ok(ChatAccessEntryDto {
                        id: r.get(0)?,
                        list_mode: ChatListMode::from_db(&r.get::<_, String>(1)?),
                        channel: ChannelKind::from_db(&r.get::<_, String>(2)?),
                        external_id: r.get(3)?,
                        is_group: r.get::<_, i64>(4)? != 0,
                        label: r.get(5)?,
                        created_at: format_display_time(&r.get::<_, String>(6)?),
                    })
                },
            )
        })
    }

    pub fn add_chat_access_entry(&self, req: &AddChatAccessEntryRequest) -> AppResult<ChatPolicyOverviewDto> {
        let (normalized_id, normalized_is_group) =
            normalize_chat_identifier(req.channel, &req.external_id, req.is_group)?;
        let label = req.label.as_deref().map(str::trim).unwrap_or("");
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chat_access_lists
                 (id, list_mode, channel, external_id, is_group, label, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(list_mode, channel, external_id) DO UPDATE SET
                   is_group = excluded.is_group,
                   label = CASE WHEN excluded.label <> '' THEN excluded.label ELSE chat_access_lists.label END",
                params![
                    format!("acl-{}", Uuid::new_v4().simple()), req.list_mode.as_str(),
                    req.channel.as_str(), normalized_id, i64::from(normalized_is_group), label, now_iso()
                ],
            )?;
            Ok(())
        })?;
        self.get_chat_policy_overview()
    }

    pub fn remove_chat_access_entry(&self, id: &str) -> AppResult<ChatPolicyOverviewDto> {
        let changed = self.with_conn(|conn| Ok(conn.execute("DELETE FROM chat_access_lists WHERE id = ?1", params![id])?))?;
        if changed == 0 {
            return Err(AppError::NotFound("未找到该名单项".to_string()));
        }
        self.get_chat_policy_overview()
    }

    pub fn get_chat_policy_overview(&self) -> AppResult<ChatPolicyOverviewDto> {
        let (access_mode, manual_list_mode) = self.get_chat_access_config()?;
        let whitelist = self.list_chat_access_entries(ChatListMode::Whitelist)?;
        let blacklist = self.list_chat_access_entries(ChatListMode::Blacklist)?;
        let policies = if access_mode == ChatAccessMode::Manual && manual_list_mode == ChatListMode::Whitelist {
            self.list_whitelist_chat_policies()?
        } else {
            self.list_auto_chat_policies()?
        };
        Ok(ChatPolicyOverviewDto { access_mode, manual_list_mode, whitelist, blacklist, policies })
    }

    fn list_auto_chat_policies(&self) -> AppResult<Vec<ChatPolicyDto>> {
        self.with_conn(|conn| {
            query_vec(
                conn,
                &format!(
                    "SELECT c.id, c.channel, c.external_id, c.is_group, c.title,
                            {CHAT_POLICY_COALESCE_COLS}, COALESCE(cp.updated_at, c.updated_at)
                     FROM conversations c
                     LEFT JOIN chat_policies cp
                       ON cp.channel = c.channel AND lower(cp.external_id) = lower(c.external_id)
                     WHERE c.channel IN ('telegram', 'qq') AND c.external_id IS NOT NULL AND trim(c.external_id) <> ''
                     ORDER BY c.updated_at DESC"
                ),
                [],
                map_chat_policy_row,
            )
        })
    }

    fn list_whitelist_chat_policies(&self) -> AppResult<Vec<ChatPolicyDto>> {
        self.with_conn(|conn| {
            query_vec(
                conn,
                &format!(
                    "SELECT c.id, a.channel, a.external_id, COALESCE(c.is_group, a.is_group),
                            COALESCE(NULLIF(trim(c.title), ''), NULLIF(trim(a.label), ''), a.external_id),
                            {CHAT_POLICY_COALESCE_COLS}, COALESCE(cp.updated_at, c.updated_at, a.created_at)
                     FROM chat_access_lists a
                     LEFT JOIN conversations c
                       ON c.channel = a.channel AND lower(c.external_id) = lower(a.external_id)
                     LEFT JOIN chat_policies cp
                       ON cp.channel = a.channel AND lower(cp.external_id) = lower(a.external_id)
                     WHERE a.list_mode = 'whitelist'
                     ORDER BY COALESCE(c.updated_at, a.created_at) DESC"
                ),
                [],
                map_chat_policy_row,
            )
        })
    }

    pub fn get_chat_policy(
        &self,
        channel: ChannelKind,
        external_id: &str,
        is_group: bool,
        fallback_title: &str,
    ) -> AppResult<ChatPolicyDto> {
        let needle = external_id.trim();
        let ver = self.versions.policies.load(Ordering::Acquire);
        let today = Local::now().date_naive();
        let cache_key = ChatPolicyCacheKey {
            channel,
            external_id_lower: needle.to_lowercase(),
            is_group,
            fallback_title: fallback_title.to_string(),
        };
        if let Ok(guard) = self.cache.read()
            && guard.chat_policies.0 == ver
            && let Some((dto, day)) = guard.chat_policies.1.get(&cache_key)
            && *day == today
        {
            return Ok(dto.clone());
        }

        let default_mode = if is_group { ChatReplyMode::MentionOnly } else { ChatReplyMode::Active };
        let (loaded_ver, dto) = self.with_conn(|conn| {
            let v = self.versions.policies.load(Ordering::Acquire);
            let row = query_opt(
                conn,
                "SELECT c.id, cp.channel, cp.external_id, cp.is_group,
                        COALESCE(NULLIF(trim(c.title), ''), ?3),
                        cp.reply_mode, cp.cooldown_seconds, cp.daily_proactive_limit,
                        cp.quiet_hours_start, cp.quiet_hours_end,
                        cp.trigger_keywords, cp.context_history_limit, cp.reply_length,
                        cp.custom_instruction, cp.allow_tools, cp.allow_image_gen,
                        cp.allow_routine_tools, cp.enable_memory_digest,
                        cp.allow_cross_chat_memory, cp.updated_at
                 FROM chat_policies cp
                 LEFT JOIN conversations c
                   ON c.channel = cp.channel AND lower(c.external_id) = lower(cp.external_id)
                 WHERE cp.channel = ?1 AND lower(cp.external_id) = lower(?2)",
                params![channel.as_str(), needle, fallback_title],
                map_chat_policy_row,
            )?;
            Ok((
                v,
                row.unwrap_or_else(|| ChatPolicyDto {
                    id: format!("{}:{needle}", channel.as_str()),
                    conversation_id: None,
                    channel,
                    external_id: needle.to_string(),
                    is_group,
                    title: fallback_title.to_string(),
                    reply_mode: default_mode,
                    cooldown_seconds: 120,
                    daily_proactive_limit: 20,
                    quiet_hours_start: None,
                    quiet_hours_end: None,
                    trigger_keywords: String::new(),
                    context_history_limit: CONTEXT_HISTORY_LIMIT_INHERIT,
                    reply_length: ChatReplyLengthPreference::Global,
                    custom_instruction: String::new(),
                    allow_tools: true,
                    allow_image_gen: true,
                    allow_routine_tools: true,
                    enable_memory_digest: true,
                    allow_cross_chat_memory: true,
                    updated_at: "默认".to_string(),
                }),
            ))
        })?;
        if let Ok(mut guard) = self.cache.write()
            && self.versions.policies.load(Ordering::Acquire) == loaded_ver
        {
            if guard.chat_policies.0 != loaded_ver {
                guard.chat_policies.1.clear();
                guard.chat_policies.0 = loaded_ver;
            }
            guard.chat_policies.1.insert(cache_key, (dto.clone(), today));
        }
        Ok(dto)
    }

    pub fn get_chat_policy_for_conversation(
        &self,
        conversation_id: &str,
        channel: ChannelKind,
        external_id: &str,
        is_group: bool,
        fallback_title: &str,
    ) -> AppResult<ChatPolicyDto> {
        let mut policy = self.get_chat_policy(channel, external_id, is_group, fallback_title)?;
        if let Some(conv) = self.get_conversation(conversation_id)? {
            policy.conversation_id = Some(conv.id);
            policy.title = conv.title;
            policy.is_group = conv.is_group;
        }
        Ok(policy)
    }

    pub fn update_chat_policy(&self, req: &UpdateChatPolicyRequest) -> AppResult<ChatPolicyDto> {
        let (normalized_id, normalized_is_group) =
            normalize_chat_identifier(req.channel, &req.external_id, req.is_group)?;
        let existing = self.get_chat_policy(req.channel, &normalized_id, normalized_is_group, &normalized_id)?;
        let (quiet_start, quiet_end) =
            normalize_quiet_hours(req.quiet_hours_start.as_deref(), req.quiet_hours_end.as_deref())?;

        let trigger_keywords = req.trigger_keywords.as_deref().map(str::trim).map(ToString::to_string).unwrap_or(existing.trigger_keywords);
        let context_history_limit = normalize_context_history_limit(req.context_history_limit.unwrap_or(existing.context_history_limit));
        let reply_length = req.reply_length.unwrap_or(existing.reply_length);
        let custom_instruction = req.custom_instruction.as_deref().map(str::trim).map(ToString::to_string).unwrap_or(existing.custom_instruction);

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chat_policies
                 (channel, external_id, is_group, reply_mode, cooldown_seconds, daily_proactive_limit,
                  quiet_hours_start, quiet_hours_end, trigger_keywords, context_history_limit,
                  reply_length, custom_instruction, allow_tools, allow_image_gen, allow_routine_tools,
                  enable_memory_digest, allow_cross_chat_memory, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                 ON CONFLICT(channel, external_id) DO UPDATE SET
                   is_group = excluded.is_group, reply_mode = excluded.reply_mode,
                   cooldown_seconds = excluded.cooldown_seconds, daily_proactive_limit = excluded.daily_proactive_limit,
                   quiet_hours_start = excluded.quiet_hours_start, quiet_hours_end = excluded.quiet_hours_end,
                   trigger_keywords = excluded.trigger_keywords, context_history_limit = excluded.context_history_limit,
                   reply_length = excluded.reply_length, custom_instruction = excluded.custom_instruction,
                   allow_tools = excluded.allow_tools, allow_image_gen = excluded.allow_image_gen,
                   allow_routine_tools = excluded.allow_routine_tools, enable_memory_digest = excluded.enable_memory_digest,
                   allow_cross_chat_memory = excluded.allow_cross_chat_memory, updated_at = excluded.updated_at",
                params![
                    req.channel.as_str(), normalized_id, i64::from(normalized_is_group),
                    req.reply_mode.as_str(), req.cooldown_seconds.clamp(0, 86400),
                    req.daily_proactive_limit.clamp(0, 500), quiet_start, quiet_end,
                    trigger_keywords, context_history_limit, reply_length.as_str(), custom_instruction,
                    i64::from(req.allow_tools.unwrap_or(existing.allow_tools)),
                    i64::from(req.allow_image_gen.unwrap_or(existing.allow_image_gen)),
                    i64::from(req.allow_routine_tools.unwrap_or(existing.allow_routine_tools)),
                    i64::from(req.enable_memory_digest.unwrap_or(existing.enable_memory_digest)),
                    i64::from(req.allow_cross_chat_memory.unwrap_or(existing.allow_cross_chat_memory)),
                    now_iso()
                ],
            )?;
            Ok(())
        })?;
        self.get_chat_policy(req.channel, &normalized_id, normalized_is_group, &normalized_id)
    }

    // ── Memory Digest Schedule & Cursors ─────────────────────────────────────

    pub fn get_memory_digest_config(&self) -> AppResult<MemoryDigestConfigDto> {
        let ver = self.versions.settings.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.digest_config.0 == ver
            && let Some(cfg) = &guard.digest_config.1
        {
            return Ok(cfg.clone());
        }
        let cfg = match self.get_setting(SETTING_MEMORY_DIGEST_CONFIG)? {
            Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            None => MemoryDigestConfigDto::default(),
        };
        let post_ver = self.versions.settings.load(Ordering::Acquire);
        if let Ok(mut guard) = self.cache.write() {
            guard.digest_config = (post_ver, Some(cfg.clone()));
        }
        Ok(cfg)
    }

    pub fn update_memory_digest_config(&self, req: &MemoryDigestConfigDto) -> AppResult<MemoryDigestConfigDto> {
        let normalized = MemoryDigestConfigDto {
            message_trigger_enabled: req.message_trigger_enabled,
            message_trigger_count: req.message_trigger_count.clamp(1, 500),
            context_enabled: req.context_enabled,
            context_limit_mode: if req.context_limit_mode == "tokens" { "tokens" } else { "messages" }.to_string(),
            context_message_count: req.context_message_count.clamp(1, 200),
            context_token_limit: req.context_token_limit.clamp(1, 200),
            timer_trigger_enabled: req.timer_trigger_enabled,
            timer_interval_value: req.timer_interval_value.clamp(1, 30),
            timer_interval_unit: req.timer_interval_unit,
            timer_daily_time: normalize_hhmm(Some(&req.timer_daily_time))?.unwrap_or_else(|| "03:00".to_string()),
            timer_dedup_hours: req.timer_dedup_hours.clamp(0, 168),
            extract_people: req.extract_people,
            extract_lore: req.extract_lore,
            extract_episodes: req.extract_episodes,
            max_messages_per_digest: req.max_messages_per_digest.clamp(10, 200),
        };
        self.set_setting(SETTING_MEMORY_DIGEST_CONFIG, &serde_json::to_string(&normalized)?)?;
        Ok(normalized)
    }

    pub fn get_memory_digest_last_timer_at(&self) -> AppResult<Option<String>> {
        self.get_setting(SETTING_MEMORY_DIGEST_LAST_TIMER_AT)
    }

    pub fn set_memory_digest_last_timer_at(&self, iso: &str) -> AppResult<()> {
        self.set_setting(SETTING_MEMORY_DIGEST_LAST_TIMER_AT, iso)
    }

    fn legacy_cursor_seq_conn(conn: &Connection, conversation_id: &str, ts: &str) -> AppResult<i64> {
        let Ok(cursor_time) = DateTime::parse_from_rfc3339(ts) else {
            return Ok(0);
        };
        let mut stmt = conn.prepare("SELECT seq, created_at FROM messages WHERE conversation_id = ?1 ORDER BY seq")?;
        let mut rows = stmt.query([conversation_id])?;
        let mut last_seq = 0;
        while let Some(row) = rows.next()? {
            let created_at: String = row.get(1)?;
            if !DateTime::parse_from_rfc3339(&created_at).is_ok_and(|time| time <= cursor_time) {
                break;
            }
            last_seq = row.get(0)?;
        }
        Ok(last_seq)
    }

    pub(crate) fn get_digest_cursor_state_conn(
        conn: &Connection,
        conversation_id: &str,
    ) -> AppResult<Option<DigestCursorState>> {
        let Some((last_digest_at, last_msg_seq, last_msg_created_at)): Option<(Option<String>, Option<i64>, Option<String>)> =
            query_opt(
                conn,
                "SELECT last_digest_at, last_digest_msg_seq, last_digest_msg_created_at FROM conversations WHERE id = ?1",
                params![conversation_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )?
        else {
            return Ok(None);
        };
        let resolved_seq = match last_msg_seq {
            Some(seq) => seq,
            None => match last_msg_created_at.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                Some(ts) => Self::legacy_cursor_seq_conn(conn, conversation_id, ts)?,
                None => 0,
            },
        };
        Ok(Some(DigestCursorState { last_digest_at, last_msg_seq: resolved_seq }))
    }

    pub fn get_conversation_digest_cursor(&self, conversation_id: &str) -> AppResult<Option<DigestCursorState>> {
        self.with_conn(|conn| Self::get_digest_cursor_state_conn(conn, conversation_id))
    }

    pub fn digest_backfill_seq_bounds(
        &self,
        conversation_id: &str,
        from_utc: &str,
        to_utc: Option<&str>,
    ) -> AppResult<Option<(i64, i64)>> {
        self.with_conn(|conn| {
            let exists: i64 = conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
                params![conversation_id],
                |r| r.get(0),
            )?;
            if exists == 0 {
                return Err(AppError::NotFound("未找到该对话".to_string()));
            }
            let parse = |text: &str| {
                DateTime::parse_from_rfc3339(text)
                    .map_err(|_| AppError::BadRequest("补提炼时间必须为 RFC3339".to_string()))
            };
            let (from, to) = (parse(from_utc)?, to_utc.map(parse).transpose()?);
            let mut bounds: Option<(i64, i64)> = None;
            for (seq, created_at) in query_vec(
                conn,
                "SELECT seq, created_at FROM messages WHERE conversation_id = ?1",
                [conversation_id],
                |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)),
            )? {
                let Ok(time) = DateTime::parse_from_rfc3339(&created_at) else { continue };
                if time < from || to.is_some_and(|end| time > end) {
                    continue;
                }
                bounds = Some(match bounds {
                    Some((min, max)) => (min.min(seq), max.max(seq)),
                    None => (seq, seq),
                });
            }
            Ok(bounds.map(|(min, max)| (min.saturating_sub(1).max(0), max)))
        })
    }

    pub fn count_pending_user_messages(&self, conversation_id: &str, after_seq: i64) -> AppResult<i32> {
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE conversation_id = ?1 AND sender_role = 'user' AND seq > ?2",
                params![conversation_id, after_seq],
                |r| r.get(0),
            )?)
        })
    }

    pub(crate) fn lore_context_before(&self, conversation_id: &str, before_seq: i64) -> AppResult<Vec<(String, String)>> {
        self.with_conn(|conn| {
            let mut rows = query_vec(
                conn,
                "SELECT created_at, substr(trim(content), 1, 96) FROM messages
                 WHERE conversation_id = ?1 AND seq < ?2 AND sender_role = 'user'
                   AND trim(content) <> '' AND trim(content) <> '[图片]'
                 ORDER BY seq DESC LIMIT 20",
                params![conversation_id, before_seq],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            rows.reverse();
            Ok(rows)
        })
    }

    pub fn list_messages_for_digest(
        &self,
        conversation_id: &str,
        after_seq: i64,
        limit: usize,
    ) -> AppResult<Vec<DigestMessageRow>> {
        self.with_conn(|conn| {
            query_vec(
                conn,
                "SELECT seq, sender_role, sender_name, sender_handle, content, attachments_json, created_at
                 FROM messages WHERE conversation_id = ?1 AND seq > ?2
                 ORDER BY seq ASC LIMIT ?3",
                params![conversation_id, after_seq, limit as i64],
                |r| {
                    let attachments_json: String = r.get(5)?;
                    let attachments = match attachments_json.trim() {
                        "" | "[]" => Vec::new(),
                        raw => match serde_json::from_str::<Vec<serde_json::Value>>(raw) {
                            Ok(items) => items.into_iter().map(|v| serde_json::from_value(v).ok()).collect(),
                            Err(_) => vec![None],
                        },
                    };
                    Ok(DigestMessageRow {
                        seq: r.get(0)?,
                        sender_role: r.get(1)?,
                        sender_name: r.get(2)?,
                        sender_handle: r.get(3)?,
                        content: r.get(4)?,
                        attachments,
                        created_at: r.get(6)?,
                    })
                },
            )
        })
    }

    pub(crate) fn mark_conversation_digested_conn(
        conn: &Connection,
        conversation_id: &str,
        last_msg_seq: i64,
    ) -> AppResult<()> {
        conn.execute(
            "UPDATE conversations
             SET last_digest_at = ?2,
                 last_digest_msg_seq = ?3,
                 last_digest_msg_created_at = COALESCE(
                     (SELECT created_at FROM messages WHERE conversation_id = ?1 AND seq = ?3),
                     last_digest_msg_created_at
                 )
             WHERE id = ?1",
            params![conversation_id, now_iso(), last_msg_seq],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub fn mark_conversation_digested(&self, conversation_id: &str, last_msg_seq: i64) -> AppResult<()> {
        self.with_conn(|conn| Self::mark_conversation_digested_conn(conn, conversation_id, last_msg_seq))
    }

    pub fn advance_conversation_digest_cursor(
        &self,
        conversation_id: &str,
        expected_seq: i64,
        new_seq: i64,
    ) -> AppResult<bool> {
        self.with_conn(|conn| {
            let Some(current) = Self::get_digest_cursor_state_conn(conn, conversation_id)? else {
                return Ok(false);
            };
            if current.last_msg_seq != expected_seq {
                return Ok(false);
            }
            let tx = conn.unchecked_transaction()?;
            Self::mark_conversation_digested_conn(&tx, conversation_id, new_seq)?;
            tx.commit()?;
            Ok(true)
        })
    }

    pub fn is_conversation_memory_digest_enabled(&self, conv: &crate::db::ConversationRecord) -> AppResult<bool> {
        if conv.channel == ChannelKind::Web {
            return Ok(true);
        }
        let Some(ext_id) = conv.external_id.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(true);
        };
        if !self.is_chat_allowed(conv.channel, ext_id)? {
            return Ok(false);
        }
        Ok(self.get_chat_policy(conv.channel, ext_id, conv.is_group, &conv.title)?.enable_memory_digest)
    }

    pub(crate) fn last_assistant_reply_timing(
        &self,
        conversation_id: &str,
    ) -> AppResult<(Option<i64>, Option<DateTime<Utc>>)> {
        self.with_conn(|conn| {
            let Some((created_at, delivered_at)): Option<(String, Option<String>)> = query_opt(
                conn,
                "SELECT created_at, CASE WHEN delivery_status = 'sent' THEN delivered_at END
                 FROM messages
                 WHERE conversation_id = ?1 AND sender_role = 'assistant'
                   AND (delivery_status IS NULL OR delivery_status <> 'failed')
                 ORDER BY created_at DESC, seq DESC LIMIT 1",
                params![conversation_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )?
            else {
                return Ok((None, None));
            };
            let cooldown_age = DateTime::parse_from_rfc3339(&created_at)
                .ok()
                .map(|dt| (Utc::now() - dt.with_timezone(&Utc)).num_seconds().max(0));
            let delivery = delivered_at
                .and_then(|raw| DateTime::parse_from_rfc3339(&raw).ok())
                .map(|dt| dt.with_timezone(&Utc));
            Ok((cooldown_age, delivery))
        })
    }

    pub fn count_assistant_replies_today(&self, conversation_id: &str) -> AppResult<i64> {
        let today_start_local = Local::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|naive| Local.from_local_datetime(&naive).earliest())
            .map(|dt| dt.with_timezone(&Utc).to_rfc3339())
            .unwrap_or_else(|| (Utc::now() - Duration::hours(24)).to_rfc3339());
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*) FROM messages
                 WHERE conversation_id = ?1 AND sender_role = 'assistant' AND created_at >= ?2
                   AND (delivery_status IS NULL OR delivery_status <> 'failed')",
                params![conversation_id, today_start_local],
                |r| r.get(0),
            )?)
        })
    }

    // ── Tool Settings ────────────────────────────────────────────────────────

    pub(crate) fn list_tool_settings(&self) -> AppResult<Vec<(ToolSettingDto, AppResult<serde_json::Value>)>> {
        let has_image_model = matches!(self.resolve_role_target(ModelRole::Image), Ok(Some(_)));
        let mut settings: HashMap<String, StoredToolSetting> = self.with_conn(|conn| {
            Ok(query_vec(conn, "SELECT name, enabled, config_json FROM tool_settings", [], |r| {
                let name: String = r.get(0)?;
                let setting = map_stored_tool_setting(r, &name, 1, 2)?;
                Ok((name, setting))
            })?
            .into_iter()
            .collect())
        })?;

        let meta: &[(&str, &str, &str)] = &[
            (TOOL_WEB_SEARCH, "联网搜索", "自然语言提问时自动检索实时资讯、天气、文档与公开资料，开箱即用。"),
            (TOOL_WEB_FETCH, "网页浏览", "读取指定链接的正文与摘要，方便聊文章、帖子或开源项目页面。"),
            (TOOL_GENERATE_IMAGE, "图片生成", "按对话需求调用生图模型画图，并在网页与 Telegram 中直接展示。"),
            (TOOL_MEMORY_OPS, "主动记忆读写", "对话中说「记住这个」或追问往事时，立即检索或写入人物、群梗与话题记忆。"),
            (TOOL_ROUTINE_OPS, "自然语言定时任务", "聊到「半小时后提醒我」「每天早上 9 点发资讯」「不用提醒了」时，自动创建、查询或取消当前会话的定时任务。"),
        ];

        Ok(meta
            .iter()
            .map(|&(name, label, description)| {
                let StoredToolSetting { enabled, config } = settings.remove(name).unwrap_or_else(default_tool_setting);
                let (available, hint) = if name == TOOL_GENERATE_IMAGE && !has_image_model {
                    (false, Some("需先在「连接」页面指派「图片生成」模型".to_string()))
                } else {
                    (true, None)
                };
                (
                    ToolSettingDto {
                        name: name.to_string(),
                        label: label.to_string(),
                        description: description.to_string(),
                        enabled,
                        available,
                        hint,
                        config: Vec::new(),
                    },
                    config,
                )
            })
            .collect())
    }

    pub(crate) fn get_tool_setting(&self, name: &str) -> AppResult<StoredToolSetting> {
        self.with_conn(|conn| Self::read_tool_setting(conn, name))
    }

    pub fn get_tool_config(&self, name: &str) -> AppResult<serde_json::Value> {
        self.get_tool_setting(name)?.config
    }

    fn read_tool_setting(conn: &Connection, name: &str) -> AppResult<StoredToolSetting> {
        Ok(query_opt(
            conn,
            "SELECT enabled, config_json FROM tool_settings WHERE name = ?1",
            params![name],
            |r| map_stored_tool_setting(r, name, 0, 1),
        )?
        .unwrap_or_else(default_tool_setting))
    }

    #[cfg(test)]
    pub fn patch_tool_config(
        &self,
        name: &str,
        patch: impl FnOnce(&serde_json::Value) -> AppResult<serde_json::Value>,
    ) -> AppResult<()> {
        self.update_tool_setting(name, None, Some(patch))
    }

    pub(crate) fn update_tool_setting(
        &self,
        name: &str,
        enabled: Option<bool>,
        patch: Option<impl FnOnce(&serde_json::Value) -> AppResult<serde_json::Value>>,
    ) -> AppResult<()> {
        if !BUILTIN_TOOL_KEYS.contains(&name) {
            return Err(AppError::NotFound("未知工具项".to_string()));
        }
        if enabled.is_none() && patch.is_none() {
            return Ok(());
        }
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let raw = match patch {
                Some(patch) => {
                    let stored = Self::read_tool_setting(&tx, name)?.config?;
                    Some(serde_json::to_string(&patch(&stored)?)?)
                }
                None => None,
            };
            tx.execute(
                "INSERT INTO tool_settings (name, enabled, config_json, updated_at)
                 VALUES (?1, COALESCE(?2, 1), COALESCE(?3, '{}'), ?4)
                 ON CONFLICT(name) DO UPDATE SET
                   enabled = COALESCE(?2, tool_settings.enabled),
                   config_json = COALESCE(?3, tool_settings.config_json),
                   updated_at = excluded.updated_at",
                params![name, enabled, raw, now_iso()],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    // ── Routines ─────────────────────────────────────────────────────────────

    pub fn list_routines(&self) -> AppResult<Vec<RoutineRecord>> {
        self.with_conn(|conn| query_vec(conn, &format!("{ROUTINE_SELECT} {ROUTINE_ORDER}"), [], map_routine_row))
    }

    pub fn list_routines_in_conversation(&self, conversation_id: &str) -> AppResult<Vec<RoutineRecord>> {
        self.with_conn(|conn| {
            query_vec(
                conn,
                &format!("{ROUTINE_SELECT} WHERE r.conversation_id = ?1 {ROUTINE_ORDER}"),
                params![conversation_id],
                map_routine_row,
            )
        })
    }

    pub fn get_routine(&self, id: &str) -> AppResult<Option<RoutineRecord>> {
        self.with_conn(|conn| get_routine_conn(conn, id))
    }

    pub fn create_routine(&self, req: &UpsertRoutineRequest) -> AppResult<RoutineRecord> {
        let (name, prompt) = validate_routine_text(req)?;
        if self.get_conversation(&req.conversation_id)?.is_none() {
            return Err(AppError::NotFound("目标会话不存在".to_string()));
        }
        let normalized_spec = normalize_schedule_spec(req.schedule_kind, &req.schedule_spec)?;
        let enabled = req.enabled.unwrap_or(true);
        let next_run = if enabled { compute_next_run_at(req.schedule_kind, &normalized_spec, Utc::now())? } else { None };
        let (id, now) = (format!("rt-{}", Uuid::new_v4().simple()), now_iso());

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO routines
                 (id, name, conversation_id, schedule_kind, schedule_spec, prompt, enabled,
                  last_run_at, next_run_at, last_status, last_error, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, 'idle', NULL, ?9, ?9)",
                params![id, name, req.conversation_id, req.schedule_kind.as_str(), normalized_spec, prompt, i64::from(enabled), next_run, now],
            )?;
            Ok(())
        })?;
        self.get_routine(&id)?
            .ok_or_else(|| AppError::Internal("创建定时任务后读取失败".to_string()))
    }

    pub fn update_routine(&self, id: &str, req: &UpsertRoutineRequest) -> AppResult<RoutineRecord> {
        let (name, prompt) = validate_routine_text(req)?;
        let normalized_spec = normalize_schedule_spec(req.schedule_kind, &req.schedule_spec)?;

        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let existing = get_routine_conn(&tx, id)?
                .ok_or_else(|| AppError::NotFound("未找到该定时任务".to_string()))?;
            let conv_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
                params![req.conversation_id],
                |r| r.get(0),
            )?;
            if !conv_exists {
                return Err(AppError::NotFound("目标会话不存在".to_string()));
            }
            let enabled = req.enabled.unwrap_or(existing.enabled);
            let now = Utc::now();
            let next_run = if enabled { compute_next_run_at(req.schedule_kind, &normalized_spec, now)? } else { None };
            tx.execute(
                "UPDATE routines
                 SET name = ?1, conversation_id = ?2, schedule_kind = ?3, schedule_spec = ?4,
                     prompt = ?5, enabled = ?6, next_run_at = ?7, updated_at = ?8,
                     run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
                 WHERE id = ?9",
                params![name, req.conversation_id, req.schedule_kind.as_str(), normalized_spec, prompt, i64::from(enabled), next_run, now.to_rfc3339(), id],
            )?;
            let updated = get_routine_conn(&tx, id)?
                .ok_or_else(|| AppError::NotFound("未找到该定时任务".to_string()))?;
            tx.commit()?;
            Ok(updated)
        })
    }

    pub fn toggle_routine(&self, id: &str, enabled: bool) -> AppResult<RoutineRecord> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let existing = get_routine_conn(&tx, id)?
                .ok_or_else(|| AppError::NotFound("未找到该定时任务".to_string()))?;
            let now = Utc::now();
            let next_run = if enabled { compute_next_run_at(existing.schedule_kind, &existing.schedule_spec, now)? } else { None };
            tx.execute(
                "UPDATE routines
                 SET enabled = ?1, next_run_at = ?2, updated_at = ?3,
                     run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
                 WHERE id = ?4",
                params![i64::from(enabled), next_run, now.to_rfc3339(), id],
            )?;
            let updated = get_routine_conn(&tx, id)?
                .ok_or_else(|| AppError::NotFound("未找到该定时任务".to_string()))?;
            tx.commit()?;
            Ok(updated)
        })
    }

    pub fn delete_routine(&self, id: &str) -> AppResult<()> {
        if self.with_conn(|conn| Ok(conn.execute("DELETE FROM routines WHERE id = ?1", params![id])?))? == 0 {
            return Err(AppError::NotFound("未找到该定时任务".to_string()));
        }
        Ok(())
    }

    pub fn delete_routine_in_conversation(&self, id: &str, conversation_id: &str) -> AppResult<()> {
        let affected = self.with_conn(|conn| {
            Ok(conn.execute("DELETE FROM routines WHERE id = ?1 AND conversation_id = ?2", params![id, conversation_id])?)
        })?;
        if affected == 0 {
            return Err(AppError::NotFound("当前会话没有找到这个定时任务".to_string()));
        }
        Ok(())
    }

    pub fn claim_due_routines(
        &self,
        now_utc: DateTime<Utc>,
        lease: Duration,
        in_flight: &[String],
        capacity: usize,
    ) -> AppResult<Vec<RoutineRecord>> {
        if capacity == 0 {
            return Ok(Vec::new());
        }
        let now_str = now_utc.to_rfc3339();
        let stale_before = (now_utc - lease).to_rfc3339();
        let token = format!("rc-{}", Uuid::new_v4().simple());

        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            recover_routine_claims(&tx, now_utc, Some(&stale_before))?;
            let candidates: Vec<String> = query_vec(
                &tx,
                "SELECT id FROM routines
                 WHERE enabled = 1 AND next_run_at IS NOT NULL AND next_run_at <= ?1 AND claim_token IS NULL
                 ORDER BY next_run_at ASC, created_at ASC, id ASC",
                params![now_str],
                |r| r.get(0),
            )?;

            let mut claimed = Vec::new();
            for id in candidates {
                if claimed.len() == capacity {
                    break;
                }
                if in_flight.iter().any(|running| running == &id) {
                    continue;
                }
                let won = tx.execute(
                    "UPDATE routines
                     SET claim_token = ?1, claimed_at = ?2, run_version = run_version + 1
                     WHERE id = ?3 AND enabled = 1
                       AND next_run_at IS NOT NULL AND next_run_at <= ?2 AND claim_token IS NULL",
                    params![token, now_str, id],
                )?;
                if won > 0
                    && let Some(record) = get_routine_conn(&tx, &id)?
                {
                    claimed.push(record);
                }
            }
            tx.commit()?;
            Ok(claimed)
        })
    }

    pub fn routine_claim_is_current(
        &self,
        routine: &RoutineRecord,
        now_utc: DateTime<Utc>,
        lease: Duration,
    ) -> AppResult<bool> {
        let Some(token) = routine.claim_token.as_deref() else {
            return Ok(false);
        };
        self.with_conn(|conn| {
            Ok(conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM routines
                 WHERE id = ?1 AND claim_token = ?2 AND run_version = ?3 AND enabled = 1 AND claimed_at > ?4)",
                params![routine.id, token, routine.run_version, (now_utc - lease).to_rfc3339()],
                |r| r.get(0),
            )?)
        })
    }

    pub fn complete_routine_run(
        &self,
        routine: &RoutineRecord,
        now_utc: DateTime<Utc>,
        result: RoutineRunResult,
        error_msg: Option<&str>,
    ) -> AppResult<bool> {
        let Some(token) = routine.claim_token.as_deref() else {
            return Ok(false);
        };
        let (next_enabled, next_run) =
            advance_routine_plan(routine.schedule_kind, &routine.schedule_spec, routine.enabled, now_utc);
        let now_str = now_utc.to_rfc3339();
        self.with_conn(|conn| {
            let affected = conn.execute(
                "UPDATE routines
                 SET enabled = ?1, last_run_at = ?2, next_run_at = ?3,
                     last_status = ?4, last_error = ?5, updated_at = ?2,
                     run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
                 WHERE id = ?6 AND claim_token = ?7 AND run_version = ?8",
                params![i64::from(next_enabled), now_str, next_run, result.as_str(), error_msg, routine.id, token, routine.run_version],
            )?;
            Ok(affected > 0)
        })
    }

    pub fn recover_stale_routine_claims(&self, now_utc: DateTime<Utc>) -> AppResult<Vec<RoutineRecord>> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let recovered = recover_routine_claims(&tx, now_utc, None)?;
            tx.commit()?;
            Ok(recovered)
        })
    }
}

fn recover_routine_claims(
    tx: &Transaction<'_>,
    now_utc: DateTime<Utc>,
    stale_before: Option<&str>,
) -> AppResult<Vec<RoutineRecord>> {
    let now_str = now_utc.to_rfc3339();
    let stale = query_vec(
        tx,
        &format!(
            "{ROUTINE_SELECT} WHERE r.claim_token IS NOT NULL
             AND (?1 IS NULL OR r.claimed_at IS NULL OR r.claimed_at <= ?1)
             ORDER BY r.next_run_at ASC"
        ),
        params![stale_before],
        map_routine_row,
    )?;

    let mut recovered = Vec::new();
    for routine in stale {
        let (next_enabled, next_run) =
            advance_routine_plan(routine.schedule_kind, &routine.schedule_spec, routine.enabled, now_utc);
        let last_run = routine.claimed_at.clone().unwrap_or_else(|| now_str.clone());
        let note = format!("执行中断或领取已过期，送达结果未知，未自动重发（上次尝试 {last_run}）");
        let affected = tx.execute(
            "UPDATE routines
             SET enabled = ?1, last_run_at = ?2, next_run_at = ?3,
                 last_status = 'unknown', last_error = ?4, updated_at = ?5,
                 run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
             WHERE id = ?6 AND claim_token = ?7 AND run_version = ?8",
            params![i64::from(next_enabled), last_run, next_run, note, now_str, routine.id, routine.claim_token, routine.run_version],
        )?;
        if affected > 0 {
            recovered.push(routine);
        }
    }
    Ok(recovered)
}

fn advance_routine_plan(
    kind: RoutineScheduleKind,
    spec: &str,
    enabled: bool,
    now_utc: DateTime<Utc>,
) -> (bool, Option<String>) {
    if kind == RoutineScheduleKind::Once || !enabled {
        return (false, None);
    }
    let next = compute_next_run_at(kind, spec, now_utc + Duration::seconds(1)).ok().flatten();
    (true, next)
}

fn map_chat_policy_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChatPolicyDto> {
    let ch_str: String = r.get(1)?;
    let ext_id: String = r.get(2)?;
    let is_group = r.get::<_, i64>(3)? != 0;
    let mode_opt: Option<String> = r.get(5)?;
    let reply_mode = match mode_opt.as_deref() {
        Some(m) => ChatReplyMode::from_db(m),
        None if is_group => ChatReplyMode::MentionOnly,
        None => ChatReplyMode::Active,
    };
    let reply_length_str: String = r.get(12)?;
    let updated_raw: String = r.get(19)?;
    Ok(ChatPolicyDto {
        id: format!("{ch_str}:{ext_id}"),
        conversation_id: r.get(0)?,
        channel: ChannelKind::from_db(&ch_str),
        external_id: ext_id,
        is_group,
        title: r.get(4)?,
        reply_mode,
        cooldown_seconds: r.get(6)?,
        daily_proactive_limit: r.get(7)?,
        quiet_hours_start: r.get(8)?,
        quiet_hours_end: r.get(9)?,
        trigger_keywords: r.get(10)?,
        context_history_limit: r.get(11)?,
        reply_length: ChatReplyLengthPreference::from_db(&reply_length_str),
        custom_instruction: r.get(13)?,
        allow_tools: r.get::<_, i64>(14)? != 0,
        allow_image_gen: r.get::<_, i64>(15)? != 0,
        allow_routine_tools: r.get::<_, i64>(16)? != 0,
        enable_memory_digest: r.get::<_, i64>(17)? != 0,
        allow_cross_chat_memory: r.get::<_, i64>(18)? != 0,
        updated_at: format_display_time(&updated_raw),
    })
}

fn map_routine_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RoutineRecord> {
    Ok(RoutineRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        conversation_id: r.get(2)?,
        conversation_title: r.get(3)?,
        channel: ChannelKind::from_db(&r.get::<_, String>(4)?),
        schedule_kind: RoutineScheduleKind::from_db(&r.get::<_, String>(5)?),
        schedule_spec: r.get(6)?,
        prompt: r.get(7)?,
        enabled: r.get::<_, i64>(8)? != 0,
        last_run_at: r.get(9)?,
        next_run_at: r.get(10)?,
        last_status: r.get(11)?,
        last_error: r.get(12)?,
        run_version: r.get(13)?,
        claim_token: r.get(14)?,
        claimed_at: r.get(15)?,
    })
}

pub fn normalize_chat_identifier(channel: ChannelKind, raw: &str, is_group: bool) -> AppResult<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("请填写平台聊天标识".to_string()));
    }
    match channel {
        ChannelKind::Web => Err(AppError::BadRequest("网页内置对话无需配置平台聊天策略".to_string())),
        ChannelKind::Qq => {
            let lower = trimmed.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("group:") {
                let id = rest.trim();
                if id.is_empty() {
                    return Err(AppError::BadRequest("请填写有效的 QQ 群号".to_string()));
                }
                Ok((format!("group:{id}"), true))
            } else if let Some(rest) = lower.strip_prefix("private:") {
                let id = rest.trim();
                if id.is_empty() {
                    return Err(AppError::BadRequest("请填写有效的 QQ 号".to_string()));
                }
                Ok((format!("private:{id}"), false))
            } else if is_group {
                Ok((format!("group:{trimmed}"), true))
            } else {
                Ok((format!("private:{trimmed}"), false))
            }
        }
        ChannelKind::Telegram => Ok((trimmed.to_string(), is_group)),
    }
}

pub fn normalize_hhmm(raw: Option<&str>) -> AppResult<Option<String>> {
    let Some(s) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    let parsed = NaiveTime::parse_from_str(s, "%H:%M")
        .map_err(|_| AppError::BadRequest(format!("时间格式无效「{s}」，请使用 HH:MM（如 09:00）")))?;
    Ok(Some(parsed.format("%H:%M").to_string()))
}

pub fn normalize_schedule_spec(kind: RoutineScheduleKind, raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("请填写触发时间规格".to_string()));
    }
    match kind {
        RoutineScheduleKind::Once => {
            if let Some(rest) = trimmed.strip_prefix('+') {
                let (num_str, unit) = rest.split_at(rest.len().saturating_sub(1));
                let n: i64 = num_str.trim().parse().map_err(|_| AppError::BadRequest("相对时间格式示例：+15m 或 +2h".to_string()))?;
                if n <= 0 {
                    return Err(AppError::BadRequest("相对时间必须大于 0".to_string()));
                }
                let delta = match unit.to_ascii_lowercase().as_str() {
                    "m" => Duration::minutes(n),
                    "h" => Duration::hours(n),
                    "d" => Duration::days(n),
                    _ => return Err(AppError::BadRequest("相对时间单位仅支持 m（分钟）/ h（小时）/ d（天）".to_string())),
                };
                return Ok((Local::now() + delta).format("%Y-%m-%d %H:%M").to_string());
            }
            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Ok(dt.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string());
            }
            for fmt in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S"] {
                if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
                    return Ok(naive.format("%Y-%m-%d %H:%M").to_string());
                }
            }
            Err(AppError::BadRequest(
                "单次触发时间格式应为 YYYY-MM-DD HH:MM（如 2026-12-09 20:30）或相对时间 +15m".to_string(),
            ))
        }
        RoutineScheduleKind::Daily => {
            let t = NaiveTime::parse_from_str(trimmed, "%H:%M")
                .map_err(|_| AppError::BadRequest("每天触发时间格式应为 HH:MM（如 09:00）".to_string()))?;
            Ok(t.format("%H:%M").to_string())
        }
        RoutineScheduleKind::Weekly => {
            let (days_part, time_part) = trimmed
                .split_once('@')
                .ok_or_else(|| AppError::BadRequest("每周触发格式应为 MON,WED,FRI@09:00".to_string()))?;
            let t = NaiveTime::parse_from_str(time_part.trim(), "%H:%M")
                .map_err(|_| AppError::BadRequest("每周触发时间部分应为 HH:MM（如 09:00）".to_string()))?;
            let mut days: Vec<&'static str> = Vec::new();
            for token in days_part.split([',', '，', ' ']).filter(|s| !s.is_empty()) {
                let wd = parse_weekday(token)
                    .ok_or_else(|| AppError::BadRequest(format!("无法识别的星期「{token}」，请使用 MON..SUN")))?;
                let code = weekday_meta(wd).0;
                if !days.contains(&code) {
                    days.push(code);
                }
            }
            if days.is_empty() {
                return Err(AppError::BadRequest("请至少选择一个星期几".to_string()));
            }
            Ok(format!("{}@{}", days.join(","), t.format("%H:%M")))
        }
        RoutineScheduleKind::Interval => {
            let mins: i64 = trimmed
                .parse()
                .map_err(|_| AppError::BadRequest("间隔频率请填写整数分钟数（如 60）".to_string()))?;
            if !(1..=10080).contains(&mins) {
                return Err(AppError::BadRequest("间隔分钟数需在 1 到 10080（7 天）之间".to_string()));
            }
            Ok(mins.to_string())
        }
    }
}

fn next_local_occurrence(
    after_local: DateTime<Local>,
    time: NaiveTime,
    max_days: i64,
    allow_day: impl Fn(Weekday) -> bool,
) -> Option<String> {
    (0..=max_days).find_map(|offset| {
        let date = after_local.date_naive() + Duration::days(offset);
        if !allow_day(date.weekday()) {
            return None;
        }
        Local
            .from_local_datetime(&date.and_time(time))
            .earliest()
            .filter(|c| *c > after_local)
            .map(|c| c.with_timezone(&Utc).to_rfc3339())
    })
}

pub fn compute_next_run_at(
    kind: RoutineScheduleKind,
    normalized_spec: &str,
    after_utc: DateTime<Utc>,
) -> AppResult<Option<String>> {
    let after_local = after_utc.with_timezone(&Local);
    match kind {
        RoutineScheduleKind::Once => {
            let naive = NaiveDateTime::parse_from_str(normalized_spec, "%Y-%m-%d %H:%M")
                .map_err(|_| AppError::BadRequest("无效的单次触发时间".to_string()))?;
            let dt = Local
                .from_local_datetime(&naive)
                .earliest()
                .ok_or_else(|| AppError::BadRequest("无法解析本地时间".to_string()))?;
            Ok(Some(dt.with_timezone(&Utc).to_rfc3339()))
        }
        RoutineScheduleKind::Daily => {
            let time = NaiveTime::parse_from_str(normalized_spec, "%H:%M")
                .map_err(|_| AppError::BadRequest("无效的每天触发时间".to_string()))?;
            Ok(next_local_occurrence(after_local, time, 2, |_| true))
        }
        RoutineScheduleKind::Weekly => {
            let (days_part, time_part) = normalized_spec
                .split_once('@')
                .ok_or_else(|| AppError::BadRequest("无效的每周触发规格".to_string()))?;
            let time = NaiveTime::parse_from_str(time_part, "%H:%M")
                .map_err(|_| AppError::BadRequest("无效的每周触发时间".to_string()))?;
            let target_days: Vec<Weekday> = days_part.split(',').filter_map(parse_weekday).collect();
            if target_days.is_empty() {
                return Ok(None);
            }
            Ok(next_local_occurrence(after_local, time, 8, |wd| target_days.contains(&wd)))
        }
        RoutineScheduleKind::Interval => {
            let mins: i64 = normalized_spec
                .parse()
                .map_err(|_| AppError::BadRequest("无效的间隔分钟数".to_string()))?;
            Ok(Some((after_utc + Duration::minutes(mins.max(1))).to_rfc3339()))
        }
    }
}

pub fn format_schedule_label(kind: RoutineScheduleKind, spec: &str) -> String {
    match kind {
        RoutineScheduleKind::Once => format!("单次 {}", spec.get(5..).unwrap_or(spec)),
        RoutineScheduleKind::Daily => format!("每天 {spec}"),
        RoutineScheduleKind::Weekly => {
            if let Some((days, time)) = spec.split_once('@') {
                let labels: Vec<&str> = days.split(',').filter_map(parse_weekday).map(|w| weekday_meta(w).1).collect();
                if !labels.is_empty() {
                    return format!("每周{} {time}", labels.join("、"));
                }
            }
            format!("每周 {spec}")
        }
        RoutineScheduleKind::Interval => match spec.parse::<i64>() {
            Ok(mins) if mins >= 60 && mins % 60 == 0 => format!("每 {} 小时", mins / 60),
            Ok(mins) => format!("每 {mins} 分钟"),
            Err(_) => format!("每 {spec} 分钟"),
        },
    }
}

fn parse_weekday(token: &str) -> Option<Weekday> {
    match token.trim().to_ascii_uppercase().as_str() {
        "MON" | "1" | "周一" | "一" => Some(Weekday::Mon),
        "TUE" | "2" | "周二" | "二" => Some(Weekday::Tue),
        "WED" | "3" | "周三" | "三" => Some(Weekday::Wed),
        "THU" | "4" | "周四" | "四" => Some(Weekday::Thu),
        "FRI" | "5" | "周五" | "五" => Some(Weekday::Fri),
        "SAT" | "6" | "周六" | "六" => Some(Weekday::Sat),
        "SUN" | "7" | "0" | "周日" | "日" => Some(Weekday::Sun),
        _ => None,
    }
}

fn weekday_meta(wd: Weekday) -> (&'static str, &'static str) {
    match wd {
        Weekday::Mon => ("MON", "一"),
        Weekday::Tue => ("TUE", "二"),
        Weekday::Wed => ("WED", "三"),
        Weekday::Thu => ("THU", "四"),
        Weekday::Fri => ("FRI", "五"),
        Weekday::Sat => ("SAT", "六"),
        Weekday::Sun => ("SUN", "日"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mem_db() -> Db {
        Db::open_in_memory().unwrap()
    }

    fn exec(db: &Db, sql: &str, p: impl rusqlite::Params) {
        db.with_conn(|c| { c.execute(sql, p)?; Ok(()) }).unwrap();
    }

    fn routine_req(conversation_id: &str, kind: RoutineScheduleKind, spec: &str) -> UpsertRoutineRequest {
        UpsertRoutineRequest {
            name: "喝水提醒".into(),
            conversation_id: conversation_id.into(),
            schedule_kind: kind,
            schedule_spec: spec.into(),
            prompt: "提醒我喝水".into(),
            enabled: Some(true),
        }
    }

    fn seed_due_routine(title: &str, kind: RoutineScheduleKind, spec: &str) -> (Db, String, RoutineRecord, DateTime<Utc>) {
        let db = mem_db();
        let conv = db.create_web_conversation(Some(title)).unwrap();
        let rt = db.create_routine(&routine_req(&conv.id, kind, spec)).unwrap();
        let due = Utc::now() + Duration::minutes(31);
        (db, conv.id, rt, due)
    }

    struct TempDbFile(std::path::PathBuf);
    impl TempDbFile {
        fn new(tag: &str) -> Self {
            Self(std::env::temp_dir().join(format!("bebot-{tag}-{}.db", Uuid::new_v4().simple())))
        }
    }
    impl Drop for TempDbFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(format!("{}-wal", self.0.display()));
            let _ = std::fs::remove_file(format!("{}-shm", self.0.display()));
        }
    }

    #[test]
    fn digest_time_bounds_compare_instants_across_offsets_and_subseconds() {
        let db = mem_db();
        let conv = db.create_web_conversation(Some("时间边界")).unwrap();
        let other = db.create_web_conversation(Some("其他会话")).unwrap();
        for (id, text, created_at) in [
            (&conv.id, "before", "2026-12-20T07:59:59.999999999+08:00"),
            (&conv.id, "after", "2026-12-19T19:00:00.000000001-05:00"),
            (&other.id, "unrelated", "2026-12-20T00:00:00Z"),
            (&conv.id, "equal", "2026-12-20T08:00:00+08:00"),
        ] {
            let msg = db.append_message(id, None, "user", "测试", text).unwrap();
            exec(&db, "UPDATE messages SET created_at = ?1 WHERE id = ?2", params![created_at, msg.id]);
        }
        let cursor_time = "2026-12-20T00:00:00Z";
        exec(&db, "UPDATE conversations SET last_digest_msg_created_at = ?1 WHERE id = ?2", params![cursor_time, conv.id]);

        assert_eq!(db.get_conversation_digest_cursor(&conv.id).unwrap().unwrap().last_msg_seq, 1);
        assert_eq!(db.digest_backfill_seq_bounds(&conv.id, cursor_time, Some(cursor_time)).unwrap(), Some((3, 4)));
        assert_eq!(db.digest_backfill_seq_bounds(&conv.id, cursor_time, None).unwrap(), Some((1, 4)));
    }

    #[test]
    fn soul_config_defaults_and_updates() {
        let db = mem_db();
        let def = db.get_soul_config().unwrap();
        assert_eq!(def.bot_name, "BeBot");
        assert!(def.quiet_hours_start.is_none());
        assert_eq!(def.max_tool_rounds, DEFAULT_MAX_TOOL_ROUNDS);

        let soul_req = |rounds| UpdateSoulConfigRequest {
            bot_name: "小贝".into(),
            persona: "爱喝美式的毒舌损友".into(),
            speaking_style: "极简口语".into(),
            boundaries: "不说教".into(),
            quiet_hours_start: Some("23:00".into()),
            quiet_hours_end: Some("08:00".into()),
            max_tool_rounds: rounds,
        };
        let updated = db.update_soul_config(&soul_req(Some(12))).unwrap();
        assert_eq!((updated.bot_name.as_str(), updated.quiet_hours_start.as_deref(), updated.max_tool_rounds), ("小贝", Some("23:00"), 12));
        // Omitting max_tool_rounds keeps the previously configured value.
        assert_eq!(db.update_soul_config(&soul_req(None)).unwrap().max_tool_rounds, 12);
    }

    #[test]
    fn context_history_limit_zero_means_follow_global_and_survives_a_save() {
        let db = mem_db();
        let fresh = db.get_chat_policy(ChannelKind::Telegram, "chat-1", false, "私聊").unwrap();
        assert_eq!(fresh.context_history_limit, CONTEXT_HISTORY_LIMIT_INHERIT);

        let save_limit = |limit: Option<i32>| {
            db.update_chat_policy(&UpdateChatPolicyRequest {
                channel: ChannelKind::Telegram,
                external_id: "chat-1".into(),
                is_group: false,
                reply_mode: fresh.reply_mode,
                cooldown_seconds: fresh.cooldown_seconds,
                daily_proactive_limit: fresh.daily_proactive_limit,
                quiet_hours_start: None,
                quiet_hours_end: None,
                trigger_keywords: None,
                context_history_limit: limit,
                reply_length: None,
                custom_instruction: None,
                allow_tools: None,
                allow_image_gen: None,
                allow_routine_tools: None,
                enable_memory_digest: None,
                allow_cross_chat_memory: None,
            })
            .unwrap()
            .context_history_limit
        };

        for (input, expected) in [
            (Some(0), CONTEXT_HISTORY_LIMIT_INHERIT),
            (Some(2), CONTEXT_HISTORY_LIMIT_MIN),
            (Some(24), 24),
            (None, 24),
            (Some(0), CONTEXT_HISTORY_LIMIT_INHERIT),
        ] {
            assert_eq!(save_limit(input), expected);
        }
        assert_eq!(
            db.get_chat_policy(ChannelKind::Telegram, "chat-1", false, "私聊").unwrap().context_history_limit,
            CONTEXT_HISTORY_LIMIT_INHERIT
        );
    }

    #[test]
    fn policy_resolution_keeps_the_concrete_account_scoped_conversation() {
        let db = mem_db();
        let convs: Vec<_> = [("account-a", "成员甲"), ("account-b", "成员乙")]
            .map(|(acct, who)| {
                db.upsert_external_conversation_for_account(ChannelKind::Telegram, Some(acct), "group:same", "同名群聊", true, who).unwrap()
            })
            .into();
        for c in &convs {
            let p = db
                .get_chat_policy_for_conversation(&c.id, c.channel, c.external_id.as_deref().unwrap(), c.is_group, &c.title)
                .unwrap();
            assert_eq!(p.conversation_id.as_deref(), Some(c.id.as_str()));
        }
    }

    #[test]
    fn routine_schedule_normalization_and_labels() {
        for (kind, raw, norm, label) in [
            (RoutineScheduleKind::Daily, "9:05", "09:05", "每天 09:05"),
            (RoutineScheduleKind::Weekly, "mon,fri@18:30", "MON,FRI@18:30", "每周一、五 18:30"),
            (RoutineScheduleKind::Interval, "120", "120", "每 2 小时"),
        ] {
            let got = normalize_schedule_spec(kind, raw).unwrap();
            assert_eq!(got, norm);
            assert_eq!(format_schedule_label(kind, &got), label);
        }
        assert_eq!(normalize_schedule_spec(RoutineScheduleKind::Once, "+15m").unwrap().len(), 16);
    }

    #[test]
    fn routine_crud_and_due_advancement() {
        let (db, _, created, due) = seed_due_routine("提醒测试", RoutineScheduleKind::Interval, "30");
        let lease = Duration::minutes(15);
        assert!(created.next_run_at.is_some());
        assert!(db.claim_due_routines(Utc::now(), lease, &[], 4).unwrap().is_empty());

        let claimed = db.claim_due_routines(due, lease, &[], 4).unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].id, created.id);
        assert!(db.complete_routine_run(&claimed[0], due, RoutineRunResult::Ok, None).unwrap());
        let after = db.get_routine(&created.id).unwrap().unwrap();
        assert_eq!(after.last_status, "ok");
        assert!(after.enabled);
    }

    #[test]
    fn chat_access_mode_switching_seeds_whitelist_and_filters_policies() {
        let db = mem_db();
        db.upsert_external_conversation(ChannelKind::Telegram, "-100999", "TG 测试群", true, "Alice").unwrap();
        db.upsert_external_conversation(ChannelKind::Qq, "private:88888", "阿明", false, "阿明").unwrap();

        let initial = db.get_chat_policy_overview().unwrap();
        assert_eq!((initial.access_mode, initial.policies.len()), (ChatAccessMode::Auto, 2));
        assert!(db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());

        let set_mode = |access_mode, manual_list_mode| {
            db.update_chat_access_config(&UpdateChatAccessConfigRequest { access_mode, manual_list_mode }).unwrap()
        };
        let add_acl = |list_mode, ext: &str, label: &str| {
            db.add_chat_access_entry(&AddChatAccessEntryRequest {
                list_mode,
                channel: ChannelKind::Qq,
                external_id: ext.into(),
                is_group: true,
                label: Some(label.into()),
            })
            .unwrap()
        };

        let manual = set_mode(ChatAccessMode::Manual, ChatListMode::Whitelist);
        assert_eq!((manual.access_mode, manual.manual_list_mode, manual.whitelist.len(), manual.policies.len()), (ChatAccessMode::Manual, ChatListMode::Whitelist, 2, 2));
        assert!(db.is_chat_allowed(ChannelKind::Telegram, "-100999").unwrap());
        assert!(db.is_chat_allowed(ChannelKind::Qq, "private:88888").unwrap());
        assert!(!db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());

        let with_new = add_acl(ChatListMode::Whitelist, "77777", "预设新群");
        assert_eq!((with_new.whitelist.len(), with_new.policies.len()), (3, 3));
        assert!(db.is_chat_allowed(ChannelKind::Qq, "group:77777").unwrap());

        let bl = set_mode(ChatAccessMode::Manual, ChatListMode::Blacklist);
        assert_eq!(bl.policies.len(), 2);
        assert!(db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());

        let bl2 = add_acl(ChatListMode::Blacklist, "group:55555", "屏蔽群");
        assert_eq!(bl2.blacklist.len(), 1);
        assert!(!db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());
    }

    // ── Routine claim identity, versioned write-back and recovery (P1-12) ────

    thread_local! {
        static WRITE_GATE: std::cell::RefCell<Option<(
            std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>,
        )>> = const { std::cell::RefCell::new(None) };
    }

    fn pause_at_write_lock(_attempt: i32) -> bool {
        WRITE_GATE.with(|gate| {
            let Some((blocked, release)) = gate.borrow_mut().take() else { return false };
            blocked.send(()).is_ok() && release.recv_timeout(std::time::Duration::from_secs(10)).is_ok()
        })
    }

    fn assert_concurrent_routine_write_uses_current_state(edit: bool) {
        let tmp = TempDbFile::new("routine-edit-toggle");
        let setup = Db::open(&tmp.0).unwrap();
        let conv = setup.create_web_conversation(Some("读改写竞争")).unwrap();
        let mut req = routine_req(&conv.id, RoutineScheduleKind::Interval, "30");
        req.enabled = Some(edit);
        let routine = setup.create_routine(&req).unwrap();
        req.schedule_spec = "240".into();
        req.enabled = None;
        let other = Db::open(&tmp.0).unwrap();
        let (blocked_tx, blocked_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let started = Utc::now();
        let result = std::thread::scope(|scope| {
            setup
                .with_conn(|conn| {
                    let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
                    let id = routine.id.clone();
                    let worker = scope.spawn(move || {
                        WRITE_GATE.with(|gate| *gate.borrow_mut() = Some((blocked_tx, release_rx)));
                        other.with_conn(|c| { c.busy_handler(Some(pause_at_write_lock))?; Ok(()) }).unwrap();
                        if edit { other.update_routine(&id, &req) } else { other.toggle_routine(&id, true) }
                    });
                    blocked_rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap();
                    tx.execute(
                        "UPDATE routines SET enabled = 0, next_run_at = NULL,
                             schedule_spec = '120', run_version = run_version + 1 WHERE id = ?1",
                        params![routine.id],
                    )?;
                    tx.commit()?;
                    release_tx.send(()).unwrap();
                    Ok(worker.join().unwrap().unwrap())
                })
                .unwrap()
        });
        let after = setup.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!((after.run_version, result.run_version), (2, 2));
        if edit {
            assert_eq!((after.schedule_spec.as_str(), after.enabled, after.next_run_at.is_none()), ("240", false, true));
        } else {
            assert_eq!((after.schedule_spec.as_str(), after.enabled), ("120", true));
            let earliest = compute_next_run_at(RoutineScheduleKind::Interval, "120", started).unwrap().unwrap();
            let latest = compute_next_run_at(RoutineScheduleKind::Interval, "120", Utc::now()).unwrap().unwrap();
            let next = after.next_run_at.unwrap();
            assert!(next >= earliest && next <= latest, "got {next}");
        }
    }

    #[test]
    fn concurrent_enable_uses_the_edited_schedule() {
        assert_concurrent_routine_write_uses_current_state(false);
    }

    #[test]
    fn concurrent_edit_preserves_the_concurrent_disable() {
        assert_concurrent_routine_write_uses_current_state(true);
    }

    #[test]
    fn claim_due_routines_hands_one_period_to_exactly_one_claimer() {
        let tmp = TempDbFile::new("routine-claim-race");
        let setup = Db::open(&tmp.0).unwrap();
        let conv = setup.create_web_conversation(Some("并发领取")).unwrap();
        let routine = setup.create_routine(&routine_req(&conv.id, RoutineScheduleKind::Interval, "1")).unwrap();
        let (now, lease) = (Utc::now() + Duration::minutes(2), Duration::minutes(15));
        let (first, second) = (Db::open(&tmp.0).unwrap(), Db::open(&tmp.0).unwrap());

        let barrier = std::sync::Barrier::new(2);
        let (a_len, b_len) = std::thread::scope(|scope| {
            let a = scope.spawn(|| { barrier.wait(); first.claim_due_routines(now, lease, &[], 4).unwrap().len() });
            let b = scope.spawn(|| { barrier.wait(); second.claim_due_routines(now, lease, &[], 4).unwrap().len() });
            (a.join().unwrap(), b.join().unwrap())
        });
        assert_eq!(a_len + b_len, 1, "one claimer wins: {a_len} / {b_len}");
        let after = setup.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(after.run_version, 1);
        assert!(after.claim_token.is_some());
    }

    #[test]
    fn claim_capacity_skips_busy_rows_and_later_serves_every_waiting_once() {
        let db = mem_db();
        let conv = db.create_web_conversation(Some("领取顺序")).unwrap();
        let routines: Vec<_> = ["+15m", "+30m", "+45m"]
            .map(|spec| db.create_routine(&routine_req(&conv.id, RoutineScheduleKind::Once, spec)).unwrap())
            .into();
        let (due, lease) = (Utc::now() + Duration::minutes(60), Duration::minutes(15));

        assert!(db.claim_due_routines(due, lease, &[], 0).unwrap().is_empty());
        assert!(routines.iter().all(|r| db.get_routine(&r.id).unwrap().unwrap().run_version == 0));

        let busy = vec![routines[0].id.clone()];
        for expected in &routines[1..] {
            let claimed = db.claim_due_routines(due, lease, &busy, 1).unwrap();
            assert_eq!(claimed.len(), 1);
            assert_eq!(claimed[0].id, expected.id);
        }
        let last = db.claim_due_routines(due, lease, &[], 1).unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(last[0].id, routines[0].id);
        assert!(db.claim_due_routines(due, lease, &[], 1).unwrap().is_empty());
    }

    #[test]
    fn expired_claims_become_unknown_without_reissuing_the_period() {
        let lease = Duration::minutes(15);
        for (kind, spec) in [(RoutineScheduleKind::Once, "+15m"), (RoutineScheduleKind::Interval, "30")] {
            let (db, _, routine, due) = seed_due_routine("租约", kind, spec);
            let first = db.claim_due_routines(due, lease, &[], 1).unwrap();
            assert_eq!(first.len(), 1);
            assert!(db.claim_due_routines(due + Duration::minutes(5), lease, &[], 1).unwrap().is_empty());

            let expired_at = due + Duration::minutes(20);
            assert!(db.claim_due_routines(expired_at, lease, &[], 1).unwrap().is_empty());
            assert!(!db.complete_routine_run(&first[0], expired_at, RoutineRunResult::Ok, None).unwrap());

            let after = db.get_routine(&routine.id).unwrap().unwrap();
            assert_eq!((after.last_status.as_str(), &after.last_run_at, after.claim_token.is_none()), ("unknown", &first[0].claimed_at, true));
            if kind == RoutineScheduleKind::Once {
                assert!(!after.enabled && after.next_run_at.is_none());
                assert!(db.claim_due_routines(expired_at + Duration::hours(2), lease, &[], 1).unwrap().is_empty());
            } else {
                assert!(after.enabled);
                let next = after.next_run_at.unwrap().parse::<DateTime<Utc>>().unwrap();
                assert!(next > expired_at);
                assert_eq!(db.claim_due_routines(next + Duration::seconds(1), lease, &[], 1).unwrap().len(), 1);
            }
        }
    }

    #[test]
    fn a_routine_still_running_here_is_never_claimed_again() {
        let (db, _, routine, due) = seed_due_routine("在途保护", RoutineScheduleKind::Interval, "30");
        assert!(db.claim_due_routines(due + Duration::hours(2), Duration::minutes(15), &[routine.id.clone()], 4).unwrap().is_empty());
        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!((after.run_version, after.claim_token.is_none()), (0, true));
    }

    #[test]
    fn stale_completion_after_disable_keeps_the_routine_disabled() {
        let (db, _, routine, due) = seed_due_routine("停用", RoutineScheduleKind::Interval, "30");
        let claimed = db.claim_due_routines(due, Duration::minutes(15), &[], 4).unwrap();
        db.toggle_routine(&routine.id, false).unwrap();
        assert!(!db.complete_routine_run(&claimed[0], due, RoutineRunResult::Ok, None).unwrap());
        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!((after.enabled, after.next_run_at.is_none(), after.last_status.as_str(), after.last_run_at.is_none()), (false, true, "idle", true));
    }

    #[test]
    fn stale_completion_after_edit_keeps_the_new_schedule() {
        let (db, conv_id, routine, due) = seed_due_routine("改期", RoutineScheduleKind::Interval, "30");
        let claimed = db.claim_due_routines(due, Duration::minutes(15), &[], 4).unwrap();
        let edited = db.update_routine(&routine.id, &routine_req(&conv_id, RoutineScheduleKind::Daily, "23:59")).unwrap();
        assert!(!db.complete_routine_run(&claimed[0], due, RoutineRunResult::Error, Some("旧失败")).unwrap());
        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!((after.schedule_spec.as_str(), after.schedule_kind, after.next_run_at, after.last_status.as_str(), after.last_error.is_none()), ("23:59", RoutineScheduleKind::Daily, edited.next_run_at, "idle", true));
    }

    #[test]
    fn stale_completion_after_delete_does_not_resurrect_the_routine() {
        let (db, _, routine, due) = seed_due_routine("删除", RoutineScheduleKind::Interval, "30");
        let claimed = db.claim_due_routines(due, Duration::minutes(15), &[], 4).unwrap();
        db.delete_routine(&routine.id).unwrap();
        assert!(!db.complete_routine_run(&claimed[0], due, RoutineRunResult::Ok, None).unwrap());
        assert!(db.get_routine(&routine.id).unwrap().is_none() && db.list_routines().unwrap().is_empty());
    }

    #[test]
    fn crash_recovery_records_unknown_delivery_and_skips_the_period() {
        let db = mem_db();
        let conv = db.create_web_conversation(Some("崩溃恢复")).unwrap();
        let interval = db.create_routine(&routine_req(&conv.id, RoutineScheduleKind::Interval, "30")).unwrap();
        let once = db.create_routine(&routine_req(&conv.id, RoutineScheduleKind::Once, "+15m")).unwrap();
        let (due, lease) = (Utc::now() + Duration::minutes(60), Duration::minutes(15));
        let claimed = db.claim_due_routines(due, lease, &[], 4).unwrap();
        assert_eq!(claimed.len(), 2);
        let claimed_interval = claimed.iter().find(|r| r.id == interval.id).unwrap();

        assert_eq!(db.recover_stale_routine_claims(due + Duration::minutes(1)).unwrap().len(), 2);
        let i_after = db.get_routine(&interval.id).unwrap().unwrap();
        assert_eq!(i_after.last_status, "unknown");
        assert!(i_after.last_error.as_deref().unwrap_or_default().contains("未知"));
        assert!(i_after.enabled && i_after.claim_token.is_none());
        assert!(i_after.next_run_at.as_deref().unwrap() > due.to_rfc3339().as_str());
        assert_eq!(i_after.last_run_at, claimed_interval.claimed_at);

        let o_after = db.get_routine(&once.id).unwrap().unwrap();
        assert_eq!((o_after.last_status.as_str(), o_after.enabled, o_after.next_run_at.is_none()), ("unknown", false, true));
        assert!(db.recover_stale_routine_claims(due + Duration::minutes(2)).unwrap().is_empty());
        assert!(db.claim_due_routines(due + Duration::minutes(2), lease, &[], 4).unwrap().is_empty());
    }

    #[test]
    fn migration_0014_keeps_existing_routines_and_relaxes_the_status_check() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        for &(_, _, sql) in crate::db::MIGRATIONS.iter().filter(|(v, _, _)| *v < 14) {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO conversations (id, channel, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at)
             VALUES ('conv-1', 'web', 'conv-1', '旧会话', 0, '[]', '', '2026-01-01T00:00:00+00:00', '2026-01-01T00:00:00+00:00');
             INSERT INTO routines (id, name, conversation_id, schedule_kind, schedule_spec, prompt, enabled, last_run_at, next_run_at, last_status, last_error, created_at, updated_at)
             VALUES ('rt-1', '旧任务', 'conv-1', 'daily', '09:00', '提醒我喝水', 1,
                 '2026-01-01T09:00:00+00:00', '2026-01-02T09:00:00+00:00', 'ok', NULL,
                 '2026-01-01T00:00:00+00:00', '2026-01-01T09:00:00+00:00');",
        ).unwrap();

        let mig14 = crate::db::MIGRATIONS.iter().find(|(v, _, _)| *v == 14).unwrap().2;
        conn.execute_batch(mig14).unwrap();

        let row: (String, i64, Option<String>, Option<String>) = conn
            .query_row("SELECT last_status, run_version, claim_token, claimed_at FROM routines WHERE id = 'rt-1'", [], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .unwrap();
        assert_eq!(row, ("ok".to_string(), 0, None, None));
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM routines", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        conn.execute("UPDATE routines SET last_status = 'unknown' WHERE id = 'rt-1'", []).unwrap();
        assert!(conn.execute("UPDATE routines SET last_status = 'bogus' WHERE id = 'rt-1'", []).is_err());
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type = 'index' AND name = 'idx_routines_due'", [], |r| r.get::<_, i64>(0)).unwrap(), 1);
        assert_eq!(conn.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| r.get::<_, i64>(0)).unwrap(), 0);
    }

    #[test]
    fn failed_deliveries_do_not_count_as_assistant_replies() {
        let db = mem_db();
        let conv = db.create_web_conversation(Some("回复统计")).unwrap();
        let sent = db.append_message_with_refs(&conv.id, None, "assistant", "BeBot", "发出去了", &[], &[], None).unwrap();
        let failed = db.append_message_with_refs(&conv.id, None, "assistant", "BeBot", "没发出去", &[], &[], None).unwrap();

        let now = Utc::now();
        let today_start = Local::now()
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|n| Local.from_local_datetime(&n).earliest())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|| now - Duration::hours(24));
        let sent_at = (now - Duration::hours(1)).max(today_start);
        exec(&db, "UPDATE messages SET delivery_status = 'sent', created_at = ?2 WHERE id = ?1", params![sent.id, sent_at.to_rfc3339()]);
        exec(&db, "UPDATE messages SET delivery_status = 'failed' WHERE id = ?1", params![failed.id]);

        assert_eq!(db.count_assistant_replies_today(&conv.id).unwrap(), 1);
        let (cooldown_age, delivery) = db.last_assistant_reply_timing(&conv.id).unwrap();
        let elapsed = cooldown_age.expect("delivered reply counts");
        assert_eq!(delivery, None);
        let expected_elapsed = (Utc::now() - sent_at).num_seconds();
        assert!(elapsed >= expected_elapsed - 2 && elapsed <= expected_elapsed + 5, "{elapsed} vs {expected_elapsed}");

        let before = Utc::now();
        db.set_message_delivery_status(&sent.id, crate::types::DeliveryStatus::Sent, None, None).unwrap();
        let delivery = db.last_assistant_reply_timing(&conv.id).unwrap().1.unwrap();
        assert!((before..=Utc::now()).contains(&delivery));

        for (index, status) in [None, Some("pending"), Some("partial"), Some("unknown")].into_iter().enumerate() {
            let extra = db.append_message_with_refs(&conv.id, None, "assistant", "BeBot", &format!("尝试 {index}"), &[], &[], None).unwrap();
            if let Some(status) = status {
                exec(&db, "UPDATE messages SET delivery_status = ?2 WHERE id = ?1", params![extra.id, status]);
            }
            let (age, del) = db.last_assistant_reply_timing(&conv.id).unwrap();
            assert!(age.is_some_and(|a| a < 30));
            assert_eq!(del, None, "{status:?} cannot prove delivery");
        }
        assert_eq!(db.count_assistant_replies_today(&conv.id).unwrap(), 5);
    }

    #[test]
    fn digest_config_ignores_removed_message_dedup_window() {
        let db = mem_db();
        let legacy = r#"{"messageTriggerEnabled":false,"messageTriggerCount":80,"contextEnabled":false,"contextLimitMode":"tokens","contextMessageCount":12,"contextTokenLimit":4,"messageDedupWindow":7,"timerTriggerEnabled":true,"timerIntervalValue":3,"timerIntervalUnit":"hours","timerDailyTime":"04:30","timerDedupHours":2,"extractPeople":true,"extractLore":false,"extractEpisodes":true,"maxMessagesPerDigest":30}"#;
        db.set_setting(SETTING_MEMORY_DIGEST_CONFIG, legacy).unwrap();

        let mut expected: serde_json::Value = serde_json::from_str(legacy).unwrap();
        expected.as_object_mut().unwrap().remove("messageDedupWindow");
        let loaded = db.get_memory_digest_config().unwrap();
        assert_eq!(serde_json::to_value(&loaded).unwrap(), expected);

        db.update_memory_digest_config(&loaded).unwrap();
        let raw = db.get_setting(SETTING_MEMORY_DIGEST_CONFIG).unwrap().unwrap();
        assert_eq!(serde_json::from_str::<serde_json::Value>(&raw).unwrap(), expected);
    }
}
