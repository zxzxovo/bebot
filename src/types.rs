use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use ts_rs::TS;

macro_rules! dto {
    ($(
        $(#[$meta:meta])*
        pub struct $name:ident {
            $( $(#[$fmeta:meta])* pub $field:ident : $ty:ty ),* $(,)?
        }
    )*) => {
        $(
            #[derive(Debug, Clone, Serialize, Deserialize, TS)]
            #[serde(rename_all = "camelCase")]
            #[ts(export)]
            $(#[$meta])*
            pub struct $name {
                $( $(#[$fmeta])* pub $field: $ty, )*
            }
        )*
    };
}

macro_rules! ts_enum {
    ($(
        $rename:literal => $(#[$meta:meta])* pub enum $name:ident { $($variant:ident),* $(,)? }
    )*) => {
        $(
            #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
            #[serde(rename_all = $rename)]
            #[ts(export)]
            $(#[$meta])*
            pub enum $name { $($variant,)* }
        )*
    };
}

macro_rules! db_enum {
    (
        $rename:literal => $(#[$meta:meta])* pub enum $name:ident {
            default: $def_var:ident => $def_str:literal,
            $($var:ident => $str:literal),* $(,)?
        }
    ) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
        #[serde(rename_all = $rename)]
        #[ts(export)]
        $(#[$meta])*
        pub enum $name { $def_var, $($var,)* }

        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self {
                    Self::$def_var => $def_str,
                    $(Self::$var => $str,)*
                }
            }
            pub fn from_db(v: &str) -> Self {
                match v {
                    $($str => Self::$var,)*
                    _ => Self::$def_var,
                }
            }
        }
    };
}

macro_rules! db_enum_opt {
    (
        $rename:literal => $(#[$meta:meta])* pub enum $name:ident { $($var:ident => $str:literal),* $(,)? }
    ) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
        #[serde(rename_all = $rename)]
        #[ts(export)]
        $(#[$meta])*
        pub enum $name { $($var,)* }

        impl $name {
            pub fn as_str(&self) -> &'static str {
                match self { $(Self::$var => $str,)* }
            }
            pub fn from_db(v: &str) -> Option<Self> {
                match v { $($str => Some(Self::$var),)* _ => None }
            }
        }
    };
}

db_enum! {
    "lowercase" => #[derive(Hash)] pub enum ChannelKind { default: Web => "web", Telegram => "telegram", Qq => "qq" }
}
db_enum! {
    "snake_case" => pub enum ProviderProtocol {
        default: OpenaiCompletions => "openai_completions",
        OpenaiResponses => "openai_responses",
        Anthropic => "anthropic",
        Gemini => "gemini",
    }
}
db_enum_opt! {
    "lowercase" => pub enum ModelRole { Chat => "chat", Memory => "memory", Image => "image" }
}
db_enum_opt! {
    "snake_case" =>
    /// Delivery result of an assistant message addressed to an external channel.
    /// `None` on `ChatMessageDto` means delivery is not tracked (web conversations, legacy rows).
    pub enum DeliveryStatus {
        Pending => "pending",
        Sent => "sent",
        Partial => "partial",
        Failed => "failed",
        Unknown => "unknown",
    }
}
db_enum! {
    "lowercase" => pub enum EpisodeStatus { default: Open => "open", Stale => "stale", Resolved => "resolved" }
}
db_enum! {
    "snake_case" => pub enum ChatReplyMode {
        default: MentionOnly => "mention_only",
        Smart => "smart",
        Active => "active",
        Muted => "muted",
    }
}
db_enum! {
    "snake_case" => pub enum ChatAccessMode { default: Auto => "auto", Manual => "manual" }
}
db_enum! {
    "snake_case" => pub enum ChatListMode { default: Whitelist => "whitelist", Blacklist => "blacklist" }
}
db_enum! {
    "snake_case" => pub enum ChatReplyLengthPreference {
        default: Global => "global",
        Concise => "concise",
        Detailed => "detailed",
    }
}
db_enum! {
    "lowercase" => pub enum RoutineScheduleKind {
        default: Daily => "daily",
        Once => "once",
        Weekly => "weekly",
        Interval => "interval",
    }
}

ts_enum! {
    "lowercase" => pub enum ModelCategory { Chat, Image }
    "lowercase" => pub enum InputModality { Text, Image, Audio, Video, Pdf }
    "lowercase" => pub enum OutputModality { Text, Image, Audio }
    "lowercase" => pub enum ReasoningEffort { None, Low, Medium, High, Xhigh, Max }
    "snake_case" => pub enum ReasoningRequestFormat { Auto, ReasoningEffort, Thinking }
    "snake_case" => pub enum LiveReplyPhase { Thinking, Streaming, Error }
    "lowercase" => pub enum MemoryDigestTimerUnit { Hours, Days }
    "lowercase" => pub enum ToolConfigKind { Toggle, Number, Select, Text, Secret }
}

impl ReasoningEffort {
    pub fn as_api_str(&self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::Low => Some("low"),
            Self::Medium => Some("medium"),
            Self::High => Some("high"),
            Self::Xhigh => Some("xhigh"),
            Self::Max => Some("max"),
        }
    }
}

pub const EPISODE_STALE_AFTER_DAYS: i64 = 7;

dto! {
    pub struct ModelConfigDto {
        pub id: String,
        pub display_name: String,
        pub description: String,
        pub category: ModelCategory,
        pub enabled: bool,
        pub input_modalities: Vec<InputModality>,
        pub output_modalities: Vec<OutputModality>,
        pub tool_call: bool,
        pub structured_output: bool,
        pub reasoning: bool,
        pub reasoning_efforts: Vec<ReasoningEffort>,
        pub default_reasoning_effort: ReasoningEffort,
        pub can_toggle_reasoning: bool,
        pub reasoning_request_format: ReasoningRequestFormat,
        pub reasoning_budget_tokens: Option<i32>,
        pub context_window: Option<i32>,
        pub max_output_tokens: Option<i32>,
        pub source: String,
    }
    pub struct AuthStatusDto { pub authenticated: bool, pub needs_setup: bool }
    pub struct LoginRequest { pub password: String }
    pub struct ProviderDto {
        pub id: String, pub name: String, pub protocol: ProviderProtocol,
        pub base_url: String, pub api_key_masked: String, pub status: String,
        pub models: Vec<String>, pub model_configs: Vec<ModelConfigDto>,
    }
    pub struct UpsertProviderRequest {
        pub name: String, pub protocol: ProviderProtocol, pub base_url: String,
        pub api_key: Option<String>, pub model_configs: Vec<ModelConfigDto>,
    }
    pub struct FetchProviderModelsRequest {
        pub provider_id: Option<String>, pub protocol: ProviderProtocol,
        pub base_url: String, pub api_key: Option<String>,
    }
    pub struct FetchProviderModelsResponse {
        pub models: Vec<ModelConfigDto>, pub matched_count: i32,
        pub fallback_count: i32, pub note: String,
    }
    pub struct MatchModelRequest { pub model_id: String }
    pub struct ProviderTestResponse { pub ok: bool, pub message: String }
    #[derive(Default, PartialEq, Eq, Hash)]
    pub struct ModelTargetDto { pub provider_id: String, pub model: String }
    #[derive(PartialEq, Eq)]
    #[serde(default)]
    pub struct ModelRolePolicyDto {
        pub retry_count: u32, pub attempt_timeout_secs: u32, pub total_timeout_secs: u32,
        pub retry_delay_ms: u32, pub fallbacks: Vec<ModelTargetDto>,
        pub vision_model: Option<ModelTargetDto>,
    }
    pub struct ModelRoleDto {
        pub role: ModelRole, pub label: String, pub hint: String,
        pub provider_id: Option<String>, pub model: Option<String>, pub policy: ModelRolePolicyDto,
    }
    pub struct ChannelDto {
        pub id: String, pub kind: ChannelKind, pub name: String, pub status: String,
        pub enabled: bool, pub account_label: String, pub summary: String,
        pub endpoint_or_token_masked: String, pub has_secret: bool,
        pub secondary_label: Option<String>, pub secondary_value: Option<String>,
        pub proxy_url: Option<String>, pub last_error: Option<String>,
    }
    pub struct CreateChannelRequest {
        pub kind: ChannelKind, pub name: String, pub enabled: bool,
        pub endpoint_or_token: Option<String>, pub secondary_value: Option<String>,
        pub proxy_url: Option<String>,
    }
    pub struct UpdateChannelRequest {
        pub name: Option<String>, pub enabled: Option<bool>, pub account_label: Option<String>,
        pub endpoint_or_token: Option<String>, pub clear_endpoint: Option<bool>,
        pub secondary_value: Option<String>, pub proxy_url: Option<String>,
    }
    pub struct ConversationDto {
        pub id: String, pub title: String, pub channel: ChannelKind, pub is_group: bool,
        pub participants: Vec<String>, pub last_message_preview: String, pub updated_at: String,
    }
    pub struct CreateConversationRequest { pub title: Option<String> }
    pub struct DeleteConversationsRequest { pub ids: Vec<String>, pub delete_related_memory: bool }
    pub struct DeleteConversationsResponse {
        pub deleted_conversations: i32, pub deleted_people: i32,
        pub deleted_lore: i32, pub deleted_episodes: i32,
    }
    pub struct ConversationDetailFieldDto { pub label: String, pub value: String }
    pub struct ConversationDetailDto {
        pub id: String, pub title: String, pub channel: ChannelKind,
        pub channel_name: String, pub channel_status: String, pub is_group: bool,
        pub external_id: Option<String>, pub participants: Vec<String>,
        pub message_count: i32, pub created_at: String, pub updated_at: String,
        pub related_people_count: i32, pub related_lore_count: i32, pub related_episodes_count: i32,
        pub channel_fields: Vec<ConversationDetailFieldDto>, pub channel_note: Option<String>,
    }
    pub struct MemoryRefDto { pub id: String, pub kind: String, pub title: String, pub snippet: String }
    pub struct ToolCallDto {
        pub id: String, pub tool_name: String, pub summary: String,
        pub result_snippet: String, pub duration_label: String,
    }
    #[derive(PartialEq, Eq)]
    pub struct AttachmentDto { pub url: String, pub mime_type: String, pub filename: String, pub size_bytes: i32 }
    /// Snapshot of the message being quoted/replied to, stored alongside the reply.
    #[derive(PartialEq, Eq)]
    pub struct MessageQuoteDto { pub message_id: String, pub sender_name: String, pub snippet: String }
    pub struct ChatMessageDto {
        pub id: String, pub conversation_id: String, pub sender_role: String,
        pub sender_name: String, pub content: String, pub sent_at: String,
        pub memory_refs: Vec<MemoryRefDto>, pub tool_calls: Vec<ToolCallDto>,
        pub attachments: Vec<AttachmentDto>, pub reply_to: Option<MessageQuoteDto>,
        #[serde(default)] pub sender_handle: Option<String>,
        #[serde(default)] pub delivery_status: Option<DeliveryStatus>,
    }
    pub struct MessageMentionDto { pub name: String, pub handle: String }
    pub struct SendMessageRequest {
        pub content: String,
        #[serde(default)] pub attachments: Vec<AttachmentDto>,
        #[serde(default)] pub reply_to_message_id: Option<String>,
        #[serde(default)] pub mentions: Vec<MessageMentionDto>,
    }
    pub struct UploadImageRequest { pub filename: String, pub mime_type: String, pub data_base64: String }
    pub struct StreamDeltaEvent { pub text: String }
    pub struct StreamErrorEvent { pub error: String }
    pub struct StreamToolEvent {
        pub tool_name: String, pub label: String, pub summary: String, pub status: String,
    }
    pub struct LiveReplySnapshotDto {
        pub conversation_id: String, pub run_id: String, pub phase: LiveReplyPhase,
        pub text: String, pub tools: Vec<StreamToolEvent>, pub error: Option<String>,
    }
    pub struct PlatformIdentityDto {
        pub id: String, pub channel: ChannelKind, pub handle: String, pub display_name: String,
    }
    pub struct PersonMemoryDto {
        pub id: String, pub person_id: String, pub event_date: String, pub event_text: String,
        pub source_label: Option<String>, pub conversation_id: Option<String>, pub created_at: String,
    }
    pub struct CreatePersonMemoryRequest {
        pub event_date: String, pub event_text: String,
        pub source_label: Option<String>, pub conversation_id: Option<String>,
    }
    pub struct UpdatePersonMemoryRequest { pub event_date: String, pub event_text: String }
    pub struct PersonDto {
        pub id: String, pub name: String, pub nickname: Option<String>, pub relationship: String,
        pub summary: String, pub traits: Vec<String>, pub identities: Vec<PlatformIdentityDto>,
        pub last_seen_at: String,
    }
    pub struct UpsertPersonRequest {
        pub name: String, pub nickname: Option<String>, pub relationship: String,
        pub summary: String, pub traits: Vec<String>,
    }
    pub struct LinkIdentityRequest {
        pub channel: ChannelKind, pub handle: String, pub display_name: Option<String>,
    }
    pub struct MergePeopleRequest { pub source_person_id: String }
    pub struct GroupLoreDto {
        pub id: String, pub group_name: String, pub channel: ChannelKind,
        pub conversation_id: Option<String>, pub source_missing: bool,
        pub phrase: String, pub meaning: String, pub origin: Option<String>, pub updated_at: String,
    }
    pub struct UpsertGroupLoreRequest {
        pub group_name: String, pub channel: ChannelKind, pub conversation_id: Option<String>,
        pub phrase: String, pub meaning: String, pub origin: Option<String>,
    }
    pub struct EpisodeDto {
        pub id: String, pub title: String, pub scope_label: String, pub channel: ChannelKind,
        pub conversation_id: Option<String>, pub source_missing: bool,
        pub status: EpisodeStatus, pub summary: String, pub updated_at: String,
    }
    pub struct SoulConfigDto {
        pub bot_name: String, pub persona: String, pub speaking_style: String,
        pub boundaries: String, pub quiet_hours_start: Option<String>,
        pub quiet_hours_end: Option<String>, pub max_tool_rounds: i32, pub updated_at: String,
    }
    pub struct UpdateSoulConfigRequest {
        pub bot_name: String, pub persona: String, pub speaking_style: String,
        pub boundaries: String, pub quiet_hours_start: Option<String>,
        pub quiet_hours_end: Option<String>,
        #[serde(default)] pub max_tool_rounds: Option<i32>,
    }
    pub struct ChatAccessEntryDto {
        pub id: String, pub list_mode: ChatListMode, pub channel: ChannelKind,
        pub external_id: String, pub is_group: bool, pub label: String, pub created_at: String,
    }
    pub struct ChatPolicyDto {
        pub id: String, pub conversation_id: Option<String>, pub channel: ChannelKind,
        pub external_id: String, pub is_group: bool, pub title: String,
        pub reply_mode: ChatReplyMode, pub cooldown_seconds: i32, pub daily_proactive_limit: i32,
        pub quiet_hours_start: Option<String>, pub quiet_hours_end: Option<String>,
        pub trigger_keywords: String, pub context_history_limit: i32,
        pub reply_length: ChatReplyLengthPreference, pub custom_instruction: String,
        pub allow_tools: bool, pub allow_image_gen: bool, pub allow_routine_tools: bool,
        pub enable_memory_digest: bool, pub allow_cross_chat_memory: bool, pub updated_at: String,
    }
    pub struct ChatPolicyOverviewDto {
        pub access_mode: ChatAccessMode, pub manual_list_mode: ChatListMode,
        pub whitelist: Vec<ChatAccessEntryDto>, pub blacklist: Vec<ChatAccessEntryDto>,
        pub policies: Vec<ChatPolicyDto>,
    }
    pub struct UpdateChatAccessConfigRequest {
        pub access_mode: ChatAccessMode, pub manual_list_mode: ChatListMode,
    }
    pub struct AddChatAccessEntryRequest {
        pub list_mode: ChatListMode, pub channel: ChannelKind, pub external_id: String,
        pub is_group: bool, pub label: Option<String>,
    }
    pub struct UpdateChatPolicyRequest {
        pub channel: ChannelKind, pub external_id: String, pub is_group: bool,
        pub reply_mode: ChatReplyMode, pub cooldown_seconds: i32, pub daily_proactive_limit: i32,
        pub quiet_hours_start: Option<String>, pub quiet_hours_end: Option<String>,
        #[serde(default)] pub trigger_keywords: Option<String>,
        #[serde(default)] pub context_history_limit: Option<i32>,
        #[serde(default)] pub reply_length: Option<ChatReplyLengthPreference>,
        #[serde(default)] pub custom_instruction: Option<String>,
        #[serde(default)] pub allow_tools: Option<bool>,
        #[serde(default)] pub allow_image_gen: Option<bool>,
        #[serde(default)] pub allow_routine_tools: Option<bool>,
        #[serde(default)] pub enable_memory_digest: Option<bool>,
        #[serde(default)] pub allow_cross_chat_memory: Option<bool>,
    }
    pub struct MemoryDigestConfigDto {
        pub message_trigger_enabled: bool, pub message_trigger_count: i32,
        #[serde(default = "default_context_enabled")] pub context_enabled: bool,
        #[serde(default = "default_context_limit_mode")] pub context_limit_mode: String,
        #[serde(default = "default_context_message_count")] pub context_message_count: i32,
        #[serde(default = "default_context_token_limit")] pub context_token_limit: i32,
        pub timer_trigger_enabled: bool, pub timer_interval_value: i32,
        pub timer_interval_unit: MemoryDigestTimerUnit, pub timer_daily_time: String,
        pub timer_dedup_hours: i32, pub extract_people: bool, pub extract_lore: bool,
        pub extract_episodes: bool, pub max_messages_per_digest: i32,
    }
    pub struct TriggerMemoryDigestResponse { pub queued: i32, pub message: String }
    pub struct BackfillMemoryDigestRequest {
        pub conversation_id: String, pub from: String, pub to: Option<String>,
    }
    pub struct BackfillMemoryDigestResponse {
        pub conversation_id: String, pub messages_scanned: i32, pub batches: i32,
        pub model_calls: i32, pub people_updated: i32, pub lore_updated: i32,
        pub episodes_updated: i32, pub message: String,
    }
    pub struct ToolConfigOptionDto { pub value: String, pub label: String }
    pub struct ToolConfigFieldDto {
        pub key: String, pub label: String, pub help: String, pub kind: ToolConfigKind,
        pub value: String, pub default_value: String, pub is_set: bool,
        pub options: Vec<ToolConfigOptionDto>, pub min: Option<i32>,
        pub max: Option<i32>, pub unit: Option<String>,
    }
    pub struct ToolSettingDto {
        pub name: String, pub label: String, pub description: String,
        pub enabled: bool, pub available: bool, pub hint: Option<String>,
        pub config: Vec<ToolConfigFieldDto>,
    }
    pub struct RoutineDto {
        pub id: String, pub name: String, pub conversation_id: String,
        pub conversation_title: String, pub channel: ChannelKind,
        pub schedule_kind: RoutineScheduleKind, pub schedule_spec: String,
        pub schedule_label: String, pub prompt: String, pub enabled: bool,
        pub history_yesterday: bool, pub history_sources: Vec<String>,
        pub last_run_at: Option<String>, pub next_run_at: Option<String>,
        pub last_status: String, pub last_error: Option<String>,
    }
    pub struct UpsertRoutineRequest {
        pub name: String, pub conversation_id: String, pub schedule_kind: RoutineScheduleKind,
        pub schedule_spec: String, pub prompt: String, pub enabled: Option<bool>,
        #[serde(default)] pub history_yesterday: bool,
        #[serde(default)] pub history_sources: Vec<String>,
    }
    pub struct ChannelStatusSummaryDto {
        pub kind: ChannelKind, pub name: String, pub enabled: bool,
        pub status: String, pub account_label: String,
    }
    pub struct SystemLogEntryDto {
        pub timestamp: String, pub level: String, pub target: String, pub message: String,
    }
    pub struct SystemStatusDto {
        pub version: String, pub uptime_label: String, pub started_at: String,
        pub db_size_label: String, pub media_count: i32, pub conversations_count: i32,
        pub messages_count: i32, pub people_count: i32, pub lore_count: i32,
        pub episodes_count: i32, pub routines_count: i32,
        pub channels: Vec<ChannelStatusSummaryDto>, pub recent_logs: Vec<SystemLogEntryDto>,
    }
    pub struct RestorePreviewDto {
        pub id: String, pub with_media: bool, pub conversations_count: i32,
        pub messages_count: i32, pub people_count: i32, pub lore_count: i32,
        pub episodes_count: i32, pub routines_count: i32, pub media_count: i32,
        pub missing_media_count: i32,
    }
    #[serde(deny_unknown_fields)]
    pub struct RestoreConfirmRequest { pub id: String, pub current_password: String }
    #[serde(deny_unknown_fields)]
    pub struct RestoreCancelRequest { pub id: String }
    pub struct RestoreStatusDto {
        pub pending_id: Option<String>, pub last_backup: Option<String>,
        pub restore_error: Option<String>,
    }
    pub struct ChangePasswordRequest { pub current_password: String, pub new_password: String }
    pub struct UpdateCheckDto {
        pub current_version: String, pub latest_version: String, pub has_update: bool,
        pub release_url: String, pub published_at: Option<String>, pub notes: String,
        pub asset_name: Option<String>, pub can_auto_update: bool,
        pub auto_update_reason: Option<String>,
    }
    pub struct UpdateApplyResponse { pub updated_to: String, pub restarted: bool, pub message: String }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateModelRoleRequest {
    pub role: ModelRole,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    #[ts(optional)]
    pub policy: Option<ModelRolePolicyDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpsertEpisodeRequest {
    pub title: String,
    pub scope_label: String,
    pub channel: ChannelKind,
    pub conversation_id: Option<String>,
    #[ts(optional)]
    pub person_id: Option<String>,
    pub status: Option<EpisodeStatus>,
    pub summary: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateToolSettingRequest {
    #[serde(default)]
    #[ts(optional)]
    pub enabled: Option<bool>,
    #[serde(default)]
    #[ts(optional)]
    pub config: Option<BTreeMap<String, Option<String>>>,
}

impl Default for ModelRolePolicyDto {
    fn default() -> Self {
        Self {
            retry_count: 0,
            attempt_timeout_secs: 120,
            total_timeout_secs: 120,
            retry_delay_ms: 1000,
            fallbacks: Vec::new(),
            vision_model: None,
        }
    }
}

fn default_context_enabled() -> bool { true }
fn default_context_limit_mode() -> String { "messages".to_string() }
fn default_context_message_count() -> i32 { 24 }
fn default_context_token_limit() -> i32 { 8 }

impl Default for MemoryDigestConfigDto {
    fn default() -> Self {
        Self {
            message_trigger_enabled: true,
            message_trigger_count: 50,
            context_enabled: true,
            context_limit_mode: "messages".to_string(),
            context_message_count: 24,
            context_token_limit: 8,
            timer_trigger_enabled: false,
            timer_interval_value: 6,
            timer_interval_unit: MemoryDigestTimerUnit::Hours,
            timer_daily_time: "03:00".to_string(),
            timer_dedup_hours: 5,
            extract_people: true,
            extract_lore: true,
            extract_episodes: true,
            max_messages_per_digest: 50,
        }
    }
}

impl ModelConfigDto {
    /// Conservative GPT-5.6-sol defaults applied when a fetched/manual model is not matched in models.dev.
    pub fn conservative_gpt56_sol(model_id: &str, source: &str) -> Self {
        let lower = model_id.to_ascii_lowercase();
        let is_image = ["image", "dall-e", "flux", "imagen"].iter().any(|k| lower.contains(k));
        if is_image {
            return Self {
                id: model_id.to_string(),
                display_name: format_model_display_name(model_id),
                description: String::new(),
                category: ModelCategory::Image,
                enabled: true,
                input_modalities: vec![InputModality::Text],
                output_modalities: vec![OutputModality::Image],
                tool_call: false,
                structured_output: false,
                reasoning: false,
                reasoning_efforts: Vec::new(),
                default_reasoning_effort: ReasoningEffort::None,
                can_toggle_reasoning: false,
                reasoning_request_format: ReasoningRequestFormat::Auto,
                reasoning_budget_tokens: None,
                context_window: Some(32_768),
                max_output_tokens: Some(4_096),
                source: source.to_string(),
            };
        }
        Self {
            id: model_id.to_string(),
            display_name: if model_id == "gpt-5.6-sol" {
                "GPT-5.6 Sol".to_string()
            } else {
                format_model_display_name(model_id)
            },
            description: String::new(),
            category: ModelCategory::Chat,
            enabled: true,
            input_modalities: vec![InputModality::Text, InputModality::Image, InputModality::Pdf],
            output_modalities: vec![OutputModality::Text],
            tool_call: true,
            structured_output: true,
            reasoning: true,
            reasoning_efforts: vec![ReasoningEffort::Low, ReasoningEffort::Medium, ReasoningEffort::High],
            default_reasoning_effort: ReasoningEffort::Medium,
            can_toggle_reasoning: true,
            reasoning_request_format: ReasoningRequestFormat::Auto,
            reasoning_budget_tokens: None,
            context_window: Some(1_050_000),
            max_output_tokens: Some(128_000),
            source: source.to_string(),
        }
    }
}

pub fn format_model_display_name(model_id: &str) -> String {
    let bare = model_id.rsplit('/').next().unwrap_or(model_id);
    bare.split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|seg| {
            let lower = seg.to_ascii_lowercase();
            if lower == "gpt" {
                "GPT".to_string()
            } else if matches!(lower.as_str(), "o3" | "o4" | "o1") {
                lower
            } else {
                let mut chars = seg.chars();
                match chars.next() {
                    Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                    None => String::new(),
                }
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

pub(crate) fn quote_snippet(content: &str, has_attachments: bool) -> String {
    const MAX_CHARS: usize = 60;
    let collapsed = content.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() && has_attachments {
        return "[图片]".to_string();
    }
    let mut chars = collapsed.chars();
    let mut snippet: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        snippet.push('…');
    }
    snippet
}

pub fn mask_secret(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••••".to_string();
    }
    let prefix: String = chars[..3].iter().collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••••{suffix}")
}

#[cfg(test)]
mod tests {
    use super::*;

    macro_rules! export_all {
        ($($ty:ty),* $(,)?) => { $( <$ty>::export().unwrap(); )* };
    }

    #[test]
    fn export_typescript_bindings() {
        export_all!(
            ChannelKind, ProviderProtocol, ModelCategory, InputModality, OutputModality,
            ReasoningEffort, ReasoningRequestFormat, ModelConfigDto, FetchProviderModelsRequest,
            FetchProviderModelsResponse, MatchModelRequest, ModelRole, AuthStatusDto, LoginRequest,
            ProviderDto, UpsertProviderRequest, ProviderTestResponse, ModelTargetDto,
            ModelRolePolicyDto, ModelRoleDto, UpdateModelRoleRequest, ChannelDto,
            CreateChannelRequest, UpdateChannelRequest, ConversationDto, CreateConversationRequest,
            DeleteConversationsRequest, DeleteConversationsResponse, ConversationDetailFieldDto,
            ConversationDetailDto, MemoryRefDto, ToolCallDto, AttachmentDto, MessageQuoteDto,
            ChatMessageDto, SendMessageRequest, UploadImageRequest, StreamDeltaEvent,
            StreamErrorEvent, PlatformIdentityDto, PersonDto, PersonMemoryDto,
            CreatePersonMemoryRequest, UpdatePersonMemoryRequest, UpsertPersonRequest,
            LinkIdentityRequest, MergePeopleRequest, GroupLoreDto, UpsertGroupLoreRequest,
            EpisodeStatus, EpisodeDto, UpsertEpisodeRequest, StreamToolEvent, LiveReplyPhase,
            LiveReplySnapshotDto, SoulConfigDto, UpdateSoulConfigRequest, DeliveryStatus,
            ChatReplyMode, ChatReplyLengthPreference, ChatAccessMode, ChatListMode,
            ChatAccessEntryDto, ChatPolicyDto, ChatPolicyOverviewDto, UpdateChatAccessConfigRequest,
            AddChatAccessEntryRequest, UpdateChatPolicyRequest, MemoryDigestTimerUnit,
            MemoryDigestConfigDto, TriggerMemoryDigestResponse, BackfillMemoryDigestRequest,
            BackfillMemoryDigestResponse, ToolSettingDto, UpdateToolSettingRequest,
            RoutineScheduleKind, RoutineDto, UpsertRoutineRequest, ChannelStatusSummaryDto,
            SystemLogEntryDto, SystemStatusDto, RestorePreviewDto, RestoreCancelRequest,
            RestoreConfirmRequest, RestoreStatusDto, ChangePasswordRequest, UpdateCheckDto,
            UpdateApplyResponse,
        );
    }
}
