use async_trait::async_trait;
use chrono::{DateTime, Utc};

use crate::types::{AttachmentDto, ChannelKind, DeliveryStatus, MessageQuoteDto};

#[derive(Debug, Clone)]
pub struct InboundMessage {
    /// Local receipt time, captured before waiting for the conversation dispatcher.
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
    /// Snapshot of the platform message this inbound message quotes/replies to, when known.
    pub reply_to: Option<MessageQuoteDto>,
}

/// A participant that can be @-mentioned on the target platform.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundMention {
    pub name: String,
    /// Platform handle: QQ number, or Telegram `@username` / numeric user id.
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

/// Split message text into plain-text and @mention parts by matching `@名字` tokens against
/// known participants (longest name wins so `@小明同学` beats `@小明`). Unknown `@...` stays text.
pub fn split_mentions(content: &str, mentions: &[OutboundMention]) -> Vec<OutboundPart> {
    let mut candidates: Vec<&OutboundMention> = mentions
        .iter()
        .filter(|m| !m.name.trim().is_empty())
        .collect();
    candidates.sort_by_key(|a| std::cmp::Reverse(a.name.len()));

    let mut parts = Vec::new();
    let mut text_start = 0usize;
    let mut idx = 0usize;
    while idx < content.len() {
        let rest = &content[idx..];
        let prev_is_email_local = content[..idx]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_ascii_alphanumeric());
        if !prev_is_email_local
            && let Some(after_at) = rest.strip_prefix('@')
            && let Some(mention) = candidates.iter().find(|m| {
                let Some(prefix) = after_at.get(..m.name.len()) else {
                    return false;
                };
                if !prefix.eq_ignore_ascii_case(&m.name) {
                    return false;
                }
                if m.name.chars().next_back().is_some_and(is_ascii_word_char) {
                    let after_name = &after_at[m.name.len()..];
                    if after_name.chars().next().is_some_and(is_ascii_word_char) {
                        return false;
                    }
                }
                true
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
    /// Platform message id to quote/reply to (Telegram reply_to_message_id / QQ reply segment).
    pub reply_to_message_id: Option<String>,
    pub content: String,
    pub media_paths: Vec<String>,
    /// Known mention candidates; adapters turn matching `@名字` tokens into native mentions.
    pub mentions: Vec<OutboundMention>,
}

/// Outcome of one outbound delivery attempt reported by a channel adapter.
///
/// Adapters never return a bare error: every attempt ends in one of the five
/// `DeliveryStatus` values, carrying the platform message id when one was returned
/// and a human-readable detail (which parts were confirmed, or why it failed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryOutcome {
    pub status: DeliveryStatus,
    pub platform_message_id: Option<String>,
    pub detail: Option<String>,
}

impl DeliveryOutcome {
    /// The whole message was confirmed delivered (a platform id is optional).
    pub fn sent(platform_message_id: Option<String>) -> Self {
        Self {
            status: DeliveryStatus::Sent,
            platform_message_id,
            detail: None,
        }
    }

    /// Some parts were confirmed delivered and others failed.
    pub fn partial(platform_message_id: Option<String>, detail: impl Into<String>) -> Self {
        Self {
            status: DeliveryStatus::Partial,
            platform_message_id,
            detail: Some(detail.into()),
        }
    }

    /// Explicitly not delivered: the platform rejected it or a local failure stopped it.
    pub fn failed(detail: impl Into<String>) -> Self {
        Self {
            status: DeliveryStatus::Failed,
            platform_message_id: None,
            detail: Some(detail.into()),
        }
    }

    /// The attempt was made but the result is unknown (timeout, connection dropped mid-send).
    pub fn unknown(detail: impl Into<String>) -> Self {
        Self {
            status: DeliveryStatus::Unknown,
            platform_message_id: None,
            detail: Some(detail.into()),
        }
    }

    pub fn is_failed(&self) -> bool {
        self.status == DeliveryStatus::Failed
    }

    /// Message for the failure surface when the outcome is not a success.
    pub fn error_text(&self) -> String {
        self.detail
            .clone()
            .unwrap_or_else(|| "平台发送失败".to_string())
    }
}

#[async_trait]
pub trait ChannelAdapter: Send + Sync {
    /// Send to the platform and report the delivery outcome (never a bare error).
    async fn send(&self, msg: OutboundMessage) -> DeliveryOutcome;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mention(name: &str, handle: &str) -> OutboundMention {
        OutboundMention {
            name: name.to_string(),
            handle: handle.to_string(),
        }
    }

    #[test]
    fn splits_mentions_at_any_position_and_prefers_longest_name() {
        let candidates = vec![mention("小明", "10001"), mention("小明同学", "10002")];

        let parts = split_mentions("@小明同学 看看", &candidates);
        assert_eq!(
            parts,
            vec![
                OutboundPart::Mention(mention("小明同学", "10002")),
                OutboundPart::Text(" 看看".to_string()),
            ]
        );

        let parts = split_mentions("你好 @小明 在吗", &candidates);
        assert_eq!(
            parts,
            vec![
                OutboundPart::Text("你好 ".to_string()),
                OutboundPart::Mention(mention("小明", "10001")),
                OutboundPart::Text(" 在吗".to_string()),
            ]
        );

        let parts = split_mentions("@小明 @小明同学", &candidates);
        assert_eq!(
            parts,
            vec![
                OutboundPart::Mention(mention("小明", "10001")),
                OutboundPart::Text(" ".to_string()),
                OutboundPart::Mention(mention("小明同学", "10002")),
            ]
        );
    }

    #[test]
    fn unknown_at_tokens_and_email_like_text_stay_plain() {
        let candidates = vec![mention("小明", "10001")];
        let parts = split_mentions("发到 a@b.com 并 @路人 一声 @小明", &candidates);
        assert_eq!(
            parts,
            vec![
                OutboundPart::Text("发到 a@b.com 并 @路人 一声 ".to_string()),
                OutboundPart::Mention(mention("小明", "10001")),
            ]
        );
        assert!(split_mentions("", &candidates).is_empty());
    }

    #[test]
    fn split_mentions_skips_emails_and_partial_ascii_words() {
        let candidates = vec![mention("bob", "1001"), mention("阿强", "1002")];
        // Email address with matching domain prefix must stay plain text.
        assert_eq!(
            split_mentions("发邮件给 user@bob.com 找@阿强", &candidates),
            vec![
                OutboundPart::Text("发邮件给 user@bob.com 找".to_string()),
                OutboundPart::Mention(mention("阿强", "1002")),
            ]
        );
        // `@bob` must not match inside `@bobby`, while ASCII case-insensitive `@Bob` matches.
        assert_eq!(
            split_mentions("不是 @bobby 是 @Bob 呀", &candidates),
            vec![
                OutboundPart::Text("不是 @bobby 是 ".to_string()),
                OutboundPart::Mention(mention("bob", "1001")),
                OutboundPart::Text(" 呀".to_string()),
            ]
        );
    }
}
