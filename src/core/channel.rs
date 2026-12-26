use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::types::{AttachmentDto, ChannelKind, DeliveryStatus, MessageQuoteDto};

#[derive(Debug, Clone)]
pub struct InboundMessage {
    pub received_at: DateTime<Utc>,
    pub channel: ChannelKind,
    pub channel_account_id: Option<String>,
    pub external_chat_id: String,
    pub chat_title: String,
    pub is_group: bool,
    pub external_message_id: Option<String>,
    pub sender_name: String,
    pub sender_handle: Option<String>,
    pub content: String,
    pub attachments: Vec<AttachmentDto>,
    pub mentioned_or_replied: bool,
    pub reply_to: Option<MessageQuoteDto>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMention {
    pub name: String,
    pub handle: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutboundPart {
    Text(String),
    Mention(OutboundMention),
}

fn is_ascii_word_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Split message text into plain-text and @mention parts (longest name wins; unknown `@...` stays text).
pub fn split_mentions(content: &str, mentions: &[OutboundMention]) -> Vec<OutboundPart> {
    let mut candidates: Vec<&OutboundMention> = mentions.iter().filter(|m| !m.name.trim().is_empty()).collect();
    candidates.sort_by_key(|a| std::cmp::Reverse(a.name.len()));

    let (mut parts, mut text_start, mut idx) = (Vec::new(), 0usize, 0usize);
    while idx < content.len() {
        let rest = &content[idx..];
        let prev_alnum = content[..idx].chars().next_back().is_some_and(|c| c.is_ascii_alphanumeric());
        if !prev_alnum
            && let Some(after_at) = rest.strip_prefix('@')
            && let Some(mention) = candidates.iter().find(|m| {
                after_at.get(..m.name.len()).is_some_and(|p| p.eq_ignore_ascii_case(&m.name))
                    && !(m.name.chars().next_back().is_some_and(is_ascii_word_char)
                        && after_at[m.name.len()..].chars().next().is_some_and(is_ascii_word_char))
            })
        {
            if idx > text_start {
                parts.push(OutboundPart::Text(content[text_start..idx].to_string()));
            }
            parts.push(OutboundPart::Mention((*mention).clone()));
            idx += 1 + mention.name.len();
            text_start = idx;
            continue;
        }
        idx += rest.chars().next().map(char::len_utf8).unwrap_or(1);
    }
    if text_start < content.len() {
        parts.push(OutboundPart::Text(content[text_start..].to_string()));
    }
    parts
}

#[derive(Debug, Clone)]
pub struct OutboundMessage {
    pub external_chat_id: String,
    pub reply_to_message_id: Option<String>,
    pub content: String,
    pub media_paths: Vec<String>,
    pub mentions: Vec<OutboundMention>,
}

/// Outcome of one outbound delivery attempt reported by a channel adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryOutcome {
    pub status: DeliveryStatus,
    pub platform_message_id: Option<String>,
    pub detail: Option<String>,
}

impl DeliveryOutcome {
    pub fn sent(platform_message_id: Option<String>) -> Self {
        Self { status: DeliveryStatus::Sent, platform_message_id, detail: None }
    }
    pub fn partial(platform_message_id: Option<String>, detail: impl Into<String>) -> Self {
        Self { status: DeliveryStatus::Partial, platform_message_id, detail: Some(detail.into()) }
    }
    pub fn failed(detail: impl Into<String>) -> Self {
        Self { status: DeliveryStatus::Failed, platform_message_id: None, detail: Some(detail.into()) }
    }
    pub fn unknown(detail: impl Into<String>) -> Self {
        Self { status: DeliveryStatus::Unknown, platform_message_id: None, detail: Some(detail.into()) }
    }
    pub fn is_failed(&self) -> bool { self.status == DeliveryStatus::Failed }
    pub fn error_text(&self) -> String {
        self.detail.clone().unwrap_or_else(|| "平台发送失败".to_string())
    }
}

#[async_trait]
pub trait ChannelAdapter: Send + Sync {
    async fn send(&self, msg: OutboundMessage) -> DeliveryOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mention(name: &str, handle: &str) -> OutboundMention {
        OutboundMention { name: name.into(), handle: handle.into() }
    }
    fn t(s: &str) -> OutboundPart { OutboundPart::Text(s.into()) }
    fn m(name: &str, handle: &str) -> OutboundPart { OutboundPart::Mention(mention(name, handle)) }

    #[test]
    fn splits_mentions_at_any_position_and_prefers_longest_name() {
        let candidates = vec![mention("小明", "10001"), mention("小明同学", "10002")];
        assert_eq!(split_mentions("@小明同学 看看", &candidates), vec![m("小明同学", "10002"), t(" 看看")]);
        assert_eq!(split_mentions("你好 @小明 在吗", &candidates), vec![t("你好 "), m("小明", "10001"), t(" 在吗")]);
        assert_eq!(split_mentions("@小明 @小明同学", &candidates), vec![m("小明", "10001"), t(" "), m("小明同学", "10002")]);
    }

    #[test]
    fn unknown_at_tokens_and_email_like_text_stay_plain() {
        let candidates = vec![mention("小明", "10001")];
        assert_eq!(
            split_mentions("发到 a@b.com 并 @路人 一声 @小明", &candidates),
            vec![t("发到 a@b.com 并 @路人 一声 "), m("小明", "10001")]
        );
        assert!(split_mentions("", &candidates).is_empty());
    }

    #[test]
    fn split_mentions_skips_emails_and_partial_ascii_words() {
        let candidates = vec![mention("bob", "1001"), mention("阿强", "1002")];
        assert_eq!(
            split_mentions("发邮件给 user@bob.com 找@阿强", &candidates),
            vec![t("发邮件给 user@bob.com 找"), m("阿强", "1002")]
        );
        assert_eq!(
            split_mentions("不是 @bobby 是 @Bob 呀", &candidates),
            vec![t("不是 @bobby 是 "), m("bob", "1001"), t(" 呀")]
        );
    }
}
