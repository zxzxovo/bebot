pub mod channel;
pub mod live;
pub mod llm;
pub mod media;
pub mod memory;
pub mod policy;
pub mod routine;
pub mod tool;

use std::collections::{HashMap, HashSet};
use std::pin::Pin;
use std::sync::Arc;

use async_stream::stream;
use chrono::Local;
use futures_util::{Stream, StreamExt};

use crate::core::channel::{InboundMessage, OutboundMention, OutboundPart, split_mentions};
use crate::core::live::{
    LiveDirectiveFilter, LiveReplyGuard, LiveReplyHub, StreamLeakFilter, strip_leaked_tool_markup,
};
use crate::core::llm::{ChatTurn, LlmGateway, LlmRequest, LlmStreamEvent, LlmToolCall};
use crate::core::media::{ImageBudget, MediaStore, role_uses_images};
use crate::core::memory::{
    MemoryDigestCoordinator, MemoryScope, RetrievedMemory, retrieve_hot_context,
};
use crate::core::policy::{
    ChatReplyDecision, ChatReplyInput, SMART_GATE_HISTORY_LIMIT, current_local_time,
    evaluate_chat_reply, run_smart_gate,
};
use crate::core::tool::{ToolContext, ToolInvocationSource, ToolRegistry, truncate_chars};
use crate::db::soul::{
    CONTEXT_HISTORY_LIMIT_INHERIT, CONTEXT_HISTORY_LIMIT_MAX, RoutineRecord, TOOL_GENERATE_IMAGE,
    normalize_context_history_limit, normalize_max_tool_rounds,
};
use crate::db::{ConversationRecord, Db};
use crate::error::{AppError, AppResult};
use crate::types::{
    AttachmentDto, ChannelKind, ChatMessageDto, ChatPolicyDto, ChatReplyLengthPreference,
    MemoryRefDto, MessageQuoteDto, ModelRole, SoulConfigDto, StreamToolEvent, ToolCallDto,
    quote_snippet,
};

#[cfg(test)]
const MAX_TOOL_ROUNDS: usize = crate::db::soul::DEFAULT_MAX_TOOL_ROUNDS as usize;
const IMAGE_TOKEN_ESTIMATE: usize = 800;
const LEAKED_TOOL_MARKUP_RECOVERY_PROMPT: &str =
    "请不要输出任何工具调用标记或内部标签，直接基于已有信息用自然语言回复；如果查询失败请如实说明。";
const LEAKED_TOOL_MARKUP_FALLBACK: &str = "刚才调用工具查询时出了点小状况，稍后再试一次吧。";
const MAX_PROMPT_MENTION_PARTICIPANTS: usize = 20;

#[derive(Debug, Default)]
pub(crate) struct ConversationMentions {
    pub prompt_labels: Vec<String>,
    pub outbound_candidates: Vec<OutboundMention>,
}

/// Strip an optional leading `[[reply]]` or `[[plain]]` directive emitted by the model on
/// external channels. Returns `(explicit_quote_choice, cleaned_content)`.
fn parse_reply_mode_directive(raw: &str) -> (Option<bool>, String) {
    let trimmed = raw.trim();
    for (tag, quote) in [("[[reply]]", true), ("[[plain]]", false)] {
        if let Some(prefix) = trimmed.get(..tag.len())
            && prefix.eq_ignore_ascii_case(tag)
        {
            let rest = trimmed[tag.len()..].trim_start();
            return (Some(quote), rest.to_string());
        }
    }
    (None, trimmed.to_string())
}

fn clean_mention_alias(raw: &str) -> Option<String> {
    let stripped = raw.trim().trim_start_matches('@').trim();
    if stripped.is_empty() {
        None
    } else {
        Some(stripped.to_string())
    }
}

fn normalize_handle_key(channel: ChannelKind, handle: &str) -> String {
    let trimmed = handle.trim();
    match channel {
        ChannelKind::Telegram => trimmed.trim_start_matches('@').to_ascii_lowercase(),
        ChannelKind::Qq | ChannelKind::Web => trimmed.to_string(),
    }
}

/// Resolve all unambiguous `@alias -> platform handle` mappings for participants who have actually
/// appeared in `conv` on `conv.channel`, plus a compact list of mentionable member names for the
/// system prompt.
pub(crate) fn resolve_conversation_mentions(
    db: &Db,
    conv: &ConversationRecord,
    extra_sender: Option<(&str, &str)>,
) -> AppResult<ConversationMentions> {
    if conv.channel == ChannelKind::Web {
        return Ok(ConversationMentions::default());
    }

    use std::sync::atomic::Ordering;
    let m_ver = db.versions.messages.load(Ordering::Acquire);
    let p_ver = db.versions.people.load(Ordering::Acquire);
    let extra_key = extra_sender
        .filter(|(_, h)| !h.trim().is_empty())
        .map(|(n, h)| (n.to_string(), h.to_string()));
    let cache_key = (conv.id.clone(), extra_key);
    if let Ok(guard) = db.cache.read()
        && guard.mentions.0 == m_ver
        && guard.mentions.1 == p_ver
        && let Some(hit) = guard.mentions.2.get(&cache_key)
    {
        return Ok(ConversationMentions {
            prompt_labels: hit.prompt_labels.clone(),
            outbound_candidates: hit.outbound_candidates.clone(),
        });
    }
    let cached_senders = db.cached_conversation_sender_identities(&conv.id)?;

    struct Participant {
        owner_key: String,
        handle: String,
        preferred_labels: Vec<String>,
        aliases: Vec<String>,
    }

    let people_idx = db.people_index()?;

    let mut participants: Vec<Participant> = Vec::new();
    let mut owner_index: HashMap<String, usize> = HashMap::new();

    let extra_iter = extra_sender
        .into_iter()
        .filter(|(_, h)| !h.trim().is_empty())
        .map(|(n, h)| (n, h));
    let all_pairs = extra_iter.chain(
        cached_senders
            .iter()
            .map(|(n, h)| (n.as_str(), h.as_str())),
    );

    for (sender_name, raw_handle) in all_pairs {
        let handle = raw_handle.trim();
        if handle.is_empty() {
            continue;
        }
        let handle_key = normalize_handle_key(conv.channel, handle);
        if handle_key.is_empty() {
            continue;
        }
        let person = people_idx
            .find_unique_by_identity(conv.channel, handle)
            .map_err(|msg| AppError::BadRequest(msg.into()))?;

        let owner_key = match person {
            Some(p) => format!("p:{}", p.id),
            None => format!("h:{handle_key}"),
        };

        let idx = if let Some(&existing) = owner_index.get(&owner_key) {
            existing
        } else {
            let idx = participants.len();
            owner_index.insert(owner_key.clone(), idx);
            participants.push(Participant {
                owner_key,
                handle: handle.to_string(),
                preferred_labels: Vec::new(),
                aliases: Vec::new(),
            });
            idx
        };

        let entry = &mut participants[idx];
        let push_unique = |list: &mut Vec<String>, candidate: Option<String>| {
            if let Some(alias) = candidate
                && !list.iter().any(|existing| existing.eq_ignore_ascii_case(&alias))
            {
                list.push(alias);
            }
        };

        if let Some(p) = person {
            push_unique(&mut entry.preferred_labels, clean_mention_alias(&p.name));
            push_unique(&mut entry.aliases, clean_mention_alias(&p.name));
            if let Some(nick) = p.nickname.as_deref() {
                push_unique(&mut entry.aliases, clean_mention_alias(nick));
            }
            for ident in &p.identities {
                if ident.channel == conv.channel
                    && normalize_handle_key(conv.channel, &ident.handle) == handle_key
                {
                    push_unique(
                        &mut entry.preferred_labels,
                        clean_mention_alias(&ident.display_name),
                    );
                    push_unique(&mut entry.aliases, clean_mention_alias(&ident.display_name));
                }
            }
        }

        push_unique(&mut entry.preferred_labels, clean_mention_alias(sender_name));
        push_unique(&mut entry.aliases, clean_mention_alias(sender_name));

        match conv.channel {
            ChannelKind::Telegram => {
                if handle.starts_with('@')
                    && let Some(username) = clean_mention_alias(handle)
                {
                    push_unique(&mut entry.preferred_labels, Some(username.clone()));
                    push_unique(&mut entry.aliases, Some(username));
                }
            }
            ChannelKind::Qq => {
                if handle.chars().all(|c| c.is_ascii_digit()) {
                    push_unique(&mut entry.aliases, Some(handle.to_string()));
                }
            }
            ChannelKind::Web => {}
        }

        if let Some(p) = person
            && let Some(nick) = p.nickname.as_deref()
        {
            push_unique(&mut entry.preferred_labels, clean_mention_alias(nick));
        }
    }

    let mut alias_owners: HashMap<String, HashSet<String>> = HashMap::new();
    for p in &participants {
        for alias in &p.aliases {
            alias_owners
                .entry(alias.to_lowercase())
                .or_default()
                .insert(p.owner_key.clone());
        }
    }

    let is_unambiguous = |alias: &str| {
        alias_owners
            .get(&alias.to_lowercase())
            .is_some_and(|owners| owners.len() == 1)
    };

    let mut outbound_candidates = Vec::new();
    let mut seen_aliases = HashSet::new();
    let mut prompt_labels = Vec::new();

    for p in &participants {
        if prompt_labels.len() < MAX_PROMPT_MENTION_PARTICIPANTS
            && let Some(label) = p
                .preferred_labels
                .iter()
                .find(|alias| is_unambiguous(alias))
        {
            prompt_labels.push(label.clone());
        }
        for alias in &p.aliases {
            let key = alias.to_lowercase();
            if is_unambiguous(alias) && seen_aliases.insert(key) {
                outbound_candidates.push(OutboundMention {
                    name: alias.clone(),
                    handle: p.handle.clone(),
                });
            }
        }
    }

    if let Ok(mut guard) = db.cache.write()
        && db.versions.messages.load(Ordering::Acquire) == m_ver
        && db.versions.people.load(Ordering::Acquire) == p_ver
    {
        if guard.mentions.0 != m_ver || guard.mentions.1 != p_ver {
            guard.mentions.2.clear();
            guard.mentions.0 = m_ver;
            guard.mentions.1 = p_ver;
        }
        guard.mentions.2.insert(
            cache_key,
            Arc::new(crate::db::cache::CachedMentionsData {
                prompt_labels: prompt_labels.clone(),
                outbound_candidates: outbound_candidates.clone(),
            }),
        );
    }

    Ok(ConversationMentions {
        prompt_labels,
        outbound_candidates,
    })
}

/// Filter `candidates` down to the mentions that actually appear in `content`.
pub(crate) fn extract_matched_mentions(
    content: &str,
    candidates: &[OutboundMention],
) -> Vec<OutboundMention> {
    if candidates.is_empty() || !content.contains('@') {
        return Vec::new();
    }
    let mut seen = HashSet::new();
    let mut matched = Vec::new();
    for part in split_mentions(content, candidates) {
        if let OutboundPart::Mention(m) = part {
            let key = (m.name.to_lowercase(), m.handle.clone());
            if seen.insert(key) {
                matched.push(m);
            }
        }
    }
    matched
}

fn estimate_tokens(text: &str) -> usize {
    let chars = text.chars().count();
    (chars / 2).max(1)
}

fn estimate_message_tokens(message: &ChatMessageDto) -> usize {
    estimate_tokens(&message.content) + message.attachments.len() * IMAGE_TOKEN_ESTIMATE
}

fn trim_history_by_tokens(history: Vec<ChatMessageDto>, token_limit: usize) -> Vec<ChatMessageDto> {
    let mut kept = Vec::new();
    let mut used = 0usize;
    for message in history.into_iter().rev() {
        let cost = estimate_message_tokens(&message);
        if !kept.is_empty() && used + cost > token_limit {
            break;
        }
        used += cost;
        kept.push(message);
    }
    kept.reverse();
    kept
}

fn append_image_placeholder(text: &mut String) {
    let trimmed_len = text.trim_end().len();
    text.truncate(trimmed_len);
    if text.is_empty() {
        text.push_str("[图片]");
    } else {
        text.push_str(" [图片]");
    }
}

/// Convert stored conversation history into LLM turns. Vision-capable chat models receive
/// image attachments as multimodal parts; text-only models (or unreadable files) get a
/// `[图片]` text placeholder instead.
fn build_history_turns(
    history: Vec<ChatMessageDto>,
    is_group: bool,
    supports_images: bool,
    media: &MediaStore,
) -> Vec<ChatTurn> {
    // Spend the shared budget on the current turn first, then the most recent history.
    let mut budget = ImageBudget::new(supports_images);
    let mut turns: Vec<_> = history
        .into_iter()
        .rev()
        .map(|message| {
            let mut text = String::new();
            if is_group && message.sender_role == "user" {
                text.push_str(&format!("[{}]: ", message.sender_name));
            }
            if let Some(quote) = &message.reply_to {
                text.push_str(&format!(
                    "（引用 {} 的消息：{}）\n",
                    quote.sender_name, quote.snippet
                ));
            }
            text.push_str(&message.content);
            let mut images = Vec::new();
            for attachment in &message.attachments {
                match budget.load(media, attachment) {
                    Some(image) => images.push(image),
                    None => append_image_placeholder(&mut text),
                }
            }
            ChatTurn::with_images(message.sender_role, text, images)
        })
        .collect();
    turns.reverse();
    turns
}

/// A turn request plus everything the tool loop needs to keep working after a failure.
struct PreparedTurn {
    req: LlmRequest,
    /// System prompt for the forced final round, when no tools are offered any more.
    answer_only_prompt: String,
    retrieved: RetrievedMemory,
    soul: SoulConfigDto,
}

/// Where an interrupted reply (tools already executed, later generation failed) is stored.
struct ReplySink<'a> {
    conversation_id: &'a str,
    bot_name: &'a str,
    memory_refs: &'a [MemoryRefDto],
}

fn append_round_text(final_text: &mut String, round_text: &str) {
    if !final_text.is_empty() && !round_text.is_empty() {
        final_text.push('\n');
    }
    final_text.push_str(round_text);
}

fn merge_partial_text(final_text: &str, round_text: &str) -> String {
    let mut out = final_text.to_string();
    append_round_text(&mut out, round_text);
    out
}

/// The final allowed round answers only: no tools, and a system prompt that no longer
/// claims any tool is available.
fn enter_answer_only_round(req: &mut LlmRequest, answer_only_prompt: &str) {
    req.tools.clear();
    req.system_prompt = answer_only_prompt.to_string();
}

/// Prepare one tool round on `req` and report whether it is the last allowed one, which
/// answers only and never executes a tool call.
fn enter_tool_round(
    round: usize,
    max_tool_rounds: usize,
    req: &mut LlmRequest,
    answer_only_prompt: &str,
) -> bool {
    let final_round = round == max_tool_rounds;
    if final_round {
        enter_answer_only_round(req, answer_only_prompt);
    }
    final_round
}

/// Bookkeeping both tool loops keep across rounds: the assistant text accumulated so far, the
/// executed tool calls that get persisted with the reply, and the media those tools produced.
#[derive(Default)]
struct ToolLoopState {
    final_text: String,
    recorded_tools: Vec<ToolCallDto>,
    media_paths: Vec<String>,
}

impl ToolLoopState {
    /// Append one round's assistant text, trimmed and separated from earlier rounds by a
    /// newline. An empty (or blank) round adds nothing.
    fn append_trimmed_text(&mut self, round_text: &str) {
        append_round_text(&mut self.final_text, round_text.trim());
    }

    /// Keep the assistant turn that asked for tools so the next round can answer it.
    fn push_assistant_tool_turn(
        &mut self,
        req: &mut LlmRequest,
        round_text: String,
        calls: &[LlmToolCall],
    ) {
        req.messages
            .push(ChatTurn::assistant_tool_calls(round_text, calls.to_vec()));
    }

    /// Keep one executed tool call for the persisted reply and answer the call in the
    /// in-flight request.
    fn record_tool_result(
        &mut self,
        req: &mut LlmRequest,
        call_id: String,
        result_json: &serde_json::Value,
        dto: ToolCallDto,
    ) {
        self.recorded_tools.push(dto);
        req.messages
            .push(ChatTurn::tool_result(call_id, result_json.to_string()));
    }
}

#[derive(Debug, Clone)]
pub struct InboundReply {
    pub message_id: String,
    pub content: String,
    pub media_paths: Vec<String>,
    /// Whether the channel adapter should quote/reply to the triggering platform message.
    pub reply_to_original: bool,
    /// Unambiguous `@alias -> platform handle` entries actually used in `content`.
    pub mentions: Vec<OutboundMention>,
}

fn message_quote_of(message: &ChatMessageDto) -> MessageQuoteDto {
    MessageQuoteDto {
        message_id: message.id.clone(),
        sender_name: message.sender_name.clone(),
        snippet: quote_snippet(&message.content, !message.attachments.is_empty()),
    }
}

#[derive(Debug, Clone)]
pub enum BrainStreamEvent {
    UserMessage(ChatMessageDto),
    ToolStatus(StreamToolEvent),
    Delta(String),
    Done { message: ChatMessageDto },
    Error(String),
}

pub type BrainEventStream = Pin<Box<dyn Stream<Item = BrainStreamEvent> + Send>>;

#[derive(Clone)]
pub struct Brain {
    db: Db,
    llm: Arc<dyn LlmGateway>,
    tools: ToolRegistry,
    media: MediaStore,
    digest: MemoryDigestCoordinator,
    live: LiveReplyHub,
}

impl Brain {
    pub fn new(db: Db, llm: Arc<dyn LlmGateway>, tools: ToolRegistry, media: MediaStore) -> Self {
        let digest = MemoryDigestCoordinator::new(db.clone(), llm.clone(), media.clone());
        Self {
            db,
            llm,
            tools,
            media,
            digest,
            live: LiveReplyHub::new(),
        }
    }

    pub fn live(&self) -> &LiveReplyHub {
        &self.live
    }

    pub fn llm(&self) -> &Arc<dyn LlmGateway> {
        &self.llm
    }

    pub fn media(&self) -> &MediaStore {
        &self.media
    }

    pub fn digest(&self) -> &MemoryDigestCoordinator {
        &self.digest
    }

    pub fn tools(&self) -> &ToolRegistry {
        &self.tools
    }

