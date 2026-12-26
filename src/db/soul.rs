use std::sync::atomic::Ordering;

use chrono::{
    DateTime, Datelike, Duration, Local, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::db::cache::ChatPolicyCacheKey;
use crate::db::{Db, format_display_time, now_iso};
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

/// Effective digest cursor for a conversation. `last_msg_seq` is the sequence number of the
/// last processed message (0 when nothing has been digested yet). Legacy rows that only
/// stored `last_digest_msg_created_at` are resolved against message sequence order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DigestCursorState {
    pub last_digest_at: Option<String>,
    pub last_msg_seq: i64,
}

/// One dedupe rule for all three memory kinds: two records that differ only by surrounding or
/// repeated whitespace, or by letter case, are the same record. The automatic digest uses this
/// key to decide "already remembered" for person events, group lore and topic episodes, and
/// manual records pass through the same key, so a digest never duplicates or rewrites a memory
/// a person wrote by hand.
pub fn memory_dedupe_key(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

pub const DEFAULT_BOT_NAME: &str = "BeBot";
pub const DEFAULT_PERSONA: &str = "你是 BeBot，一个自然、真诚、有性格的陪伴型智能伙伴，而不是冷冰冰的客服或指令机器人。你有记忆、有观点、懂分寸，会像熟悉的朋友一样记住大家聊过的话题和群里的梗。";
pub const DEFAULT_SPEAKING_STYLE: &str = "说话像熟人日常发消息，简短利落，不写长篇大论，不用「当然」「很高兴为您服务」「请问有什么可以帮您」这类机械开场白。用用户使用的语言回复。";
pub const DEFAULT_BOUNDARIES: &str = "不编造未核实的事实，拿不准的时效信息先用联网工具查证；在群聊里注意看发言人名字，不刷屏、不抢话、不泄露私聊隐私。";

/// Range a per-conversation history override is clamped to. The chat hot path reads the same
/// window when it builds the history slice, so the console can never promise a value that
/// context building then ignores.
pub const CONTEXT_HISTORY_LIMIT_MIN: i32 = 4;
pub const CONTEXT_HISTORY_LIMIT_MAX: i32 = 80;
/// The one value outside the override range: `0` means the conversation has no window of its
/// own and follows the global 消息上下文控制 setting. Every conversation without a stored
/// policy row reports it.
pub const CONTEXT_HISTORY_LIMIT_INHERIT: i32 = 0;

/// Fold a submitted per-conversation history limit into the two states the hot path knows:
/// `0` keeps following the global setting, anything else becomes an override inside
/// `4..=80`.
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

pub(crate) struct StoredToolSetting {
    pub enabled: bool,
    pub config: AppResult<serde_json::Value>,
}

fn default_tool_setting() -> StoredToolSetting {
    StoredToolSetting {
        enabled: true,
        config: Ok(serde_json::json!({})),
    }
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
        raw.ok().and_then(|raw| parse_search_config(&raw).ok())
            .ok_or_else(|| AppError::Internal("搜索配置无法读取".into()))
    } else {
        raw.map(|raw| {
            serde_json::from_str::<serde_json::Value>(&raw).ok()
                .filter(serde_json::Value::is_object)
                .unwrap_or_else(|| serde_json::json!({}))
        }).map_err(AppError::from)
    };
    Ok(StoredToolSetting { enabled, config })
}

