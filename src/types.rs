use serde::{Deserialize, Serialize};
use ts_rs::TS;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ChannelKind {
    Web,
    Telegram,
    Qq,
}

impl ChannelKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChannelKind::Web => "web",
            ChannelKind::Telegram => "telegram",
            ChannelKind::Qq => "qq",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "telegram" => ChannelKind::Telegram,
            "qq" => ChannelKind::Qq,
            _ => ChannelKind::Web,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ProviderProtocol {
    OpenaiCompletions,
    OpenaiResponses,
    Anthropic,
    Gemini,
}

impl ProviderProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProviderProtocol::OpenaiCompletions => "openai_completions",
            ProviderProtocol::OpenaiResponses => "openai_responses",
            ProviderProtocol::Anthropic => "anthropic",
            ProviderProtocol::Gemini => "gemini",
        }
    }

    pub fn from_db(value: &str) -> Self {
        match value {
            "anthropic" => ProviderProtocol::Anthropic,
            "openai_responses" => ProviderProtocol::OpenaiResponses,
            "gemini" => ProviderProtocol::Gemini,
            _ => ProviderProtocol::OpenaiCompletions,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ModelCategory {
    Chat,
    Image,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum InputModality {
    Text,
    Image,
    Audio,
    Video,
    Pdf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum OutputModality {
    Text,
    Image,
    Audio,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ReasoningEffort {
    None,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    pub fn as_api_str(&self) -> Option<&'static str> {
        match self {
            ReasoningEffort::None => None,
            ReasoningEffort::Low => Some("low"),
            ReasoningEffort::Medium => Some("medium"),
            ReasoningEffort::High => Some("high"),
            ReasoningEffort::Xhigh => Some("xhigh"),
            ReasoningEffort::Max => Some("max"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ReasoningRequestFormat {
    Auto,
    ReasoningEffort,
    Thinking,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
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

impl ModelConfigDto {
    /// Conservative GPT-5.6-sol defaults applied when a fetched/manual model is not matched in models.dev.
    pub fn conservative_gpt56_sol(model_id: &str, source: &str) -> Self {
        let lower = model_id.to_ascii_lowercase();
        let is_image = lower.contains("image")
            || lower.contains("dall-e")
            || lower.contains("flux")
            || lower.contains("imagen");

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
            input_modalities: vec![
                InputModality::Text,
                InputModality::Image,
                InputModality::Pdf,
            ],
            output_modalities: vec![OutputModality::Text],
            tool_call: true,
            structured_output: true,
            reasoning: true,
            reasoning_efforts: vec![
                ReasoningEffort::Low,
                ReasoningEffort::Medium,
                ReasoningEffort::High,
            ],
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
            if matches!(lower.as_str(), "gpt") {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ModelRole {
    Chat,
    Memory,
    Image,
}

impl ModelRole {
    pub fn as_str(&self) -> &'static str {
        match self {
            ModelRole::Chat => "chat",
            ModelRole::Memory => "memory",
            ModelRole::Image => "image",
        }
    }

    pub fn from_db(value: &str) -> Option<Self> {
        match value {
            "chat" => Some(ModelRole::Chat),
            "memory" => Some(ModelRole::Memory),
            "image" => Some(ModelRole::Image),
            _ => None,
        }
    }
}

// ── Auth DTOs ────────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AuthStatusDto {
    pub authenticated: bool,
    pub needs_setup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LoginRequest {
    pub password: String,
}

// ── Provider & Model Role DTOs ───────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProviderDto {
    pub id: String,
    pub name: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub api_key_masked: String,
    pub status: String,
    pub models: Vec<String>,
    pub model_configs: Vec<ModelConfigDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpsertProviderRequest {
    pub name: String,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub api_key: Option<String>,
    pub model_configs: Vec<ModelConfigDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FetchProviderModelsRequest {
    pub provider_id: Option<String>,
    pub protocol: ProviderProtocol,
    pub base_url: String,
    pub api_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct FetchProviderModelsResponse {
    pub models: Vec<ModelConfigDto>,
    pub matched_count: i32,
    pub fallback_count: i32,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MatchModelRequest {
    pub model_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ProviderTestResponse {
    pub ok: bool,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ModelTargetDto {
    pub provider_id: String,
    pub model: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(default, rename_all = "camelCase")]
#[ts(export)]
pub struct ModelRolePolicyDto {
    pub retry_count: u32,
    pub attempt_timeout_secs: u32,
    pub total_timeout_secs: u32,
    pub retry_delay_ms: u32,
    pub fallbacks: Vec<ModelTargetDto>,
    pub vision_model: Option<ModelTargetDto>,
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

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ModelRoleDto {
    pub role: ModelRole,
    pub label: String,
    pub hint: String,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub policy: ModelRolePolicyDto,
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

// ── Channel DTOs ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChannelDto {
    pub id: String,
    pub kind: ChannelKind,
    pub name: String,
    pub status: String,
    pub enabled: bool,
    pub account_label: String,
    pub summary: String,
    pub endpoint_or_token_masked: String,
    pub has_secret: bool,
    pub secondary_label: Option<String>,
    pub secondary_value: Option<String>,
    pub proxy_url: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateChannelRequest {
    pub kind: ChannelKind,
    pub name: String,
    pub enabled: bool,
    pub endpoint_or_token: Option<String>,
    pub secondary_value: Option<String>,
    pub proxy_url: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateChannelRequest {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    pub account_label: Option<String>,
    pub endpoint_or_token: Option<String>,
    pub clear_endpoint: Option<bool>,
    pub secondary_value: Option<String>,
    pub proxy_url: Option<String>,
}

// ── Conversation & Message DTOs ──────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConversationDto {
    pub id: String,
    pub title: String,
    pub channel: ChannelKind,
    pub is_group: bool,
    pub participants: Vec<String>,
    pub last_message_preview: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreateConversationRequest {
    pub title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeleteConversationsRequest {
    pub ids: Vec<String>,
    pub delete_related_memory: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct DeleteConversationsResponse {
    pub deleted_conversations: i32,
    pub deleted_people: i32,
    pub deleted_lore: i32,
    pub deleted_episodes: i32,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConversationDetailFieldDto {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ConversationDetailDto {
    pub id: String,
    pub title: String,
    pub channel: ChannelKind,
    pub channel_name: String,
    pub channel_status: String,
    pub is_group: bool,
    pub external_id: Option<String>,
    pub participants: Vec<String>,
    pub message_count: i32,
    pub created_at: String,
    pub updated_at: String,
    pub related_people_count: i32,
    pub related_lore_count: i32,
    pub related_episodes_count: i32,
    pub channel_fields: Vec<ConversationDetailFieldDto>,
    pub channel_note: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MemoryRefDto {
    pub id: String,
    pub kind: String,
    pub title: String,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ToolCallDto {
    pub id: String,
    pub tool_name: String,
    pub summary: String,
    pub result_snippet: String,
    pub duration_label: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AttachmentDto {
    pub url: String,
    pub mime_type: String,
    pub filename: String,
    pub size_bytes: i32,
}

/// Snapshot of the message being quoted/replied to, stored alongside the reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MessageQuoteDto {
    pub message_id: String,
    pub sender_name: String,
    pub snippet: String,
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

/// Delivery result of an assistant message addressed to an external channel.
/// `None` on `ChatMessageDto` means delivery is not tracked (web conversations, legacy rows).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum DeliveryStatus {
    /// Saved and queued for sending; the attempt has not produced a result yet.
    Pending,
    /// Confirmed delivered (at least the whole message), with or without a platform id.
    Sent,
    /// Some parts were confirmed delivered (e.g. text sent, image failed).
    Partial,
    /// Explicitly not delivered: platform rejection or a local failure before sending.
    Failed,
    /// The attempt was made but its result is unknown (timeout, connection lost mid-send).
    Unknown,
}

impl DeliveryStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            DeliveryStatus::Pending => "pending",
            DeliveryStatus::Sent => "sent",
            DeliveryStatus::Partial => "partial",
            DeliveryStatus::Failed => "failed",
            DeliveryStatus::Unknown => "unknown",
        }
    }

    pub fn from_db(v: &str) -> Option<Self> {
        match v {
            "pending" => Some(DeliveryStatus::Pending),
            "sent" => Some(DeliveryStatus::Sent),
            "partial" => Some(DeliveryStatus::Partial),
            "failed" => Some(DeliveryStatus::Failed),
            "unknown" => Some(DeliveryStatus::Unknown),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChatMessageDto {
    pub id: String,
    pub conversation_id: String,
    pub sender_role: String,
    pub sender_name: String,
    pub content: String,
    pub sent_at: String,
    pub memory_refs: Vec<MemoryRefDto>,
    pub tool_calls: Vec<ToolCallDto>,
    pub attachments: Vec<AttachmentDto>,
    pub reply_to: Option<MessageQuoteDto>,
    /// Platform identity handle of the sender (QQ number, Telegram @username / id, `admin` for web).
    #[serde(default)]
    pub sender_handle: Option<String>,
    /// Delivery result for external-channel assistant messages; `None` when not tracked.
    #[serde(default)]
    pub delivery_status: Option<DeliveryStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MessageMentionDto {
    pub name: String,
    pub handle: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SendMessageRequest {
    pub content: String,
    #[serde(default)]
    pub attachments: Vec<AttachmentDto>,
    #[serde(default)]
    pub reply_to_message_id: Option<String>,
    #[serde(default)]
    pub mentions: Vec<MessageMentionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UploadImageRequest {
    pub filename: String,
    pub mime_type: String,
    pub data_base64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StreamDeltaEvent {
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StreamErrorEvent {
    pub error: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct StreamToolEvent {
    pub tool_name: String,
    pub label: String,
    pub summary: String,
    pub status: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum LiveReplyPhase {
    Thinking,
    Streaming,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LiveReplySnapshotDto {
    pub conversation_id: String,
    pub run_id: String,
    pub phase: LiveReplyPhase,
    pub text: String,
    pub tools: Vec<StreamToolEvent>,
    pub error: Option<String>,
}

// ── Memory DTOs (Phase 2 / M1) ───────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PlatformIdentityDto {
    pub id: String,
    pub channel: ChannelKind,
    pub handle: String,
    pub display_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PersonMemoryDto {
    pub id: String,
    pub person_id: String,
    pub event_date: String,
    pub event_text: String,
    pub source_label: Option<String>,
    pub conversation_id: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct CreatePersonMemoryRequest {
    pub event_date: String,
    pub event_text: String,
    pub source_label: Option<String>,
    pub conversation_id: Option<String>,
}

/// Correcting one timeline entry only rewrites what the user can see and fix:
/// the date and the text. Provenance stays as it was recorded.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdatePersonMemoryRequest {
    pub event_date: String,
    pub event_text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct PersonDto {
    pub id: String,
    pub name: String,
    pub nickname: Option<String>,
    pub relationship: String,
    pub summary: String,
    pub traits: Vec<String>,
    pub identities: Vec<PlatformIdentityDto>,
    pub last_seen_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpsertPersonRequest {
    pub name: String,
    pub nickname: Option<String>,
    pub relationship: String,
    pub summary: String,
    pub traits: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct LinkIdentityRequest {
    pub channel: ChannelKind,
    pub handle: String,
    pub display_name: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MergePeopleRequest {
    pub source_person_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct GroupLoreDto {
    pub id: String,
    pub group_name: String,
    pub channel: ChannelKind,
    pub conversation_id: Option<String>,
    pub source_missing: bool,
    pub phrase: String,
    pub meaning: String,
    pub origin: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpsertGroupLoreRequest {
    pub group_name: String,
    pub channel: ChannelKind,
    pub conversation_id: Option<String>,
    pub phrase: String,
    pub meaning: String,
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum EpisodeStatus {
    Open,
    Stale,
    Resolved,
}

pub const EPISODE_STALE_AFTER_DAYS: i64 = 7;

impl EpisodeStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            EpisodeStatus::Open => "open",
            EpisodeStatus::Stale => "stale",
            EpisodeStatus::Resolved => "resolved",
        }
    }

    pub fn from_db(v: &str) -> Self {
        match v {
            "stale" => EpisodeStatus::Stale,
            "resolved" => EpisodeStatus::Resolved,
            _ => EpisodeStatus::Open,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct EpisodeDto {
    pub id: String,
    pub title: String,
    pub scope_label: String,
    pub channel: ChannelKind,
    pub conversation_id: Option<String>,
    pub source_missing: bool,
    pub status: EpisodeStatus,
    pub summary: String,
    pub updated_at: String,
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

// ── Soul, Group Policy, Tools & Routines DTOs (Phase 3 / M2) ─────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SoulConfigDto {
    pub bot_name: String,
    pub persona: String,
    pub speaking_style: String,
    pub boundaries: String,
    pub quiet_hours_start: Option<String>,
    pub quiet_hours_end: Option<String>,
    pub max_tool_rounds: i32,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateSoulConfigRequest {
    pub bot_name: String,
    pub persona: String,
    pub speaking_style: String,
    pub boundaries: String,
    pub quiet_hours_start: Option<String>,
    pub quiet_hours_end: Option<String>,
    #[serde(default)]
    pub max_tool_rounds: Option<i32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ChatReplyMode {
    MentionOnly,
    Smart,
    Active,
    Muted,
}

impl ChatReplyMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChatReplyMode::MentionOnly => "mention_only",
            ChatReplyMode::Smart => "smart",
            ChatReplyMode::Active => "active",
            ChatReplyMode::Muted => "muted",
        }
    }

    pub fn from_db(v: &str) -> Self {
        match v {
            "smart" => ChatReplyMode::Smart,
            "active" => ChatReplyMode::Active,
            "muted" => ChatReplyMode::Muted,
            _ => ChatReplyMode::MentionOnly,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ChatAccessMode {
    Auto,
    Manual,
}

impl ChatAccessMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChatAccessMode::Auto => "auto",
            ChatAccessMode::Manual => "manual",
        }
    }

    pub fn from_db(v: &str) -> Self {
        match v {
            "manual" => ChatAccessMode::Manual,
            _ => ChatAccessMode::Auto,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ChatListMode {
    Whitelist,
    Blacklist,
}

impl ChatListMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChatListMode::Whitelist => "whitelist",
            ChatListMode::Blacklist => "blacklist",
        }
    }

    pub fn from_db(v: &str) -> Self {
        match v {
            "blacklist" => ChatListMode::Blacklist,
            _ => ChatListMode::Whitelist,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChatAccessEntryDto {
    pub id: String,
    pub list_mode: ChatListMode,
    pub channel: ChannelKind,
    pub external_id: String,
    pub is_group: bool,
    pub label: String,
    pub created_at: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
#[ts(export)]
pub enum ChatReplyLengthPreference {
    Global,
    Concise,
    Detailed,
}

impl ChatReplyLengthPreference {
    pub fn as_str(&self) -> &'static str {
        match self {
            ChatReplyLengthPreference::Global => "global",
            ChatReplyLengthPreference::Concise => "concise",
            ChatReplyLengthPreference::Detailed => "detailed",
        }
    }

    pub fn from_db(v: &str) -> Self {
        match v {
            "concise" => ChatReplyLengthPreference::Concise,
            "detailed" => ChatReplyLengthPreference::Detailed,
            _ => ChatReplyLengthPreference::Global,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChatPolicyDto {
    pub id: String,
    pub conversation_id: Option<String>,
    pub channel: ChannelKind,
    pub external_id: String,
    pub is_group: bool,
    pub title: String,
    pub reply_mode: ChatReplyMode,
    pub cooldown_seconds: i32,
    pub daily_proactive_limit: i32,
    pub quiet_hours_start: Option<String>,
    pub quiet_hours_end: Option<String>,
    pub trigger_keywords: String,
    // Zero inherits the global limit; 4..=80 overrides it.
    pub context_history_limit: i32,
    pub reply_length: ChatReplyLengthPreference,
    pub custom_instruction: String,
    pub allow_tools: bool,
    pub allow_image_gen: bool,
    pub allow_routine_tools: bool,
    pub enable_memory_digest: bool,
    pub allow_cross_chat_memory: bool,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChatPolicyOverviewDto {
    pub access_mode: ChatAccessMode,
    pub manual_list_mode: ChatListMode,
    pub whitelist: Vec<ChatAccessEntryDto>,
    pub blacklist: Vec<ChatAccessEntryDto>,
    pub policies: Vec<ChatPolicyDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateChatAccessConfigRequest {
    pub access_mode: ChatAccessMode,
    pub manual_list_mode: ChatListMode,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct AddChatAccessEntryRequest {
    pub list_mode: ChatListMode,
    pub channel: ChannelKind,
    pub external_id: String,
    pub is_group: bool,
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateChatPolicyRequest {
    pub channel: ChannelKind,
    pub external_id: String,
    pub is_group: bool,
    pub reply_mode: ChatReplyMode,
    pub cooldown_seconds: i32,
    pub daily_proactive_limit: i32,
    pub quiet_hours_start: Option<String>,
    pub quiet_hours_end: Option<String>,
    #[serde(default)]
    pub trigger_keywords: Option<String>,
    // None preserves the saved limit; Some(0) restores inheritance.
    #[serde(default)]
    pub context_history_limit: Option<i32>,
    #[serde(default)]
    pub reply_length: Option<ChatReplyLengthPreference>,
    #[serde(default)]
    pub custom_instruction: Option<String>,
    #[serde(default)]
    pub allow_tools: Option<bool>,
    #[serde(default)]
    pub allow_image_gen: Option<bool>,
    #[serde(default)]
    pub allow_routine_tools: Option<bool>,
    #[serde(default)]
    pub enable_memory_digest: Option<bool>,
    #[serde(default)]
    pub allow_cross_chat_memory: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum MemoryDigestTimerUnit {
    Hours,
    Days,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct MemoryDigestConfigDto {
    pub message_trigger_enabled: bool,
    pub message_trigger_count: i32,
    #[serde(default = "default_context_enabled")]
    pub context_enabled: bool,
    #[serde(default = "default_context_limit_mode")]
    pub context_limit_mode: String,
    #[serde(default = "default_context_message_count")]
    pub context_message_count: i32,
    #[serde(default = "default_context_token_limit")]
    pub context_token_limit: i32,
    pub timer_trigger_enabled: bool,
    pub timer_interval_value: i32,
    pub timer_interval_unit: MemoryDigestTimerUnit,
    pub timer_daily_time: String,
    pub timer_dedup_hours: i32,
    pub extract_people: bool,
    pub extract_lore: bool,
    pub extract_episodes: bool,
    pub max_messages_per_digest: i32,
}

fn default_context_enabled() -> bool {
    true
}

fn default_context_limit_mode() -> String {
    "messages".to_string()
}

fn default_context_message_count() -> i32 {
    24
}

fn default_context_token_limit() -> i32 {
    8
}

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

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct TriggerMemoryDigestResponse {
    pub queued: i32,
    pub message: String,
}

/// Manual backfill over a chosen conversation and time window. Re-digests matching
/// messages in place using the same dedupe rules as normal digestion; the production
/// digest cursor is never moved. `from` is the inclusive RFC3339 lower bound; `to` is
/// the optional inclusive upper bound (defaults to the latest message).
///
/// Field-level doc comments are intentionally avoided: ts-rs turns them into JSDoc lines
/// that carry trailing whitespace into the generated TypeScript file.
#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BackfillMemoryDigestRequest {
    pub conversation_id: String,
    pub from: String,
    pub to: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct BackfillMemoryDigestResponse {
    pub conversation_id: String,
    pub messages_scanned: i32,
    pub batches: i32,
    pub model_calls: i32,
    pub people_updated: i32,
    pub lore_updated: i32,
    pub episodes_updated: i32,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum ToolConfigKind {
    Toggle,
    Number,
    Select,
    Text,
    Secret,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ToolConfigOptionDto {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ToolConfigFieldDto {
    pub key: String,
    pub label: String,
    pub help: String,
    pub kind: ToolConfigKind,
    pub value: String,
    pub default_value: String,
    pub is_set: bool,
    pub options: Vec<ToolConfigOptionDto>,
    pub min: Option<i32>,
    pub max: Option<i32>,
    pub unit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ToolSettingDto {
    pub name: String,
    pub label: String,
    pub description: String,
    pub enabled: bool,
    pub available: bool,
    pub hint: Option<String>,
    pub config: Vec<ToolConfigFieldDto>,
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateToolSettingRequest {
    #[serde(default)]
    #[ts(optional)]
    pub enabled: Option<bool>,
    #[serde(default)]
    #[ts(optional)]
    pub config: Option<std::collections::BTreeMap<String, Option<String>>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "lowercase")]
#[ts(export)]
pub enum RoutineScheduleKind {
    Once,
    Daily,
    Weekly,
    Interval,
}

impl RoutineScheduleKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            RoutineScheduleKind::Once => "once",
            RoutineScheduleKind::Daily => "daily",
            RoutineScheduleKind::Weekly => "weekly",
            RoutineScheduleKind::Interval => "interval",
        }
    }

    pub fn from_db(v: &str) -> Self {
        match v {
            "once" => RoutineScheduleKind::Once,
            "weekly" => RoutineScheduleKind::Weekly,
            "interval" => RoutineScheduleKind::Interval,
            _ => RoutineScheduleKind::Daily,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RoutineDto {
    pub id: String,
    pub name: String,
    pub conversation_id: String,
    pub conversation_title: String,
    pub channel: ChannelKind,
    pub schedule_kind: RoutineScheduleKind,
    pub schedule_spec: String,
    pub schedule_label: String,
    pub prompt: String,
    pub enabled: bool,
    pub last_run_at: Option<String>,
    pub next_run_at: Option<String>,
    pub last_status: String,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpsertRoutineRequest {
    pub name: String,
    pub conversation_id: String,
    pub schedule_kind: RoutineScheduleKind,
    pub schedule_spec: String,
    pub prompt: String,
    pub enabled: Option<bool>,
}

// ── System DTOs (Phase 4 / M3) ───────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChannelStatusSummaryDto {
    pub kind: ChannelKind,
    pub name: String,
    pub enabled: bool,
    pub status: String,
    pub account_label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SystemLogEntryDto {
    pub timestamp: String,
    pub level: String,
    pub target: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct SystemStatusDto {
    pub version: String,
    pub uptime_label: String,
    pub started_at: String,
    pub db_size_label: String,
    pub media_count: i32,
    pub conversations_count: i32,
    pub messages_count: i32,
    pub people_count: i32,
    pub lore_count: i32,
    pub episodes_count: i32,
    pub routines_count: i32,
    pub channels: Vec<ChannelStatusSummaryDto>,
    pub recent_logs: Vec<SystemLogEntryDto>,
}

#[derive(Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestorePreviewDto {
    pub id: String,
    pub with_media: bool,
    pub conversations_count: i32,
    pub messages_count: i32,
    pub people_count: i32,
    pub lore_count: i32,
    pub episodes_count: i32,
    pub routines_count: i32,
    pub media_count: i32,
    pub missing_media_count: i32,
}

#[derive(Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export)]
pub struct RestoreConfirmRequest {
    pub id: String,
    pub current_password: String,
}

#[derive(Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[ts(export)]
pub struct RestoreCancelRequest {
    pub id: String,
}

#[derive(Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct RestoreStatusDto {
    pub pending_id: Option<String>,
    pub last_backup: Option<String>,
    pub restore_error: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateCheckDto {
    pub current_version: String,
    pub latest_version: String,
    pub has_update: bool,
    pub release_url: String,
    pub published_at: Option<String>,
    pub notes: String,
    pub asset_name: Option<String>,
    pub can_auto_update: bool,
    pub auto_update_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export)]
pub struct UpdateApplyResponse {
    pub updated_to: String,
    pub restarted: bool,
    pub message: String,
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

    #[test]
    fn export_typescript_bindings() {
        ChannelKind::export().unwrap();
        ProviderProtocol::export().unwrap();
        ModelCategory::export().unwrap();
        InputModality::export().unwrap();
        OutputModality::export().unwrap();
        ReasoningEffort::export().unwrap();
        ReasoningRequestFormat::export().unwrap();
        ModelConfigDto::export().unwrap();
        FetchProviderModelsRequest::export().unwrap();
        FetchProviderModelsResponse::export().unwrap();
        MatchModelRequest::export().unwrap();
        ModelRole::export().unwrap();
        AuthStatusDto::export().unwrap();
        LoginRequest::export().unwrap();
        ProviderDto::export().unwrap();
        UpsertProviderRequest::export().unwrap();
        ProviderTestResponse::export().unwrap();
        ModelTargetDto::export().unwrap();
        ModelRolePolicyDto::export().unwrap();
        ModelRoleDto::export().unwrap();
        UpdateModelRoleRequest::export().unwrap();
        ChannelDto::export().unwrap();
        CreateChannelRequest::export().unwrap();
        UpdateChannelRequest::export().unwrap();
        ConversationDto::export().unwrap();
        CreateConversationRequest::export().unwrap();
        DeleteConversationsRequest::export().unwrap();
        DeleteConversationsResponse::export().unwrap();
        ConversationDetailFieldDto::export().unwrap();
        ConversationDetailDto::export().unwrap();
        MemoryRefDto::export().unwrap();
        ToolCallDto::export().unwrap();
        AttachmentDto::export().unwrap();
        MessageQuoteDto::export().unwrap();
        ChatMessageDto::export().unwrap();
        SendMessageRequest::export().unwrap();
        UploadImageRequest::export().unwrap();
        StreamDeltaEvent::export().unwrap();
        StreamErrorEvent::export().unwrap();
        PlatformIdentityDto::export().unwrap();
        PersonDto::export().unwrap();
        PersonMemoryDto::export().unwrap();
        CreatePersonMemoryRequest::export().unwrap();
        UpdatePersonMemoryRequest::export().unwrap();
        UpsertPersonRequest::export().unwrap();
        LinkIdentityRequest::export().unwrap();
        MergePeopleRequest::export().unwrap();
        GroupLoreDto::export().unwrap();
        UpsertGroupLoreRequest::export().unwrap();
        EpisodeStatus::export().unwrap();
        EpisodeDto::export().unwrap();
        UpsertEpisodeRequest::export().unwrap();
        StreamToolEvent::export().unwrap();
        LiveReplyPhase::export().unwrap();
        LiveReplySnapshotDto::export().unwrap();
        SoulConfigDto::export().unwrap();
        UpdateSoulConfigRequest::export().unwrap();
        DeliveryStatus::export().unwrap();
        ChatReplyMode::export().unwrap();
        ChatReplyLengthPreference::export().unwrap();
        ChatAccessMode::export().unwrap();
        ChatListMode::export().unwrap();
        ChatAccessEntryDto::export().unwrap();
        ChatPolicyDto::export().unwrap();
        ChatPolicyOverviewDto::export().unwrap();
        UpdateChatAccessConfigRequest::export().unwrap();
        AddChatAccessEntryRequest::export().unwrap();
        UpdateChatPolicyRequest::export().unwrap();
        MemoryDigestTimerUnit::export().unwrap();
        MemoryDigestConfigDto::export().unwrap();
        TriggerMemoryDigestResponse::export().unwrap();
        BackfillMemoryDigestRequest::export().unwrap();
        BackfillMemoryDigestResponse::export().unwrap();
        ToolSettingDto::export().unwrap();
        UpdateToolSettingRequest::export().unwrap();
        RoutineScheduleKind::export().unwrap();
        RoutineDto::export().unwrap();
        UpsertRoutineRequest::export().unwrap();
        ChannelStatusSummaryDto::export().unwrap();
        SystemLogEntryDto::export().unwrap();
        SystemStatusDto::export().unwrap();
        RestorePreviewDto::export().unwrap();
        RestoreCancelRequest::export().unwrap();
        RestoreConfirmRequest::export().unwrap();
        RestoreStatusDto::export().unwrap();
        ChangePasswordRequest::export().unwrap();
        UpdateCheckDto::export().unwrap();
        UpdateApplyResponse::export().unwrap();
    }
}