    /// Whether the image tool's `reply_to_original` default is on. Only image-carrying replies
    /// consult this; text-only replies keep their channel's existing quote behavior.
    fn image_reply_quotes_original(&self) -> bool {
        self.tools
            .tool_config(&self.db, TOOL_GENERATE_IMAGE)
            .bool("reply_to_original")
            .unwrap_or(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn compose_system_prompt(
        &self,
        soul: &SoulConfigDto,
        conv: &ConversationRecord,
        policy: Option<&ChatPolicyDto>,
        retrieved: &RetrievedMemory,
        has_tools: bool,
        tools_exhausted: bool,
        has_images: bool,
        has_quotes: bool,
        mentionable_labels: &[String],
        allow_reply_mode_directive: bool,
    ) -> String {
        let now_local = Local::now().format("%Y-%m-%d %H:%M (%A)").to_string();
        let mut prompt = String::new();
        prompt.push_str(&format!("你的名字是「{}」。\n", soul.bot_name));
        prompt.push_str(&soul.persona);
        prompt.push('\n');
        if !soul.speaking_style.trim().is_empty() {
            prompt.push_str("表达风格：");
            prompt.push_str(soul.speaking_style.trim());
            prompt.push('\n');
        }
        if !soul.boundaries.trim().is_empty() {
            prompt.push_str("行为边界：");
            prompt.push_str(soul.boundaries.trim());
            prompt.push('\n');
        }
        prompt.push_str(&format!("当前本地时间：{now_local}。\n"));
        if conv.is_group {
            prompt.push_str(&format!(
                "当前处于群聊「{}」，消息前缀 [人名] 表示发言者，请自然贴合群聊语境。\n",
                conv.title
            ));
        }
        if let Some(p) = policy {
            match p.reply_length {
                ChatReplyLengthPreference::Concise => {
                    prompt.push_str("本会话回复偏好：尽量简短利落，通常控制在 1~3 句以内。\n");
                }
                ChatReplyLengthPreference::Detailed => {
                    prompt.push_str("本会话回复偏好：可以展开说明细节，给出更充分完整的回答。\n");
                }
                ChatReplyLengthPreference::Global => {}
            }
            if !p.custom_instruction.trim().is_empty() {
                prompt.push_str("当前会话专属要求：");
                prompt.push_str(p.custom_instruction.trim());
                prompt.push('\n');
            }
        }
        if has_tools {
            prompt.push_str(
                "你配备了实用工具（联网搜索、网页浏览、生图、记忆读写、定时任务）。需要时直接自然调用，不要向用户暴露内部参数名；如果调用了生图工具，回复中请原样保留返回的 Markdown 图片链接；同一工具连续失败时不要反复重试相同请求，请换关键词或如实说明。\n",
            );
        } else if tools_exhausted {
            prompt.push_str(
                "工具调用次数已用完，本轮严禁再调用任何工具或输出任何工具调用标记（如 DSML、tool_call 标签等），请直接基于已有信息用自然语言回复；如果查询失败请如实简短说明。\n",
            );
        }
        if has_images {
            prompt.push_str(
                "对话中包含图片，请直接结合图片内容理解和回应，不要复述「你发了张图片」这类废话。\n",
            );
        }
        if has_quotes {
            prompt.push_str(
                "消息中的「（引用 某人 的消息：…）」表示对方在回复那条历史消息，请结合被引用的内容理解；消息里的 @名字 是在提及某人。\n",
            );
        }
        if conv.channel != ChannelKind::Web {
            if allow_reply_mode_directive {
                if conv.is_group {
                    prompt.push_str(
                        "发送方式说明（系统会自动处理，不要向用户解释这些规则）：\n\
                         - 若要引用回复当前触发消息，请在回复最开头加 `[[reply]]`；若直接普通发送（不引用），请在最开头加 `[[plain]]`。被明确 @ 或回复时通常用 `[[reply]]`，顺嘴接话或自然延续话题时优先用 `[[plain]]`。\n\
                         - 需要真实 @ 本群成员时，写 `@成员名`（系统会转为平台原生 @）；已经引用回复对方时通常不必再重复 @ 对方。不要 @ 不在本群的人，未在本群出现过的记忆人物直接叫名字即可。\n",
                    );
                } else {
                    prompt.push_str(
                        "发送方式说明（系统会自动处理，不要向用户解释这些规则）：\n\
                         - 私聊默认直接普通发送（可加 `[[plain]]` 或省略）；只有需要明确引用回复当前这条消息时，在回复最开头加 `[[reply]]`。私聊通常不必 @ 对方。\n",
                    );
                }
            }
            if conv.is_group && !mentionable_labels.is_empty() {
                prompt.push_str("本群可直接 @ 的成员：");
                prompt.push_str(&mentionable_labels.join("、"));
                prompt.push('\n');
            }
        }
        if !retrieved.prompt_block.is_empty() {
            prompt.push_str(&retrieved.prompt_block);
        }
        prompt
    }

    /// History slice that goes in front of the current message.
    ///
    /// `context_enabled` decides whether any history is sent at all; the current message is
    /// appended separately and is never counted against any limit. A conversation setting of
    /// `0` follows the global 消息上下文控制 setting as it is. A setting of `4..=80` replaces
    /// it: in count mode that number is the whole window, in token mode it caps the candidate
    /// window the token budget then trims. A conversation with no stored value therefore gets
    /// exactly what the global setting promises, and one that pins `24` keeps its `24` even
    /// when the global count is `8`.
    fn build_history_slice(
        &self,
        conv: &ConversationRecord,
        policy: Option<&ChatPolicyDto>,
        current: &ChatMessageDto,
    ) -> AppResult<Vec<ChatMessageDto>> {
        let digest_cfg = self.db.get_memory_digest_config()?;
        if !digest_cfg.context_enabled {
            return Ok(Vec::new());
        }
        let override_limit = policy
            .map(|p| normalize_context_history_limit(p.context_history_limit))
            .filter(|limit| *limit != CONTEXT_HISTORY_LIMIT_INHERIT)
            .map(|limit| limit as usize);
        // Token mode has no count to bound the read, so it draws at most the largest window a
        // conversation could ask for; an unbounded read would pull the whole transcript in.
        let candidate_limit =
            override_limit.unwrap_or(CONTEXT_HISTORY_LIMIT_MAX as usize);
        // Failed attempts remain in the transcript but do not consume the model's history budget.
        let capped = self
            .db
            .list_context_before(&conv.id, &current.id, candidate_limit)?;
        if digest_cfg.context_limit_mode == "tokens" {
            return Ok(trim_history_by_tokens(
                capped,
                digest_cfg.context_token_limit.max(1) as usize * 1000,
            ));
        }
        let global_count = digest_cfg.context_message_count.clamp(1, 200) as usize;
        let effective = override_limit.unwrap_or(global_count);
        let skip = capped.len().saturating_sub(effective);
        Ok(capped.into_iter().skip(skip).collect())
    }

    fn build_request_with_memory(
        &self,
        conv: &ConversationRecord,
        policy: Option<&ChatPolicyDto>,
        speaker_name: &str,
        speaker_handle: Option<&str>,
        current: &ChatMessageDto,
    ) -> AppResult<PreparedTurn> {
        let mut history = self.build_history_slice(conv, policy, current)?;
        let soul = self.db.get_soul_config()?;

        let recent_text: String = history
            .iter()
            .map(|m| m.content.as_str())
            .chain(std::iter::once(current.content.as_str()))
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .take(3)
            .collect::<Vec<_>>()
            .join("\n");

        let scope = MemoryScope::from_policy(&self.db, conv, policy)?;
        let retrieved = retrieve_hot_context(
            &self.db,
            conv,
            speaker_name,
            speaker_handle,
            &recent_text,
            &scope,
        )?;

        let mut tool_specs = self.tools.enabled_specs(&self.db);
        if let Some(p) = policy {
            if !p.allow_tools {
                tool_specs.clear();
            } else {
                if !p.allow_image_gen {
                    tool_specs.retain(|t| t.name != "generate_image");
                }
                if !p.allow_routine_tools {
                    tool_specs.retain(|t| {
                        !matches!(
                            t.name.as_str(),
                            "create_routine" | "list_routines" | "delete_routine"
                        )
                    });
                }
            }
        }

        let has_quotes = history.iter().any(|m| m.reply_to.is_some()) || current.reply_to.is_some();
        history.push(current.clone());
        let supports_images = history.iter().any(|m| !m.attachments.is_empty())
            && role_uses_images(&self.db, ModelRole::Chat);
        let messages = build_history_turns(history, conv.is_group, supports_images, &self.media);
        let has_images = messages.iter().any(|turn| !turn.images.is_empty());

        let conv_mentions = resolve_conversation_mentions(
            &self.db,
            conv,
            speaker_handle.map(|h| (speaker_name, h)),
        )?;
        let allow_reply_mode_directive = conv.channel != ChannelKind::Web;

        let system_prompt = self.compose_system_prompt(
            &soul,
            conv,
            policy,
            &retrieved,
            !tool_specs.is_empty(),
            false,
            has_images,
            has_quotes,
            &conv_mentions.prompt_labels,
            allow_reply_mode_directive,
        );
        let answer_only_prompt = self.compose_system_prompt(
            &soul,
            conv,
            policy,
            &retrieved,
            false,
            !tool_specs.is_empty(),
            has_images,
            has_quotes,
            &conv_mentions.prompt_labels,
            allow_reply_mode_directive,
        );

        Ok(PreparedTurn {
            req: LlmRequest {
                role: ModelRole::Chat,
                system_prompt,
                messages,
                tools: tool_specs,
            },
            answer_only_prompt,
            retrieved,
            soul,
        })
    }

    fn persist_tool_reply(
        &self,
        reply: &ReplySink<'_>,
        content: &str,
        recorded_tools: &[ToolCallDto],
        media_paths: &[String],
        reply_to: Option<&MessageQuoteDto>,
        error: Option<&str>,
    ) -> AppResult<ChatMessageDto> {
        let attachments = self.media.generated_attachments(media_paths)?;
        self.media
            .with_validated_attachments(content, &attachments, |attachments| {
                self.db.append_assistant_reply(
                    reply.conversation_id,
                    reply.bot_name,
                    content,
                    reply.memory_refs,
                    recorded_tools,
                    attachments,
                    reply_to,
                    error,
                )
            })
    }

    /// Persist a reply that was interrupted after tools already ran: the executed tool calls
    /// and an explicit failure marker are stored so the operation is never reported as never
    /// having happened. Without executed tools nothing is written.
    fn persist_interrupted_reply(
        &self,
        reply: &ReplySink<'_>,
        partial_text: &str,
        state: &ToolLoopState,
        error: &str,
    ) -> Option<ChatMessageDto> {
        if state.recorded_tools.is_empty() {
            return None;
        }
        let marker = format!("（回复生成中断：{error}）");
        let content = if partial_text.trim().is_empty() {
            marker
        } else {
            format!("{}\n{marker}", partial_text.trim())
        };
        match self.persist_tool_reply(
            reply, &content, &state.recorded_tools, &state.media_paths, None, Some(error),
        ) {
            Ok(msg) => Some(msg),
            Err(err) => {
                tracing::warn!(error = %err, "failed to persist interrupted assistant reply");
                None
            }
        }
    }

    /// Persist a Web user message, stream LLM response with transparent multi-round tool calls,
    /// persist the final assistant message with memory_refs + tool_calls, and trigger cold digest.
    pub fn run_web_turn(
        &self,
        conversation_id: String,
        sender_name: String,
        content: String,
        attachments: Vec<AttachmentDto>,
        reply_to: Option<MessageQuoteDto>,
    ) -> BrainEventStream {
        let brain = self.clone();
        Box::pin(stream! {
            let conv = match brain.db.get_conversation(&conversation_id) {
                Ok(Some(c)) => c,
                Ok(None) => {
                    yield BrainStreamEvent::Error("未找到该对话".to_string());
                    return;
                }
                Err(err) => {
                    yield BrainStreamEvent::Error(err.to_string());
                    return;
                }
            };

            let speaker_handle = if conv.channel == ChannelKind::Web {
                Some("admin")
            } else {
                None
            };
            let resolved_name = if let Some(handle) = speaker_handle {
                brain
                    .db
                    .find_person_by_identity(ChannelKind::Web, handle)
                    .ok()
                    .flatten()
                    .map(|p| p.name)
                    .unwrap_or_else(|| sender_name.clone())
            } else {
                sender_name.clone()
            };

            let user_msg = match brain.media.with_validated_attachments(&content, &attachments, |attachments| {
                brain.db.append_message_with_attachments(
                    &conversation_id,
                    None,
                    "user",
                    &resolved_name,
                    speaker_handle,
                    &content,
                    attachments,
                    reply_to.as_ref(),
                )
            }) {
                Ok(m) => m,
                Err(err) => {
                    yield BrainStreamEvent::Error(err.to_string());
                    return;
                }
            };
            // Non-blocking message-count check for scheduled memory digestion
            brain.digest.notify_user_message(&conversation_id);
            yield BrainStreamEvent::UserMessage(user_msg.clone());

            let prepared = match brain.build_request_with_memory(
                &conv,
                None,
                &resolved_name,
                speaker_handle,
                &user_msg,
            ) {
                Ok(prepared) => prepared,
                Err(err) => {
                    yield BrainStreamEvent::Error(err.to_string());
                    return;
                }
            };
            let PreparedTurn {
                mut req,
                answer_only_prompt,
                retrieved,
                soul,
            } = prepared;

            let tool_ctx = ToolContext {
                conversation_id: conv.id.clone(),
                conversation_title: conv.title.clone(),
                channel: conv.channel,
                is_group: conv.is_group,
                speaker_name: resolved_name.clone(),
                speaker_handle: user_msg.sender_handle.clone(),
                invocation_source: ToolInvocationSource::Chat,
            };

            let reply = ReplySink {
                conversation_id: &conversation_id,
                bot_name: &soul.bot_name,
                memory_refs: &retrieved.refs,
            };
            let mut state = ToolLoopState::default();
            let max_tool_rounds = normalize_max_tool_rounds(soul.max_tool_rounds) as usize;
            let mut saw_leaked_markup = false;

            for round in 0..=max_tool_rounds {
                let final_round = enter_tool_round(round, max_tool_rounds, &mut req, &answer_only_prompt);

                let mut delta_stream = match brain.llm.chat_stream(req.clone()).await {
                    Ok(s) => s,
                    Err(err) => {
                        brain.persist_interrupted_reply(
                            &reply,
                            &state.final_text,
                            &state,
                            &err.to_string(),
                        );
                        yield BrainStreamEvent::Error(err.to_string());
                        return;
                    }
                };

                let mut round_text = String::new();
                let mut pending_calls: Vec<LlmToolCall> = Vec::new();
                let mut stream_error: Option<AppError> = None;
                let mut leak_filter = StreamLeakFilter::new();

                while let Some(ev_res) = delta_stream.next().await {
                    match ev_res {
                        Ok(LlmStreamEvent::TextDelta(delta)) => {
                            round_text.push_str(&delta);
                            let safe = leak_filter.push(&delta);
                            if !safe.is_empty() {
                                yield BrainStreamEvent::Delta(safe);
                            }
                        }
                        Ok(LlmStreamEvent::ToolCalls(calls)) => {
                            pending_calls.extend(calls);
                        }
                        Err(err) => {
                            stream_error = Some(err);
                            break;
                        }
                    }
                }
                let leak_tail = leak_filter.finish();
                if !leak_tail.is_empty() {
                    yield BrainStreamEvent::Delta(leak_tail);
                }

                if let Some(err) = stream_error {
                    let (clean_round, _) = strip_leaked_tool_markup(&round_text);
                    let partial = merge_partial_text(&state.final_text, &clean_round);
                    brain.persist_interrupted_reply(
                        &reply,
                        &partial,
                        &state,
                        &err.to_string(),
                    );
                    yield BrainStreamEvent::Error(err.to_string());
                    return;
                }

                let (clean_round, leaked) = strip_leaked_tool_markup(&round_text);
                if leaked || leak_filter.had_leak() {
                    saw_leaked_markup = true;
                    tracing::warn!(
                        conversation_id = %conversation_id,
                        round,
                        "stripped leaked model tool-call markup from web reply"
                    );
                }

                if final_round {
                    // The last allowed round answers only; tool calls returned here are
                    // never executed.
                    append_round_text(&mut state.final_text, &clean_round);
                    break;
                }

                if pending_calls.is_empty() {
                    append_round_text(&mut state.final_text, &clean_round);
                    break;
                }

                if !clean_round.trim().is_empty() {
                    state.append_trimmed_text(&clean_round);
                    yield BrainStreamEvent::Delta("\n".to_string());
                }

                state.push_assistant_tool_turn(&mut req, clean_round, &pending_calls);

                for call in pending_calls {
                    let label = brain.tools.label_for(&call.name);
                    let preview = summarize_tool_args(&call.arguments);
                    yield BrainStreamEvent::ToolStatus(StreamToolEvent {
                        tool_name: call.name.clone(),
                        label: label.clone(),
                        summary: preview.clone(),
                        status: "running".to_string(),
                    });

                    let (result_json, dto, mut paths) = brain
                        .tools
                        .execute_call(&brain.db, &tool_ctx, &call.name, call.arguments)
                        .await;
                    state.media_paths.append(&mut paths);
                    let is_err = result_json.get("error").is_some();

                    yield BrainStreamEvent::ToolStatus(StreamToolEvent {
                        tool_name: call.name.clone(),
                        label,
                        summary: dto.result_snippet.clone(),
                        status: if is_err { "error" } else { "done" }.to_string(),
                    });

                    state.record_tool_result(&mut req, call.id, &result_json, dto);
                }
            }

            // If the entire reply was leaked tool-call markup (e.g. malformed DeepSeek DSML),
            // attempt one clean answer-only recovery pass instead of emitting raw markup.
            if saw_leaked_markup && state.final_text.trim().is_empty() && state.media_paths.is_empty() {
                enter_answer_only_round(&mut req, &answer_only_prompt);
                req.messages.push(ChatTurn::text("user", LEAKED_TOOL_MARKUP_RECOVERY_PROMPT));
                if let Ok(mut retry_stream) = brain.llm.chat_stream(req.clone()).await {
                    let mut retry_text = String::new();
                    let mut retry_filter = StreamLeakFilter::new();
                    while let Some(Ok(ev)) = retry_stream.next().await {
                        if let LlmStreamEvent::TextDelta(delta) = ev {
                            retry_text.push_str(&delta);
                            let safe = retry_filter.push(&delta);
                            if !safe.is_empty() {
                                yield BrainStreamEvent::Delta(safe);
                            }
                        }
                    }
                    let tail = retry_filter.finish();
                    if !tail.is_empty() {
                        yield BrainStreamEvent::Delta(tail);
                    }
                    let (clean_retry, _) = strip_leaked_tool_markup(&retry_text);
                    append_round_text(&mut state.final_text, &clean_retry);
                }
                if state.final_text.trim().is_empty() {
                    append_round_text(&mut state.final_text, LEAKED_TOOL_MARKUP_FALLBACK);
                    yield BrainStreamEvent::Delta(LEAKED_TOOL_MARKUP_FALLBACK.to_string());
                }
            }

            let trimmed = state.final_text.trim();
            if trimmed.is_empty() && state.media_paths.is_empty() {
                let message = "模型返回了空内容，请检查模型配置。";
                brain.persist_interrupted_reply(&reply, "", &state, message);
                yield BrainStreamEvent::Error(message.to_string());
                return;
            }

            // An image-carrying reply quotes the user's message when the image tool's
            // `reply_to_original` default is on.
            let reply_quote = (!state.media_paths.is_empty()
                && brain.image_reply_quotes_original())
            .then(|| message_quote_of(&user_msg));

            match brain.persist_tool_reply(
                &reply,
                trimmed,
                &state.recorded_tools,
                &state.media_paths,
                reply_quote.as_ref(),
                None,
            ) {
                Ok(bot_msg) => {
                    yield BrainStreamEvent::Done { message: bot_msg };
                }
                Err(err) => {
                    yield BrainStreamEvent::Error(err.to_string());
                }
            }
        })
    }

    /// Execute an agentic turn for inbound external messages (Telegram, QQ), streaming tokens
    /// and tool status updates to `live` in real time when the gateway supports streaming.
    async fn run_inbound_tool_loop(
        &self,
        mut req: LlmRequest,
        answer_only_prompt: &str,
        max_tool_rounds: usize,
        tool_ctx: &ToolContext,
        reply: &ReplySink<'_>,
        live: &LiveReplyGuard,
    ) -> Result<(String, Vec<ToolCallDto>, Vec<String>), (AppError, Option<ChatMessageDto>)> {
        let mut state = ToolLoopState::default();
        let mut directive_filter = LiveDirectiveFilter::new();
        let mut emitted_any_live_text = false;
        let mut saw_leaked_markup = false;

        for round in 0..=max_tool_rounds {
            let final_round = enter_tool_round(round, max_tool_rounds, &mut req, answer_only_prompt);
            let mut leak_filter = StreamLeakFilter::new();

            let (round_text, pending_calls) = if self.llm.prefers_inbound_stream() {
                let mut delta_stream = match self.llm.chat_stream(req.clone()).await {
                    Ok(stream) => stream,
                    Err(err) => {
                        let persisted = self.persist_interrupted_reply(
                            reply,
                            &state.final_text,
                            &state,
                            &err.to_string(),
                        );
                        return Err((err, persisted));
                    }
                };
                let mut round_text = String::new();
                let mut pending_calls: Vec<LlmToolCall> = Vec::new();
                let mut stream_error: Option<AppError> = None;

                while let Some(ev_res) = delta_stream.next().await {
                    match ev_res {
                        Ok(LlmStreamEvent::TextDelta(delta)) => {
                            round_text.push_str(&delta);
                            let safe = leak_filter.push(&delta);
                            let visible = directive_filter.push(&safe);
                            if !visible.is_empty() {
                                emitted_any_live_text = true;
                                live.append_delta(&visible);
                            }
                        }
                        Ok(LlmStreamEvent::ToolCalls(calls)) => {
                            pending_calls.extend(calls);
                        }
                        Err(err) => {
                            stream_error = Some(err);
                            break;
                        }
                    }
                }
                let leak_tail = leak_filter.finish();
                let visible_tail = directive_filter.push(&leak_tail);
                if !visible_tail.is_empty() {
                    emitted_any_live_text = true;
                    live.append_delta(&visible_tail);
                }

                if let Some(err) = stream_error {
                    let (clean_round, _) = strip_leaked_tool_markup(&round_text);
                    let partial = merge_partial_text(&state.final_text, &clean_round);
                    let persisted =
                        self.persist_interrupted_reply(reply, &partial, &state, &err.to_string());
                    return Err((err, persisted));
                }
                (round_text, pending_calls)
            } else {
                let turn = match self.llm.chat_complete_turn(req.clone()).await {
                    Ok(turn) => turn,
                    Err(err) => {
                        let persisted = self.persist_interrupted_reply(
                            reply,
                            &state.final_text,
                            &state,
                            &err.to_string(),
                        );
                        return Err((err, persisted));
                    }
                };
                let (clean_live, _) = strip_leaked_tool_markup(&turn.text);
                let visible = directive_filter.push(&clean_live);
                if !visible.is_empty() {
                    emitted_any_live_text = true;
                    live.append_delta(&visible);
                }
                (turn.text, turn.tool_calls)
            };

            let (clean_round, leaked) = strip_leaked_tool_markup(&round_text);
            if leaked || leak_filter.had_leak() {
                saw_leaked_markup = true;
                tracing::warn!(
                    conversation_id = %reply.conversation_id,
                    round,
                    "stripped leaked model tool-call markup from inbound reply"
                );
            }

            if final_round || pending_calls.is_empty() {
                state.append_trimmed_text(&clean_round);
                break;
            }

            if !clean_round.trim().is_empty() {
                state.append_trimmed_text(&clean_round);
                if emitted_any_live_text {
                    live.append_delta("\n");
                }
            }
            state.push_assistant_tool_turn(&mut req, clean_round, &pending_calls);

            for call in pending_calls {
                let label = self.tools.label_for(&call.name);
                let preview = summarize_tool_args(&call.arguments);
                live.push_tool(StreamToolEvent {
                    tool_name: call.name.clone(),
                    label: label.clone(),
                    summary: preview,
                    status: "running".to_string(),
                });

                let (result_json, dto, mut paths) = self
                    .tools
                    .execute_call(&self.db, tool_ctx, &call.name, call.arguments)
                    .await;
                state.media_paths.append(&mut paths);
                let is_err = result_json.get("error").is_some();
                live.push_tool(StreamToolEvent {
                    tool_name: call.name.clone(),
                    label,
                    summary: dto.result_snippet.clone(),
                    status: if is_err { "error" } else { "done" }.to_string(),
                });
                state.record_tool_result(&mut req, call.id, &result_json, dto);
            }
        }

        let tail = directive_filter.finish();
        if !tail.is_empty() {
            live.append_delta(&tail);
        }

        // Recovery: if the model emitted ONLY leaked tool-call markup, retry once answer-only.
        if saw_leaked_markup && state.final_text.trim().is_empty() && state.media_paths.is_empty() {
            enter_answer_only_round(&mut req, answer_only_prompt);
            req.messages
                .push(ChatTurn::text("user", LEAKED_TOOL_MARKUP_RECOVERY_PROMPT));
            let recovered = if self.llm.prefers_inbound_stream() {
                match self.llm.chat_stream(req.clone()).await {
                    Ok(mut retry_stream) => {
                        let mut retry_text = String::new();
                        let mut retry_leak = StreamLeakFilter::new();
                        let mut retry_dir = LiveDirectiveFilter::new();
                        while let Some(Ok(ev)) = retry_stream.next().await {
                            if let LlmStreamEvent::TextDelta(delta) = ev {
                                retry_text.push_str(&delta);
                                let safe = retry_leak.push(&delta);
                                let vis = retry_dir.push(&safe);
                                if !vis.is_empty() {
                                    live.append_delta(&vis);
                                }
                            }
                        }
                        let tail = retry_dir.push(&retry_leak.finish());
                        if !tail.is_empty() {
                            live.append_delta(&tail);
                        }
                        let tail2 = retry_dir.finish();
                        if !tail2.is_empty() {
                            live.append_delta(&tail2);
                        }
                        strip_leaked_tool_markup(&retry_text).0
                    }
                    Err(_) => String::new(),
                }
            } else {
                match self.llm.chat_complete_turn(req.clone()).await {
                    Ok(turn) => {
                        let (clean, _) = strip_leaked_tool_markup(&turn.text);
                        if !clean.is_empty() {
                            live.append_delta(&clean);
                        }
                        clean
                    }
                    Err(_) => String::new(),
                }
            };
            if !recovered.trim().is_empty() {
                state.append_trimmed_text(&recovered);
            } else {
                state.append_trimmed_text(LEAKED_TOOL_MARKUP_FALLBACK);
                live.append_delta(LEAKED_TOOL_MARKUP_FALLBACK);
            }
        }

        let reply_text = state.final_text.trim().to_string();
        if reply_text.is_empty() && state.media_paths.is_empty() && !state.recorded_tools.is_empty()
        {
            let message = "模型在最后一轮未返回回复内容";
            let persisted = self.persist_interrupted_reply(reply, "", &state, message);
            return Err((AppError::Upstream(message.to_string()), persisted));
        }
        Ok((reply_text, state.recorded_tools, state.media_paths))
    }

    /// Execute an agentic non-streaming turn (used by Routines).
    ///
    /// Enforces the same round budget as the streaming path: the final allowed round answers
    /// only, clearing tools and any tool calls the model returns there. A model failure after
    /// tools already ran persists the executed calls with an explicit failure marker.
    async fn run_complete_tool_loop(
        &self,
        mut req: LlmRequest,
        answer_only_prompt: &str,
        max_tool_rounds: usize,
        tool_ctx: &ToolContext,
        reply: &ReplySink<'_>,
    ) -> AppResult<(String, Vec<ToolCallDto>, Vec<String>)> {
        let mut state = ToolLoopState::default();
        let mut saw_leaked_markup = false;

        for round in 0..=max_tool_rounds {
            let final_round = enter_tool_round(round, max_tool_rounds, &mut req, answer_only_prompt);

            let turn = match self.llm.chat_complete_turn(req.clone()).await {
                Ok(turn) => turn,
                Err(err) => {
                    self.persist_interrupted_reply(reply, &state.final_text, &state, &err.to_string());
                    return Err(err);
                }
            };

            let (clean_text, leaked) = strip_leaked_tool_markup(&turn.text);
            if leaked {
                saw_leaked_markup = true;
            }

            if final_round || turn.tool_calls.is_empty() {
                state.append_trimmed_text(&clean_text);
                break;
            }

            state.append_trimmed_text(&clean_text);
            state.push_assistant_tool_turn(&mut req, clean_text, &turn.tool_calls);

            for call in turn.tool_calls {
                let (result_json, dto, mut paths) = self
                    .tools
                    .execute_call(&self.db, tool_ctx, &call.name, call.arguments)
                    .await;
                state.media_paths.append(&mut paths);
                state.record_tool_result(&mut req, call.id, &result_json, dto);
            }
        }

        if saw_leaked_markup && state.final_text.trim().is_empty() && state.media_paths.is_empty() {
            enter_answer_only_round(&mut req, answer_only_prompt);
            req.messages
                .push(ChatTurn::text("user", LEAKED_TOOL_MARKUP_RECOVERY_PROMPT));
            if let Ok(turn) = self.llm.chat_complete_turn(req.clone()).await {
                let (clean, _) = strip_leaked_tool_markup(&turn.text);
                state.append_trimmed_text(&clean);
            }
        }

        let reply_text = state.final_text.trim().to_string();
        if reply_text.is_empty() && state.media_paths.is_empty() && !state.recorded_tools.is_empty() {
            let message = "模型在最后一轮未返回回复内容";
            self.persist_interrupted_reply(reply, "", &state, message);
            return Err(AppError::Upstream(message.to_string()));
        }
        Ok((reply_text, state.recorded_tools, state.media_paths))
    }

    /// Handle an inbound message from an external channel (Telegram, QQ, etc.).
    pub async fn handle_inbound(&self, inbound: InboundMessage) -> AppResult<Option<InboundReply>> {
        // Check global chat access policy (auto / manual whitelist / manual blacklist)
        // before creating any conversation record or persisting messages.
        if !self
            .db
            .is_chat_allowed(inbound.channel, &inbound.external_chat_id)?
        {
            tracing::debug!(
                channel = inbound.channel.as_str(),
                "ignoring inbound message blocked by chat access policy"
            );
            return Ok(None);
        }

        let resolved_speaker = if let Some(ref handle) = inbound.sender_handle {
            self.db
                .find_person_by_identity(inbound.channel, handle)?
                .map(|p| p.name)
                .unwrap_or_else(|| inbound.sender_name.clone())
        } else {
            inbound.sender_name.clone()
        };

        let conv = self.db.upsert_external_conversation_for_account(
            inbound.channel,
            inbound.channel_account_id.as_deref(),
            &inbound.external_chat_id,
            &inbound.chat_title,
            inbound.is_group,
            &resolved_speaker,
        )?;

        let user_msg = self
            .media
            .with_validated_attachments(&inbound.content, &inbound.attachments, |attachments| {
                self.db.append_message_with_attachments(
                    &conv.id,
                    inbound.external_message_id.as_deref(),
                    "user",
                    &resolved_speaker,
                    inbound.sender_handle.as_deref(),
                    &inbound.content,
                    attachments,
                    inbound.reply_to.as_ref(),
                )
            })?;

        // Notify any browser watching this external conversation immediately so the incoming
        // peer message appears without waiting for the 5-second poll.
        self.live.publish_message(&conv.id, &user_msg);

        // Trigger non-blocking memory digest threshold check for EVERY allowed inbound user message
        // (even if the bot decides not to reply in mention_only / smart / muted mode).
        self.digest.notify_user_message(&conv.id);

        // Evaluate chat participation policy
        let soul = self.db.get_soul_config()?;
        let policy = Some(self.db.get_chat_policy_for_conversation(
            &conv.id,
            conv.channel,
            &inbound.external_chat_id,
            conv.is_group,
            &conv.title,
        )?);
        let lore_phrases: Vec<String> = if conv.is_group {
            let scope = MemoryScope::from_policy(&self.db, &conv, policy.as_ref())?;
            self.db
                .list_lore()
                .unwrap_or_default()
                .into_iter()
                .filter(|l| scope.owns_lore(l))
                .map(|l| l.phrase)
                .collect()
        } else {
            Vec::new()
        };
        let (cooldown_age, delivered_at) = if conv.is_group {
            self.db.last_assistant_reply_timing(&conv.id)?
        } else {
            (None, None)
        };
        let replies_today = if conv.is_group {
            self.db.count_assistant_replies_today(&conv.id)?
        } else {
            0
        };

        let policy_content = if inbound.content.trim().is_empty() && !inbound.attachments.is_empty()
        {
            "[图片]"
        } else {
            inbound.content.as_str()
        };
        let decision = evaluate_chat_reply(&ChatReplyInput {
            is_group: conv.is_group,
            mentioned_or_replied: inbound.mentioned_or_replied,
            content: policy_content,
            bot_name: &soul.bot_name,
            policy: policy.as_ref(),
            soul: &soul,
            group_lore_phrases: &lore_phrases,
            seconds_since_last_reply: cooldown_age,
            arrival_after_delivery: delivered_at.map(|time| inbound.received_at - time),
            assistant_replies_today: replies_today,
            current_local_time: current_local_time(),
        });

        let decision = if let ChatReplyDecision::SmartCandidate(reason) = decision {
            let history = async {
                let db = self.db.clone();
                let conversation_id = conv.id.clone();
                let message_id = user_msg.id.clone();
                tokio::task::spawn_blocking(move || {
                    if !db.get_memory_digest_config()?.context_enabled {
                        return Ok(Vec::new());
                    }
                    db.list_context_before(&conversation_id, &message_id, SMART_GATE_HISTORY_LIMIT)
                        .map(|history| {
                            history
                                .into_iter()
                                .map(|msg| format!("[{}] {}", msg.sender_name, msg.content))
                                .collect()
                        })
                })
                .await
                .map_err(|_| AppError::Internal("无法读取 Smart 门控上下文".into()))?
            };
            run_smart_gate(self.llm.as_ref(), &soul.bot_name, policy_content, history)
                .await
                .decision(reason)
        } else {
            decision
        };
        match decision {
            ChatReplyDecision::Reply(_) => {}
            ChatReplyDecision::Skip(reason) | ChatReplyDecision::SmartCandidate(reason) => {
                tracing::debug!(
                    conversation_id = %conv.id,
                    reason,
                    "skipping reply per chat participation policy"
                );
                return Ok(None);
            }
        }

        // Bot has committed to replying and is entering the LLM stage: show the live thinking
        // bubble immediately in any browser viewing this conversation.
        let live_guard = self.live.begin(&conv.id);

        let PreparedTurn {
            req,
            answer_only_prompt,
            retrieved,
            soul,
        } = match self.build_request_with_memory(
            &conv,
            policy.as_ref(),
            &resolved_speaker,
            inbound.sender_handle.as_deref(),
            &user_msg,
        ) {
            Ok(turn) => turn,
            Err(err) => {
                live_guard.fail(err.to_string());
                return Err(err);
            }
        };

        let tool_ctx = ToolContext {
            conversation_id: conv.id.clone(),
            conversation_title: conv.title.clone(),
            channel: conv.channel,
            is_group: conv.is_group,
            speaker_name: resolved_speaker.clone(),
            speaker_handle: user_msg.sender_handle.clone(),
            invocation_source: ToolInvocationSource::Chat,
        };
        let reply_sink = ReplySink {
            conversation_id: &conv.id,
            bot_name: &soul.bot_name,
            memory_refs: &retrieved.refs,
        };

        let max_tool_rounds = normalize_max_tool_rounds(soul.max_tool_rounds) as usize;
        let (raw_reply_text, recorded_tools, media_paths) = match self
            .run_inbound_tool_loop(
                req,
                &answer_only_prompt,
                max_tool_rounds,
                &tool_ctx,
                &reply_sink,
                &live_guard,
            )
            .await
        {
            Ok(res) => res,
            Err((err, Some(persisted_interrupted))) => {
                live_guard.complete(&persisted_interrupted);
                return Err(err);
            }
            Err((err, None)) => {
                live_guard.fail(err.to_string());
                return Err(err);
            }
        };
        let (explicit_quote, reply_text) = parse_reply_mode_directive(&raw_reply_text);
        if reply_text.is_empty() && media_paths.is_empty() {
            live_guard.clear();
            return Ok(None);
        }

        let reply_to_original = if !media_paths.is_empty() {
            self.image_reply_quotes_original()
        } else {
            explicit_quote.unwrap_or(conv.is_group && inbound.mentioned_or_replied)
        };
        let persisted_reply_to = reply_to_original.then(|| message_quote_of(&user_msg));

        let bot_msg = match self.persist_tool_reply(
            &reply_sink,
            &reply_text,
            &recorded_tools,
            &media_paths,
            persisted_reply_to.as_ref(),
            None,
        ) {
            Ok(msg) => msg,
            Err(err) => {
                live_guard.fail(err.to_string());
                return Err(err);
            }
        };
        live_guard.complete(&bot_msg);
        let media_paths = self.media.paths_for(&bot_msg.attachments);
        let conv_mentions = resolve_conversation_mentions(
            &self.db,
            &conv,
            user_msg
                .sender_handle
                .as_deref()
                .map(|h| (resolved_speaker.as_str(), h)),
        )?;
        let mentions = extract_matched_mentions(&reply_text, &conv_mentions.outbound_candidates);

        Ok(Some(InboundReply {
            message_id: bot_msg.id,
            content: reply_text,
            media_paths,
            reply_to_original,
            mentions,
        }))
    }

    /// Execute a scheduled routine proactively in its target conversation.
    pub async fn run_routine(
        &self,
        routine: &RoutineRecord,
    ) -> AppResult<(ChatMessageDto, Vec<String>)> {
        let conv = self
            .db
            .get_conversation(&routine.conversation_id)?
            .ok_or_else(|| AppError::NotFound("定时任务目标会话不存在".to_string()))?;

        let soul = self.db.get_soul_config()?;
        // A routine is not an inbound chat, so there is no request policy in hand; the target
        // conversation's stored policy decides the scope, same rule as the chat hot path.
        let scope = MemoryScope::resolve(&self.db, &conv)?;
        let retrieved =
            retrieve_hot_context(&self.db, &conv, "主人", None, &routine.prompt, &scope)?;
        // A routine run is handed no tool that could create or cancel routines.
        let tool_specs = self
            .tools
            .enabled_specs_for(&self.db, ToolInvocationSource::Routine);
        let conv_mentions = resolve_conversation_mentions(&self.db, &conv, None)?;
        let system_prompt = self.compose_system_prompt(
            &soul,
            &conv,
            None,
            &retrieved,
            !tool_specs.is_empty(),
            false,
            false,
            false,
            &conv_mentions.prompt_labels,
            false,
        );
        let answer_only_prompt = self.compose_system_prompt(
            &soul,
            &conv,
            None,
            &retrieved,
            false,
            !tool_specs.is_empty(),
            false,
            false,
            &conv_mentions.prompt_labels,
            false,
        );

        let trigger_prompt = format!(
            "【定时任务触发：{}】\n请用自然熟人聊天的口吻直接向会话发送一条主动消息，完成以下任务：\n{}\n不要说「好的，我现在执行定时任务」，直接输出发给对方看的内容。",
            routine.name, routine.prompt
        );

        let req = LlmRequest {
            role: ModelRole::Chat,
            system_prompt,
            messages: vec![ChatTurn::text("user", trigger_prompt)],
            tools: tool_specs,
        };

        let tool_ctx = ToolContext {
            conversation_id: conv.id.clone(),
            conversation_title: conv.title.clone(),
            channel: conv.channel,
            is_group: conv.is_group,
            speaker_name: "定时任务".to_string(),
            speaker_handle: None,
            invocation_source: ToolInvocationSource::Routine,
        };
        let reply_sink = ReplySink {
            conversation_id: &conv.id,
            bot_name: &soul.bot_name,
            memory_refs: &retrieved.refs,
        };

        let max_tool_rounds = normalize_max_tool_rounds(soul.max_tool_rounds) as usize;
        let (reply_text, recorded_tools, media_paths) = self
            .run_complete_tool_loop(
                req,
                &answer_only_prompt,
                max_tool_rounds,
                &tool_ctx,
                &reply_sink,
            )
            .await?;
        let final_text = if reply_text.is_empty() {
            format!("⏰ {}", routine.name)
        } else {
            reply_text
        };

        let msg = self.persist_tool_reply(
            &reply_sink, &final_text, &recorded_tools, &media_paths, None, None,
        )?;
        let media_paths = self.media.paths_for(&msg.attachments);
        Ok((msg, media_paths))
    }
}

fn summarize_tool_args(args: &serde_json::Value) -> String {
    for key in ["query", "url", "prompt", "title", "name"] {
        if let Some(s) = args.get(key).and_then(|v| v.as_str()) {
            let trimmed = s.trim();
            if !trimmed.is_empty() {
                return truncate_chars(trimmed, 42);
            }
        }
    }
    "执行中…".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::{GeneratedImage, LlmStream, LlmToolCall, LlmTurnOutput};
    use crate::core::tool::{Tool, ToolConfig, ToolOutput};
    use crate::db::ProviderRecord;
    use crate::types::{DeliveryStatus, RoutineScheduleKind, UpdateChatPolicyRequest};
    use async_trait::async_trait;
    use serde_json::json;
    use std::fs;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn test_media(tag: &str) -> MediaStore {
        MediaStore::new(std::env::temp_dir().join(format!(
            "bebot-brain-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        )))
    }

    struct ScriptedLlm {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmGateway for ScriptedLlm {
        async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
            let turn = self.step.fetch_add(1, Ordering::SeqCst);
            let events = if turn == 0 {
                vec![Ok(LlmStreamEvent::ToolCalls(vec![LlmToolCall {
                    id: "call_1".to_string(),
                    name: "save_memory".to_string(),
                    arguments: json!({
                        "kind": "person",
                        "title": "小明",
                        "detail": "不喝香菜也不喝拿铁，只喝美式",
                        "traits": ["美式爱好者"]
                    }),
                }]))]
            } else {
                vec![Ok(LlmStreamEvent::TextDelta(
                    "记下了，以后给你推荐美式～".to_string(),
                ))]
            };
            Ok(Box::pin(futures_util::stream::iter(events)))
        }

        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
            Ok("{}".to_string())
        }

        async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
            Ok(LlmTurnOutput {
                text: "起床喝水啦～".to_string(),
                tool_calls: Vec::new(),
            })
        }

        async fn generate_image(
            &self,
            _prompt: &str,
            _size: Option<&str>,
        ) -> AppResult<GeneratedImage> {
            Err(AppError::BadRequest("not used".to_string()))
        }

        async fn test_provider(&self, _provider: &ProviderRecord) -> AppResult<String> {
            Ok("ok".to_string())
        }
    }

    #[tokio::test]
    async fn web_turn_executes_tool_and_persists_tool_call() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("工具测试")).unwrap();
        let llm: Arc<dyn LlmGateway> = Arc::new(ScriptedLlm {
            step: AtomicUsize::new(0),
        });
        let media = test_media("tool");
        let tools = crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        let brain = Brain::new(db.clone(), llm, tools, media);

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "记住小明只喝美式".to_string(),
            Vec::new(),
            None,
        );
        let mut saw_tool_running = false;
        let mut done_msg = None;
        while let Some(ev) = stream.next().await {
            match ev {
                BrainStreamEvent::ToolStatus(s) if s.status == "running" => saw_tool_running = true,
                BrainStreamEvent::Done { message } => done_msg = Some(message),
                _ => {}
            }
        }

        assert!(saw_tool_running);
        let msg = done_msg.expect("should finish with Done");
        assert!(msg.content.contains("美式"));
        assert_eq!(msg.tool_calls.len(), 1);
        assert_eq!(msg.tool_calls[0].tool_name, "save_memory");

        let people = db.list_people().unwrap();
        assert!(people.iter().any(|p| p.name == "小明"));
    }