fn parse_search_config(raw: &str) -> Result<serde_json::Value, serde_json::Error> {
    use serde::de::{Error as _, MapAccess, Visitor};

    struct UniqueFields;
    impl<'de> Visitor<'de> for UniqueFields {
        type Value = serde_json::Value;

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a search config object with unique fields")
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

    let mut deserializer = serde_json::Deserializer::from_str(raw);
    let parsed = serde::Deserializer::deserialize_map(&mut deserializer, UniqueFields)?;
    deserializer.end()?;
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
    /// Bumped on every claim, edit, toggle and completion. A write-back that carries an older
    /// version than the row belongs to a run whose routine has moved on, and is rejected.
    pub run_version: i64,
    /// Claim identity for an admitted attempt. `None` means unclaimed, even when already due.
    /// A token means execution was admitted with capacity, never queued waiting for a permit.
    /// Reads preserve it; manual trials must ignore it and own no plan period.
    pub claim_token: Option<String>,
    /// When the live claim was taken (RFC 3339, UTC). Also the lease origin.
    pub claimed_at: Option<String>,
}

/// Result of one formal (scheduled) routine run, as stored in `routines.last_status`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineRunResult {
    /// The message was produced and, for an external conversation, delivered.
    Ok,
    /// Explicitly failed: generation failed, or the channel platform rejected the send.
    Error,
    /// The attempt happened but its result is unknown (the process died mid-run, or the
    /// delivery outcome could not be confirmed). Never resent automatically.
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

impl Db {
    pub(crate) fn seed_soul_and_tools(&self) -> AppResult<()> {
        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT OR IGNORE INTO soul_config
                 (id, bot_name, persona, speaking_style, boundaries, quiet_hours_start, quiet_hours_end, updated_at)
                 VALUES ('default', ?1, ?2, ?3, ?4, NULL, NULL, ?5)",
                params![
                    DEFAULT_BOT_NAME,
                    DEFAULT_PERSONA,
                    DEFAULT_SPEAKING_STYLE,
                    DEFAULT_BOUNDARIES,
                    now
                ],
            )?;

            for name in BUILTIN_TOOL_KEYS {
                conn.execute(
                    "INSERT OR IGNORE INTO tool_settings (name, enabled, updated_at)
                     VALUES (?1, 1, ?2)",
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
            let mut stmt = conn.prepare_cached(
                "SELECT bot_name, persona, speaking_style, boundaries, quiet_hours_start, quiet_hours_end, updated_at
                 FROM soul_config WHERE id = 'default'",
            )?;
            let row = stmt
                .query_row([], |r| {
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
                })
                .optional()?;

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
        let bot_name = req.bot_name.trim();
        if bot_name.is_empty() {
            return Err(AppError::BadRequest("伙伴名称不能为空".to_string()));
        }
        let persona = req.persona.trim();
        if persona.is_empty() {
            return Err(AppError::BadRequest("人设描述不能为空".to_string()));
        }
        let quiet_start = normalize_hhmm(req.quiet_hours_start.as_deref())?;
        let quiet_end = normalize_hhmm(req.quiet_hours_end.as_deref())?;
        if quiet_start.is_some() != quiet_end.is_some() {
            return Err(AppError::BadRequest(
                "免打扰开始与结束时间需成对填写（格式 HH:MM）".to_string(),
            ));
        }

        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO soul_config
                 (id, bot_name, persona, speaking_style, boundaries, quiet_hours_start, quiet_hours_end, updated_at)
                 VALUES ('default', ?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(id) DO UPDATE SET
                   bot_name = excluded.bot_name,
                   persona = excluded.persona,
                   speaking_style = excluded.speaking_style,
                   boundaries = excluded.boundaries,
                   quiet_hours_start = excluded.quiet_hours_start,
                   quiet_hours_end = excluded.quiet_hours_end,
                   updated_at = excluded.updated_at",
                params![
                    bot_name,
                    persona,
                    req.speaking_style.trim(),
                    req.boundaries.trim(),
                    quiet_start,
                    quiet_end,
                    now
                ],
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
        let access_raw = self.get_setting(SETTING_CHAT_ACCESS_MODE)?;
        let list_raw = self.get_setting(SETTING_CHAT_MANUAL_LIST_MODE)?;
        let access_mode = access_raw
            .as_deref()
            .map(ChatAccessMode::from_db)
            .unwrap_or(ChatAccessMode::Auto);
        let manual_list_mode = list_raw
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

        let needle = external_id.trim();
        let in_list: bool = self.with_conn(|conn| {
            conn.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM chat_access_lists
                    WHERE list_mode = ?1 AND channel = ?2 AND lower(external_id) = lower(?3)
                )",
                params![manual_list_mode.as_str(), channel.as_str(), needle],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })?;

        Ok(match manual_list_mode {
            ChatListMode::Whitelist => in_list,
            ChatListMode::Blacklist => !in_list,
        })
    }

    pub fn update_chat_access_config(
        &self,
        req: &UpdateChatAccessConfigRequest,
    ) -> AppResult<ChatPolicyOverviewDto> {
        let (prev_access_mode, _) = self.get_chat_access_config()?;

        // When switching from Auto to Manual, seed all current platform conversations into whitelist.
        if prev_access_mode == ChatAccessMode::Auto && req.access_mode == ChatAccessMode::Manual {
            let now = now_iso();
            self.with_conn(|conn| {
                let mut stmt = conn.prepare(
                    "SELECT channel, external_id, is_group, title
                     FROM conversations
                     WHERE channel IN ('telegram', 'qq')
                       AND external_id IS NOT NULL
                       AND trim(external_id) <> ''",
                )?;
                let rows = stmt.query_map([], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })?;
                let mut existing_chats = Vec::new();
                for item in rows {
                    existing_chats.push(item?);
                }
                drop(stmt);

                for (ch, ext_id, is_group, title) in existing_chats {
                    let entry_id = format!("acl-{}", Uuid::new_v4().simple());
                    conn.execute(
                        "INSERT OR IGNORE INTO chat_access_lists
                         (id, list_mode, channel, external_id, is_group, label, created_at)
                         VALUES (?1, 'whitelist', ?2, ?3, ?4, ?5, ?6)",
                        params![entry_id, ch, ext_id.trim(), is_group, title.trim(), now],
                    )?;
                }
                Ok(())
            })?;
        }

        self.set_setting(SETTING_CHAT_ACCESS_MODE, req.access_mode.as_str())?;
        self.set_setting(SETTING_CHAT_MANUAL_LIST_MODE, req.manual_list_mode.as_str())?;
        self.get_chat_policy_overview()
    }

    pub fn list_chat_access_entries(
        &self,
        list_mode: ChatListMode,
    ) -> AppResult<Vec<ChatAccessEntryDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT a.id, a.list_mode, a.channel, a.external_id, a.is_group,
                        COALESCE(NULLIF(trim(a.label), ''), c.title, a.external_id),
                        a.created_at
                 FROM chat_access_lists a
                 LEFT JOIN conversations c
                   ON c.channel = a.channel AND lower(c.external_id) = lower(a.external_id)
                 WHERE a.list_mode = ?1
                 ORDER BY a.created_at DESC",
            )?;
            let rows = stmt.query_map(params![list_mode.as_str()], |r| {
                let lm: String = r.get(1)?;
                let ch: String = r.get(2)?;
                let is_group_int: i64 = r.get(4)?;
                let created_raw: String = r.get(6)?;
                Ok(ChatAccessEntryDto {
                    id: r.get(0)?,
                    list_mode: ChatListMode::from_db(&lm),
                    channel: ChannelKind::from_db(&ch),
                    external_id: r.get(3)?,
                    is_group: is_group_int != 0,
                    label: r.get(5)?,
                    created_at: format_display_time(&created_raw),
                })
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    pub fn add_chat_access_entry(
        &self,
        req: &AddChatAccessEntryRequest,
    ) -> AppResult<ChatPolicyOverviewDto> {
        let (normalized_id, normalized_is_group) =
            normalize_chat_identifier(req.channel, &req.external_id, req.is_group)?;
        let label = req
            .label
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("")
            .to_string();
        let entry_id = format!("acl-{}", Uuid::new_v4().simple());
        let now = now_iso();

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chat_access_lists
                 (id, list_mode, channel, external_id, is_group, label, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(list_mode, channel, external_id) DO UPDATE SET
                   is_group = excluded.is_group,
                   label = CASE WHEN excluded.label <> '' THEN excluded.label ELSE chat_access_lists.label END",
                params![
                    entry_id,
                    req.list_mode.as_str(),
                    req.channel.as_str(),
                    normalized_id,
                    if normalized_is_group { 1 } else { 0 },
                    label,
                    now
                ],
            )?;
            Ok(())
        })?;

        self.get_chat_policy_overview()
    }

    pub fn remove_chat_access_entry(&self, id: &str) -> AppResult<ChatPolicyOverviewDto> {
        let changed = self.with_conn(|conn| {
            Ok(conn.execute("DELETE FROM chat_access_lists WHERE id = ?1", params![id])?)
        })?;
        if changed == 0 {
            return Err(AppError::NotFound("未找到该名单项".to_string()));
        }
        self.get_chat_policy_overview()
    }

    pub fn get_chat_policy_overview(&self) -> AppResult<ChatPolicyOverviewDto> {
        let (access_mode, manual_list_mode) = self.get_chat_access_config()?;
        let whitelist = self.list_chat_access_entries(ChatListMode::Whitelist)?;
        let blacklist = self.list_chat_access_entries(ChatListMode::Blacklist)?;

        let policies = if access_mode == ChatAccessMode::Manual
            && manual_list_mode == ChatListMode::Whitelist
        {
            self.list_whitelist_chat_policies()?
        } else {
            self.list_auto_chat_policies()?
        };

        Ok(ChatPolicyOverviewDto {
            access_mode,
            manual_list_mode,
            whitelist,
            blacklist,
            policies,
        })
    }

    fn list_auto_chat_policies(&self) -> AppResult<Vec<ChatPolicyDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT c.id, c.channel, c.external_id, c.is_group, c.title,
                        cp.reply_mode,
                        COALESCE(cp.cooldown_seconds, 120),
                        COALESCE(cp.daily_proactive_limit, 20),
                        cp.quiet_hours_start,
                        cp.quiet_hours_end,
                        COALESCE(cp.trigger_keywords, ''),
                        COALESCE(cp.context_history_limit, {CONTEXT_HISTORY_LIMIT_INHERIT}),
                        COALESCE(cp.reply_length, 'global'),
                        COALESCE(cp.custom_instruction, ''),
                        COALESCE(cp.allow_tools, 1),
                        COALESCE(cp.allow_image_gen, 1),
                        COALESCE(cp.allow_routine_tools, 1),
                        COALESCE(cp.enable_memory_digest, 1),
                        COALESCE(cp.allow_cross_chat_memory, 1),
                        COALESCE(cp.updated_at, c.updated_at)
                 FROM conversations c
                 LEFT JOIN chat_policies cp
                   ON cp.channel = c.channel AND lower(cp.external_id) = lower(c.external_id)
                 WHERE c.channel IN ('telegram', 'qq')
                   AND c.external_id IS NOT NULL
                   AND trim(c.external_id) <> ''
                 ORDER BY c.updated_at DESC"
            ))?;
            let rows = stmt.query_map([], map_chat_policy_row)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    fn list_whitelist_chat_policies(&self) -> AppResult<Vec<ChatPolicyDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "SELECT c.id, a.channel, a.external_id,
                        COALESCE(c.is_group, a.is_group),
                        COALESCE(NULLIF(trim(c.title), ''), NULLIF(trim(a.label), ''), a.external_id),
                        cp.reply_mode,
                        COALESCE(cp.cooldown_seconds, 120),
                        COALESCE(cp.daily_proactive_limit, 20),
                        cp.quiet_hours_start,
                        cp.quiet_hours_end,
                        COALESCE(cp.trigger_keywords, ''),
                        COALESCE(cp.context_history_limit, {CONTEXT_HISTORY_LIMIT_INHERIT}),
                        COALESCE(cp.reply_length, 'global'),
                        COALESCE(cp.custom_instruction, ''),
                        COALESCE(cp.allow_tools, 1),
                        COALESCE(cp.allow_image_gen, 1),
                        COALESCE(cp.allow_routine_tools, 1),
                        COALESCE(cp.enable_memory_digest, 1),
                        COALESCE(cp.allow_cross_chat_memory, 1),
                        COALESCE(cp.updated_at, c.updated_at, a.created_at)
                 FROM chat_access_lists a
                 LEFT JOIN conversations c
                   ON c.channel = a.channel AND lower(c.external_id) = lower(a.external_id)
                 LEFT JOIN chat_policies cp
                   ON cp.channel = a.channel AND lower(cp.external_id) = lower(a.external_id)
                 WHERE a.list_mode = 'whitelist'
                 ORDER BY COALESCE(c.updated_at, a.created_at) DESC"
            ))?;
            let rows = stmt.query_map([], map_chat_policy_row)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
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

        let default_mode = if is_group {
            ChatReplyMode::MentionOnly
        } else {
            ChatReplyMode::Active
        };

        let (loaded_ver, dto) = self.with_conn(|conn| {
            let v = self.versions.policies.load(Ordering::Acquire);
            let mut stmt = conn.prepare_cached(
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
            )?;
            let row = stmt
                .query_row(
                    params![channel.as_str(), needle, fallback_title],
                    map_chat_policy_row,
                )
                .optional()?;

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

    /// Resolve a policy for a concrete conversation. Policy settings remain shared by
    /// channel and external id, but the DTO must carry the caller's own account-scoped
    /// conversation rather than an arbitrary sibling with the same external id.
    pub fn get_chat_policy_for_conversation(
        &self,
        conversation_id: &str,
        channel: ChannelKind,
        external_id: &str,
        is_group: bool,
        fallback_title: &str,
    ) -> AppResult<ChatPolicyDto> {
        let mut policy = self.get_chat_policy(channel, external_id, is_group, fallback_title)?;
        if let Some(conversation) = self.get_conversation(conversation_id)? {
            policy.conversation_id = Some(conversation.id);
            policy.title = conversation.title;
            policy.is_group = conversation.is_group;
        }
        Ok(policy)
    }
    pub fn update_chat_policy(&self, req: &UpdateChatPolicyRequest) -> AppResult<ChatPolicyDto> {
        let (normalized_id, normalized_is_group) =
            normalize_chat_identifier(req.channel, &req.external_id, req.is_group)?;

        let existing = self.get_chat_policy(
            req.channel,
            &normalized_id,
            normalized_is_group,
            &normalized_id,
        )?;

        let cooldown = req.cooldown_seconds.clamp(0, 86400);
        let daily_limit = req.daily_proactive_limit.clamp(0, 500);
        let quiet_start = normalize_hhmm(req.quiet_hours_start.as_deref())?;
        let quiet_end = normalize_hhmm(req.quiet_hours_end.as_deref())?;
        if quiet_start.is_some() != quiet_end.is_some() {
            return Err(AppError::BadRequest(
                "免打扰开始与结束时间需成对填写（格式 HH:MM）".to_string(),
            ));
        }

        let trigger_keywords = req
            .trigger_keywords
            .as_deref()
            .map(str::trim)
            .map(ToString::to_string)
            .unwrap_or(existing.trigger_keywords);
        let context_history_limit = normalize_context_history_limit(
            req.context_history_limit
                .unwrap_or(existing.context_history_limit),
        );
        let reply_length = req.reply_length.unwrap_or(existing.reply_length);
        let custom_instruction = req
            .custom_instruction
            .as_deref()
            .map(str::trim)
            .map(ToString::to_string)
            .unwrap_or(existing.custom_instruction);
        let allow_tools = req.allow_tools.unwrap_or(existing.allow_tools);
        let allow_image_gen = req.allow_image_gen.unwrap_or(existing.allow_image_gen);
        let allow_routine_tools = req
            .allow_routine_tools
            .unwrap_or(existing.allow_routine_tools);
        let enable_memory_digest = req
            .enable_memory_digest
            .unwrap_or(existing.enable_memory_digest);
        let allow_cross_chat_memory = req
            .allow_cross_chat_memory
            .unwrap_or(existing.allow_cross_chat_memory);

        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO chat_policies
                 (channel, external_id, is_group, reply_mode, cooldown_seconds, daily_proactive_limit,
                  quiet_hours_start, quiet_hours_end, trigger_keywords, context_history_limit,
                  reply_length, custom_instruction, allow_tools, allow_image_gen, allow_routine_tools,
                  enable_memory_digest, allow_cross_chat_memory, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18)
                 ON CONFLICT(channel, external_id) DO UPDATE SET
                   is_group = excluded.is_group,
                   reply_mode = excluded.reply_mode,
                   cooldown_seconds = excluded.cooldown_seconds,
                   daily_proactive_limit = excluded.daily_proactive_limit,
                   quiet_hours_start = excluded.quiet_hours_start,
                   quiet_hours_end = excluded.quiet_hours_end,
                   trigger_keywords = excluded.trigger_keywords,
                   context_history_limit = excluded.context_history_limit,
                   reply_length = excluded.reply_length,
                   custom_instruction = excluded.custom_instruction,
                   allow_tools = excluded.allow_tools,
                   allow_image_gen = excluded.allow_image_gen,
                   allow_routine_tools = excluded.allow_routine_tools,
                   enable_memory_digest = excluded.enable_memory_digest,
                   allow_cross_chat_memory = excluded.allow_cross_chat_memory,
                   updated_at = excluded.updated_at",
                params![
                    req.channel.as_str(),
                    normalized_id,
                    if normalized_is_group { 1 } else { 0 },
                    req.reply_mode.as_str(),
                    cooldown,
                    daily_limit,
                    quiet_start,
                    quiet_end,
                    trigger_keywords,
                    context_history_limit,
                    reply_length.as_str(),
                    custom_instruction,
                    if allow_tools { 1 } else { 0 },
                    if allow_image_gen { 1 } else { 0 },
                    if allow_routine_tools { 1 } else { 0 },
                    if enable_memory_digest { 1 } else { 0 },
                    if allow_cross_chat_memory { 1 } else { 0 },
                    now
                ],
            )?;
            Ok(())
        })?;

        self.get_chat_policy(
            req.channel,
            &normalized_id,
            normalized_is_group,
            &normalized_id,
        )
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

    pub fn update_memory_digest_config(
        &self,
        req: &MemoryDigestConfigDto,
    ) -> AppResult<MemoryDigestConfigDto> {
        let daily_time =
            normalize_hhmm(Some(&req.timer_daily_time))?.unwrap_or_else(|| "03:00".to_string());
        let normalized = MemoryDigestConfigDto {
            message_trigger_enabled: req.message_trigger_enabled,
            message_trigger_count: req.message_trigger_count.clamp(1, 500),
            context_enabled: req.context_enabled,
            context_limit_mode: if req.context_limit_mode == "tokens" {
                "tokens".to_string()
            } else {
                "messages".to_string()
            },
            context_message_count: req.context_message_count.clamp(1, 200),
            context_token_limit: req.context_token_limit.clamp(1, 200),
            timer_trigger_enabled: req.timer_trigger_enabled,
            timer_interval_value: req.timer_interval_value.clamp(1, 30),
            timer_interval_unit: req.timer_interval_unit,
            timer_daily_time: daily_time,
            timer_dedup_hours: req.timer_dedup_hours.clamp(0, 168),
            extract_people: req.extract_people,
            extract_lore: req.extract_lore,
            extract_episodes: req.extract_episodes,
            max_messages_per_digest: req.max_messages_per_digest.clamp(10, 200),
        };
        let raw = serde_json::to_string(&normalized)?;
        self.set_setting(SETTING_MEMORY_DIGEST_CONFIG, &raw)?;
        Ok(normalized)
    }

    pub fn get_memory_digest_last_timer_at(&self) -> AppResult<Option<String>> {
        self.get_setting(SETTING_MEMORY_DIGEST_LAST_TIMER_AT)
    }

    pub fn set_memory_digest_last_timer_at(&self, iso: &str) -> AppResult<()> {
        self.set_setting(SETTING_MEMORY_DIGEST_LAST_TIMER_AT, iso)
    }

    /// Conservative legacy-cursor resolution.
    ///
    /// The old cursor meant "everything with `created_at <= ts` was digested". With only a
    /// timestamp we cannot trust that clock order matches insertion (`seq`) order. To avoid
    /// silently skipping a message the old filter would still have considered unprocessed,
    /// only accept the longest prefix of messages that are all `<= ts`; any interleaved
    /// message after that boundary is re-included and handled by idempotent digest dedupe.
    fn legacy_cursor_seq_conn(
        conn: &Connection,
        conversation_id: &str,
        ts: &str,
    ) -> AppResult<i64> {
        let Ok(cursor_time) = DateTime::parse_from_rfc3339(ts) else {
            return Ok(0);
        };
        let mut stmt = conn.prepare(
            "SELECT seq, created_at FROM messages WHERE conversation_id = ?1 ORDER BY seq",
        )?;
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
        let row: Option<(Option<String>, Option<i64>, Option<String>)> = conn
            .query_row(
                "SELECT last_digest_at, last_digest_msg_seq, last_digest_msg_created_at
                 FROM conversations WHERE id = ?1",
                params![conversation_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()?;
        let Some((last_digest_at, last_msg_seq, last_msg_created_at)) = row else {
            return Ok(None);
        };
        let resolved_seq = match last_msg_seq {
            Some(seq) => seq,
            // Legacy cursor stored only a timestamp: resolve it conservatively against seq order.
            None => match last_msg_created_at
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                Some(ts) => Self::legacy_cursor_seq_conn(conn, conversation_id, ts)?,
                None => 0,
            },
        };
        Ok(Some(DigestCursorState {
            last_digest_at,
            last_msg_seq: resolved_seq,
        }))
    }

    pub fn get_conversation_digest_cursor(
        &self,
        conversation_id: &str,
    ) -> AppResult<Option<DigestCursorState>> {
        self.with_conn(|conn| Self::get_digest_cursor_state_conn(conn, conversation_id))
    }

    /// Resolve an inclusive RFC3339 time window into `(after_seq, end_seq)` bounds for a
    /// manual backfill run. Returns None when no message falls in the window.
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
            let from = parse(from_utc)?;
            let to = to_utc.map(parse).transpose()?;
            let mut stmt =
                conn.prepare("SELECT seq, created_at FROM messages WHERE conversation_id = ?1")?;
            let mut rows = stmt.query([conversation_id])?;
            let mut bounds: Option<(i64, i64)> = None;
            while let Some(row) = rows.next()? {
                let created_at: String = row.get(1)?;
                let Ok(time) = DateTime::parse_from_rfc3339(&created_at) else {
                    continue;
                };
                if time < from || to.is_some_and(|end| time > end) {
                    continue;
                }
                let seq: i64 = row.get(0)?;
                bounds = Some(match bounds {
                    Some((min, max)) => (min.min(seq), max.max(seq)),
                    None => (seq, seq),
                });
            }
            Ok(bounds.map(|(min, max)| (min.saturating_sub(1).max(0), max)))
        })
    }

    pub fn count_pending_user_messages(
        &self,
        conversation_id: &str,
        after_seq: i64,
    ) -> AppResult<i32> {
        self.with_conn(|conn| {
            let count: i32 = conn.query_row(
                "SELECT COUNT(*) FROM messages
                 WHERE conversation_id = ?1 AND sender_role = 'user' AND seq > ?2",
                params![conversation_id, after_seq],
                |r| r.get(0),
            )?;
            Ok(count)
        })
    }

    /// Reference only: exclude account data, bot replies and attachment-only messages.
    pub(crate) fn lore_context_before(
        &self,
        conversation_id: &str,
        before_seq: i64,
    ) -> AppResult<Vec<(String, String)>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT created_at, substr(trim(content), 1, 96) FROM messages
                 WHERE conversation_id = ?1 AND seq < ?2 AND sender_role = 'user'
                   AND trim(content) <> '' AND trim(content) <> '[图片]'
                 ORDER BY seq DESC LIMIT 20",
            )?;
            let mut rows = stmt
                .query_map(params![conversation_id, before_seq], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?;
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
            let mut out = Vec::new();
            let map_row = |r: &rusqlite::Row<'_>| -> rusqlite::Result<DigestMessageRow> {
                // Preserve slots even for a corrupt descriptor. One bad attachment must
                // not discard the caption or prevent the rest of the batch being digested.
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
            };
            let mut stmt = conn.prepare_cached(
                "SELECT seq, sender_role, sender_name, sender_handle, content, attachments_json, created_at
                 FROM messages
                 WHERE conversation_id = ?1 AND seq > ?2
                 ORDER BY seq ASC
                 LIMIT ?3",
            )?;
            let rows =
                stmt.query_map(params![conversation_id, after_seq, limit as i64], map_row)?;
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    pub(crate) fn mark_conversation_digested_conn(
        conn: &Connection,
        conversation_id: &str,
        last_msg_seq: i64,
    ) -> AppResult<()> {
        let now = now_iso();
        conn.execute(
            "UPDATE conversations
             SET last_digest_at = ?2,
                 last_digest_msg_seq = ?3,
                 last_digest_msg_created_at = COALESCE(
                     (SELECT created_at FROM messages WHERE conversation_id = ?1 AND seq = ?3),
                     last_digest_msg_created_at
                 )
             WHERE id = ?1",
            params![conversation_id, now, last_msg_seq],
        )?;
        Ok(())
    }

    #[cfg(test)]
    pub fn mark_conversation_digested(
        &self,
        conversation_id: &str,
        last_msg_seq: i64,
    ) -> AppResult<()> {
        self.with_conn(|conn| {
            Self::mark_conversation_digested_conn(conn, conversation_id, last_msg_seq)
        })
    }

    /// Atomically advance the digest cursor only if it still points at `expected_seq`.
    /// Returns false when the conversation was deleted or another run moved the cursor.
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

    pub fn is_conversation_memory_digest_enabled(
        &self,
        conv: &crate::db::ConversationRecord,
    ) -> AppResult<bool> {
        if conv.channel == ChannelKind::Web {
            return Ok(true);
        }
        let Some(ext_id) = conv.external_id.as_deref().filter(|s| !s.trim().is_empty()) else {
            return Ok(true);
        };
        if !self.is_chat_allowed(conv.channel, ext_id)? {
            return Ok(false);
        }
        let policy = self.get_chat_policy(conv.channel, ext_id, conv.is_group, &conv.title)?;
        Ok(policy.enable_memory_digest)
    }

    /// Cooldown age (from creation) and confirmed delivery time of the latest nonfailed
    /// assistant attempt. An unconfirmed attempt still counts toward cooldown, but cannot
    /// prove a follow-up or borrow an earlier attempt's receipt.
    pub(crate) fn last_assistant_reply_timing(
        &self,
        conversation_id: &str,
    ) -> AppResult<(Option<i64>, Option<DateTime<Utc>>)> {
        self.with_conn(|conn| {
            let last: Option<(String, Option<String>)> = conn
                .query_row(
                    "SELECT created_at, CASE WHEN delivery_status = 'sent' THEN delivered_at END
                     FROM messages
                     WHERE conversation_id = ?1 AND sender_role = 'assistant'
                       AND (delivery_status IS NULL OR delivery_status <> 'failed')
                     ORDER BY created_at DESC, seq DESC LIMIT 1",
                    params![conversation_id],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()?;
            let Some((created_at, delivered_at)) = last else {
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

    /// Count assistant replies sent in this conversation since local midnight today.
    ///
    /// Same rule as cooldown: an explicitly `failed` reply does not spend the daily budget.
    pub fn count_assistant_replies_today(&self, conversation_id: &str) -> AppResult<i64> {
        let local_now = Local::now();
        let today_start_local = local_now
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|naive| Local.from_local_datetime(&naive).earliest())
            .map(|dt| dt.with_timezone(&Utc).to_rfc3339())
            .unwrap_or_else(|| (Utc::now() - Duration::hours(24)).to_rfc3339());

        self.with_conn(|conn| {
            let count: i64 = conn.query_row(
                "SELECT COUNT(*) FROM messages
                 WHERE conversation_id = ?1 AND sender_role = 'assistant' AND created_at >= ?2
                   AND (delivery_status IS NULL OR delivery_status <> 'failed')",
                params![conversation_id, today_start_local],
                |r| r.get(0),
            )?;
            Ok(count)
        })
    }

    // ── Tool Settings ────────────────────────────────────────────────────────

    pub(crate) fn list_tool_settings(&self) -> AppResult<Vec<(ToolSettingDto, AppResult<serde_json::Value>)>> {
        // An invalid image binding is a configuration problem, not a tool list failure: the
        // settings page still loads and simply reports image generation as unavailable.
        let has_image_model = matches!(self.resolve_role_target(ModelRole::Image), Ok(Some(_)));

        let mut settings = self.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT name, enabled, config_json FROM tool_settings")?;
            let rows = stmt.query_map([], |r| {
                let name: String = r.get(0)?;
                let setting = map_stored_tool_setting(r, &name, 1, 2)?;
                Ok((name, setting))
            })?;
            let mut map = std::collections::HashMap::new();
            for row in rows {
                let (name, setting) = row?;
                map.insert(name, setting);
            }
            Ok(map)
        })?;

        let meta: &[(&str, &str, &str)] = &[
            (
                TOOL_WEB_SEARCH,
                "联网搜索",
                "自然语言提问时自动检索实时资讯、天气、文档与公开资料，开箱即用。",
            ),
            (
                TOOL_WEB_FETCH,
                "网页浏览",
                "读取指定链接的正文与摘要，方便聊文章、帖子或开源项目页面。",
            ),
            (
                TOOL_GENERATE_IMAGE,
                "图片生成",
                "按对话需求调用生图模型画图，并在网页与 Telegram 中直接展示。",
            ),
            (
                TOOL_MEMORY_OPS,
                "主动记忆读写",
                "对话中说「记住这个」或追问往事时，立即检索或写入人物、群梗与话题记忆。",
            ),
            (
                TOOL_ROUTINE_OPS,
                "自然语言定时任务",
                "聊到「半小时后提醒我」「每天早上 9 点发资讯」「不用提醒了」时，自动创建、查询或取消当前会话的定时任务。",
            ),
        ];

        let mut out = Vec::with_capacity(meta.len());
        for &(name, label, description) in meta {
            let StoredToolSetting { enabled, config } = settings.remove(name).unwrap_or_else(default_tool_setting);
            let (available, hint) = if name == TOOL_GENERATE_IMAGE && !has_image_model {
                (
                    false,
                    Some("需先在「连接」页面指派「图片生成」模型".to_string()),
                )
            } else {
                (true, None)
            };
            out.push((ToolSettingDto {
                name: name.to_string(),
                label: label.to_string(),
                description: description.to_string(),
                enabled,
                available,
                hint,
                config: Vec::new(),
            }, config));
        }
        Ok(out)
    }

    pub(crate) fn get_tool_setting(&self, name: &str) -> AppResult<StoredToolSetting> {
        self.with_conn(|conn| Self::read_tool_setting(conn, name))
    }

    pub fn get_tool_config(&self, name: &str) -> AppResult<serde_json::Value> {
        self.get_tool_setting(name)?.config
    }

    fn read_tool_setting(conn: &Connection, name: &str) -> AppResult<StoredToolSetting> {
        let setting = conn.query_row(
            "SELECT enabled, config_json FROM tool_settings WHERE name = ?1",
            params![name],
            |r| map_stored_tool_setting(r, name, 0, 1),
        ).optional()?;
        Ok(setting.unwrap_or_else(default_tool_setting))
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
            let raw = if let Some(patch) = patch {
                let stored = Self::read_tool_setting(&tx, name)?.config?;
                Some(serde_json::to_string(&patch(&stored)?)?)
            } else {
                None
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
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "{ROUTINE_SELECT}
                 ORDER BY r.enabled DESC, COALESCE(r.next_run_at, '9999') ASC, r.created_at DESC"
            ))?;
            let rows = stmt.query_map([], map_routine_row)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    /// Routines owned by one conversation, same order as the global list. Chat-side tools
    /// read this so another conversation's schedules never reach the model.
    pub fn list_routines_in_conversation(
        &self,
        conversation_id: &str,
    ) -> AppResult<Vec<RoutineRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(&format!(
                "{ROUTINE_SELECT}
                 WHERE r.conversation_id = ?1
                 ORDER BY r.enabled DESC, COALESCE(r.next_run_at, '9999') ASC, r.created_at DESC"
            ))?;
            let rows = stmt.query_map(params![conversation_id], map_routine_row)?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    pub fn get_routine(&self, id: &str) -> AppResult<Option<RoutineRecord>> {
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    &format!("{ROUTINE_SELECT} WHERE r.id = ?1"),
                    params![id],
                    map_routine_row,
                )
                .optional()?;
            Ok(row)
        })
    }

    pub fn create_routine(&self, req: &UpsertRoutineRequest) -> AppResult<RoutineRecord> {
        let name = req.name.trim();
        let prompt = req.prompt.trim();
        if name.is_empty() {
            return Err(AppError::BadRequest("任务名称不能为空".to_string()));
        }
        if prompt.is_empty() {
            return Err(AppError::BadRequest("任务执行说明不能为空".to_string()));
        }
        if self.get_conversation(&req.conversation_id)?.is_none() {
            return Err(AppError::NotFound("目标会话不存在".to_string()));
        }

        let normalized_spec = normalize_schedule_spec(req.schedule_kind, &req.schedule_spec)?;
        let enabled = req.enabled.unwrap_or(true);
        let next_run = if enabled {
            compute_next_run_at(req.schedule_kind, &normalized_spec, Utc::now())?
        } else {
            None
        };

        let id = format!("rt-{}", Uuid::new_v4().simple());
        let now = now_iso();
        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO routines
                 (id, name, conversation_id, schedule_kind, schedule_spec, prompt, enabled,
                  last_run_at, next_run_at, last_status, last_error, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, 'idle', NULL, ?9, ?9)",
                params![
                    id,
                    name,
                    req.conversation_id,
                    req.schedule_kind.as_str(),
                    normalized_spec,
                    prompt,
                    if enabled { 1 } else { 0 },
                    next_run,
                    now
                ],
            )?;
            Ok(())
        })?;

        self.get_routine(&id)?
            .ok_or_else(|| AppError::Internal("创建定时任务后读取失败".to_string()))
    }

    pub fn update_routine(&self, id: &str, req: &UpsertRoutineRequest) -> AppResult<RoutineRecord> {
        let name = req.name.trim();
        let prompt = req.prompt.trim();
        if name.is_empty() {
            return Err(AppError::BadRequest("任务名称不能为空".to_string()));
        }
        if prompt.is_empty() {
            return Err(AppError::BadRequest("任务执行说明不能为空".to_string()));
        }
        let normalized_spec = normalize_schedule_spec(req.schedule_kind, &req.schedule_spec)?;

        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let existing = tx
                .query_row(
                    &format!("{ROUTINE_SELECT} WHERE r.id = ?1"),
                    params![id],
                    map_routine_row,
                )
                .optional()?
                .ok_or_else(|| AppError::NotFound("未找到该定时任务".to_string()))?;
            let conversation_exists: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM conversations WHERE id = ?1)",
                params![req.conversation_id],
                |r| r.get(0),
            )?;
            if !conversation_exists {
                return Err(AppError::NotFound("目标会话不存在".to_string()));
            }
            let enabled = req.enabled.unwrap_or(existing.enabled);
            let now = Utc::now();
            let next_run = if enabled {
                compute_next_run_at(req.schedule_kind, &normalized_spec, now)?
            } else {
                None
            };
            tx.execute(
                // A new plan invalidates a previously admitted run and its completion.
                "UPDATE routines
                 SET name = ?1, conversation_id = ?2, schedule_kind = ?3, schedule_spec = ?4,
                     prompt = ?5, enabled = ?6, next_run_at = ?7, updated_at = ?8,
                     run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
                 WHERE id = ?9",
                params![
                    name,
                    req.conversation_id,
                    req.schedule_kind.as_str(),
                    normalized_spec,
                    prompt,
                    if enabled { 1 } else { 0 },
                    next_run,
                    now.to_rfc3339(),
                    id
                ],
            )?;
            let updated = tx.query_row(
                &format!("{ROUTINE_SELECT} WHERE r.id = ?1"),
                params![id],
                map_routine_row,
            )?;
            tx.commit()?;
            Ok(updated)
        })
    }

    pub fn toggle_routine(&self, id: &str, enabled: bool) -> AppResult<RoutineRecord> {
        self.with_conn(|conn| {
            // Take the write reservation before reading the schedule. A concurrent edit must
            // happen wholly before or after this read/compute/write, not between its steps.
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let existing = tx
                .query_row(
                    &format!("{ROUTINE_SELECT} WHERE r.id = ?1"),
                    params![id],
                    map_routine_row,
                )
                .optional()?
                .ok_or_else(|| AppError::NotFound("未找到该定时任务".to_string()))?;
            let now = Utc::now();
            let next_run = if enabled {
                compute_next_run_at(existing.schedule_kind, &existing.schedule_spec, now)?
            } else {
                None
            };
            tx.execute(
                "UPDATE routines
                 SET enabled = ?1, next_run_at = ?2, updated_at = ?3,
                     run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
                 WHERE id = ?4",
                params![if enabled { 1 } else { 0 }, next_run, now.to_rfc3339(), id],
            )?;
            let updated = tx.query_row(
                &format!("{ROUTINE_SELECT} WHERE r.id = ?1"),
                params![id],
                map_routine_row,
            )?;
            tx.commit()?;
            Ok(updated)
        })
    }

    pub fn delete_routine(&self, id: &str) -> AppResult<()> {
        let affected = self.with_conn(|conn| {
            Ok(conn.execute("DELETE FROM routines WHERE id = ?1", params![id])?)
        })?;
        if affected == 0 {
            return Err(AppError::NotFound("未找到该定时任务".to_string()));
        }
        Ok(())
    }

    /// Delete a routine only when it belongs to `conversation_id`. Ownership is part of the
    /// statement, so a caller holding another conversation's id cannot remove that routine.
    pub fn delete_routine_in_conversation(&self, id: &str, conversation_id: &str) -> AppResult<()> {
        let affected = self.with_conn(|conn| {
            Ok(conn.execute(
                "DELETE FROM routines WHERE id = ?1 AND conversation_id = ?2",
                params![id, conversation_id],
            )?)
        })?;
        if affected == 0 {
            return Err(AppError::NotFound(
                "当前会话没有找到这个定时任务".to_string(),
            ));
        }
        Ok(())
    }

    /// Atomically admit at most `capacity` due routines for immediate execution.
    ///
    /// The caller must already own capacity and must start each returned run without waiting
    /// for another resource. There is no durable waiting state: a claim means the attempt
    /// started. Overflow remains unclaimed at its original due time. Expired claims are
    /// reconciled as unknown before selection, never handed out for another attempt.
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
            let candidates: Vec<String> = {
                let mut stmt = tx.prepare(
                    "SELECT id FROM routines
                     WHERE enabled = 1 AND next_run_at IS NOT NULL AND next_run_at <= ?1
                       AND claim_token IS NULL
                     ORDER BY next_run_at ASC, created_at ASC, id ASC",
                )?;
                let rows = stmt.query_map(params![now_str], |r| r.get::<_, String>(0))?;
                let mut ids = Vec::new();
                for row in rows {
                    ids.push(row?);
                }
                ids
            };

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
                       AND next_run_at IS NOT NULL AND next_run_at <= ?2
                       AND claim_token IS NULL",
                    params![token, now_str, id],
                )?;
                if won == 0 {
                    continue;
                }
                let record = tx.query_row(
                    &format!("{ROUTINE_SELECT} WHERE r.id = ?1"),
                    params![id],
                    map_routine_row,
                )?;
                claimed.push(record);
            }

            tx.commit()?;
            Ok(claimed)
        })
    }

    /// Revalidate an admitted snapshot when its task is first polled, before invoking the
    /// brain. Later changes invalidate completion but cannot undo effects already in progress.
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
                 WHERE id = ?1 AND claim_token = ?2 AND run_version = ?3
                   AND enabled = 1 AND claimed_at > ?4)",
                params![
                    routine.id,
                    token,
                    routine.run_version,
                    (now_utc - lease).to_rfc3339()
                ],
                |r| r.get(0),
            )?)
        })
    }

    /// Write back the result of a claimed run (compare-and-swap).
    ///
    /// Applied only while the row still carries the claim token and version this run was
    /// claimed at, so a routine that was disabled, edited (any field, schedule included) or
    /// deleted while the run was in flight keeps its newer state: the stale completion is
    /// rejected and `Ok(false)` is returned. The message the run already produced is not
    /// touched — an external send that happened stays real. Returns `Ok(false)` as well for a
    /// record with no claim, which owns no period (a manual trial run) and must never advance
    /// the plan.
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
        let (next_enabled, next_run) = advance_routine_plan(
            routine.schedule_kind,
            &routine.schedule_spec,
            routine.enabled,
            now_utc,
        );
        let now_str = now_utc.to_rfc3339();
        self.with_conn(|conn| {
            let affected = conn.execute(
                "UPDATE routines
                 SET enabled = ?1, last_run_at = ?2, next_run_at = ?3,
                     last_status = ?4, last_error = ?5, updated_at = ?2,
                     run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
                 WHERE id = ?6 AND claim_token = ?7 AND run_version = ?8",
                params![
                    if next_enabled { 1 } else { 0 },
                    now_str,
                    next_run,
                    result.as_str(),
                    error_msg,
                    routine.id,
                    token,
                    routine.run_version
                ],
            )?;
            Ok(affected > 0)
        })
    }

    /// Reconcile claims left behind by a process that died mid-run.
    ///
    /// One process owns the DB, so every leftover claim found at startup belongs to an
    /// interrupted run whose delivery result is unknown. Each is recorded as `last_status =
    /// 'unknown'` (distinct from the explicit failure `'error'`) and its plan is moved past the
    /// interrupted period: a one-shot routine finishes, a recurring one takes its next period
    /// from `now_utc`. Nothing is resent, because an unknown delivery must not be repeated
    /// automatically. Returns the reconciled routines.
    pub fn recover_stale_routine_claims(
        &self,
        now_utc: DateTime<Utc>,
    ) -> AppResult<Vec<RoutineRecord>> {
        self.with_conn(|conn| {
            let tx = Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?;
            let recovered = recover_routine_claims(&tx, now_utc, None)?;
            tx.commit()?;
            Ok(recovered)
        })
    }
}