    #[tokio::test]
    async fn routine_runs_and_persists_proactive_message() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("提醒测试")).unwrap();
        let routine = db
            .create_routine(&crate::types::UpsertRoutineRequest {
                name: "喝水提醒".to_string(),
                conversation_id: conv.id.clone(),
                schedule_kind: RoutineScheduleKind::Daily,
                schedule_spec: "09:00".to_string(),
                prompt: "提醒我喝水".to_string(),
                enabled: Some(true),
            })
            .unwrap();
        let llm: Arc<dyn LlmGateway> = Arc::new(ScriptedLlm {
            step: AtomicUsize::new(0),
        });
        let media = test_media("routine");
        let tools = crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        let brain = Brain::new(db.clone(), llm, tools, media);

        let (msg, _) = brain.run_routine(&routine).await.unwrap();
        assert_eq!(msg.sender_role, "assistant");
        assert!(msg.content.contains("喝水"));
        let stored = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(stored.len(), 1);
    }

    #[tokio::test]
    async fn web_turn_persists_image_attachment_with_message() {
        let db = Db::open_in_memory().unwrap();
        let conv = db.create_web_conversation(Some("图片测试")).unwrap();
        let media = test_media("web-image");
        let attachment = media
            .save_image(b"fake-png-bytes", Some("image/png"), Some("cat.png"))
            .unwrap();
        let llm: Arc<dyn LlmGateway> = Arc::new(ScriptedLlm {
            step: AtomicUsize::new(0),
        });
        let tools = crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        let brain = Brain::new(db.clone(), llm, tools, media.clone());

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            String::new(),
            vec![attachment.clone()],
            None,
        );
        let mut user_msg = None;
        while let Some(ev) = stream.next().await {
            match ev {
                BrainStreamEvent::UserMessage(m) => user_msg = Some(m),
                BrainStreamEvent::Error(err) => panic!("unexpected error: {err}"),
                _ => {}
            }
        }

        let persisted = user_msg.expect("should emit persisted user message");
        assert_eq!(persisted.attachments, vec![attachment.clone()]);
        let stored = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(stored[0].attachments.len(), 1);
        assert_eq!(stored[0].attachments[0].url, attachment.url);
        assert_eq!(stored[0].content, "");
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[test]
    fn history_turns_attach_images_for_vision_models_only() {
        let media = test_media("turns");
        let attachment = media
            .save_image(b"png-bytes", Some("image/png"), Some("shot.png"))
            .unwrap();
        let history = vec![ChatMessageDto {
            id: "m1".to_string(),
            conversation_id: "c1".to_string(),
            sender_role: "user".to_string(),
            sender_name: "Clara".to_string(),
            content: "看看这张图".to_string(),
            sent_at: "刚刚".to_string(),
            memory_refs: Vec::new(),
            tool_calls: Vec::new(),
            attachments: vec![attachment],
            reply_to: None,
            sender_handle: None,
            delivery_status: None,
        }];

        let vision = build_history_turns(history.clone(), false, true, &media);
        assert_eq!(vision.len(), 1);
        assert_eq!(vision[0].content, "看看这张图");
        assert_eq!(vision[0].images.len(), 1);
        assert_eq!(vision[0].images[0].mime_type, "image/png");

        let text_only = build_history_turns(history, false, false, &media);
        assert!(text_only[0].images.is_empty());
        assert_eq!(text_only[0].content, "看看这张图 [图片]");
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[test]
    fn history_turns_degrade_missing_or_image_only_messages_to_placeholder() {
        let media = test_media("missing");
        let missing = AttachmentDto {
            url: "/api/media/img-does-not-exist.png".to_string(),
            mime_type: "image/png".to_string(),
            filename: "gone.png".to_string(),
            size_bytes: 10,
        };
        let history = vec![ChatMessageDto {
            id: "m1".to_string(),
            conversation_id: "c1".to_string(),
            sender_role: "user".to_string(),
            sender_name: "阿强".to_string(),
            content: String::new(),
            sent_at: "刚刚".to_string(),
            memory_refs: Vec::new(),
            tool_calls: Vec::new(),
            attachments: vec![missing],
            reply_to: None,
            sender_handle: None,
            delivery_status: None,
        }];
        let turns = build_history_turns(history, true, true, &media);
        assert!(turns[0].images.is_empty());
        assert_eq!(turns[0].content, "[阿强]: [图片]");
    }

    #[test]
    fn history_turns_render_quoted_message_context_for_the_model() {
        let media = test_media("quote");
        let history = vec![ChatMessageDto {
            id: "m2".to_string(),
            conversation_id: "c1".to_string(),
            sender_role: "user".to_string(),
            sender_name: "阿强".to_string(),
            content: "@小美 这个不错".to_string(),
            sent_at: "刚刚".to_string(),
            memory_refs: Vec::new(),
            tool_calls: Vec::new(),
            attachments: Vec::new(),
            reply_to: Some(MessageQuoteDto {
                message_id: "m1".to_string(),
                sender_name: "小美".to_string(),
                snippet: "周末去爬山吗".to_string(),
            }),
            sender_handle: None,
            delivery_status: None,
        }];
        let turns = build_history_turns(history, true, true, &media);
        assert_eq!(
            turns[0].content,
            "[阿强]: （引用 小美 的消息：周末去爬山吗）\n@小美 这个不错"
        );

        let dm = vec![ChatMessageDto {
            id: "m3".to_string(),
            conversation_id: "c2".to_string(),
            sender_role: "user".to_string(),
            sender_name: "你".to_string(),
            content: "这句是什么意思".to_string(),
            sent_at: "刚刚".to_string(),
            memory_refs: Vec::new(),
            tool_calls: Vec::new(),
            attachments: Vec::new(),
            reply_to: Some(MessageQuoteDto {
                message_id: "m1".to_string(),
                sender_name: "BeBot".to_string(),
                snippet: "这是一句测试".to_string(),
            }),
            sender_handle: None,
            delivery_status: None,
        }];
        let dm_turns = build_history_turns(dm, false, true, &media);
        assert_eq!(
            dm_turns[0].content,
            "（引用 BeBot 的消息：这是一句测试）\n这句是什么意思"
        );
    }

    // ── Scripted gateway + counting tool for the turn/round tests ──────────────

    #[derive(Clone)]
    enum ScriptStep {
        Stream {
            events: Vec<LlmStreamEvent>,
            error: Option<String>,
        },
        Complete {
            output: Option<LlmTurnOutput>,
            error: Option<String>,
        },
    }

    fn stream_text(text: &str) -> ScriptStep {
        ScriptStep::Stream {
            events: vec![LlmStreamEvent::TextDelta(text.to_string())],
            error: None,
        }
    }

    fn stream_tool_calls(calls: Vec<LlmToolCall>, text: &str) -> ScriptStep {
        let mut events = Vec::new();
        if !text.is_empty() {
            events.push(LlmStreamEvent::TextDelta(text.to_string()));
        }
        events.push(LlmStreamEvent::ToolCalls(calls));
        ScriptStep::Stream {
            events,
            error: None,
        }
    }

    fn stream_failure(error: &str, partial: &str) -> ScriptStep {
        let mut events = Vec::new();
        if !partial.is_empty() {
            events.push(LlmStreamEvent::TextDelta(partial.to_string()));
        }
        ScriptStep::Stream {
            events,
            error: Some(error.to_string()),
        }
    }

    fn complete_text(text: &str) -> ScriptStep {
        ScriptStep::Complete {
            output: Some(LlmTurnOutput {
                text: text.to_string(),
                tool_calls: Vec::new(),
            }),
            error: None,
        }
    }

    fn complete_tool_calls(calls: Vec<LlmToolCall>, text: &str) -> ScriptStep {
        ScriptStep::Complete {
            output: Some(LlmTurnOutput {
                text: text.to_string(),
                tool_calls: calls,
            }),
            error: None,
        }
    }

    fn complete_failure(error: &str) -> ScriptStep {
        ScriptStep::Complete {
            output: None,
            error: Some(error.to_string()),
        }
    }

    struct RecordingGateway {
        requests: std::sync::Mutex<Vec<LlmRequest>>,
        steps: std::sync::Mutex<std::collections::VecDeque<ScriptStep>>,
    }

    impl RecordingGateway {
        fn new(steps: Vec<ScriptStep>) -> Self {
            Self {
                requests: std::sync::Mutex::new(Vec::new()),
                steps: std::sync::Mutex::new(steps.into()),
            }
        }

        fn requests(&self) -> Vec<LlmRequest> {
            self.requests.lock().unwrap().clone()
        }
    }

    #[async_trait]
    impl LlmGateway for RecordingGateway {
        async fn chat_stream(&self, req: LlmRequest) -> AppResult<LlmStream> {
            self.requests.lock().unwrap().push(req);
            let step = self.steps.lock().unwrap().pop_front();
            match step {
                Some(ScriptStep::Stream { events, error }) => {
                    let mut items: Vec<AppResult<LlmStreamEvent>> =
                        events.into_iter().map(Ok).collect();
                    if let Some(err) = error {
                        items.push(Err(AppError::Upstream(err)));
                    }
                    Ok(Box::pin(futures_util::stream::iter(items)))
                }
                Some(_) => Err(AppError::Internal(
                    "script step is not a stream step".to_string(),
                )),
                None => Err(AppError::Upstream("script exhausted".to_string())),
            }
        }

        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
            Ok(String::new())
        }

        async fn chat_complete_turn(&self, req: LlmRequest) -> AppResult<LlmTurnOutput> {
            self.requests.lock().unwrap().push(req);
            match self.steps.lock().unwrap().pop_front() {
                Some(ScriptStep::Complete { output, error }) => match (output, error) {
                    (Some(output), _) => Ok(output),
                    (None, Some(err)) => Err(AppError::Upstream(err)),
                    (None, None) => Ok(LlmTurnOutput::default()),
                },
                Some(_) => Err(AppError::Internal(
                    "script step is not a completion step".to_string(),
                )),
                None => Err(AppError::Upstream("script exhausted".to_string())),
            }
        }

        async fn generate_image(
            &self,
            _prompt: &str,
            _size: Option<&str>,
        ) -> AppResult<GeneratedImage> {
            Err(AppError::BadRequest("not used".to_string()))
        }

        async fn test_provider(&self, _provider: &ProviderRecord) -> AppResult<String> {
            Ok("ok".to_string())
        }
    }

    type RecordedInputs = Arc<std::sync::Mutex<Vec<serde_json::Value>>>;

    struct CountingTool {
        calls: Arc<AtomicUsize>,
        inputs: RecordedInputs,
    }

    #[async_trait]
    impl Tool for CountingTool {
        fn name(&self) -> &'static str {
            "counter_tool"
        }

        fn label(&self) -> &'static str {
            "计数器"
        }

        fn setting_key(&self) -> &'static str {
            "counter_tool"
        }

        fn description(&self) -> &'static str {
            "记录调用次数"
        }

        fn parameters_schema(&self, _config: &ToolConfig) -> serde_json::Value {
            json!({ "type": "object", "properties": {} })
        }

        async fn execute(
            &self,
            _ctx: &ToolContext,
            _config: &ToolConfig,
            input: serde_json::Value,
        ) -> AppResult<ToolOutput> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.inputs.lock().unwrap().push(input);
            Ok(ToolOutput {
                content_for_llm: json!({ "ok": true }),
                summary: "已执行".to_string(),
                result_snippet: "ok".to_string(),
                media_paths: Vec::new(),
            })
        }
    }

    fn harness(
        tag: &str,
        steps: Vec<ScriptStep>,
    ) -> (
        Db,
        Arc<RecordingGateway>,
        Brain,
        Arc<AtomicUsize>,
        RecordedInputs,
        MediaStore,
    ) {
        let db = Db::open_in_memory().unwrap();
        let gateway = Arc::new(RecordingGateway::new(steps));
        let llm: Arc<dyn LlmGateway> = gateway.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let inputs: RecordedInputs = Arc::new(std::sync::Mutex::new(Vec::new()));
        let mut tools = ToolRegistry::new();
        tools.register(Arc::new(CountingTool {
            calls: calls.clone(),
            inputs: inputs.clone(),
        }));
        let media = test_media(tag);
        let brain = Brain::new(db.clone(), llm, tools, media.clone());
        (db, gateway, brain, calls, inputs, media)
    }

    fn set_context_enabled(db: &Db, enabled: bool) {
        let cfg = crate::types::MemoryDigestConfigDto {
            context_enabled: enabled,
            ..Default::default()
        };
        db.update_memory_digest_config(&cfg).unwrap();
    }

    fn create_chat_provider(db: &Db, supports_images: bool) {
        let mut cfg = crate::types::ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "test");
        if !supports_images {
            cfg.input_modalities = vec![crate::types::InputModality::Text];
        }
        db.create_provider(
            "测试提供商",
            crate::types::ProviderProtocol::OpenaiCompletions,
            "http://127.0.0.1:1",
            "test-key",
            &[cfg],
        )
        .unwrap();
    }

    fn private_inbound(content: &str) -> InboundMessage {
        InboundMessage {
            received_at: chrono::Utc::now(),
            channel: ChannelKind::Telegram,
            channel_account_id: None,
            external_chat_id: "chat-1".to_string(),
            chat_title: "私聊".to_string(),
            is_group: false,
            external_message_id: None,
            sender_name: "小明".to_string(),
            sender_handle: None,
            content: content.to_string(),
            attachments: Vec::new(),
            mentioned_or_replied: false,
            reply_to: None,
        }
    }

    async fn drain_stream(stream: &mut BrainEventStream) -> Vec<BrainStreamEvent> {
        let mut events = Vec::new();
        while let Some(event) = stream.next().await {
            events.push(event);
        }
        events
    }

    fn context_config(
        mode: &str,
        message_count: i32,
        token_limit: i32,
    ) -> crate::types::MemoryDigestConfigDto {
        crate::types::MemoryDigestConfigDto {
            context_enabled: true,
            context_limit_mode: mode.to_string(),
            context_message_count: message_count,
            context_token_limit: token_limit,
            ..crate::types::MemoryDigestConfigDto::default()
        }
    }

    fn set_digest_config(db: &Db, cfg: crate::types::MemoryDigestConfigDto) {
        db.update_memory_digest_config(&cfg).unwrap();
    }

    /// Save a chat policy for the Telegram chat `chat-1` the test fixtures use.
    fn set_chat_policy(
        db: &Db,
        history_limit: i32,
        allow_cross_chat_memory: bool,
        enable_memory_digest: bool,
    ) {
        let existing = db
            .get_chat_policy(ChannelKind::Telegram, "chat-1", false, "私聊")
            .unwrap();
        db.update_chat_policy(&UpdateChatPolicyRequest {
            channel: ChannelKind::Telegram,
            external_id: "chat-1".to_string(),
            is_group: false,
            reply_mode: existing.reply_mode,
            cooldown_seconds: existing.cooldown_seconds,
            daily_proactive_limit: existing.daily_proactive_limit,
            quiet_hours_start: existing.quiet_hours_start,
            quiet_hours_end: existing.quiet_hours_end,
            trigger_keywords: Some(existing.trigger_keywords),
            context_history_limit: Some(history_limit),
            reply_length: Some(existing.reply_length),
            custom_instruction: Some(existing.custom_instruction),
            allow_tools: Some(existing.allow_tools),
            allow_image_gen: Some(existing.allow_image_gen),
            allow_routine_tools: Some(existing.allow_routine_tools),
            enable_memory_digest: Some(enable_memory_digest),
            allow_cross_chat_memory: Some(allow_cross_chat_memory),
        })
        .unwrap();
    }

    /// Message contents of the single request the model received.
    fn requested_contents(gateway: &RecordingGateway, index: usize) -> Vec<String> {
        gateway.requests()[index]
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect()
    }

    fn single_call() -> Vec<LlmToolCall> {
        vec![LlmToolCall {
            id: "call_1".to_string(),
            name: "counter_tool".to_string(),
            arguments: json!({}),
        }]
    }

    #[tokio::test]
    async fn web_turn_sends_current_message_once_when_history_is_disabled() {
        let (db, gateway, brain, ..) = harness("web-nohist", vec![stream_text("收到")]);
        set_context_enabled(&db, false);
        let conv = db.create_web_conversation(Some("测试")).unwrap();
        db.append_message(&conv.id, None, "user", "你", "上一句")
            .unwrap();
        db.append_message(&conv.id, None, "assistant", "BeBot", "上一句回复")
            .unwrap();

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "这一句要发出去".to_string(),
            Vec::new(),
            None,
        );
        let events = drain_stream(&mut stream).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BrainStreamEvent::Done { .. }))
        );

        let requests = gateway.requests();
        assert_eq!(requests.len(), 1);
        let messages = &requests[0].messages;
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "user");
        assert_eq!(messages[0].content, "这一句要发出去");
    }

    #[tokio::test]
    async fn web_turn_sends_history_then_the_current_message_exactly_once() {
        let (db, gateway, brain, ..) = harness("web-history", vec![stream_text("收到")]);
        let conv = db.create_web_conversation(Some("测试")).unwrap();
        db.append_message(&conv.id, None, "user", "你", "第一句")
            .unwrap();
        db.append_message(&conv.id, None, "assistant", "BeBot", "第一句回复")
            .unwrap();

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "第二句".to_string(),
            Vec::new(),
            None,
        );
        drain_stream(&mut stream).await;

        let requests = gateway.requests();
        let contents: Vec<&str> = requests[0]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(contents, vec!["第一句", "第一句回复", "第二句"]);
    }

    #[tokio::test]
    async fn current_message_image_attaches_for_vision_and_degrades_for_text_only() {
        let (db, gateway, brain, _calls, _inputs, media) =
            harness("web-vision", vec![stream_text("看到了")]);
        create_chat_provider(&db, true);
        let attachment = media
            .save_image(b"png-bytes", Some("image/png"), Some("cat.png"))
            .unwrap();
        let conv = db.create_web_conversation(Some("图片")).unwrap();
        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "看看这张图".to_string(),
            vec![attachment],
            None,
        );
        drain_stream(&mut stream).await;
        let requests = gateway.requests();
        let current = requests[0].messages.last().unwrap();
        assert_eq!(current.content, "看看这张图");
        assert_eq!(current.images.len(), 1);
        assert_eq!(current.images[0].mime_type, "image/png");
        assert!(requests[0].system_prompt.contains("对话中包含图片"));
        let _ = std::fs::remove_dir_all(media.dir());

        // Text-only model: an image-only message degrades to the [图片] placeholder.
        let (db, gateway, brain, _calls, _inputs, media) =
            harness("web-textonly", vec![stream_text("嗯")]);
        create_chat_provider(&db, false);
        let attachment = media
            .save_image(b"png-bytes", Some("image/png"), Some("cat.png"))
            .unwrap();
        let conv = db.create_web_conversation(Some("图片")).unwrap();
        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            String::new(),
            vec![attachment],
            None,
        );
        drain_stream(&mut stream).await;
        let requests = gateway.requests();
        let current = requests[0].messages.last().unwrap();
        assert!(current.images.is_empty());
        assert_eq!(current.content, "[图片]");
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn current_message_keeps_quote_context_for_the_model() {
        let (db, gateway, brain, ..) = harness("web-quote", vec![stream_text("嗯嗯")]);
        let conv = db.create_web_conversation(Some("引用")).unwrap();
        let quote = MessageQuoteDto {
            message_id: "m0".to_string(),
            sender_name: "小美".to_string(),
            snippet: "周末去爬山吗".to_string(),
        };
        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "好啊".to_string(),
            Vec::new(),
            Some(quote),
        );
        drain_stream(&mut stream).await;

        let requests = gateway.requests();
        let current = requests[0].messages.last().unwrap();
        assert_eq!(current.content, "（引用 小美 的消息：周末去爬山吗）\n好啊");
        assert!(requests[0].system_prompt.contains("引用 某人 的消息"));
    }

    #[tokio::test]
    async fn inbound_private_turn_sends_current_message_once_when_history_disabled() {
        let (db, gateway, brain, ..) = harness("inbound-nohist", vec![complete_text("好的")]);
        set_context_enabled(&db, false);
        let reply = brain.handle_inbound(private_inbound("在吗")).await.unwrap();
        assert_eq!(reply.unwrap().content, "好的");

        let requests = gateway.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].messages.len(), 1);
        assert_eq!(requests[0].messages[0].content, "在吗");
    }

    #[tokio::test]
    async fn consecutive_inbound_messages_each_answer_with_their_own_turn() {
        let (db, gateway, brain, ..) = harness(
            "consecutive",
            vec![complete_text("回一"), complete_text("回二")],
        );
        let _ = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "chat-1",
                "私聊",
                false,
                "小明",
            )
            .unwrap();

        let first = brain
            .handle_inbound(private_inbound("第一条"))
            .await
            .unwrap()
            .unwrap();
        let second = brain
            .handle_inbound(private_inbound("第二条"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(first.content, "回一");
        assert_eq!(second.content, "回二");

        let requests = gateway.requests();
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].messages.len(), 1);
        assert_eq!(requests[0].messages[0].content, "第一条");
        let second_contents: Vec<&str> = requests[1]
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(second_contents, vec!["第一条", "回一", "第二条"]);
    }

    #[tokio::test]
    async fn failed_delivery_is_dropped_from_history_while_pending_partial_unknown_stay() {
        let steps = vec![
            complete_text("这条没送出去"),
            complete_text("重新答一次"),
            complete_text("图文只送出一半"),
            complete_text("这条送出去了"),
            complete_text("结果未知"),
            complete_text("最后一条"),
        ];
        let (db, gateway, brain, ..) = harness("delivery-history", steps);
        let conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "chat-1",
                "私聊",
                false,
                "小明",
            )
            .unwrap();

        // 1. The reply is persisted as pending, then the platform explicitly rejects it.
        let failed = brain
            .handle_inbound(private_inbound("第一条"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(failed.content, "这条没送出去");
        let pending = db.list_messages(&conv.id, 10).unwrap().pop().unwrap();
        assert_eq!(pending.id, failed.message_id);
        assert_eq!(pending.delivery_status, Some(DeliveryStatus::Pending));
        db.set_message_delivery_status(
            &failed.message_id,
            DeliveryStatus::Failed,
            None,
            Some("平台拒绝"),
        )
        .unwrap();

        // 2. A failed reply is never delivered content, so it stays out of the next turn.
        let second = brain
            .handle_inbound(private_inbound("第二条"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(second.content, "重新答一次");

        // 3. A reply left pending was sent but not confirmed, so it stays in history.
        let third = brain
            .handle_inbound(private_inbound("第三条"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(third.content, "图文只送出一半");
        // 4. A partially delivered reply reached the user, so it stays in history too.
        db.set_message_delivery_status(
            &third.message_id,
            DeliveryStatus::Partial,
            Some("tg-1"),
            Some("文本已送达，图片被拒绝"),
        )
        .unwrap();

        let fourth = brain
            .handle_inbound(private_inbound("第四条"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fourth.content, "这条送出去了");
        db.set_message_delivery_status(
            &fourth.message_id,
            DeliveryStatus::Sent,
            Some("tg-2"),
            None,
        )
        .unwrap();

        // 5. A confirmed reply stays in history; the next reply ends up unknown.
        let fifth = brain
            .handle_inbound(private_inbound("第五条"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(fifth.content, "结果未知");
        db.set_message_delivery_status(
            &fifth.message_id,
            DeliveryStatus::Unknown,
            None,
            Some("发送超时"),
        )
        .unwrap();

        // 6. An unconfirmed result may have reached the user, so it stays in history too.
        let sixth = brain
            .handle_inbound(private_inbound("第六条"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(sixth.content, "最后一条");

        let contents = |index: usize| -> Vec<String> {
            gateway.requests()[index]
                .messages
                .iter()
                .map(|m| m.content.clone())
                .collect()
        };
        assert_eq!(contents(0), vec!["第一条"]);
        assert_eq!(contents(1), vec!["第一条", "第二条"]);
        assert_eq!(
            contents(2),
            vec!["第一条", "第二条", "重新答一次", "第三条"]
        );
        assert_eq!(
            contents(3),
            vec![
                "第一条",
                "第二条",
                "重新答一次",
                "第三条",
                "图文只送出一半",
                "第四条"
            ]
        );
        assert_eq!(
            contents(4),
            vec![
                "第一条",
                "第二条",
                "重新答一次",
                "第三条",
                "图文只送出一半",
                "第四条",
                "这条送出去了",
                "第五条"
            ]
        );
        assert_eq!(
            contents(5),
            vec![
                "第一条",
                "第二条",
                "重新答一次",
                "第三条",
                "图文只送出一半",
                "第四条",
                "这条送出去了",
                "第五条",
                "结果未知",
                "第六条"
            ]
        );
    }

    #[tokio::test]
    async fn inbound_quote_snapshot_is_persisted_and_forwarded_to_the_model() {
        let (db, gateway, brain, ..) = harness("inbound-quote", vec![complete_text("收到")]);
        let conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "chat-1",
                "私聊",
                false,
                "小明",
            )
            .unwrap();
        let quote = MessageQuoteDto {
            message_id: "tg-500".to_string(),
            sender_name: "小美".to_string(),
            snippet: "周末去爬山吗".to_string(),
        };
        let mut inbound = private_inbound("@小美 这个不错");
        inbound.reply_to = Some(quote.clone());

        let reply = brain.handle_inbound(inbound).await.unwrap().unwrap();
        assert_eq!(reply.content, "收到");

        // The snapshot is stored on the inbound user message, not only used for this turn.
        let stored = db.list_messages(&conv.id, 10).unwrap();
        let user_msg = stored
            .iter()
            .find(|m| m.sender_role == "user")
            .expect("inbound message persisted");
        assert_eq!(user_msg.reply_to.as_ref(), Some(&quote));

        // The model receives the quote rendered from the persisted snapshot.
        let requests = gateway.requests();
        assert_eq!(requests.len(), 1);
        let current = requests[0].messages.last().unwrap();
        assert_eq!(
            current.content,
            "（引用 小美 的消息：周末去爬山吗）\n@小美 这个不错"
        );
    }

    #[tokio::test]
    async fn request_for_an_earlier_message_excludes_messages_saved_after_it() {
        let (db, gateway, brain, ..) = harness("boundary", Vec::new());
        let conv = db.create_web_conversation(Some("边界")).unwrap();
        let append = |content: &str| {
            db.append_message(&conv.id, None, "user", "你", content)
                .unwrap()
        };
        append("第零条");
        let first = append("第一条");
        // A second inbound message raced in right after the first was persisted.
        append("第二条");
        assert!(gateway.requests().is_empty());

        let prepared = brain
            .build_request_with_memory(&conv, None, "你", None, &first)
            .unwrap();
        let contents: Vec<&str> = prepared
            .req
            .messages
            .iter()
            .map(|m| m.content.as_str())
            .collect();
        assert_eq!(contents, vec!["第零条", "第一条"]);
    }

    #[tokio::test]
    async fn web_turn_limits_tool_rounds_and_clears_tools_on_the_final_round() {
        let steps = (0..=MAX_TOOL_ROUNDS)
            .map(|_| stream_tool_calls(single_call(), "继续查"))
            .collect();
        let (db, gateway, brain, calls, inputs, media) = harness("rounds-web", steps);
        let conv = db.create_web_conversation(Some("轮次")).unwrap();

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "帮我查".to_string(),
            Vec::new(),
            None,
        );
        let events = drain_stream(&mut stream).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BrainStreamEvent::Done { .. }))
        );
        assert_eq!(
            events
                .iter()
                .filter(|e| matches!(e, BrainStreamEvent::ToolStatus(s) if s.status == "running"))
                .count(),
            MAX_TOOL_ROUNDS
        );

        // The final allowed round never executes tools.
        assert_eq!(calls.load(Ordering::SeqCst), MAX_TOOL_ROUNDS);
        assert_eq!(inputs.lock().unwrap().len(), MAX_TOOL_ROUNDS);
        let requests = gateway.requests();
        assert_eq!(requests.len(), MAX_TOOL_ROUNDS + 1);
        for request in &requests[..MAX_TOOL_ROUNDS] {
            assert_eq!(request.tools.len(), 1);
            assert!(request.system_prompt.contains("你配备了实用工具"));
        }
        let final_request = requests.last().unwrap();
        assert!(final_request.tools.is_empty());
        assert!(!final_request.system_prompt.contains("你配备了实用工具"));

        let stored = db.list_messages(&conv.id, 10).unwrap();
        let assistant = stored
            .iter()
            .find(|m| m.sender_role == "assistant")
            .expect("assistant reply should be persisted");
        assert_eq!(assistant.tool_calls.len(), MAX_TOOL_ROUNDS);
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn inbound_turn_limits_tool_rounds_and_clears_tools_on_the_final_round() {
        let steps = (0..=MAX_TOOL_ROUNDS)
            .map(|_| complete_tool_calls(single_call(), "继续"))
            .collect();
        let (db, gateway, brain, calls, inputs, media) = harness("rounds-inbound", steps);
        let conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "chat-1",
                "私聊",
                false,
                "小明",
            )
            .unwrap();

        let reply = brain
            .handle_inbound(private_inbound("帮我查"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.content, ["继续"; MAX_TOOL_ROUNDS + 1].join("\n"));
        assert_eq!(calls.load(Ordering::SeqCst), MAX_TOOL_ROUNDS);
        assert_eq!(inputs.lock().unwrap().len(), MAX_TOOL_ROUNDS);

        let requests = gateway.requests();
        assert_eq!(requests.len(), MAX_TOOL_ROUNDS + 1);
        for request in &requests[..MAX_TOOL_ROUNDS] {
            assert_eq!(request.tools.len(), 1);
            assert!(request.system_prompt.contains("你配备了实用工具"));
        }
        let final_request = requests.last().unwrap();
        assert!(final_request.tools.is_empty());
        assert!(!final_request.system_prompt.contains("你配备了实用工具"));

        let stored = db.list_messages(&conv.id, 10).unwrap();
        let assistant = stored
            .iter()
            .find(|m| m.sender_role == "assistant")
            .expect("assistant reply should be persisted");
        assert_eq!(assistant.tool_calls.len(), MAX_TOOL_ROUNDS);
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn web_turn_records_executed_tools_when_a_later_stream_fails() {
        let steps = vec![
            stream_tool_calls(single_call(), ""),
            stream_failure("连接中断", "已经查到一半"),
        ];
        let (db, _gateway, brain, calls, _inputs, media) = harness("interrupt-web", steps);
        let conv = db.create_web_conversation(Some("中断")).unwrap();

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "帮我查".to_string(),
            Vec::new(),
            None,
        );
        let events = drain_stream(&mut stream).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BrainStreamEvent::Error(msg) if msg.contains("连接中断"))),
            "stream should end with the upstream error"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let stored = db.list_messages(&conv.id, 10).unwrap();
        let assistant = stored
            .iter()
            .find(|m| m.sender_role == "assistant")
            .expect("executed tool must be recorded");
        assert_eq!(assistant.tool_calls.len(), 1);
        assert_eq!(assistant.tool_calls[0].tool_name, "counter_tool");
        assert!(
            assistant.content.contains("已经查到一半"),
            "{}",
            assistant.content
        );
        assert!(
            assistant.content.contains("回复生成中断"),
            "{}",
            assistant.content
        );
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn inbound_turn_records_executed_tools_when_a_later_generation_fails() {
        let steps = vec![
            complete_tool_calls(single_call(), ""),
            complete_failure("上游返回 500"),
        ];
        let (db, _gateway, brain, calls, _inputs, media) = harness("interrupt-inbound", steps);
        let conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "chat-1",
                "私聊",
                false,
                "小明",
            )
            .unwrap();

        let err = brain
            .handle_inbound(private_inbound("帮我查"))
            .await
            .expect_err("follow-up failure must propagate");
        assert!(err.to_string().contains("上游返回 500"));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let stored = db.list_messages(&conv.id, 10).unwrap();
        let assistant = stored
            .iter()
            .find(|m| m.sender_role == "assistant")
            .expect("executed tool must be recorded");
        assert_eq!(assistant.tool_calls.len(), 1);
        assert_eq!(assistant.tool_calls[0].tool_name, "counter_tool");
        assert!(
            assistant.content.contains("回复生成中断"),
            "{}",
            assistant.content
        );
        assert!(
            assistant.content.contains("上游返回 500"),
            "{}",
            assistant.content
        );
        assert_eq!(assistant.delivery_status, Some(DeliveryStatus::Failed));
        assert_eq!(
            db.get_conversation(&conv.id)
                .unwrap()
                .unwrap()
                .last_message_preview,
            "帮我查"
        );
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn web_turn_discards_partial_text_and_tools_when_the_stream_fails_early() {
        let steps = vec![stream_failure("上游断开", "半截正文")];
        let (db, _gateway, brain, calls, _inputs, media) = harness("early-fail", steps);
        let conv = db.create_web_conversation(Some("失败")).unwrap();

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "帮我查".to_string(),
            Vec::new(),
            None,
        );
        let events = drain_stream(&mut stream).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BrainStreamEvent::Error(_)))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        let stored = db.list_messages(&conv.id, 10).unwrap();
        assert!(stored.iter().all(|m| m.sender_role != "assistant"));
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn argument_less_tool_call_executes_with_an_empty_object() {
        let steps = vec![stream_tool_calls(single_call(), ""), stream_text("好了")];
        let (db, _gateway, brain, calls, inputs, media) = harness("argless", steps);
        let conv = db.create_web_conversation(Some("无参")).unwrap();

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "查一下".to_string(),
            Vec::new(),
            None,
        );
        let events = drain_stream(&mut stream).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, BrainStreamEvent::Done { .. }))
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(inputs.lock().unwrap().as_slice(), &[json!({})]);
        let _ = std::fs::remove_dir_all(media.dir());
    }

    /// Seed `count` history messages in the Telegram chat `chat-1` and answer one more
    /// inbound message, returning the message contents the model received.
    async fn telegram_turn_with_history(
        tag: &str,
        cfg: crate::types::MemoryDigestConfigDto,
        history_limit: i32,
        count: usize,
        content_len: usize,
    ) -> Vec<String> {
        telegram_turn_with_policy_limit(tag, cfg, Some(history_limit), count, content_len).await
    }

    /// Same as `telegram_turn_with_history`, but `None` leaves the chat without any stored
    /// policy row, so the conversation reports the default `0` (follow the global window)
    /// instead of an override.
    async fn telegram_turn_with_policy_limit(
        tag: &str,
        cfg: crate::types::MemoryDigestConfigDto,
        history_limit: Option<i32>,
        count: usize,
        content_len: usize,
    ) -> Vec<String> {
        let (db, gateway, brain, ..) = harness(tag, vec![complete_text("好的")]);
        let conv = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "chat-1",
                "私聊",
                false,
                "小明",
            )
            .unwrap();
        set_digest_config(&db, cfg);
        if let Some(limit) = history_limit {
            set_chat_policy(&db, limit, true, true);
        }
        for i in 0..count {
            let body = "话".repeat(content_len);
            db.append_message(&conv.id, None, "user", "小明", &format!("历史{i}-{body}"))
                .unwrap();
        }
        brain
            .handle_inbound(private_inbound("当前这句"))
            .await
            .unwrap()
            .unwrap();
        let contents = requested_contents(&gateway, 0);
        // The current message is always the last turn and is never counted against a limit.
        assert_eq!(contents.last().map(String::as_str), Some("当前这句"));
        contents
    }

    #[tokio::test]
    async fn a_conversation_history_limit_of_zero_follows_the_global_count() {
        // No stored policy row: the chat reports 0 and gets exactly the global 8 messages.
        let contents = telegram_turn_with_policy_limit(
            "ctx-inherit",
            context_config("messages", 8, 8),
            None,
            12,
            4,
        )
        .await;
        let history: Vec<&str> = contents.iter().map(String::as_str).collect();
        assert_eq!(
            history.len(),
            9,
            "8 global history messages plus the current one"
        );
        assert!(history[0].starts_with("历史4-"));
        assert!(history[7].starts_with("历史11-"));
        assert_eq!(history[8], "当前这句");

        // A row saved as 0 (the 沿用全局 button) sends the same 8.
        let contents = telegram_turn_with_history(
            "ctx-inherit-saved",
            context_config("messages", 8, 8),
            0,
            12,
            4,
        )
        .await;
        assert_eq!(contents.len(), 9);
        assert!(contents[0].starts_with("历史4-"));
    }

    #[tokio::test]
    async fn a_conversation_history_override_replaces_the_global_count() {
        // The global count of 10 no longer caps a conversation that pins 4.
        let contents =
            telegram_turn_with_history("ctx-ovr-a", context_config("messages", 10, 8), 4, 6, 4)
                .await;
        let history: Vec<&str> = contents.iter().map(String::as_str).collect();
        assert_eq!(history.len(), 5, "4 overriding messages plus the current one");
        assert!(history[0].starts_with("历史2-"));
        assert!(history[3].starts_with("历史5-"));
        assert_eq!(history[4], "当前这句");

        // Upgrade regression: a row already stored as 24 keeps its 24 and now sends 24 even
        // though the global count is 8 (the old rule sent min(8, 24) = 8).
        let contents = telegram_turn_with_history(
            "ctx-ovr-upgrade",
            context_config("messages", 8, 8),
            24,
            30,
            4,
        )
        .await;
        let history: Vec<&str> = contents.iter().map(String::as_str).collect();
        assert_eq!(
            history.len(),
            25,
            "24 stored override messages plus the current one"
        );
        assert!(history[0].starts_with("历史6-"));
        assert!(history[23].starts_with("历史29-"));
        assert_eq!(history[24], "当前这句");
    }

    #[tokio::test]
    async fn token_mode_reads_at_most_the_largest_conversation_window() {
        // A generous budget over a 90 message transcript: with no override the read still stops
        // at 80 candidates instead of pulling the whole history into memory.
        let contents = telegram_turn_with_policy_limit(
            "ctx-token-inherit",
            context_config("tokens", 24, 200),
            None,
            90,
            4,
        )
        .await;
        let history: Vec<&str> = contents.iter().map(String::as_str).collect();
        assert_eq!(history.len(), 81, "80 candidates plus the current one");
        assert!(history[0].starts_with("历史10-"));
        assert_eq!(history[80], "当前这句");

        // An override of 4 caps the candidates before the budget is spent.
        let contents = telegram_turn_with_history(
            "ctx-token-override",
            context_config("tokens", 24, 200),
            4,
            90,
            4,
        )
        .await;
        let history: Vec<&str> = contents.iter().map(String::as_str).collect();
        assert_eq!(history.len(), 5, "4 candidates plus the current one");
        assert!(history[0].starts_with("历史86-"));
        assert_eq!(history[4], "当前这句");
    }

    #[tokio::test]
    async fn token_mode_caps_message_count_first_and_then_spends_the_token_budget() {
        // Budget is generous (8000 tokens), so only the conversation limit of 4 binds.
        let contents =
            telegram_turn_with_history("ctx-token-cap", context_config("tokens", 24, 8), 4, 6, 100)
                .await;
        let history: Vec<&str> = contents.iter().map(String::as_str).collect();
        assert_eq!(history.len(), 5, "4 history messages plus the current one");
        assert!(history[0].starts_with("历史2-"));
        assert_eq!(history[4], "当前这句");

        // Budget is tight (1000 tokens) and each history message costs ~452: two survive even
        // though the conversation would allow 80.
        let contents = telegram_turn_with_history(
            "ctx-token-budget",
            context_config("tokens", 24, 1),
            80,
            6,
            900,
        )
        .await;
        let history: Vec<&str> = contents.iter().map(String::as_str).collect();
        assert_eq!(history.len(), 3, "2 history messages plus the current one");
        assert!(history[0].starts_with("历史4-"));
        assert!(history[1].starts_with("历史5-"));
        assert_eq!(history[2], "当前这句");
    }

    #[tokio::test]
    async fn disabled_context_sends_no_history_but_still_sends_the_current_message() {
        let mut cfg = context_config("messages", 10, 8);
        cfg.context_enabled = false;
        let contents = telegram_turn_with_history("ctx-off", cfg, 80, 6, 4).await;
        assert_eq!(contents, vec!["当前这句".to_string()]);
    }

    /// The chat hot path applies the same scope rule the digest prompt and the memory search
    /// tool use: `allow_cross_chat_memory` decides whether another chat's memory can reach the
    /// model.
    #[tokio::test]
    async fn cross_chat_scope_decides_whether_other_chats_memories_reach_the_model() {
        let (db, _gateway, brain, ..) = harness("scope", Vec::new());
        let conv_a = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "group:-3001",
                "周五下班喝一杯",
                true,
                "小满",
            )
            .unwrap();
        let conv_b = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "group:-3002",
                "周末怪猎小分队",
                true,
                "老周",
            )
            .unwrap();
        db.create_lore(
            "周末怪猎小分队",
            ChannelKind::Telegram,
            "战术猫车",
            "被怪物打回营地",
            None,
            Some(&conv_b.id),
        )
        .unwrap();
        let current = db
            .append_message(&conv_a.id, None, "user", "小满", "昨天又战术猫车了")
            .unwrap();
        let mut policy = db
            .get_chat_policy(ChannelKind::Telegram, "group:-3001", true, "周五下班喝一杯")
            .unwrap();

        let open = brain
            .build_request_with_memory(&conv_a, Some(&policy), "小满", None, &current)
            .unwrap();
        assert!(open.req.system_prompt.contains("战术猫车"));
        assert!(!open.retrieved.refs.is_empty());

        policy.allow_cross_chat_memory = false;
        let scoped = brain
            .build_request_with_memory(&conv_a, Some(&policy), "小满", None, &current)
            .unwrap();
        assert!(
            !scoped.req.system_prompt.contains("战术猫车"),
            "a conversation with cross-chat memory off must not see another group's lore"
        );
        assert!(scoped.retrieved.refs.is_empty());
    }

    #[tokio::test]
    async fn inbound_namesake_recall_requires_account_and_policy() {
        let (db, gateway, brain, ..) = harness(
            "inbound-person-scope",
            vec![complete_text("未识别"), complete_text("已识别")],
        );
        set_chat_policy(&db, 10, false, false);
        let own = db.create_person("小明", None, "本人", "本群档案", &[]).unwrap();
        let other = db.create_person("小明", None, "他人", "另一位档案", &[]).unwrap();
        db.link_person_identity(&own.id, ChannelKind::Telegram, "local-user", "小明").unwrap();
        db.link_person_identity(&own.id, ChannelKind::Qq, "private-qq-user", "平台别名").unwrap();
        db.link_person_identity(&other.id, ChannelKind::Telegram, "outside-user", "小明").unwrap();

        for account in ["unrecognized-user", "local-user"] {
            let inbound = InboundMessage {
                sender_handle: Some(account.into()),
                ..private_inbound("我是小明，帮我看看")
            };
            assert!(brain.handle_inbound(inbound).await.unwrap().is_some());
        }
        let requests = gateway.requests();
        assert_eq!(requests.len(), 2);
        for req in &requests {
            assert!(!req.system_prompt.contains("另一位档案"));
            assert!(!req.system_prompt.contains("private-qq-user"));
        }
        assert!(!requests[0].system_prompt.contains("本群档案"));
        assert!(requests[1].system_prompt.contains("本群档案"));

        db.with_conn(|conn| {
            conn.execute_batch("ALTER TABLE chat_policies RENAME COLUMN allow_cross_chat_memory TO unavailable")?;
            Ok(())
        }).unwrap();
        assert!(brain.handle_inbound(private_inbound("我是小明")).await.is_err());
        assert_eq!(gateway.requests().len(), 2, "policy read failure must not call the model");
    }

    #[tokio::test]
    async fn inbound_save_person_passes_the_trusted_account_to_the_tool() {
        let db = Db::open_in_memory().unwrap();
        set_chat_policy(&db, 10, false, false);
        let other = db.create_person("小明", None, "群友", "原有摘要", &[]).unwrap();
        db.link_person_identity(&other.id, ChannelKind::Telegram, "outside-account", "小明").unwrap();
        let gateway = Arc::new(RecordingGateway::new(vec![
            complete_tool_calls(vec![LlmToolCall {
                id: "save-account".into(),
                name: "save_memory".into(),
                arguments: json!({
                    "kind": "person", "title": "小明", "person_target": "speaker",
                    "detail": "偏好手冲", "handle": "outside-account"
                }),
            }], ""),
            complete_text("记住了"),
        ]));
        let media = test_media("save-account");
        let tools = crate::tools::build_default_registry(db.clone(), gateway.clone(), media.clone());
        let brain = Brain::new(db.clone(), gateway.clone(), tools, media);
        let message = InboundMessage {
            sender_handle: Some("trusted-account".into()),
            ..private_inbound("请记住我偏好手冲")
        };
        assert_eq!(brain.handle_inbound(message).await.unwrap().unwrap().content, "记住了");
        let own = db.find_person_by_identity(ChannelKind::Telegram, "trusted-account").unwrap().unwrap();
        assert_eq!(own.summary, "偏好手冲");
        assert_ne!(own.id, other.id);
        assert_eq!(db.get_person(&other.id).unwrap().unwrap().summary, "原有摘要");
    }

    #[tokio::test]
    async fn inbound_lore_triggers_only_for_local_group_after_rename() {
        let (db, gateway, brain, ..) =
            harness("inbound-lore-scope", vec![complete_text("记得这个梗")]);
        let channel = ChannelKind::Telegram;
        let local = db
            .upsert_external_conversation(channel, "group-a", "旧茶会", true, "群友")
            .unwrap();
        let other = db
            .upsert_external_conversation(channel, "group-b", "新版茶会", true, "群友")
            .unwrap();
        for (group, phrase, owner) in [
            ("旧茶会", "本群暗号", Some(local.id.as_str())),
            ("新版茶会", "外群暗号", Some(other.id.as_str())),
            ("新版茶会", "历史暗号", None),
        ] {
            db.create_lore(group, channel, phrase, "测试含义", None, owner)
                .unwrap();
        }
        db.update_chat_policy(&UpdateChatPolicyRequest {
            channel,
            external_id: "group-a".to_string(),
            is_group: true,
            reply_mode: crate::types::ChatReplyMode::Smart,
            cooldown_seconds: 0,
            daily_proactive_limit: 20,
            quiet_hours_start: None,
            quiet_hours_end: None,
            trigger_keywords: None,
            context_history_limit: None,
            reply_length: None,
            custom_instruction: None,
            allow_tools: None,
            allow_image_gen: None,
            allow_routine_tools: None,
            enable_memory_digest: Some(false),
            allow_cross_chat_memory: Some(true),
        })
        .unwrap();
        let inbound = |content| InboundMessage {
            external_chat_id: "group-a".to_string(),
            chat_title: "新版茶会".to_string(),
            is_group: true,
            ..private_inbound(content)
        };

        for text in ["有人提到了外群暗号", "有人提到了历史暗号"] {
            assert!(brain.handle_inbound(inbound(text)).await.unwrap().is_none());
        }
        let reply = brain
            .handle_inbound(inbound("刚才用的是本群暗号"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.content, "记得这个梗");
        assert_eq!(gateway.requests().len(), 1);
    }

    // ── P2-07 image-read harness and regression ─────────────────────────────

    fn history_with_image_attachments(
        attachment: &AttachmentDto,
        count: usize,
    ) -> Vec<ChatMessageDto> {
        (0..count)
            .map(|i| ChatMessageDto {
                id: format!("hist-{i}"),
                conversation_id: "c1".to_string(),
                sender_role: if i % 2 == 0 {
                    "user".to_string()
                } else {
                    "assistant".to_string()
                },
                sender_name: "Clara".to_string(),
                content: format!("历史图片消息 {i}"),
                sent_at: "刚刚".to_string(),
                memory_refs: Vec::new(),
                tool_calls: Vec::new(),
                attachments: vec![attachment.clone()],
                reply_to: None,
                sender_handle: None,
                delivery_status: None,
            })
            .collect()
    }

    #[test]
    #[ignore = "benchmark harness: cargo test bench_p2_07 -- --ignored --nocapture --test-threads=1"]
    fn bench_p2_07_image_reads() {
        const HISTORY: usize = 24; // default context_message_count
        let media = test_media("bench-image");
        let attachment = media
            .save_image(b"fake-png-bytes", Some("image/png"), Some("shot.png"))
            .unwrap();
        let history = history_with_image_attachments(&attachment, HISTORY);

        let before = media.image_reads.load(Ordering::SeqCst);
        let text_only = build_history_turns(history.clone(), false, false, &media);
        let text_only_reads = media.image_reads.load(Ordering::SeqCst) - before;

        let before = media.image_reads.load(Ordering::SeqCst);
        let vision = build_history_turns(history, false, true, &media);
        let vision_reads = media.image_reads.load(Ordering::SeqCst) - before;

        println!("\n=== P2-07 image reads for a {HISTORY}-message history with one image each ===");
        println!("text-only model (supports_images=false): turn_image calls = {text_only_reads}");
        println!("vision model (supports_images=true):    turn_image calls = {vision_reads}");

        assert!(text_only.iter().all(|t| t.images.is_empty()));
        assert!(text_only[0].content.ends_with("[图片]"));
        assert_eq!(vision.iter().map(|t| t.images.len()).sum::<usize>(), 6);
        assert_eq!(vision_reads, 6);
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[test]
    fn text_only_history_never_reads_image_files() {
        let media = test_media("text-only-history");
        let attachment = media
            .save_image(b"fake-png-bytes", Some("image/png"), Some("shot.png"))
            .unwrap();
        let history = history_with_image_attachments(&attachment, 6);

        let before = media.image_reads.load(Ordering::SeqCst);
        let turns = build_history_turns(history.clone(), false, false, &media);
        let reads = media.image_reads.load(Ordering::SeqCst) - before;
        assert_eq!(reads, 0, "a text-only model must not read image files");
        for turn in &turns {
            assert!(turn.images.is_empty());
            assert!(turn.content.ends_with("[图片]"), "{}", turn.content);
        }

        // The same history still reaches a vision model image by image.
        let before = media.image_reads.load(Ordering::SeqCst);
        let vision = build_history_turns(history, false, true, &media);
        assert_eq!(media.image_reads.load(Ordering::SeqCst) - before, 6);
        assert!(vision.iter().all(|t| t.images.len() == 1));
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[test]
    fn chat_images_use_fallback_or_relay_and_prioritize_current_turn() {
        use crate::types::{
            InputModality, ModelConfigDto, ModelRolePolicyDto, ModelTargetDto, ProviderProtocol,
        };
        let (db, _, brain, _, _, media) = harness("image-policy", Vec::new());
        let mut text = ModelConfigDto::conservative_gpt56_sol("text", "test");
        text.input_modalities = vec![InputModality::Text];
        let vision = ModelConfigDto::conservative_gpt56_sol("vision", "test");
        let provider = db
            .create_provider(
                "test",
                ProviderProtocol::OpenaiCompletions,
                "http://127.0.0.1:1",
                "test-key",
                &[text, vision],
            )
            .unwrap();
        let target = ModelTargetDto {
            provider_id: provider.id.clone(),
            model: "vision".into(),
        };
        let conv = db.create_web_conversation(Some("图片预算")).unwrap();
        let a = media.save_image(b"a", Some("image/png"), None).unwrap();
        let b = media.save_image(b"b", Some("image/jpeg"), None).unwrap();
        let append = |caption: &str, attachments: &[AttachmentDto]| {
            db.append_message_with_attachments(
                &conv.id,
                None,
                "user",
                "你",
                None,
                caption,
                attachments,
                None,
            )
            .unwrap()
        };
        for i in 0..7 {
            append(&format!("历史{i}"), std::slice::from_ref(&a));
        }
        let current = append("现在", &[b, a]);
        for policy in [
            ModelRolePolicyDto {
                fallbacks: vec![target.clone()],
                ..Default::default()
            },
            ModelRolePolicyDto {
                vision_model: Some(target),
                ..Default::default()
            },
        ] {
            db.update_model_role_with_policy(
                ModelRole::Chat,
                Some(&provider.id),
                Some("text"),
                Some(&policy),
            )
            .unwrap();
            assert!(
                !role_uses_images(&db, ModelRole::Memory),
                "Memory must not inherit Chat policy"
            );
            let req = brain
                .build_request_with_memory(&conv, None, "你", None, &current)
                .unwrap()
                .req;
            assert_eq!(req.messages.len(), 8);
            assert_eq!(req.messages[0].content, "历史0 [图片]");
            assert!(req.messages[..3].iter().all(|m| m.images.is_empty()));
            assert!(req.messages[3..7].iter().all(|m| m.images.len() == 1));
            let last = &req.messages[7];
            assert_eq!(last.content, "现在");
            assert_eq!(last.images.len(), 2);
            assert_eq!(last.images[0].data_base64, "Yg==");
            assert_eq!(last.images[1].data_base64, "YQ==");
        }
        let _ = std::fs::remove_dir_all(media.dir());
    }

    #[tokio::test]
    async fn text_only_chat_request_never_reads_history_image_files() {
        let (db, _gateway, brain, _calls, _inputs, media) =
            harness("text-only-request", Vec::new());
        let conv = db.create_web_conversation(Some("纯文本模型")).unwrap();
        let attachment = media
            .save_image(b"fake-png-bytes", Some("image/png"), Some("shot.png"))
            .unwrap();
        for i in 0..3 {
            db.append_message_with_attachments(
                &conv.id,
                None,
                if i % 2 == 0 { "user" } else { "assistant" },
                "你",
                None,
                "看看这张图",
                std::slice::from_ref(&attachment),
                None,
            )
            .unwrap();
        }
        let current = db
            .append_message_with_attachments(
                &conv.id,
                None,
                "user",
                "你",
                None,
                "这张呢",
                std::slice::from_ref(&attachment),
                None,
            )
            .unwrap();

        let before = media.image_reads.load(Ordering::SeqCst);
        let prepared = brain
            .build_request_with_memory(&conv, None, "你", None, &current)
            .unwrap();
        let reads = media.image_reads.load(Ordering::SeqCst) - before;
        assert_eq!(
            reads, 0,
            "no provider configured means a text-only chat model"
        );
        assert!(prepared.req.messages.iter().all(|t| t.images.is_empty()));
        assert!(
            prepared
                .req
                .messages
                .last()
                .is_some_and(|t| t.content.ends_with("[图片]"))
        );
        let _ = std::fs::remove_dir_all(media.dir());
    }

    // ── P2-08 concurrent DB boundary harness ────────────────────────────────

    /// Answers every call immediately so the measured latency is the app + SQLite work itself.
    struct BenchLlm;

    #[async_trait]
    impl LlmGateway for BenchLlm {
        async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
            Ok(Box::pin(futures_util::stream::iter(vec![Ok(
                LlmStreamEvent::TextDelta("基准回复".to_string()),
            )])))
        }

        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
            // A complete digest payload with one record of each kind, so the measured digest
            // also takes the person / lore / episode write paths on every batch.
            Ok(concat!(
                "{\"people_updates\":[{\"name\":\"基准提炼人物\",\"nickname\":\"提炼昵称\",",
                "\"relationship\":\"朋友\",\"summary\":\"提炼简介\",\"traits\":[\"基准标签\"],",
                "\"handle\":\"bench-digest-handle\",\"memories\":[\"提炼记忆一\"]}],",
                "\"lore_updates\":[{\"phrase\":\"提炼群梗\",\"meaning\":\"提炼含义\",",
                "\"origin\":\"提炼来源\"}],",
                "\"episode_updates\":[{\"title\":\"提炼话题\",\"scope_label\":\"提炼范围\",",
                "\"summary\":\"提炼摘要\",\"status\":\"open\"}]}"
            )
            .to_string())
        }

        async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
            Ok(LlmTurnOutput {
                text: "基准定时消息".to_string(),
                tool_calls: Vec::new(),
            })
        }

        async fn generate_image(
            &self,
            _prompt: &str,
            _size: Option<&str>,
        ) -> AppResult<GeneratedImage> {
            Err(AppError::BadRequest("not used".to_string()))
        }

        async fn test_provider(&self, _provider: &ProviderRecord) -> AppResult<String> {
            Ok("ok".to_string())
        }
    }

    fn report_task(name: &str, samples: &[f64], errors: &[String]) {
        let max = samples.iter().cloned().fold(0.0_f64, f64::max);
        let mut sorted = samples.to_vec();
        sorted.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        let p50 = sorted[sorted.len() / 2];
        println!(
            "{name:<22} p50={p50:>8.2}ms max={max:>8.2}ms errors={}",
            errors.len()
        );
        for (i, e) in errors.iter().enumerate() {
            println!("    error[{i}]: {e}");
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[ignore = "benchmark harness: cargo test bench_p2_08 -- --ignored --nocapture --test-threads=1"]
    async fn bench_p2_08_concurrent_db_boundary() {
        const REPEATS: usize = 3;
        const CONFIG_READS: usize = 50;
        const APPEND_SAMPLES: usize = 100;

        let dir = std::env::temp_dir().join(format!(
            "bebot-bench-p2-08-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("bench.db")).unwrap();
        let d = crate::db::bench_data::seed(&db);

        // The background message-count trigger is switched off so the only digest work is the
        // task joined below; every other digest setting stays at its default.
        let digest_cfg = crate::types::MemoryDigestConfigDto {
            message_trigger_enabled: false,
            ..Default::default()
        };
        db.update_memory_digest_config(&digest_cfg).unwrap();

        let llm: Arc<dyn LlmGateway> = Arc::new(BenchLlm);
        let media = MediaStore::new(dir.join("media"));
        let tools = crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        let brain = Brain::new(db.clone(), llm.clone(), tools, media);
        let channels = crate::channels::ChannelManager::new(db.clone(), brain.clone());
        let routine = db
            .create_routine(&crate::types::UpsertRoutineRequest {
                name: "基准定时任务".to_string(),
                conversation_id: d.web_conversation_id.clone(),
                schedule_kind: RoutineScheduleKind::Daily,
                schedule_spec: "09:00".to_string(),
                prompt: "提醒我喝水".to_string(),
                enabled: Some(true),
            })
            .unwrap();
        let web_conv_id = d.web_conversation_id.clone();

        println!(
            "\n=== P2-08 concurrent chat / digest / config-read / routine on one SQLite file ==="
        );
        println!(
            "dataset: people={} identities={} person_memories={} lore={} episodes={} messages={} web_history={}",
            crate::db::bench_data::PEOPLE,
            crate::db::bench_data::PEOPLE * crate::db::bench_data::IDENTITIES_PER_PERSON,
            crate::db::bench_data::PEOPLE * crate::db::bench_data::MEMORIES_PER_PERSON,
            crate::db::bench_data::LORE_ROWS,
            crate::db::bench_data::EPISODE_ROWS,
            d.messages,
            crate::db::bench_data::WEB_MESSAGES,
        );
        println!(
            "runtime: multi_thread worker_threads=4, repeats={REPEATS}, config_read_loops={CONFIG_READS}"
        );

        let mut chat_ms = Vec::new();
        let mut digest_ms = Vec::new();
        let mut config_ms = Vec::new();
        let mut routine_ms = Vec::new();
        let mut chat_errs = Vec::new();
        let mut digest_errs = Vec::new();
        let mut config_errs = Vec::new();
        let mut routine_errs = Vec::new();
        let mut lock_waits = Vec::new();
        let mut db_calls = Vec::new();

        for repeat in 0..REPEATS {
            crate::db::bench::reset();
            let wall_started = std::time::Instant::now();

            let chat = async {
                let started = std::time::Instant::now();
                let mut stream = brain.run_web_turn(
                    web_conv_id.clone(),
                    "你".to_string(),
                    format!("基准提问 {repeat}"),
                    Vec::new(),
                    None,
                );
                let mut err = None;
                let mut finished = false;
                while let Some(ev) = stream.next().await {
                    match ev {
                        BrainStreamEvent::Error(e) => {
                            err = Some(e);
                            break;
                        }
                        BrainStreamEvent::Done { .. } => finished = true,
                        _ => {}
                    }
                }
                if err.is_none() && !finished {
                    err = Some("chat stream ended without Done".to_string());
                }
                (started.elapsed().as_secs_f64() * 1e3, err)
            };
            let digest = async {
                let started = std::time::Instant::now();
                let result = brain
                    .digest()
                    .backfill_range(&web_conv_id, "2026-01-01T00:00:00+00:00", None)
                    .await;
                (
                    started.elapsed().as_secs_f64() * 1e3,
                    result.err().map(|e| e.to_string()),
                )
            };
            let config_reads = async {
                let started = std::time::Instant::now();
                let mut err = None;
                for _ in 0..CONFIG_READS {
                    if let Err(e) = db.get_soul_config() {
                        err = Some(e.to_string());
                        break;
                    }
                    if let Err(e) =
                        db.get_chat_policy(ChannelKind::Web, &web_conv_id, false, "基准网页对话")
                    {
                        err = Some(e.to_string());
                        break;
                    }
                    if let Err(e) = db.get_memory_digest_config() {
                        err = Some(e.to_string());
                        break;
                    }
                }
                (started.elapsed().as_secs_f64() * 1e3, err)
            };
            let routine_run = async {
                let started = std::time::Instant::now();
                let result = crate::core::routine::execute_and_deliver_routine(
                    &db,
                    &brain,
                    &channels,
                    &routine,
                    crate::core::routine::RoutineTrigger::Manual,
                )
                .await;
                (
                    started.elapsed().as_secs_f64() * 1e3,
                    result.err().map(|e| e.to_string()),
                )
            };

            let (chat_out, digest_out, config_out, routine_out) =
                tokio::join!(chat, digest, config_reads, routine_run);
            let wall_ms = wall_started.elapsed().as_secs_f64() * 1e3;
            let snap = crate::db::bench::snapshot();

            chat_ms.push(chat_out.0);
            if let Some(e) = chat_out.1 {
                chat_errs.push(e);
            }
            digest_ms.push(digest_out.0);
            if let Some(e) = digest_out.1 {
                digest_errs.push(e);
            }
            config_ms.push(config_out.0);
            if let Some(e) = config_out.1 {
                config_errs.push(e);
            }
            routine_ms.push(routine_out.0);
            if let Some(e) = routine_out.1 {
                routine_errs.push(e);
            }
            lock_waits.push(snap.lock_wait_nanos as f64 / 1e6);
            db_calls.push(snap.db_calls);

            println!(
                "repeat {}: chat={:.2}ms digest={:.2}ms config={:.2}ms routine={:.2}ms wall={:.2}ms db_calls={} lock_wait={:.2}ms",
                repeat + 1,
                chat_out.0,
                digest_out.0,
                config_out.0,
                routine_out.0,
                wall_ms,
                snap.db_calls,
                snap.lock_wait_nanos as f64 / 1e6
            );
        }

        println!("\nper-task latency over {REPEATS} concurrent runs:");
        report_task("chat_turn", &chat_ms, &chat_errs);
        report_task("memory_digest", &digest_ms, &digest_errs);
        report_task("config_reads", &config_ms, &config_errs);
        report_task("routine_run", &routine_ms, &routine_errs);
        println!("db_calls per run: {db_calls:?}\nmutex wait per run (ms): {lock_waits:?}");

        // Single-operation latency with nothing else running.
        let mut append_us = Vec::new();
        for i in 0..APPEND_SAMPLES {
            let started = std::time::Instant::now();
            db.append_message_with_attachments(
                &web_conv_id,
                None,
                "user",
                "你",
                None,
                &format!("单条追加 {i}"),
                &[],
                None,
            )
            .unwrap();
            append_us.push(started.elapsed().as_secs_f64() * 1e6);
        }
        append_us.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
        println!(
            "\nsingle message append (no concurrency, {APPEND_SAMPLES} samples): p50={:.1}us p95={:.1}us max={:.1}us",
            append_us[APPEND_SAMPLES / 2],
            append_us[APPEND_SAMPLES * 95 / 100],
            append_us[APPEND_SAMPLES - 1]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    #[ignore = "benchmark harness: cargo test bench_hot_path_suite -- --ignored --nocapture --test-threads=1"]
    fn bench_hot_path_suite() {
        let dir = std::env::temp_dir().join(format!(
            "bebot-bench-hot-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("bench.db")).unwrap();
        let d = crate::db::bench_data::seed(&db);
        let big_conv = db.get_conversation(&d.big_conversation_id).unwrap().unwrap();
        let web_conv = db.get_conversation(&d.web_conversation_id).unwrap().unwrap();
        let scope = MemoryScope::new(&db, &big_conv, true).unwrap();

        let token = "bench-session-token-0123456789abcdef";
        let expires = (chrono::Utc::now() + chrono::Duration::days(30)).to_rfc3339();
        db.create_session(token, &expires).unwrap();

        fn bench_us(iters: usize, mut f: impl FnMut()) -> (f64, f64) {
            f(); // warmup
            let mut samples = Vec::with_capacity(iters);
            for _ in 0..iters {
                let t0 = std::time::Instant::now();
                f();
                samples.push(t0.elapsed().as_secs_f64() * 1e6);
            }
            samples.sort_by(|a, b| a.partial_cmp(b).unwrap());
            let mean = samples.iter().sum::<f64>() / samples.len() as f64;
            (mean, samples[samples.len() / 2])
        }

        let (m_ret, p_ret) = bench_us(50, || {
            let r = retrieve_hot_context(
                &db,
                &big_conv,
                "基准人物 001",
                Some("tg_user_001"),
                "今天聊聊基准话题和群梗测试 Rust 异步性能优化方案",
                &scope,
            )
            .unwrap();
            assert!(!r.refs.is_empty());
        });
        let (m_sess, p_sess) = bench_us(500, || {
            assert!(db.validate_session(token).unwrap());
        });
        let (m_ment, p_ment) = bench_us(20, || {
            let m = resolve_conversation_mentions(&db, &big_conv, Some(("基准人物 001", "tg_user_001"))).unwrap();
            assert!(!m.prompt_labels.is_empty());
        });
        let (m_cfg, p_cfg) = bench_us(500, || {
            let _ = db.get_soul_config().unwrap();
            let _ = db.get_memory_digest_config().unwrap();
            let _ = db.get_chat_policy(ChannelKind::Web, &web_conv.id, false, &web_conv.title).unwrap();
        });

        println!("\n=== Hot Path Suite (400 people / 400 lore / 400 episodes / 4400 msgs) ===");
        println!("retrieve_hot_context          mean={m_ret:>9.1}us  p50={p_ret:>9.1}us");
        println!("validate_session              mean={m_sess:>9.1}us  p50={p_sess:>9.1}us");
        println!("resolve_conversation_mentions mean={m_ment:>9.1}us  p50={p_ment:>9.1}us");
        println!("config_bundle_read (3 reads)  mean={m_cfg:>9.1}us  p50={p_cfg:>9.1}us");

        let _ = std::fs::remove_dir_all(&dir);
    }

    // ── Image reply default: quote the original message when configured ─────────

    struct ImageScriptGateway {
        step: AtomicUsize,
    }

    #[async_trait]
    impl LlmGateway for ImageScriptGateway {
        async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
            let turn = self.step.fetch_add(1, Ordering::SeqCst);
            let events = if turn.is_multiple_of(2) {
                vec![Ok(LlmStreamEvent::ToolCalls(vec![LlmToolCall {
                    id: format!("call_img_{turn}"),
                    name: "generate_image".to_string(),
                    arguments: json!({ "prompt": "一只橘猫" }),
                }]))]
            } else {
                vec![Ok(LlmStreamEvent::TextDelta("画好啦".to_string()))]
            };
            Ok(Box::pin(futures_util::stream::iter(events)))
        }

        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
            Ok(String::new())
        }

        async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
            let turn = self.step.fetch_add(1, Ordering::SeqCst);
            if turn.is_multiple_of(2) {
                Ok(LlmTurnOutput {
                    text: String::new(),
                    tool_calls: (0..2).map(|index| LlmToolCall {
                        id: format!("call_img_{turn}_{index}"),
                        name: "generate_image".to_string(),
                        arguments: json!({ "prompt": "一只橘猫" }),
                    }).collect(),
                })
            } else {
                Ok(LlmTurnOutput {
                    text: "画好啦".to_string(),
                    tool_calls: Vec::new(),
                })
            }
        }

        async fn generate_image(
            &self,
            _prompt: &str,
            _size: Option<&str>,
        ) -> AppResult<GeneratedImage> {
            Ok(GeneratedImage {
                bytes: vec![1, 2, 3],
                mime_type: "image/png".to_string(),
                revised_prompt: None,
            })
        }

        async fn test_provider(&self, _provider: &ProviderRecord) -> AppResult<String> {
            Ok("ok".to_string())
        }
    }

    fn image_brain(tag: &str) -> (Db, Brain, std::path::PathBuf) {
        let db = Db::open_in_memory().unwrap();
        let llm: Arc<dyn LlmGateway> = Arc::new(ImageScriptGateway {
            step: AtomicUsize::new(0),
        });
        let media_dir = std::env::temp_dir().join(format!(
            "bebot-img-reply-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        ));
        let media = MediaStore::new(media_dir.clone());
        let tools = crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        let brain = Brain::new(db.clone(), llm, tools, media);
        (db, brain, media_dir)
    }

    fn set_image_reply_to_original(db: &Db, brain: &Brain, value: &str) {
        crate::core::tool::update_tool_setting(
            db,
            brain.tools(),
            crate::db::soul::TOOL_GENERATE_IMAGE,
            &crate::types::UpdateToolSettingRequest {
                enabled: None,
                config: Some(std::collections::BTreeMap::from([(
                    "reply_to_original".to_string(),
                    Some(value.to_string()),
                )])),
            },
        )
        .unwrap();
    }

    #[tokio::test]
    async fn external_image_reply_quotes_original_only_when_configured() {
        let (db, brain, media_dir) = image_brain("inbound-quote");

        let conv = db.upsert_external_conversation(ChannelKind::Telegram, "chat-1", "私聊", false, "小明").unwrap();
        let reply = brain
            .handle_inbound(private_inbound("画只猫"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reply.media_paths.len(), 1);
        let stored = db.list_messages(&conv.id, 10).unwrap().pop().unwrap();
        assert_eq!(stored.id, reply.message_id);
        assert_eq!(stored.content, "画好啦");
        assert_eq!(stored.attachments.len(), 1);
        assert_eq!(brain.media().paths_for(&stored.attachments), reply.media_paths);
        assert_eq!(fs::read(&reply.media_paths[0]).unwrap(), [1, 2, 3]);
        assert!(reply.reply_to_original, "default config quotes the original message");

        set_image_reply_to_original(&db, &brain, "false");
        let reply = brain
            .handle_inbound(private_inbound("再画一只"))
            .await
            .unwrap()
            .unwrap();
        assert!(!reply.media_paths.is_empty());
        assert!(
            !reply.reply_to_original,
            "disabled config stops quoting image replies"
        );

        let _ = std::fs::remove_dir_all(&media_dir);
    }

    #[tokio::test]
    async fn routine_image_reply_persists_deduplicated_media_with_plain_text() {
        let (db, brain, media_dir) = image_brain("routine");
        let conv = db.create_web_conversation(Some("定时画画")).unwrap();
        let routine = db.create_routine(&crate::types::UpsertRoutineRequest {
            name: "定时画画".to_string(),
            conversation_id: conv.id.clone(),
            schedule_kind: RoutineScheduleKind::Daily,
            schedule_spec: "09:00".to_string(),
            prompt: "画只猫".to_string(),
            enabled: Some(true),
        }).unwrap();

        let (reply, paths) = brain.run_routine(&routine).await.unwrap();
        assert_eq!(reply.content, "画好啦");
        assert_eq!(reply.tool_calls.len(), 2);
        assert_eq!(reply.attachments.len(), 1);
        assert_eq!(paths.len(), 1);
        assert_eq!(fs::read(&paths[0]).unwrap(), [1, 2, 3]);
        let stored = db.list_messages(&conv.id, 10).unwrap().pop().unwrap();
        assert_eq!(stored.id, reply.id);
        assert_eq!(stored.attachments, reply.attachments);
        fs::remove_dir_all(media_dir).unwrap();
    }

    #[tokio::test]
    async fn web_image_reply_attaches_quote_of_user_message_when_configured() {
        let (db, brain, media_dir) = image_brain("web-quote");
        let conv = db.create_web_conversation(Some("画画")).unwrap();

        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "画只猫".to_string(),
            Vec::new(),
            None,
        );
        let mut done = None;
        while let Some(ev) = stream.next().await {
            if let BrainStreamEvent::Done { message } = ev {
                done = Some(message);
            }
        }
        let msg = done.expect("web turn should finish");
        assert_eq!(msg.content, "画好啦");
        assert_eq!(msg.attachments.len(), 1);
        let path = brain.media().path_for(&msg.attachments[0]).unwrap();
        assert_eq!(fs::read(path).unwrap(), [1, 2, 3]);
        let stored = db.list_messages(&conv.id, 10).unwrap().pop().unwrap();
        assert_eq!(stored.id, msg.id);
        assert_eq!(stored.attachments, msg.attachments);
        let quote = msg
            .reply_to
            .expect("image reply quotes the user message by default");
        assert_eq!(quote.sender_name, "你");
        assert_eq!(quote.snippet, "画只猫");

        set_image_reply_to_original(&db, &brain, "false");
        let mut stream = brain.run_web_turn(
            conv.id.clone(),
            "你".to_string(),
            "再画一只".to_string(),
            Vec::new(),
            None,
        );
        let mut done = None;
        while let Some(ev) = stream.next().await {
            if let BrainStreamEvent::Done { message } = ev {
                done = Some(message);
            }
        }
        assert!(done.expect("web turn should finish").reply_to.is_none());

        let _ = std::fs::remove_dir_all(&media_dir);
    }

    #[test]
    fn parses_leading_reply_mode_directives_cleanly() {
        assert_eq!(
            parse_reply_mode_directive("[[reply]] 收到啦"),
            (Some(true), "收到啦".to_string())
        );
        assert_eq!(
            parse_reply_mode_directive("  [[PLAIN]]\n哈哈确实"),
            (Some(false), "哈哈确实".to_string())
        );
        assert_eq!(
            parse_reply_mode_directive("普通内容 [[reply]] 在中间不动"),
            (None, "普通内容 [[reply]] 在中间不动".to_string())
        );
        assert_eq!(
            parse_reply_mode_directive("[[plain]]   "),
            (Some(false), String::new())
        );
    }

    #[tokio::test]
    async fn inbound_reply_resolves_reply_mode_and_native_mentions_safely() {
        let db = Db::open_in_memory().unwrap();
        // Participant A: archived with memory name, nickname, and platform display name.
        let p_a = db
            .create_person("阿强", Some("强哥"), "群友", "爱打桌游", &[])
            .unwrap();
        db.link_person_identity(&p_a.id, ChannelKind::Qq, "10001", "群里的阿强")
            .unwrap();

        // Participant B & C: share the same ambiguous display name "小明", distinct handles.
        let p_b = db
            .create_person("小明", Some("明哥"), "群友", "", &[])
            .unwrap();
        db.link_person_identity(&p_b.id, ChannelKind::Qq, "10002", "小明A")
            .unwrap();

        // Person D: exists only in memory (another channel/chat), never spoke in this QQ group.
        let p_d = db
            .create_person("小满", Some("满满"), "朋友", "", &[])
            .unwrap();
        db.link_person_identity(&p_d.id, ChannelKind::Telegram, "@xiaoman", "小满")
            .unwrap();

        // Seed existing QQ group participants.
        let conv = db
            .upsert_external_conversation(
                ChannelKind::Qq,
                "group:999001",
                "周末开黑群",
                true,
                "阿强",
            )
            .unwrap();
        db.append_message_with_attachments(
            &conv.id,
            Some("m1"),
            "user",
            "小明",
            Some("10002"),
            "我先到了",
            &[],
            None,
        )
        .unwrap();
        db.append_message_with_attachments(
            &conv.id,
            Some("m2"),
            "user",
            "小明",
            Some("10003"),
            "我也到了",
            &[],
            None,
        )
        .unwrap();
        // Set group policy to Active so non-mentioned message also triggers a reply.
        db.update_chat_policy(&crate::types::UpdateChatPolicyRequest {
            channel: ChannelKind::Qq,
            external_id: "group:999001".to_string(),
            is_group: true,
            reply_mode: crate::types::ChatReplyMode::Active,
            cooldown_seconds: 0,
            daily_proactive_limit: 50,
            quiet_hours_start: None,
            quiet_hours_end: None,
            trigger_keywords: None,
            enable_memory_digest: Some(false),
            reply_length: None,
            allow_tools: None,
            allow_image_gen: None,
            allow_routine_tools: None,
            allow_cross_chat_memory: None,
            context_history_limit: None,
            custom_instruction: None,
        })
        .unwrap();

        let gateway = Arc::new(RecordingGateway::new(vec![
            // Turn 1: explicit [[plain]] on mentioned group msg + @memory_name, @nickname, @ambiguous, @outsider
            complete_text("[[plain]] 找 @阿强 和 @强哥，顺便问下 @小明 和 @小满"),
            // Turn 2: unmentioned group chime-in without tag defaults to plain (no quote)
            complete_text("哈哈笑死，叫上 @群里的阿强 一起"),
            // Turn 3: unmentioned group chime-in with explicit [[reply]] quotes triggering msg
            complete_text("[[reply]] @明哥 说的对"),
        ]));
        let brain = Brain::new(
            db.clone(),
            gateway.clone(),
            ToolRegistry::new(),
            MediaStore::open(std::env::temp_dir().join("bebot-mention-test"), db.clone()),
        );

        let group_msg = |ext_id: &str, text: &str, mentioned: bool| InboundMessage {
            received_at: chrono::Utc::now(),
            channel: ChannelKind::Qq,
            channel_account_id: None,
            external_chat_id: "group:999001".to_string(),
            chat_title: "周末开黑群".to_string(),
            is_group: true,
            external_message_id: Some(ext_id.to_string()),
            sender_name: "群里的阿强".to_string(),
            sender_handle: Some("10001".to_string()),
            content: text.to_string(),
            attachments: Vec::new(),
            mentioned_or_replied: mentioned,
            reply_to: None,
        };

        // Turn 1: [[plain]] overrides mentioned group default; resolves @阿强 and @强哥,
        // ignores ambiguous @小明 and non-participant @小满.
        let r1 = brain
            .handle_inbound(group_msg("m3", "@BeBot 叫一下大家", true))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(r1.content, "找 @阿强 和 @强哥，顺便问下 @小明 和 @小满");
        assert!(!r1.reply_to_original, "[[plain]] disables quoting even when mentioned");
        assert!(
            r1.mentions.contains(&OutboundMention {
                name: "阿强".to_string(),
                handle: "10001".to_string(),
            })
        );
        assert!(
            r1.mentions.contains(&OutboundMention {
                name: "强哥".to_string(),
                handle: "10001".to_string(),
            })
        );
        assert!(
            !r1.mentions.iter().any(|m| m.name == "小明"),
            "ambiguous same-name participants must never be guessed"
        );
        assert!(
            !r1.mentions.iter().any(|m| m.name == "小满"),
            "people only in cross-chat memory must not resolve as group mentions"
        );
        let stored1 = db.list_messages(&conv.id, 10).unwrap().pop().unwrap();
        assert!(stored1.reply_to.is_none());

        // Turn 2: unmentioned group chime-in without directive defaults to plain send,
        // and resolves platform display_name alias `@群里的阿强`.
        let r2 = brain
            .handle_inbound(group_msg("m4", "今晚开黑吗", false))
            .await
            .unwrap()
            .unwrap();
        assert!(!r2.reply_to_original, "casual group chime-in defaults to plain");
        assert_eq!(
            r2.mentions,
            vec![OutboundMention {
                name: "群里的阿强".to_string(),
                handle: "10001".to_string(),
            }]
        );

        // Turn 3: explicit [[reply]] quotes triggering msg and persists reply_to snapshot;
        // resolves unambiguous nickname `@明哥` of one of the two 小明s.
        let r3 = brain
            .handle_inbound(group_msg("m5", "我觉得行", false))
            .await
            .unwrap()
            .unwrap();
        assert!(r3.reply_to_original, "[[reply]] quotes the triggering message");
        assert_eq!(r3.content, "@明哥 说的对");
        assert_eq!(
            r3.mentions,
            vec![OutboundMention {
                name: "明哥".to_string(),
                handle: "10002".to_string(),
            }]
        );
        let stored3 = db.list_messages(&conv.id, 10).unwrap().pop().unwrap();
        assert_eq!(stored3.reply_to.as_ref().map(|q| q.snippet.as_str()), Some("我觉得行"));

        // Prompt includes delivery mode instructions and only unambiguous group members.
        let reqs = gateway.requests.lock().unwrap();
        assert!(reqs[0].system_prompt.contains("[[reply]]"));
        assert!(reqs[0].system_prompt.contains("[[plain]]"));
        assert!(reqs[0].system_prompt.contains("本群可直接 @ 的成员："));
        assert!(reqs[0].system_prompt.contains("阿强"));
        assert!(!reqs[0].system_prompt.contains("本群可直接 @ 的成员：小满"));
    }

    #[tokio::test]
    async fn inbound_streaming_broadcasts_thinking_deltas_and_failure() {
        struct StreamingInboundGateway {
            steps: std::sync::Mutex<std::collections::VecDeque<Vec<AppResult<LlmStreamEvent>>>>,
        }

        #[async_trait::async_trait]
        impl LlmGateway for StreamingInboundGateway {
            fn prefers_inbound_stream(&self) -> bool {
                true
            }

            async fn chat_stream(&self, _req: LlmRequest) -> AppResult<crate::core::llm::LlmStream> {
                let events = self.steps.lock().unwrap().pop_front().unwrap_or_default();
                Ok(Box::pin(futures_util::stream::iter(events)))
            }

            async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
                unreachable!()
            }

            async fn chat_complete_turn(
                &self,
                _req: LlmRequest,
            ) -> AppResult<crate::core::llm::LlmTurnOutput> {
                unreachable!()
            }

            async fn generate_image(
                &self,
                _prompt: &str,
                _size: Option<&str>,
            ) -> AppResult<crate::core::llm::GeneratedImage> {
                unreachable!()
            }

            async fn test_provider(&self, _provider: &crate::db::ProviderRecord) -> AppResult<String> {
                unreachable!()
            }
        }

        let db = Db::open_in_memory().unwrap();
        let gateway = Arc::new(StreamingInboundGateway {
            steps: std::sync::Mutex::new(
                vec![
                    vec![
                        Ok(LlmStreamEvent::TextDelta("[[re".to_string())),
                        Ok(LlmStreamEvent::TextDelta("ply]] ".to_string())),
                        Ok(LlmStreamEvent::TextDelta("慢慢".to_string())),
                        Ok(LlmStreamEvent::TextDelta("揭露".to_string())),
                    ],
                    vec![
                        Ok(LlmStreamEvent::TextDelta("一半".to_string())),
                        Err(AppError::Upstream("上游流中断".to_string())),
                    ],
                ]
                .into(),
            ),
        });
        let brain = Brain::new(
            db.clone(),
            gateway,
            ToolRegistry::new(),
            MediaStore::open(std::env::temp_dir().join("bebot-live-stream-test"), db.clone()),
        );
        let mut rx = brain.live().subscribe();

        // Turn 1: succeeds while hiding `[[reply]] ` from streamed deltas.
        let reply = brain
            .handle_inbound(private_inbound("第一句"))
            .await
            .unwrap()
            .unwrap();
        assert!(reply.reply_to_original);
        assert_eq!(reply.content, "慢慢揭露");

        let mut events1 = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            events1.push(ev);
        }
        assert!(events1.iter().any(|ev| matches!(ev, crate::core::live::LiveReplyEvent::Message { .. })));
        assert!(events1.iter().any(|ev| matches!(
            ev,
            crate::core::live::LiveReplyEvent::Snapshot(s)
                if s.phase == crate::types::LiveReplyPhase::Thinking
        )));
        let streamed_text: String = events1
            .iter()
            .filter_map(|ev| match ev {
                crate::core::live::LiveReplyEvent::Delta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(streamed_text, "慢慢揭露");
        assert!(events1.iter().any(|ev| matches!(
            ev,
            crate::core::live::LiveReplyEvent::Done { message, .. } if message.content == "慢慢揭露"
        )));

        // Turn 2: fails mid-stream and broadcasts error without leaving stuck snapshot.
        let err = brain.handle_inbound(private_inbound("第二句")).await.unwrap_err();
        assert!(err.to_string().contains("上游流中断"));
        let mut saw_error = false;
        while let Ok(ev) = rx.try_recv() {
            if let crate::core::live::LiveReplyEvent::Error { error, .. } = ev
                && error.contains("上游流中断")
            {
                saw_error = true;
            }
        }
        assert!(saw_error, "stream failure must broadcast live error event");
        let conv = db.list_conversations().unwrap().pop().unwrap();
        assert!(brain.live().snapshot(&conv.id).is_none());
    }

    #[tokio::test]
    async fn custom_max_tool_rounds_and_dsml_leak_recovery() {
        let leaked_dsml = "<｜DSML｜ calls>\n<｜DSML｜ invoke name=\"web_fetch\">\n<｜DSML｜ parameter name=\"url\" string=\"true\">https://example.test</｜DSML｜ parameter>\n</｜DSML｜ invoke>\n</｜DSML｜ calls>";
        // Configure max_tool_rounds = 2; model calls tool twice, then leaks pure DSML on final round,
        // and recovers cleanly on the automatic answer-only retry.
        let steps = vec![
            complete_tool_calls(single_call(), ""),
            complete_tool_calls(single_call(), ""),
            complete_text(leaked_dsml),
            complete_text("刚才查网页没成功，稍后再帮你看。"),
        ];
        let (db, gateway, brain, calls, _inputs, media) = harness("custom-rounds-dsml", steps);
        let current = db.get_soul_config().unwrap();
        assert_eq!(current.max_tool_rounds, 8);
        db.update_soul_config(&crate::types::UpdateSoulConfigRequest {
            bot_name: current.bot_name,
            persona: current.persona,
            speaking_style: current.speaking_style,
            boundaries: current.boundaries,
            quiet_hours_start: current.quiet_hours_start,
            quiet_hours_end: current.quiet_hours_end,
            max_tool_rounds: Some(2),
        })
        .unwrap();

        let reply = brain
            .handle_inbound(private_inbound("查一下这篇论文"))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2, "custom max_tool_rounds=2 must cap tool calls");
        assert_eq!(reply.content, "刚才查网页没成功，稍后再帮你看。");
        assert!(!reply.content.contains("DSML"));

        let requests = gateway.requests();
        assert_eq!(requests.len(), 4);
        assert!(requests[2].tools.is_empty());
        assert!(requests[2].system_prompt.contains("工具调用次数已用完"));
        assert!(requests[3].tools.is_empty());

        let _ = std::fs::remove_dir_all(media.dir());
    }
}