/// Both startup and lease expiry consume only admitted attempts, never unclaimed due work.
fn recover_routine_claims(
    tx: &Transaction<'_>,
    now_utc: DateTime<Utc>,
    stale_before: Option<&str>,
) -> AppResult<Vec<RoutineRecord>> {
    let now_str = now_utc.to_rfc3339();
    let stale: Vec<RoutineRecord> = {
        let mut stmt = tx.prepare(&format!(
            "{ROUTINE_SELECT} WHERE r.claim_token IS NOT NULL
             AND (?1 IS NULL OR r.claimed_at IS NULL OR r.claimed_at <= ?1)
             ORDER BY r.next_run_at ASC"
        ))?;
        let rows = stmt.query_map(params![stale_before], map_routine_row)?;
        let mut out = Vec::new();
        for item in rows {
            out.push(item?);
        }
        out
    };

    let mut recovered = Vec::new();
    for routine in stale {
        let (next_enabled, next_run) = advance_routine_plan(
            routine.schedule_kind,
            &routine.schedule_spec,
            routine.enabled,
            now_utc,
        );
        let last_run = routine
            .claimed_at
            .clone()
            .unwrap_or_else(|| now_str.clone());
        let note = format!(
            "执行中断或领取已过期，送达结果未知，未自动重发（上次尝试 {}）",
            last_run
        );
        let affected = tx.execute(
            "UPDATE routines
             SET enabled = ?1, last_run_at = ?2, next_run_at = ?3,
                 last_status = 'unknown', last_error = ?4, updated_at = ?5,
                 run_version = run_version + 1, claim_token = NULL, claimed_at = NULL
             WHERE id = ?6 AND claim_token = ?7 AND run_version = ?8",
            params![
                if next_enabled { 1 } else { 0 },
                last_run,
                next_run,
                note,
                now_str,
                routine.id,
                routine.claim_token,
                routine.run_version
            ],
        )?;
        if affected > 0 {
            recovered.push(routine);
        }
    }
    Ok(recovered)
}

/// Move a routine past the period that just ran: a one-shot routine finishes, a recurring
/// enabled routine moves to its next period counted from `now_utc`.
fn advance_routine_plan(
    kind: RoutineScheduleKind,
    spec: &str,
    enabled: bool,
    now_utc: DateTime<Utc>,
) -> (bool, Option<String>) {
    if kind == RoutineScheduleKind::Once || !enabled {
        return (false, None);
    }
    let next = compute_next_run_at(kind, spec, now_utc + Duration::seconds(1))
        .ok()
        .flatten();
    (true, next)
}

fn map_chat_policy_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<ChatPolicyDto> {
    let conv_id: Option<String> = r.get(0)?;
    let ch_str: String = r.get(1)?;
    let ext_id: String = r.get(2)?;
    let is_group = r.get::<_, i64>(3)? != 0;
    let title: String = r.get(4)?;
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
        conversation_id: conv_id,
        channel: ChannelKind::from_db(&ch_str),
        external_id: ext_id,
        is_group,
        title,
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
    let ch_str: String = r.get(4)?;
    let kind_str: String = r.get(5)?;
    Ok(RoutineRecord {
        id: r.get(0)?,
        name: r.get(1)?,
        conversation_id: r.get(2)?,
        conversation_title: r.get(3)?,
        channel: ChannelKind::from_db(&ch_str),
        schedule_kind: RoutineScheduleKind::from_db(&kind_str),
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

/// Columns every routine read maps through `map_routine_row`, in that order.
const ROUTINE_SELECT: &str = "SELECT r.id, r.name, r.conversation_id, c.title, c.channel,
        r.schedule_kind, r.schedule_spec, r.prompt, r.enabled,
        r.last_run_at, r.next_run_at, r.last_status, r.last_error,
        r.run_version, r.claim_token, r.claimed_at
 FROM routines r
 JOIN conversations c ON c.id = r.conversation_id";

pub fn normalize_chat_identifier(
    channel: ChannelKind,
    raw: &str,
    is_group: bool,
) -> AppResult<(String, bool)> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("请填写平台聊天标识".to_string()));
    }
    match channel {
        ChannelKind::Web => Err(AppError::BadRequest(
            "网页内置对话无需配置平台聊天策略".to_string(),
        )),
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
    let parsed = NaiveTime::parse_from_str(s, "%H:%M").map_err(|_| {
        AppError::BadRequest(format!("时间格式无效「{s}」，请使用 HH:MM（如 09:00）"))
    })?;
    Ok(Some(parsed.format("%H:%M").to_string()))
}

pub fn normalize_schedule_spec(kind: RoutineScheduleKind, raw: &str) -> AppResult<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AppError::BadRequest("请填写触发时间规格".to_string()));
    }

    match kind {
        RoutineScheduleKind::Once => {
            // Support relative shorthand like "+15m" or "+2h"
            if let Some(rest) = trimmed.strip_prefix('+') {
                let (num_str, unit) = rest.split_at(rest.len().saturating_sub(1));
                let n: i64 = num_str.trim().parse().map_err(|_| {
                    AppError::BadRequest("相对时间格式示例：+15m 或 +2h".to_string())
                })?;
                if n <= 0 {
                    return Err(AppError::BadRequest("相对时间必须大于 0".to_string()));
                }
                let delta = match unit.to_ascii_lowercase().as_str() {
                    "m" => Duration::minutes(n),
                    "h" => Duration::hours(n),
                    "d" => Duration::days(n),
                    _ => {
                        return Err(AppError::BadRequest(
                            "相对时间单位仅支持 m（分钟）/ h（小时）/ d（天）".to_string(),
                        ));
                    }
                };
                let target = Local::now() + delta;
                return Ok(target.format("%Y-%m-%d %H:%M").to_string());
            }

            if let Ok(dt) = DateTime::parse_from_rfc3339(trimmed) {
                return Ok(dt
                    .with_timezone(&Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string());
            }

            for fmt in ["%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%Y-%m-%d %H:%M:%S"] {
                if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, fmt) {
                    return Ok(naive.format("%Y-%m-%d %H:%M").to_string());
                }
            }

            Err(AppError::BadRequest(
                "单次触发时间格式应为 YYYY-MM-DD HH:MM（如 2026-12-09 20:30）或相对时间 +15m"
                    .to_string(),
            ))
        }
        RoutineScheduleKind::Daily => {
            let t = NaiveTime::parse_from_str(trimmed, "%H:%M").map_err(|_| {
                AppError::BadRequest("每天触发时间格式应为 HH:MM（如 09:00）".to_string())
            })?;
            Ok(t.format("%H:%M").to_string())
        }
        RoutineScheduleKind::Weekly => {
            let (days_part, time_part) = trimmed.split_once('@').ok_or_else(|| {
                AppError::BadRequest("每周触发格式应为 MON,WED,FRI@09:00".to_string())
            })?;
            let t = NaiveTime::parse_from_str(time_part.trim(), "%H:%M").map_err(|_| {
                AppError::BadRequest("每周触发时间部分应为 HH:MM（如 09:00）".to_string())
            })?;
            let mut days: Vec<&'static str> = Vec::new();
            for token in days_part.split([',', '，', ' ']).filter(|s| !s.is_empty()) {
                let wd = parse_weekday(token).ok_or_else(|| {
                    AppError::BadRequest(format!("无法识别的星期「{token}」，请使用 MON..SUN"))
                })?;
                let code = weekday_code(wd);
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
            let mins: i64 = trimmed.parse().map_err(|_| {
                AppError::BadRequest("间隔频率请填写整数分钟数（如 60）".to_string())
            })?;
            if !(1..=10080).contains(&mins) {
                return Err(AppError::BadRequest(
                    "间隔分钟数需在 1 到 10080（7 天）之间".to_string(),
                ));
            }
            Ok(mins.to_string())
        }
    }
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
            for day_offset in 0..=2 {
                let date = after_local.date_naive() + Duration::days(day_offset);
                let naive = date.and_time(time);
                if let Some(candidate) = Local.from_local_datetime(&naive).earliest()
                    && candidate > after_local
                {
                    return Ok(Some(candidate.with_timezone(&Utc).to_rfc3339()));
                }
            }
            Ok(None)
        }
        RoutineScheduleKind::Weekly => {
            let (days_part, time_part) = normalized_spec
                .split_once('@')
                .ok_or_else(|| AppError::BadRequest("无效的每周触发规格".to_string()))?;
            let time = NaiveTime::parse_from_str(time_part, "%H:%M")
                .map_err(|_| AppError::BadRequest("无效的每周触发时间".to_string()))?;
            let target_days: Vec<Weekday> =
                days_part.split(',').filter_map(parse_weekday).collect();
            if target_days.is_empty() {
                return Ok(None);
            }
            for day_offset in 0..=8 {
                let date = after_local.date_naive() + Duration::days(day_offset);
                if !target_days.contains(&date.weekday()) {
                    continue;
                }
                let naive = date.and_time(time);
                if let Some(candidate) = Local.from_local_datetime(&naive).earliest()
                    && candidate > after_local
                {
                    return Ok(Some(candidate.with_timezone(&Utc).to_rfc3339()));
                }
            }
            Ok(None)
        }
        RoutineScheduleKind::Interval => {
            let mins: i64 = normalized_spec
                .parse()
                .map_err(|_| AppError::BadRequest("无效的间隔分钟数".to_string()))?;
            let next = after_utc + Duration::minutes(mins.max(1));
            Ok(Some(next.to_rfc3339()))
        }
    }
}

pub fn format_schedule_label(kind: RoutineScheduleKind, spec: &str) -> String {
    match kind {
        RoutineScheduleKind::Once => {
            // "2026-12-09 20:30" -> "单次 12-09 20:30"
            if let Some(short) = spec.get(5..) {
                format!("单次 {short}")
            } else {
                format!("单次 {spec}")
            }
        }
        RoutineScheduleKind::Daily => format!("每天 {spec}"),
        RoutineScheduleKind::Weekly => {
            if let Some((days, time)) = spec.split_once('@') {
                let labels: Vec<&str> = days
                    .split(',')
                    .filter_map(parse_weekday)
                    .map(weekday_zh)
                    .collect();
                if !labels.is_empty() {
                    return format!("每周{} {time}", labels.join("、"));
                }
            }
            format!("每周 {spec}")
        }
        RoutineScheduleKind::Interval => {
            if let Ok(mins) = spec.parse::<i64>() {
                if mins % 60 == 0 && mins >= 60 {
                    return format!("每 {} 小时", mins / 60);
                }
                return format!("每 {mins} 分钟");
            }
            format!("每 {spec} 分钟")
        }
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

fn weekday_code(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "MON",
        Weekday::Tue => "TUE",
        Weekday::Wed => "WED",
        Weekday::Thu => "THU",
        Weekday::Fri => "FRI",
        Weekday::Sat => "SAT",
        Weekday::Sun => "SUN",
    }
}

fn weekday_zh(wd: Weekday) -> &'static str {
    match wd {
        Weekday::Mon => "一",
        Weekday::Tue => "二",
        Weekday::Wed => "三",
        Weekday::Thu => "四",
        Weekday::Fri => "五",
        Weekday::Sat => "六",
        Weekday::Sun => "日",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn digest_time_bounds_compare_instants_across_offsets_and_subseconds() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("时间边界")).unwrap();
        let other = db.create_web_conversation(Some("其他会话")).unwrap();
        for (id, text, created_at) in [
            (&conv.id, "before", "2026-12-20T07:59:59.999999999+08:00"),
            (&conv.id, "after", "2026-12-19T19:00:00.000000001-05:00"),
            (&other.id, "unrelated", "2026-12-20T00:00:00Z"),
            (&conv.id, "equal", "2026-12-20T08:00:00+08:00"),
        ] {
            let message = db.append_message(id, None, "user", "测试", text).unwrap();
            db.with_conn(|conn| {
                conn.execute(
                    "UPDATE messages SET created_at = ?1 WHERE id = ?2",
                    params![created_at, message.id],
                )?;
                Ok(())
            })
            .unwrap();
        }
        let cursor_time = "2026-12-20T00:00:00Z";
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE conversations SET last_digest_msg_created_at = ?1 WHERE id = ?2",
                params![cursor_time, conv.id],
            )?;
            Ok(())
        })
        .unwrap();

        assert_eq!(
            db.get_conversation_digest_cursor(&conv.id)
                .unwrap()
                .unwrap()
                .last_msg_seq,
            1
        );
        assert_eq!(
            db.digest_backfill_seq_bounds(&conv.id, cursor_time, Some(cursor_time))
                .unwrap(),
            Some((3, 4))
        );
        assert_eq!(
            db.digest_backfill_seq_bounds(&conv.id, cursor_time, None)
                .unwrap(),
            Some((1, 4))
        );
    }

    #[test]
    fn soul_config_defaults_and_updates() {
        let db = Db::open_in_memory().unwrap();
        let def = db.get_soul_config().unwrap();
        assert_eq!(def.bot_name, "BeBot");
        assert!(def.quiet_hours_start.is_none());
        assert_eq!(def.max_tool_rounds, DEFAULT_MAX_TOOL_ROUNDS);

        let updated = db
            .update_soul_config(&UpdateSoulConfigRequest {
                bot_name: "小贝".to_string(),
                persona: "爱喝美式的毒舌损友".to_string(),
                speaking_style: "极简口语".to_string(),
                boundaries: "不说教".to_string(),
                quiet_hours_start: Some("23:00".to_string()),
                quiet_hours_end: Some("08:00".to_string()),
                max_tool_rounds: Some(12),
            })
            .unwrap();
        assert_eq!(updated.bot_name, "小贝");
        assert_eq!(updated.quiet_hours_start.as_deref(), Some("23:00"));
        assert_eq!(updated.max_tool_rounds, 12);

        // Omitting max_tool_rounds keeps the previously configured value.
        let kept = db
            .update_soul_config(&UpdateSoulConfigRequest {
                bot_name: "小贝".to_string(),
                persona: "爱喝美式的毒舌损友".to_string(),
                speaking_style: "极简口语".to_string(),
                boundaries: "不说教".to_string(),
                quiet_hours_start: Some("23:00".to_string()),
                quiet_hours_end: Some("08:00".to_string()),
                max_tool_rounds: None,
            })
            .unwrap();
        assert_eq!(kept.max_tool_rounds, 12);
    }

    #[test]
    fn context_history_limit_zero_means_follow_global_and_survives_a_save() {
        let db = Db::open_in_memory().unwrap();
        // No stored row yet: the chat reports 0, i.e. it follows the global setting.
        let fresh = db
            .get_chat_policy(ChannelKind::Telegram, "chat-1", false, "私聊")
            .unwrap();
        assert_eq!(fresh.context_history_limit, CONTEXT_HISTORY_LIMIT_INHERIT);

        let request = |limit: Option<i32>| UpdateChatPolicyRequest {
            channel: ChannelKind::Telegram,
            external_id: "chat-1".to_string(),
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
        };

        // Saving 0 keeps 0 instead of landing on the floor of 4.
        let saved = db.update_chat_policy(&request(Some(0))).unwrap();
        assert_eq!(saved.context_history_limit, CONTEXT_HISTORY_LIMIT_INHERIT);
        // Anything else becomes an override inside 4..=80; a stored 24 is left alone.
        assert_eq!(
            db.update_chat_policy(&request(Some(2)))
                .unwrap()
                .context_history_limit,
            CONTEXT_HISTORY_LIMIT_MIN
        );
        assert_eq!(
            db.update_chat_policy(&request(Some(24)))
                .unwrap()
                .context_history_limit,
            24
        );
        // Saving another field without a context limit keeps the stored override.
        assert_eq!(
            db.update_chat_policy(&request(None))
                .unwrap()
                .context_history_limit,
            24
        );
        // A stored 0 comes back as 0, not as the fallback of a fresh chat.
        db.update_chat_policy(&request(Some(0))).unwrap();
        assert_eq!(
            db.get_chat_policy(ChannelKind::Telegram, "chat-1", false, "私聊")
                .unwrap()
                .context_history_limit,
            CONTEXT_HISTORY_LIMIT_INHERIT
        );
    }

    #[test]
    fn policy_resolution_keeps_the_concrete_account_scoped_conversation() {
        let db = Db::open_in_memory().unwrap();
        let first = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("account-a"),
                "group:same",
                "同名群聊",
                true,
                "成员甲",
            )
            .unwrap();
        let second = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                Some("account-b"),
                "group:same",
                "同名群聊",
                true,
                "成员乙",
            )
            .unwrap();
        let first_policy = db
            .get_chat_policy_for_conversation(
                &first.id,
                first.channel,
                first.external_id.as_deref().unwrap(),
                first.is_group,
                &first.title,
            )
            .unwrap();
        let second_policy = db
            .get_chat_policy_for_conversation(
                &second.id,
                second.channel,
                second.external_id.as_deref().unwrap(),
                second.is_group,
                &second.title,
            )
            .unwrap();
        assert_eq!(
            first_policy.conversation_id.as_deref(),
            Some(first.id.as_str())
        );
        assert_eq!(
            second_policy.conversation_id.as_deref(),
            Some(second.id.as_str())
        );
    }
    #[test]
    fn routine_schedule_normalization_and_labels() {
        let daily = normalize_schedule_spec(RoutineScheduleKind::Daily, "9:05").unwrap();
        assert_eq!(daily, "09:05");
        assert_eq!(
            format_schedule_label(RoutineScheduleKind::Daily, &daily),
            "每天 09:05"
        );

        let weekly = normalize_schedule_spec(RoutineScheduleKind::Weekly, "mon,fri@18:30").unwrap();
        assert_eq!(weekly, "MON,FRI@18:30");
        assert_eq!(
            format_schedule_label(RoutineScheduleKind::Weekly, &weekly),
            "每周一、五 18:30"
        );

        let interval = normalize_schedule_spec(RoutineScheduleKind::Interval, "120").unwrap();
        assert_eq!(
            format_schedule_label(RoutineScheduleKind::Interval, &interval),
            "每 2 小时"
        );

        let once = normalize_schedule_spec(RoutineScheduleKind::Once, "+15m").unwrap();
        assert!(once.len() == 16);
    }

    #[test]
    fn routine_crud_and_due_advancement() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("提醒测试")).unwrap();

        let created = db
            .create_routine(&UpsertRoutineRequest {
                name: "喝水提醒".to_string(),
                conversation_id: conv.id.clone(),
                schedule_kind: RoutineScheduleKind::Interval,
                schedule_spec: "30".to_string(),
                prompt: "提醒我喝口水".to_string(),
                enabled: Some(true),
            })
            .unwrap();
        assert!(created.next_run_at.is_some());

        // Not due immediately
        assert!(
            db.claim_due_routines(Utc::now(), Duration::minutes(15), &[], 4)
                .unwrap()
                .is_empty()
        );
        // Due 31 minutes later
        let claimed = db
            .claim_due_routines(
                Utc::now() + Duration::minutes(31),
                Duration::minutes(15),
                &[],
                4,
            )
            .unwrap();
        assert_eq!(claimed.len(), 1);
        assert_eq!(claimed[0].id, created.id);
        assert!(
            db.complete_routine_run(
                &claimed[0],
                Utc::now() + Duration::minutes(31),
                RoutineRunResult::Ok,
                None,
            )
            .unwrap()
        );
        let after = db.get_routine(&created.id).unwrap().unwrap();
        assert_eq!(after.last_status, "ok");
        assert!(after.enabled);
    }

    #[test]
    fn chat_access_mode_switching_seeds_whitelist_and_filters_policies() {
        let db = Db::open_in_memory().unwrap();
        let _tg_group = db
            .upsert_external_conversation(
                ChannelKind::Telegram,
                "-100999",
                "TG 测试群",
                true,
                "Alice",
            )
            .unwrap();
        let _qq_dm = db
            .upsert_external_conversation(ChannelKind::Qq, "private:88888", "阿明", false, "阿明")
            .unwrap();

        // Default mode is Auto, allowing all chats and listing both platform chats
        let initial = db.get_chat_policy_overview().unwrap();
        assert_eq!(initial.access_mode, ChatAccessMode::Auto);
        assert_eq!(initial.policies.len(), 2);
        assert!(db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());

        // Switching from Auto -> Manual seeds all existing platform chats into whitelist
        let manual = db
            .update_chat_access_config(&UpdateChatAccessConfigRequest {
                access_mode: ChatAccessMode::Manual,
                manual_list_mode: ChatListMode::Whitelist,
            })
            .unwrap();
        assert_eq!(manual.access_mode, ChatAccessMode::Manual);
        assert_eq!(manual.manual_list_mode, ChatListMode::Whitelist);
        assert_eq!(manual.whitelist.len(), 2);
        assert_eq!(manual.policies.len(), 2);

        // Whitelist mode blocks unknown chats and allows listed ones
        assert!(
            db.is_chat_allowed(ChannelKind::Telegram, "-100999")
                .unwrap()
        );
        assert!(
            db.is_chat_allowed(ChannelKind::Qq, "private:88888")
                .unwrap()
        );
        assert!(!db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());

        // Adding a new whitelist entry shows it in whitelist policies even before first message
        let with_new = db
            .add_chat_access_entry(&AddChatAccessEntryRequest {
                list_mode: ChatListMode::Whitelist,
                channel: ChannelKind::Qq,
                external_id: "77777".to_string(),
                is_group: true,
                label: Some("预设新群".to_string()),
            })
            .unwrap();
        assert_eq!(with_new.whitelist.len(), 3);
        assert_eq!(with_new.policies.len(), 3);
        assert!(db.is_chat_allowed(ChannelKind::Qq, "group:77777").unwrap());

        // Switching to Blacklist keeps policy list identical to Auto (current conversations only)
        let bl = db
            .update_chat_access_config(&UpdateChatAccessConfigRequest {
                access_mode: ChatAccessMode::Manual,
                manual_list_mode: ChatListMode::Blacklist,
            })
            .unwrap();
        assert_eq!(bl.policies.len(), 2);
        assert!(db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());

        let bl2 = db
            .add_chat_access_entry(&AddChatAccessEntryRequest {
                list_mode: ChatListMode::Blacklist,
                channel: ChannelKind::Qq,
                external_id: "group:55555".to_string(),
                is_group: true,
                label: Some("屏蔽群".to_string()),
            })
            .unwrap();
        assert_eq!(bl2.blacklist.len(), 1);
        assert!(!db.is_chat_allowed(ChannelKind::Qq, "group:55555").unwrap());
    }

    // ── Routine claim identity, versioned write-back and recovery (P1-12) ────

    fn routine_request(
        conversation_id: &str,
        kind: RoutineScheduleKind,
        spec: &str,
    ) -> UpsertRoutineRequest {
        UpsertRoutineRequest {
            name: "喝水提醒".to_string(),
            conversation_id: conversation_id.to_string(),
            schedule_kind: kind,
            schedule_spec: spec.to_string(),
            prompt: "提醒我喝水".to_string(),
            enabled: Some(true),
        }
    }

    fn temp_db_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("bebot-{tag}-{}.db", Uuid::new_v4().simple()))
    }

    /// Drop the WAL database files a test created in the temp directory.
    fn remove_temp_db(path: &std::path::Path) {
        let _ = std::fs::remove_file(path);
        let _ = std::fs::remove_file(format!("{}-wal", path.display()));
        let _ = std::fs::remove_file(format!("{}-shm", path.display()));
    }

    thread_local! {
        static WRITE_GATE: std::cell::RefCell<Option<(
            std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>,
        )>> = const { std::cell::RefCell::new(None) };
    }

    fn pause_at_write_lock(_attempt: i32) -> bool {
        WRITE_GATE.with(|gate| {
            let Some((blocked, release)) = gate.borrow_mut().take() else {
                return false;
            };
            if blocked.send(()).is_err() {
                return false;
            }
            release
                .recv_timeout(std::time::Duration::from_secs(10))
                .is_ok()
        })
    }

    fn assert_concurrent_routine_write_uses_current_state(edit: bool) {
        let path = temp_db_path("routine-edit-toggle");
        let setup = Db::open(&path).unwrap();
        let conv = setup.create_web_conversation(Some("读改写竞争")).unwrap();
        let mut req = routine_request(&conv.id, RoutineScheduleKind::Interval, "30");
        req.enabled = Some(edit);
        let routine = setup.create_routine(&req).unwrap();
        req.schedule_spec = "240".to_string();
        req.enabled = None;
        let other = Db::open(&path).unwrap();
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
                        other
                            .with_conn(|conn| {
                                conn.busy_handler(Some(pause_at_write_lock))?;
                                Ok(())
                            })
                            .unwrap();
                        if edit {
                            other.update_routine(&id, &req)
                        } else {
                            other.toggle_routine(&id, true)
                        }
                    });
                    // An independent writer wins while the public operation is waiting for
                    // SQLite's write lock. No timing sleep decides the interleaving.
                    blocked_rx
                        .recv_timeout(std::time::Duration::from_secs(10))
                        .unwrap();
                    tx.execute(
                        "UPDATE routines SET enabled = 0, next_run_at = NULL,
                             schedule_spec = '120', run_version = run_version + 1
                         WHERE id = ?1",
                        params![routine.id],
                    )?;
                    tx.commit()?;
                    release_tx.send(()).unwrap();
                    Ok(worker.join().unwrap().unwrap())
                })
                .unwrap()
        });
        let after = setup.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(after.run_version, 2);
        assert_eq!(result.run_version, after.run_version);
        if edit {
            assert_eq!(after.schedule_spec, "240");
            assert!(
                !after.enabled,
                "enabled=None must preserve the concurrent disable"
            );
            assert!(after.next_run_at.is_none());
        } else {
            assert_eq!(after.schedule_spec, "120");
            assert!(after.enabled);
            let earliest = compute_next_run_at(RoutineScheduleKind::Interval, "120", started)
                .unwrap()
                .unwrap();
            let latest = compute_next_run_at(RoutineScheduleKind::Interval, "120", Utc::now())
                .unwrap()
                .unwrap();
            let next = after.next_run_at.unwrap();
            assert!(
                next >= earliest && next <= latest,
                "enable must compute with the new 120-minute plan, got {next}"
            );
        }
        drop(setup);
        remove_temp_db(&path);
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
        let path = temp_db_path("routine-claim-race");
        let setup = Db::open(&path).unwrap();
        let conv = setup.create_web_conversation(Some("并发领取")).unwrap();
        let routine = setup
            .create_routine(&routine_request(
                &conv.id,
                RoutineScheduleKind::Interval,
                "1",
            ))
            .unwrap();
        let now = Utc::now() + Duration::minutes(2);
        let lease = Duration::minutes(15);
        let first = Db::open(&path).unwrap();
        let second = Db::open(&path).unwrap();

        // Two independent connections (as two processes would) claim the same period at once.
        let barrier = std::sync::Barrier::new(2);
        let (claimed_first, claimed_second) = std::thread::scope(|scope| {
            let a = scope.spawn(|| {
                barrier.wait();
                first.claim_due_routines(now, lease, &[], 4).unwrap()
            });
            let b = scope.spawn(|| {
                barrier.wait();
                second.claim_due_routines(now, lease, &[], 4).unwrap()
            });
            (a.join().unwrap(), b.join().unwrap())
        });

        assert_eq!(
            claimed_first.len() + claimed_second.len(),
            1,
            "one claimer wins the period: {:?} / {:?}",
            claimed_first.len(),
            claimed_second.len()
        );
        let after = setup.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(
            after.run_version, 1,
            "the winning claim bumps the version once"
        );
        assert!(after.claim_token.is_some());
        drop(first);
        drop(second);
        drop(setup);
        remove_temp_db(&path);
    }

    #[test]
    fn claim_capacity_skips_busy_rows_and_later_serves_every_waiting_once() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("领取顺序")).unwrap();
        let mut routines = Vec::new();
        for spec in ["+15m", "+30m", "+45m"] {
            routines.push(
                db.create_routine(&routine_request(&conv.id, RoutineScheduleKind::Once, spec))
                    .unwrap(),
            );
        }
        let due = Utc::now() + Duration::minutes(60);
        let lease = Duration::minutes(15);
        assert!(
            db.claim_due_routines(due, lease, &[], 0)
                .unwrap()
                .is_empty()
        );
        for routine in &routines {
            assert_eq!(db.get_routine(&routine.id).unwrap().unwrap().run_version, 0);
        }
        // The first item is busy locally, and the second gets a live claim. Neither may
        // hide the third item when the next caller asks for just one slot.
        let busy = vec![routines[0].id.clone()];
        for expected in &routines[1..] {
            let claimed = db.claim_due_routines(due, lease, &busy, 1).unwrap();
            assert_eq!(claimed.len(), 1);
            assert_eq!(claimed[0].id, expected.id);
        }
        let last = db.claim_due_routines(due, lease, &[], 1).unwrap();
        assert_eq!(last.len(), 1);
        assert_eq!(
            last[0].id, routines[0].id,
            "the formerly busy item is not starved"
        );
        assert!(
            db.claim_due_routines(due, lease, &[], 1)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn expired_claims_become_unknown_without_reissuing_the_period() {
        for (kind, spec) in [
            (RoutineScheduleKind::Once, "+15m"),
            (RoutineScheduleKind::Interval, "30"),
        ] {
            let db = Db::open_in_memory().unwrap();
            let conv = db.create_web_conversation(Some("租约")).unwrap();
            let routine = db
                .create_routine(&routine_request(&conv.id, kind, spec))
                .unwrap();
            let due = Utc::now() + Duration::minutes(31);
            let lease = Duration::minutes(15);
            let first = db.claim_due_routines(due, lease, &[], 1).unwrap();
            assert_eq!(first.len(), 1);
            assert!(
                db.claim_due_routines(due + Duration::minutes(5), lease, &[], 1)
                    .unwrap()
                    .is_empty()
            );

            let expired_at = due + Duration::minutes(20);
            assert!(
                db.claim_due_routines(expired_at, lease, &[], 1)
                    .unwrap()
                    .is_empty(),
                "an expired attempt must not be sent again"
            );
            assert!(
                !db.complete_routine_run(&first[0], expired_at, RoutineRunResult::Ok, None,)
                    .unwrap(),
                "a late result must lose to unknown recovery"
            );
            let after = db.get_routine(&routine.id).unwrap().unwrap();
            assert_eq!(after.last_status, "unknown");
            assert_eq!(after.last_run_at, first[0].claimed_at);
            assert!(after.claim_token.is_none());
            if kind == RoutineScheduleKind::Once {
                assert!(!after.enabled);
                assert!(after.next_run_at.is_none());
                assert!(
                    db.claim_due_routines(expired_at + Duration::hours(2), lease, &[], 1)
                        .unwrap()
                        .is_empty()
                );
            } else {
                assert!(after.enabled);
                let next = after.next_run_at.unwrap().parse::<DateTime<Utc>>().unwrap();
                assert!(next > expired_at);
                assert_eq!(
                    db.claim_due_routines(next + Duration::seconds(1), lease, &[], 1)
                        .unwrap()
                        .len(),
                    1,
                    "a new recurring period may still run"
                );
            }
        }
    }

    #[test]
    fn a_routine_still_running_here_is_never_claimed_again() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("在途保护")).unwrap();
        let routine = db
            .create_routine(&routine_request(
                &conv.id,
                RoutineScheduleKind::Interval,
                "30",
            ))
            .unwrap();
        let due = Utc::now() + Duration::minutes(31);
        let in_flight = vec![routine.id.clone()];

        // Even with an expired lease, a routine this process is still running stays untouched.
        assert!(
            db.claim_due_routines(
                due + Duration::hours(2),
                Duration::minutes(15),
                &in_flight,
                4
            )
            .unwrap()
            .is_empty()
        );
        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(after.run_version, 0);
        assert!(after.claim_token.is_none());
    }

    #[test]
    fn stale_completion_after_disable_keeps_the_routine_disabled() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("停用")).unwrap();
        let routine = db
            .create_routine(&routine_request(
                &conv.id,
                RoutineScheduleKind::Interval,
                "30",
            ))
            .unwrap();
        let due = Utc::now() + Duration::minutes(31);
        let claimed = db
            .claim_due_routines(due, Duration::minutes(15), &[], 4)
            .unwrap();

        db.toggle_routine(&routine.id, false).unwrap();
        let applied = db
            .complete_routine_run(&claimed[0], due, RoutineRunResult::Ok, None)
            .unwrap();
        assert!(
            !applied,
            "a stale completion must not touch a disabled routine"
        );

        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert!(!after.enabled);
        assert!(after.next_run_at.is_none());
        assert_eq!(after.last_status, "idle");
        assert!(after.last_run_at.is_none());
    }

    #[test]
    fn stale_completion_after_edit_keeps_the_new_schedule() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("改期")).unwrap();
        let routine = db
            .create_routine(&routine_request(
                &conv.id,
                RoutineScheduleKind::Interval,
                "30",
            ))
            .unwrap();
        let due = Utc::now() + Duration::minutes(31);
        let claimed = db
            .claim_due_routines(due, Duration::minutes(15), &[], 4)
            .unwrap();

        let edited = db
            .update_routine(
                &routine.id,
                &routine_request(&conv.id, RoutineScheduleKind::Daily, "23:59"),
            )
            .unwrap();
        let applied = db
            .complete_routine_run(&claimed[0], due, RoutineRunResult::Error, Some("旧失败"))
            .unwrap();
        assert!(!applied, "a stale completion must not overwrite a new plan");

        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(after.schedule_spec, "23:59");
        assert_eq!(after.schedule_kind, RoutineScheduleKind::Daily);
        assert_eq!(after.next_run_at, edited.next_run_at);
        assert_eq!(after.last_status, "idle");
        assert!(after.last_error.is_none());
    }

    #[test]
    fn stale_completion_after_delete_does_not_resurrect_the_routine() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("删除")).unwrap();
        let routine = db
            .create_routine(&routine_request(
                &conv.id,
                RoutineScheduleKind::Interval,
                "30",
            ))
            .unwrap();
        let due = Utc::now() + Duration::minutes(31);
        let claimed = db
            .claim_due_routines(due, Duration::minutes(15), &[], 4)
            .unwrap();

        db.delete_routine(&routine.id).unwrap();
        let applied = db
            .complete_routine_run(&claimed[0], due, RoutineRunResult::Ok, None)
            .unwrap();
        assert!(!applied);
        assert!(db.get_routine(&routine.id).unwrap().is_none());
        assert!(db.list_routines().unwrap().is_empty());
    }

    #[test]
    fn crash_recovery_records_unknown_delivery_and_skips_the_period() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("崩溃恢复")).unwrap();
        let interval = db
            .create_routine(&routine_request(
                &conv.id,
                RoutineScheduleKind::Interval,
                "30",
            ))
            .unwrap();
        let once = db
            .create_routine(&routine_request(
                &conv.id,
                RoutineScheduleKind::Once,
                "+15m",
            ))
            .unwrap();
        let due = Utc::now() + Duration::minutes(60);
        let claimed = db
            .claim_due_routines(due, Duration::minutes(15), &[], 4)
            .unwrap();
        assert_eq!(claimed.len(), 2);
        let claimed_interval = claimed
            .iter()
            .find(|r| r.id == interval.id)
            .expect("the interval routine was claimed");

        // The process dies mid-run: nothing completes the claim. Startup recovery reconciles it.
        let recovered = db
            .recover_stale_routine_claims(due + Duration::minutes(1))
            .unwrap();
        assert_eq!(recovered.len(), 2);

        let interval_after = db.get_routine(&interval.id).unwrap().unwrap();
        assert_eq!(
            interval_after.last_status, "unknown",
            "an interrupted run is unknown delivery, not an explicit failure"
        );
        assert!(
            interval_after
                .last_error
                .as_deref()
                .unwrap_or_default()
                .contains("未知")
        );
        assert!(interval_after.enabled, "a recurring routine keeps running");
        assert!(interval_after.claim_token.is_none());
        // The plan moved past the interrupted period instead of resending it.
        assert!(interval_after.next_run_at.as_deref().unwrap() > due.to_rfc3339().as_str());
        assert_eq!(
            interval_after.last_run_at, claimed_interval.claimed_at,
            "the interrupted attempt started when it was claimed"
        );

        let once_after = db.get_routine(&once.id).unwrap().unwrap();
        assert_eq!(once_after.last_status, "unknown");
        assert!(!once_after.enabled, "a one-shot routine is not resent");
        assert!(once_after.next_run_at.is_none());

        // Recovery is idempotent and nothing is due right after it.
        assert!(
            db.recover_stale_routine_claims(due + Duration::minutes(2))
                .unwrap()
                .is_empty()
        );
        assert!(
            db.claim_due_routines(due + Duration::minutes(2), Duration::minutes(15), &[], 4)
                .unwrap()
                .is_empty()
        );
    }

    // ── Migration 0014 upgrade path ─────────────────────────────────────────

    #[test]
    fn migration_0014_keeps_existing_routines_and_relaxes_the_status_check() {
        let conn = Connection::open_in_memory().unwrap();
        conn.pragma_update(None, "foreign_keys", "ON").unwrap();
        for (_version, _name, sql) in crate::db::MIGRATIONS.iter().filter(|(v, _, _)| *v < 14) {
            conn.execute_batch(sql).unwrap();
        }
        conn.execute_batch(
            "INSERT INTO conversations (id, channel, external_id, title, is_group,
                 participants_json, last_message_preview, created_at, updated_at)
             VALUES ('conv-1', 'web', 'conv-1', '旧会话', 0, '[]', '', '2026-01-01T00:00:00+00:00',
                 '2026-01-01T00:00:00+00:00');
             INSERT INTO routines (id, name, conversation_id, schedule_kind, schedule_spec, prompt,
                 enabled, last_run_at, next_run_at, last_status, last_error, created_at, updated_at)
             VALUES ('rt-1', '旧任务', 'conv-1', 'daily', '09:00', '提醒我喝水', 1,
                 '2026-01-01T09:00:00+00:00', '2026-01-02T09:00:00+00:00', 'ok', NULL,
                 '2026-01-01T00:00:00+00:00', '2026-01-01T09:00:00+00:00');",
        )
        .unwrap();

        let migration = crate::db::MIGRATIONS
            .iter()
            .find(|(version, _, _)| *version == 14)
            .expect("migration 0014 is registered");
        conn.execute_batch(migration.2).unwrap();

        let (status, run_version, claim_token, claimed_at): (
            String,
            i64,
            Option<String>,
            Option<String>,
        ) = conn
            .query_row(
                "SELECT last_status, run_version, claim_token, claimed_at FROM routines WHERE id = 'rt-1'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(status, "ok", "existing rows keep their result");
        assert_eq!(run_version, 0, "existing rows start unclaimed");
        assert!(claim_token.is_none());
        assert!(claimed_at.is_none());
        assert_eq!(
            conn.query_row("SELECT COUNT(*) FROM routines", [], |r| r.get::<_, i64>(0))
                .unwrap(),
            1
        );

        // 'unknown' is now a legal last_status; a bogus value still is not.
        conn.execute(
            "UPDATE routines SET last_status = 'unknown' WHERE id = 'rt-1'",
            [],
        )
        .unwrap();
        assert!(
            conn.execute(
                "UPDATE routines SET last_status = 'bogus' WHERE id = 'rt-1'",
                [],
            )
            .is_err()
        );
        // The rebuild kept the index the scheduler reads and left no dangling references.
        let due_index: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_routines_due'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(due_index, 1);
        let fk_violations: i64 = conn
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fk_violations, 0);
    }

    // ── Reply statistics skip explicitly failed deliveries (P1-08) ──────────

    #[test]
    fn failed_deliveries_do_not_count_as_assistant_replies() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("回复统计")).unwrap();
        let sent = db
            .append_message_with_refs(
                &conv.id,
                None,
                "assistant",
                "BeBot",
                "发出去了",
                &[],
                &[],
                None,
            )
            .unwrap();
        let failed = db
            .append_message_with_refs(
                &conv.id,
                None,
                "assistant",
                "BeBot",
                "没发出去",
                &[],
                &[],
                None,
            )
            .unwrap();

        // Keep the delivered reply inside today's local window: during the first hour after
        // local midnight "an hour ago" is yesterday and the daily count would rightly be 0.
        let now = Utc::now();
        let local_now = Local::now();
        let today_start = local_now
            .date_naive()
            .and_hms_opt(0, 0, 0)
            .and_then(|naive| Local.from_local_datetime(&naive).earliest())
            .map(|dt| dt.with_timezone(&Utc))
            .unwrap_or_else(|| now - Duration::hours(24));
        let sent_at = (now - Duration::hours(1)).max(today_start);
        let sent_at_raw = sent_at.to_rfc3339();
        db.with_conn(|conn| {
            conn.execute(
                "UPDATE messages SET delivery_status = 'sent', created_at = ?2 WHERE id = ?1",
                params![sent.id, sent_at_raw],
            )?;
            conn.execute(
                "UPDATE messages SET delivery_status = 'failed' WHERE id = ?1",
                params![failed.id],
            )?;
            Ok(())
        })
        .unwrap();

        // The explicitly failed reply is not a reply: it spends no daily budget and does not
        // reset the cooldown, so the last real reply stays an hour old.
        assert_eq!(db.count_assistant_replies_today(&conv.id).unwrap(), 1);
        let (cooldown_age, delivery) = db.last_assistant_reply_timing(&conv.id).unwrap();
        let elapsed = cooldown_age.expect("the delivered reply still counts");
        assert_eq!(delivery, None, "legacy sent rows have no delivery timestamp");
        let expected_elapsed = (Utc::now() - sent_at).num_seconds();
        assert!(
            elapsed >= expected_elapsed - 2 && elapsed <= expected_elapsed + 5,
            "elapsed should follow the sent reply: {elapsed} vs expected {expected_elapsed}"
        );

        let before = Utc::now();
        db.set_message_delivery_status(&sent.id, crate::types::DeliveryStatus::Sent, None, None)
            .unwrap();
        let delivery = db.last_assistant_reply_timing(&conv.id).unwrap().1.unwrap();
        assert!((before..=Utc::now()).contains(&delivery));

        // Web and legacy rows (NULL) still count, as do pending / partial / unknown attempts.
        for (index, status) in [None, Some("pending"), Some("partial"), Some("unknown")]
            .into_iter()
            .enumerate()
        {
            let extra = db
                .append_message_with_refs(
                    &conv.id,
                    None,
                    "assistant",
                    "BeBot",
                    &format!("尝试 {index}"),
                    &[],
                    &[],
                    None,
                )
                .unwrap();
            if let Some(status) = status {
                db.with_conn(|conn| {
                    conn.execute(
                        "UPDATE messages SET delivery_status = ?2 WHERE id = ?1",
                        params![extra.id, status],
                    )?;
                    Ok(())
                })
                .unwrap();
            }
            let (cooldown_age, delivery) = db.last_assistant_reply_timing(&conv.id).unwrap();
            assert!(cooldown_age.is_some_and(|age| age < 30));
            assert_eq!(delivery, None, "{status:?} cannot prove delivery");
        }
        assert_eq!(db.count_assistant_replies_today(&conv.id).unwrap(), 5);
    }

    #[test]
    fn digest_config_ignores_removed_message_dedup_window() {
        let db = Db::open_in_memory().unwrap();
        let legacy = r#"{
            "messageTriggerEnabled": false,
            "messageTriggerCount": 80,
            "contextEnabled": false,
            "contextLimitMode": "tokens",
            "contextMessageCount": 12,
            "contextTokenLimit": 4,
            "messageDedupWindow": 7,
            "timerTriggerEnabled": true,
            "timerIntervalValue": 3,
            "timerIntervalUnit": "hours",
            "timerDailyTime": "04:30",
            "timerDedupHours": 2,
            "extractPeople": true,
            "extractLore": false,
            "extractEpisodes": true,
            "maxMessagesPerDigest": 30
        }"#;
        db.set_setting(SETTING_MEMORY_DIGEST_CONFIG, legacy)
            .unwrap();

        let mut expected: serde_json::Value = serde_json::from_str(legacy).unwrap();
        expected.as_object_mut().unwrap().remove("messageDedupWindow");
        let loaded = db.get_memory_digest_config().unwrap();
        assert_eq!(serde_json::to_value(&loaded).unwrap(), expected);

        db.update_memory_digest_config(&loaded).unwrap();
        let raw = db.get_setting(SETTING_MEMORY_DIGEST_CONFIG).unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&raw).unwrap(),
            expected
        );
    }
}
