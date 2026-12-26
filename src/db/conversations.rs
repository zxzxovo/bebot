use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use chrono::{Local, Utc};
use rusqlite::{OptionalExtension, params};
use uuid::Uuid;

use super::{Db, format_display_time, format_display_time_with_today, now_iso};
use crate::core::media::{MEDIA_URL_PREFIX, local_media_names, media_reference_name};
use crate::error::{AppError, AppResult};
use crate::types::{
    AttachmentDto, ChannelKind, ChatMessageDto, ConversationDto, DeleteConversationsResponse,
    DeliveryStatus, MemoryRefDto, MessageQuoteDto, ToolCallDto, quote_snippet,
};

#[derive(Debug, Clone)]
pub struct ConversationRecord {
    pub id: String,
    pub channel: ChannelKind,
    pub channel_account_id: Option<String>,
    pub external_id: Option<String>,
    pub title: String,
    pub is_group: bool,
    pub participants: Vec<String>,
    pub last_message_preview: String,
    pub updated_at: String,
}

impl ConversationRecord {
    pub fn to_dto(&self) -> ConversationDto {
        ConversationDto {
            id: self.id.clone(),
            title: self.title.clone(),
            channel: self.channel,
            is_group: self.is_group,
            participants: self.participants.clone(),
            last_message_preview: self.last_message_preview.clone(),
            updated_at: format_display_time(&self.updated_at),
        }
    }
}

/// A message found by its platform identity (see `Db::find_message_by_external_id`).
#[derive(Debug, Clone)]
pub struct ExternalMessageRecord {
    pub message_id: String,
    pub sender_role: String,
    pub sender_name: String,
    pub content: String,
    pub attachments: Vec<AttachmentDto>,
}

impl ExternalMessageRecord {
    /// Snapshot of this message in the same shape as a local quote (see `MessageQuoteDto`).
    pub fn quote_snapshot(&self) -> MessageQuoteDto {
        MessageQuoteDto {
            message_id: self.message_id.clone(),
            sender_name: self.sender_name.clone(),
            snippet: quote_snippet(&self.content, !self.attachments.is_empty()),
        }
    }

    pub fn is_assistant(&self) -> bool {
        self.sender_role == "assistant"
    }
}

#[derive(Debug, Clone)]
pub struct StoredMessageRecord {
    pub id: String,
    pub external_id: Option<String>,
    pub sender_name: String,
    pub content: String,
    pub attachments: Vec<AttachmentDto>,
}

#[derive(Debug, Clone, Default)]
pub struct RelatedMemoryIds {
    pub person_ids: Vec<String>,
    pub lore_ids: Vec<String>,
    pub episode_ids: Vec<String>,
}

impl Db {
    // ── Conversations & Messages ─────────────────────────────────────────────

    pub fn list_conversations(&self) -> AppResult<Vec<ConversationRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, channel, channel_account_id, external_id, title, is_group,
                        participants_json, last_message_preview, updated_at
                 FROM conversations
                 ORDER BY updated_at DESC",
            )?;
            let rows = stmt.query_map([], |row| {
                let channel_str: String = row.get(1)?;
                let is_group_int: i64 = row.get(5)?;
                let participants_json: String = row.get(6)?;
                let participants: Vec<String> =
                    serde_json::from_str(&participants_json).unwrap_or_default();
                Ok(ConversationRecord {
                    id: row.get(0)?,
                    channel: ChannelKind::from_db(&channel_str),
                    channel_account_id: row.get(2)?,
                    external_id: row.get(3)?,
                    title: row.get(4)?,
                    is_group: is_group_int != 0,
                    participants,
                    last_message_preview: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    pub fn get_conversation(&self, id: &str) -> AppResult<Option<ConversationRecord>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, channel, channel_account_id, external_id, title, is_group,
                        participants_json, last_message_preview, updated_at
                 FROM conversations WHERE id = ?1",
            )?;
            stmt.query_row(params![id], |row| {
                let channel_str: String = row.get(1)?;
                let is_group_int: i64 = row.get(5)?;
                let participants_json: String = row.get(6)?;
                let participants: Vec<String> =
                    serde_json::from_str(&participants_json).unwrap_or_default();
                Ok(ConversationRecord {
                    id: row.get(0)?,
                    channel: ChannelKind::from_db(&channel_str),
                    channel_account_id: row.get(2)?,
                    external_id: row.get(3)?,
                    title: row.get(4)?,
                    is_group: is_group_int != 0,
                    participants,
                    last_message_preview: row.get(7)?,
                    updated_at: row.get(8)?,
                })
            })
            .optional()
            .map_err(Into::into)
        })
    }

    /// Resolve a manual person selection, never a display name or a mutable handle.
    pub(crate) fn unique_private_conversation_for_person(
        &self,
        person_id: &str,
    ) -> AppResult<(String, ChannelKind)> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT c.id, c.channel, i.handle
                 FROM person_identities i JOIN conversations c ON c.channel = i.channel
                 WHERE i.person_id = ?1 AND c.is_group = 0 AND (
                     (c.channel = 'telegram' AND c.external_id = i.handle)
                     OR (c.channel = 'qq' AND c.external_id = 'private:' || i.handle)
                     OR (c.channel = 'web' AND c.channel_account_id = 'ch-web' AND i.handle = 'admin')
                 )",
            )?;
            let mut rows = stmt.query([person_id])?;
            let mut matched = None;
            while let Some(row) = rows.next()? {
                let channel = ChannelKind::from_db(&row.get::<_, String>(1)?);
                let handle: String = row.get(2)?;
                if stable_memory_handle(channel, &handle).is_none() {
                    continue;
                }
                if matched.is_some() {
                    matched = None;
                    break;
                }
                matched = Some((row.get(0)?, channel));
            }
            matched.ok_or_else(|| AppError::BadRequest(
                "所选人物没有唯一可验证的私聊，请直接选择会话或手动填写".into(),
            ))
        })
    }

    pub fn create_web_conversation(&self, title: Option<&str>) -> AppResult<ConversationRecord> {
        let id = format!("conv-web-{}", Uuid::new_v4().simple());
        let now = now_iso();
        let web_count: i64 = self.with_conn(|conn| {
            conn.query_row(
                "SELECT COUNT(*) FROM conversations WHERE channel = 'web'",
                [],
                |r| r.get(0),
            )
            .map_err(Into::into)
        })?;
        let final_title = title
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("网页对话 {}", web_count + 1));
        let participants = vec!["你".to_string(), "BeBot".to_string()];
        let participants_json = serde_json::to_string(&participants)?;

        self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO conversations
                 (id, channel, channel_account_id, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at)
                 VALUES (?1, 'web', 'ch-web', ?2, ?3, 0, ?4, '刚创建的对话', ?5, ?5)",
                params![id, id, final_title, participants_json, now],
            )?;
            Ok(())
        })?;

        Ok(ConversationRecord {
            id,
            channel: ChannelKind::Web,
            channel_account_id: Some("ch-web".to_string()),
            external_id: None,
            title: final_title,
            is_group: false,
            participants,
            last_message_preview: "刚创建的对话".to_string(),
            updated_at: now,
        })
    }

    #[cfg(test)]
    pub fn upsert_external_conversation(
        &self,
        channel: ChannelKind,
        external_id: &str,
        title: &str,
        is_group: bool,
        participant_name: &str,
    ) -> AppResult<ConversationRecord> {
        self.upsert_external_conversation_for_account(
            channel,
            None,
            external_id,
            title,
            is_group,
            participant_name,
        )
    }

    pub fn upsert_external_conversation_for_account(
        &self,
        channel: ChannelKind,
        channel_account_id: Option<&str>,
        external_id: &str,
        title: &str,
        is_group: bool,
        participant_name: &str,
    ) -> AppResult<ConversationRecord> {
        let now = now_iso();
        // Identity is channel + channel_account_id + external_id, with an explicit NULL slot
        // (`COALESCE(channel_account_id, '')`) that matches idx_conversations_external_identity.
        // Lookup, update and insert share one transaction, so two concurrent inbound for the same
        // identity cannot both insert; the unique index rejects the loser instead of duplicating.
        let id = self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let existing: Option<(String, String)> = tx
                .query_row(
                    "SELECT id, participants_json FROM conversations
                     WHERE channel = ?1 AND external_id = ?2
                       AND COALESCE(channel_account_id, '') = COALESCE(?3, '')",
                    params![channel.as_str(), external_id, channel_account_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;

            if let Some((id, p_json)) = existing {
                let mut participants: Vec<String> =
                    serde_json::from_str(&p_json).unwrap_or_default();
                if !participant_name.is_empty()
                    && !participants.iter().any(|p| p == participant_name)
                {
                    participants.push(participant_name.to_string());
                }
                if !participants.iter().any(|p| p == "BeBot") {
                    participants.push("BeBot".to_string());
                }
                let updated_json = serde_json::to_string(&participants)?;
                tx.execute(
                    "UPDATE conversations
                     SET title = ?2, is_group = ?3, participants_json = ?4, updated_at = ?5
                     WHERE id = ?1",
                    params![
                        id,
                        title,
                        if is_group { 1 } else { 0 },
                        updated_json,
                        now
                    ],
                )?;
                tx.commit()?;
                return Ok(id);
            }

            let id = format!("conv-{}-{}", channel.as_str(), Uuid::new_v4().simple());
            let mut participants = Vec::new();
            if !participant_name.is_empty() {
                participants.push(participant_name.to_string());
            }
            participants.push("BeBot".to_string());
            let participants_json = serde_json::to_string(&participants)?;
            tx.execute(
                "INSERT INTO conversations
                 (id, channel, channel_account_id, external_id, title, is_group, participants_json, last_message_preview, created_at, updated_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, '', ?8, ?8)",
                params![
                    id,
                    channel.as_str(),
                    channel_account_id,
                    external_id,
                    title,
                    if is_group { 1 } else { 0 },
                    participants_json,
                    now
                ],
            )?;
            tx.commit()?;
            Ok(id)
        })?;

        self.get_conversation(&id)?
            .ok_or_else(|| AppError::Internal("会话创建失败".to_string()))
    }

    pub fn list_messages(
        &self,
        conversation_id: &str,
        limit: usize,
    ) -> AppResult<Vec<ChatMessageDto>> {
        self.list_message_window(conversation_id, limit, None, false)
    }

    pub fn list_messages_before(
        &self,
        conversation_id: &str,
        before_id: &str,
        limit: usize,
    ) -> AppResult<Vec<ChatMessageDto>> {
        self.list_message_window(conversation_id, limit, Some(before_id), false)
    }

    /// Earlier messages eligible for model context. Unconfirmed and partial deliveries
    /// remain eligible; only explicitly failed deliveries are excluded before applying the limit.
    pub fn list_context_before(
        &self,
        conversation_id: &str,
        current_id: &str,
        limit: usize,
    ) -> AppResult<Vec<ChatMessageDto>> {
        self.list_message_window(conversation_id, limit, Some(current_id), true)
    }

    fn list_message_window(
        &self,
        conversation_id: &str,
        limit: usize,
        before_id: Option<&str>,
        for_context: bool,
    ) -> AppResult<Vec<ChatMessageDto>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, conversation_id, sender_role, sender_name, content,
                        memory_refs_json, tool_calls_json, attachments_json, reply_to_json, created_at,
                        sender_handle, delivery_status
                 FROM (
                    SELECT * FROM messages
                    WHERE conversation_id = ?1
                      AND (?3 IS NULL OR CASE WHEN ?4 THEN
                          seq < (SELECT seq FROM messages WHERE conversation_id = ?1 AND id = ?3)
                      ELSE
                          (created_at, seq) < (SELECT created_at, seq FROM messages
                                              WHERE conversation_id = ?1 AND id = ?3)
                      END)
                      AND (NOT ?4 OR delivery_status IS NULL OR delivery_status <> 'failed')
                    ORDER BY created_at DESC, seq DESC
                    LIMIT ?2
                 )
                 ORDER BY created_at ASC, seq ASC",
            )?;
            let today = (!for_context).then(|| Local::now().date_naive());
            let rows = stmt.query_map(params![conversation_id, limit as i64, before_id, for_context], |row| {
                let mem_json: String = row.get(5)?;
                let tool_json: String = row.get(6)?;
                let attachments_json: String = row.get(7)?;
                let reply_to_json: Option<String> = row.get(8)?;
                let created_at: String = row.get(9)?;
                let sender_handle: Option<String> = row.get(10)?;
                let delivery_status: Option<String> = row.get(11)?;
                let memory_refs: Vec<MemoryRefDto> = if mem_json == "[]" {
                    Vec::new()
                } else {
                    serde_json::from_str(&mem_json).unwrap_or_default()
                };
                let tool_calls: Vec<ToolCallDto> = if tool_json == "[]" {
                    Vec::new()
                } else {
                    serde_json::from_str(&tool_json).unwrap_or_default()
                };
                let attachments: Vec<AttachmentDto> = if attachments_json == "[]" {
                    Vec::new()
                } else {
                    serde_json::from_str(&attachments_json).unwrap_or_default()
                };
                let reply_to: Option<MessageQuoteDto> = reply_to_json
                    .as_deref()
                    .and_then(|raw| serde_json::from_str(raw).ok());
                let sent_at = match today {
                    Some(day) => format_display_time_with_today(&created_at, day),
                    None => String::new(),
                };
                Ok(ChatMessageDto {
                    id: row.get(0)?,
                    conversation_id: row.get(1)?,
                    sender_role: row.get(2)?,
                    sender_name: row.get(3)?,
                    content: row.get(4)?,
                    sent_at,
                    memory_refs,
                    tool_calls,
                    attachments,
                    reply_to,
                    sender_handle,
                    delivery_status: delivery_status
                        .as_deref()
                        .and_then(DeliveryStatus::from_db),
                })
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })
    }

    /// Keep the connection locked until the caller finishes using the complete reference set.
    /// Normal message writes use the same connection lock, so none can commit mid-sweep.
    pub(crate) fn with_message_media_references<T>(
        &self,
        use_references: impl FnOnce(&dyn Fn(&str) -> bool) -> AppResult<T>,
    ) -> AppResult<T> {
        self.with_conn(|conn| {
            let referenced: HashSet<_> = Self::scan_message_media_names(conn, false)?
                .into_iter()
                .map(|name| media_reference_name(&name).into_owned())
                .collect();
            use_references(&|name| referenced.contains(media_reference_name(name).as_ref()))
        })
    }

    /// Extract exact spellings from a trusted snapshot or a separately validated database.
    pub(crate) fn message_media_names(conn: &rusqlite::Connection) -> AppResult<HashSet<String>> {
        Self::scan_message_media_names(conn, true)
    }

    fn scan_message_media_names(
        conn: &rusqlite::Connection,
        local_only: bool,
    ) -> AppResult<HashSet<String>> {
        let mut stmt = conn.prepare(
            "SELECT content, attachments_json, tool_calls_json FROM messages
             WHERE attachments_json <> '[]' OR instr(content, ?1) > 0
                OR instr(tool_calls_json, 'generate_image') > 0",
        )?;
        let mut rows = stmt.query([MEDIA_URL_PREFIX])?;
        let mut referenced = HashSet::new();
        fn add_text_names(referenced: &mut HashSet<String>, text: &str, local_only: bool) {
            if local_only {
                referenced.extend(transfer_text_media_names(text).map(str::to_owned));
            } else {
                // Cleanup deliberately errs on the side of protecting a possible reference.
                referenced.extend(local_media_names(text).map(str::to_owned));
            }
        }
        while let Some(row) = rows.next()? {
            let content: String = row.get(0)?;
            let attachments_json: String = row.get(1)?;
            let tools_json: String = row.get(2)?;
            let attachments: Vec<AttachmentDto> = serde_json::from_str(&attachments_json)
                .map_err(|err| AppError::Internal(format!("无法扫描消息附件: {err}")))?;
            let tools: Vec<ToolCallDto> = serde_json::from_str(&tools_json)
                .map_err(|err| AppError::Internal(format!("无法扫描工具记录: {err}")))?;
            referenced.extend(attachments.iter().filter_map(|attachment| {
                let name = attachment.url.strip_prefix(MEDIA_URL_PREFIX)?;
                let name = if local_only {
                    name.split(['?', '#']).next().unwrap_or_default()
                } else {
                    name
                };
                Some(name.to_owned())
            }));
            add_text_names(&mut referenced, &content, local_only);
            for tool in tools.iter().filter(|tool| tool.tool_name == "generate_image") {
                // Before generated images were stored as attachments, the filename survived
                // only in the tool summary if the model didn't echo the Markdown URL.
                if let Some((name, _)) = tool.result_snippet.strip_prefix("已保存 ")
                    .and_then(|saved| saved.split_once('（'))
                {
                    referenced.insert(name.trim().to_owned());
                }
                add_text_names(&mut referenced, &tool.result_snippet, local_only);
            }
        }
        Ok(referenced)
    }

    #[cfg(test)]
    pub fn append_message(
        &self,
        conversation_id: &str,
        external_id: Option<&str>,
        sender_role: &str,
        sender_name: &str,
        content: &str,
    ) -> AppResult<ChatMessageDto> {
        self.append_message_full(
            conversation_id,
            external_id,
            sender_role,
            sender_name,
            None,
            content,
            &[],
            None,
            &[],
            &[],
            None,
        )
    }

    #[cfg(test)]
    pub fn append_message_with_handle(
        &self,
        conversation_id: &str,
        external_id: Option<&str>,
        sender_role: &str,
        sender_name: &str,
        sender_handle: Option<&str>,
        content: &str,
    ) -> AppResult<ChatMessageDto> {
        self.append_message_full(
            conversation_id,
            external_id,
            sender_role,
            sender_name,
            sender_handle,
            content,
            &[],
            None,
            &[],
            &[],
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn append_message_with_attachments(
        &self,
        conversation_id: &str,
        external_id: Option<&str>,
        sender_role: &str,
        sender_name: &str,
        sender_handle: Option<&str>,
        content: &str,
        attachments: &[AttachmentDto],
        reply_to: Option<&MessageQuoteDto>,
    ) -> AppResult<ChatMessageDto> {
        self.append_message_full(
            conversation_id,
            external_id,
            sender_role,
            sender_name,
            sender_handle,
            content,
            attachments,
            reply_to,
            &[],
            &[],
            None,
        )
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub fn append_message_with_refs(
        &self,
        conversation_id: &str,
        external_id: Option<&str>,
        sender_role: &str,
        sender_name: &str,
        content: &str,
        memory_refs: &[MemoryRefDto],
        tool_calls: &[ToolCallDto],
        reply_to: Option<&MessageQuoteDto>,
    ) -> AppResult<ChatMessageDto> {
        self.append_message_full(
            conversation_id,
            external_id,
            sender_role,
            sender_name,
            None,
            content,
            &[],
            reply_to,
            memory_refs,
            tool_calls,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn append_assistant_reply(
        &self,
        conversation_id: &str,
        bot_name: &str,
        content: &str,
        memory_refs: &[MemoryRefDto],
        tool_calls: &[ToolCallDto],
        attachments: &[AttachmentDto],
        reply_to: Option<&MessageQuoteDto>,
        generation_error: Option<&str>,
    ) -> AppResult<ChatMessageDto> {
        self.append_message_full(
            conversation_id,
            None,
            "assistant",
            bot_name,
            None,
            content,
            attachments,
            reply_to,
            memory_refs,
            tool_calls,
            generation_error,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn append_message_full(
        &self,
        conversation_id: &str,
        external_id: Option<&str>,
        sender_role: &str,
        sender_name: &str,
        sender_handle: Option<&str>,
        content: &str,
        attachments: &[AttachmentDto],
        reply_to: Option<&MessageQuoteDto>,
        memory_refs: &[MemoryRefDto],
        tool_calls: &[ToolCallDto],
        generation_error: Option<&str>,
    ) -> AppResult<ChatMessageDto> {
        let id = format!("msg-{}", Uuid::new_v4().simple());
        let now = now_iso();
        let preview = message_preview(content, !attachments.is_empty());
        let mem_json = serde_json::to_string(memory_refs)?;
        let tool_json = serde_json::to_string(tool_calls)?;
        let attachments_json = serde_json::to_string(attachments)?;
        let reply_to_json = reply_to.map(serde_json::to_string).transpose()?;
        let clean_handle = sender_handle.map(str::trim).filter(|s| !s.is_empty());

        // External assistant replies start pending unless generation already failed before any
        // send. Web and inbound messages do not track delivery.
        let delivery_status = self.with_conn(|conn| {
            // One transaction for the channel read, the message insert and the conversation
            // preview: a preview that cannot be written must not leave a committed message
            // behind, and the three statements share a single commit instead of three.
            let tx = conn.unchecked_transaction()?;
            let channel: Option<String> = {
                let mut stmt =
                    tx.prepare_cached("SELECT channel FROM conversations WHERE id = ?1")?;
                stmt.query_row(params![conversation_id], |row| row.get(0))
                    .optional()?
            };
            let tracked = sender_role == "assistant"
                && channel.as_deref().is_some_and(|ch| ch != ChannelKind::Web.as_str());
            let delivery_status = tracked.then_some(if generation_error.is_some() {
                DeliveryStatus::Failed
            } else {
                DeliveryStatus::Pending
            });
            let delivery_detail = generation_error.filter(|_| tracked);

            {
                let mut stmt = tx.prepare_cached(
                    "INSERT INTO messages
                     (id, conversation_id, external_id, sender_role, sender_name, sender_handle, content, memory_refs_json, tool_calls_json, attachments_json, reply_to_json, created_at, seq, delivery_status, delivery_detail)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12,
                             (SELECT COALESCE(MAX(seq), 0) + 1 FROM messages), ?13, ?14)",
                )?;
                stmt.execute(params![id, conversation_id, external_id, sender_role, sender_name, clean_handle, content, mem_json, tool_json, attachments_json, reply_to_json, now, delivery_status.map(|s| s.as_str()), delivery_detail])?;
            }
            self.versions
                .suppress_conv_preview
                .store(true, Ordering::Relaxed);
            let update_res = (|| -> rusqlite::Result<()> {
                let mut stmt = tx.prepare_cached(
                    "UPDATE conversations
                     SET last_message_preview = COALESCE(?2, last_message_preview), updated_at = ?3
                     WHERE id = ?1",
                )?;
                stmt.execute(params![
                    conversation_id,
                    (delivery_status != Some(DeliveryStatus::Failed)).then_some(preview),
                    now
                ])?;
                Ok(())
            })();
            self.versions
                .suppress_conv_preview
                .store(false, Ordering::Relaxed);
            update_res?;
            tx.commit()?;
            Ok(delivery_status)
        })?;

        Ok(ChatMessageDto {
            id,
            conversation_id: conversation_id.to_string(),
            sender_role: sender_role.to_string(),
            sender_name: sender_name.to_string(),
            content: content.to_string(),
            sent_at: format_display_time(&now),
            memory_refs: memory_refs.to_vec(),
            tool_calls: tool_calls.to_vec(),
            attachments: attachments.to_vec(),
            reply_to: reply_to.cloned(),
            sender_handle: clean_handle.map(ToString::to_string),
            delivery_status,
        })
    }

    /// Internal record used to resolve quotes, @mentions and platform message ids.
    pub fn get_message_record(
        &self,
        conversation_id: &str,
        message_id: &str,
    ) -> AppResult<Option<StoredMessageRecord>> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT id, external_id, sender_name, content, attachments_json
                 FROM messages WHERE conversation_id = ?1 AND id = ?2",
                params![conversation_id, message_id],
                |row| {
                    let attachments_json: String = row.get(4)?;
                    let attachments: Vec<AttachmentDto> =
                        serde_json::from_str(&attachments_json).unwrap_or_default();
                    Ok(StoredMessageRecord {
                        id: row.get(0)?,
                        external_id: row.get(1)?,
                        sender_name: row.get(2)?,
                        content: row.get(3)?,
                        attachments,
                    })
                },
            )
            .optional()
            .map_err(Into::into)
        })
    }

    /// Look up a stored message by platform identity: channel + account + external chat +
    /// platform message id. Used to resolve inbound quotes (QQ has only the platform id) and to
    /// recognise replies to the bot's own messages after the in-memory cache was lost/restarted.
    pub fn find_message_by_external_id(
        &self,
        channel: ChannelKind,
        channel_account_id: Option<&str>,
        external_chat_id: &str,
        external_message_id: &str,
    ) -> AppResult<Option<ExternalMessageRecord>> {
        let external_message_id = external_message_id.trim();
        if external_message_id.is_empty() {
            return Ok(None);
        }
        self.with_conn(|conn| {
            let row = conn
                .query_row(
                    "SELECT m.id, m.sender_role, m.sender_name, m.content, m.attachments_json
                     FROM messages m
                     JOIN conversations c ON c.id = m.conversation_id
                     WHERE c.channel = ?1
                       AND COALESCE(c.channel_account_id, '') = COALESCE(?2, '')
                       AND c.external_id = ?3
                       AND m.external_id = ?4
                     ORDER BY m.created_at DESC
                     LIMIT 1",
                    params![
                        channel.as_str(),
                        channel_account_id,
                        external_chat_id,
                        external_message_id
                    ],
                    |row| {
                        let attachments_json: String = row.get(4)?;
                        let attachments: Vec<AttachmentDto> =
                            serde_json::from_str(&attachments_json).unwrap_or_default();
                        Ok(ExternalMessageRecord {
                            message_id: row.get(0)?,
                            sender_role: row.get(1)?,
                            sender_name: row.get(2)?,
                            content: row.get(3)?,
                            attachments,
                        })
                    },
                )
                .optional()?;
            Ok(row)
        })
    }

    /// Run before starting workers, when no external sends are in flight.
    pub fn reconcile_pending_external_deliveries(&self) -> AppResult<usize> {
        self.with_conn(|conn| {
            let count = conn.execute(
                "UPDATE messages
                 SET delivery_status = 'unknown',
                     delivery_detail = COALESCE(delivery_detail, ?1)
                 WHERE delivery_status = 'pending' AND sender_role = 'assistant'
                   AND conversation_id IN (SELECT id FROM conversations WHERE channel <> 'web')",
                params!["服务重启前未能确认送达结果，未重新发送"],
            )?;
            Ok(count)
        })
    }

    /// Record the delivery result of a sent reply. Called by the channel agent and the routine
    /// agent once the platform attempt finished (see `core::channel::DeliveryOutcome`).
    ///
    /// Writes the status, the human-readable detail and the platform message id in one
    /// transaction. An absent or blank `platform_message_id` keeps the id already stored, so a
    /// later status change never erases an id recorded earlier. `conversations.updated_at` is
    /// deliberately left alone: only the delivery result changed, not the conversation content
    /// or its activity time.
    ///
    /// A `Failed` reply never reached the user, so it also stops being the conversation preview:
    /// the preview falls back to the newest message of that conversation whose delivery did not
    /// fail, and becomes empty when the failed reply was the only message.
    pub fn set_message_delivery_status(
        &self,
        message_id: &str,
        status: DeliveryStatus,
        platform_message_id: Option<&str>,
        detail: Option<&str>,
    ) -> AppResult<()> {
        let platform_id = platform_message_id.map(str::trim).unwrap_or_default();
        let detail = detail.map(str::trim).filter(|s| !s.is_empty());
        // Sample before waiting for the DB lock. Only confirmed, complete delivery proves
        // that an inbound message could be a follow-up. Do not round to whole seconds.
        let delivered_at = (status == DeliveryStatus::Sent).then(|| Utc::now().to_rfc3339());

        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let conversation_id: Option<String> = tx
                .query_row(
                    "SELECT conversation_id FROM messages WHERE id = ?1",
                    params![message_id],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(conversation_id) = conversation_id else {
                return Err(AppError::NotFound("未找到该消息".to_string()));
            };

            tx.execute(
                "UPDATE messages
                 SET delivery_status = ?2,
                     delivery_detail = ?3,
                     external_id = COALESCE(NULLIF(?4, ''), external_id),
                     delivered_at = CASE WHEN ?5 IS NULL THEN NULL ELSE COALESCE(delivered_at, ?5) END
                 WHERE id = ?1",
                params![message_id, status.as_str(), detail, platform_id, delivered_at],
            )?;

            if status == DeliveryStatus::Failed {
                // Newest message of the conversation that was not an explicitly failed reply;
                // `seq` breaks same-timestamp ties the way insertion order does.
                let preview: Option<(String, bool)> = tx
                    .query_row(
                        "SELECT content, attachments_json FROM messages
                         WHERE conversation_id = ?1
                           AND (delivery_status IS NULL OR delivery_status <> 'failed')
                         ORDER BY created_at DESC, seq DESC
                         LIMIT 1",
                        params![conversation_id],
                        |row| {
                            let content: String = row.get(0)?;
                            let attachments_json: String = row.get(1)?;
                            let has_attachments =
                                !serde_json::from_str::<Vec<AttachmentDto>>(&attachments_json)
                                    .unwrap_or_default()
                                    .is_empty();
                            Ok((content, has_attachments))
                        },
                    )
                    .optional()?;
                let preview = match preview {
                    Some((content, has_attachments)) => {
                        message_preview(content.as_str(), has_attachments)
                    }
                    None => String::new(),
                };
                tx.execute(
                    "UPDATE conversations SET last_message_preview = ?2 WHERE id = ?1",
                    params![conversation_id, preview],
                )?;
            }

            tx.commit()?;
            Ok(())
        })
    }

    /// Distinct historical sender name and handle pairs for validating a mention chip.
    /// Unlike the display helper below, keep every observed handle so a chip attached to an
    /// older message remains valid after that sender changes their platform identity.
    pub fn list_conversation_sender_identities(
        &self,
        conversation_id: &str,
    ) -> AppResult<Vec<(String, String)>> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT DISTINCT sender_name, sender_handle FROM messages
                 WHERE conversation_id = ?1 AND sender_handle IS NOT NULL AND trim(sender_handle) <> ''",
            )?;
            let rows = stmt.query_map(params![conversation_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    /// Distinct user sender `(sender_name, sender_handle)` pairs in a conversation, ordered from
    /// most recently active to oldest so bot @-mention resolution prefers current handles/names.
    pub(crate) fn cached_conversation_sender_identities(
        &self,
        conversation_id: &str,
    ) -> AppResult<Arc<Vec<(String, String)>>> {
        let ver = self.versions.messages.load(Ordering::Acquire);
        if let Ok(guard) = self.cache.read()
            && guard.sender_identities.0 == ver
            && let Some(list) = guard.sender_identities.1.get(conversation_id)
        {
            return Ok(Arc::clone(list));
        }

        let (loaded_ver, list) = self.with_conn(|conn| {
            let v = self.versions.messages.load(Ordering::Acquire);
            let mut stmt = conn.prepare_cached(
                "SELECT sender_name, sender_handle
                 FROM messages
                 WHERE conversation_id = ?1
                   AND sender_role = 'user'
                   AND sender_handle IS NOT NULL
                   AND trim(sender_handle) <> ''
                 GROUP BY sender_name, sender_handle
                 ORDER BY MAX(created_at) DESC, MAX(rowid) DESC",
            )?;
            let rows = stmt.query_map(params![conversation_id], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok((v, Arc::new(out)))
        })?;
        if let Ok(mut guard) = self.cache.write()
            && self.versions.messages.load(Ordering::Acquire) == loaded_ver
        {
            if guard.sender_identities.0 != loaded_ver {
                guard.sender_identities.1.clear();
                guard.sender_identities.0 = loaded_ver;
            }
            guard
                .sender_identities
                .1
                .insert(conversation_id.to_string(), Arc::clone(&list));
        }
        Ok(list)
    }

    /// Distinct senders mapped to their latest non-empty handle, in first-seen order.
    #[cfg(test)]
    pub fn list_conversation_sender_handles(
        &self,
        conversation_id: &str,
    ) -> AppResult<Vec<(String, String)>> {
        // lock is released.
        let rows = self.with_conn(|conn| {
            // SQLite groups this conversation's rows per sender_name and hands back one row per
            // sender: the first and the last `(created_at, rowid)` it spoke at plus the handle of
            // that last utterance, instead of every message of the conversation. `rowid` breaks
            // same-timestamp ties the way the message index scan always did, so first-seen order
            // and the "latest non-empty handle" winner are unchanged. Trimming stays in Rust, so
            // non-ASCII whitespace is treated like everywhere else in this codebase.
            let mut stmt = conn.prepare(
                "SELECT f.sender_name, f.first_at, f.first_rid, l.last_at, l.last_rid, l.sender_handle
                 FROM (
                     SELECT sender_name, MIN(created_at) AS first_at, rowid AS first_rid
                     FROM messages
                     WHERE conversation_id = ?1
                       AND sender_handle IS NOT NULL AND trim(sender_handle) <> ''
                     GROUP BY sender_name
                 ) f
                 JOIN (
                     SELECT sender_name, MAX(created_at) AS last_at, rowid AS last_rid, sender_handle
                     FROM messages
                     WHERE conversation_id = ?1
                       AND sender_handle IS NOT NULL AND trim(sender_handle) <> ''
                     GROUP BY sender_name
                 ) l ON l.sender_name = f.sender_name",
            )?;
            let rows = stmt.query_map(params![conversation_id], |row| {
                #[cfg(test)]
                crate::db::bench::bump_rows();
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, i64>(4)?,
                    row.get::<_, String>(5)?,
                ))
            })?;
            let mut out = Vec::new();
            for item in rows {
                out.push(item?);
            }
            Ok(out)
        })?;

        // trimmed name -> first (created_at, rowid) it spoke at
        let mut first_seen: std::collections::HashMap<String, (String, i64)> =
            std::collections::HashMap::new();
        // trimmed name -> (created_at, rowid, handle) of its newest utterance
        let mut latest: std::collections::HashMap<String, (String, i64, String)> =
            std::collections::HashMap::new();
        for (raw_name, first_at, first_rid, last_at, last_rid, raw_handle) in rows {
            let name = raw_name.trim().to_string();
            if name.is_empty() {
                continue;
            }
            let slot = first_seen
                .entry(name.clone())
                .or_insert_with(|| (first_at.clone(), first_rid));
            if (first_at.as_str(), first_rid) < (slot.0.as_str(), slot.1) {
                *slot = (first_at, first_rid);
            }
            let handle = raw_handle.trim().to_string();
            let newer = match latest.get(&name) {
                Some((at, previous_rid, _)) => {
                    (last_at.as_str(), last_rid) > (at.as_str(), *previous_rid)
                }
                None => true,
            };
            if newer {
                latest.insert(name, (last_at, last_rid, handle));
            }
        }
        let mut out: Vec<((String, i64), (String, String))> = first_seen
            .into_iter()
            .filter_map(|(name, first)| {
                latest
                    .get(&name)
                    .map(|(_, _, handle)| (first, (name, handle.clone())))
            })
            .collect();
        out.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(out.into_iter().map(|(_, pair)| pair).collect())
    }

    pub fn get_conversation_meta(
        &self,
        id: &str,
    ) -> AppResult<Option<(ConversationRecord, String, i32)>> {
        let Some(conv) = self.get_conversation(id)? else {
            return Ok(None);
        };
        let (created_at, message_count): (String, i32) = self.with_conn(|conn| {
            let created: String = conn.query_row(
                "SELECT created_at FROM conversations WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            let count: i32 = conn.query_row(
                "SELECT COUNT(*) FROM messages WHERE conversation_id = ?1",
                params![id],
                |r| r.get(0),
            )?;
            Ok((created, count))
        })?;
        Ok(Some((
            conv,
            format_display_time(&created_at),
            message_count,
        )))
    }

    /// Preview the exact set eligible for deletion in a single database snapshot.
    pub fn find_related_memory_ids(&self, conversation_ids: &[String]) -> AppResult<RelatedMemoryIds> {
        let selected = selected_conversation_ids(conversation_ids);
        self.with_conn(|conn| {
            let tx = conn.unchecked_transaction()?;
            let related = Self::find_related_memory_ids_conn(&tx, &selected)?;
            tx.commit()?;
            Ok(related)
        })
    }

    fn find_related_memory_ids_conn(
        conn: &rusqlite::Connection,
        selected: &HashSet<&str>,
    ) -> AppResult<RelatedMemoryIds> {
        if selected.is_empty() {
            return Ok(RelatedMemoryIds::default());
        }
        let mut sources = HashSet::new();
        let mut selected_accounts = HashSet::new();
        let mut remaining_accounts = HashSet::new();
        let mut uncertain_channels = HashSet::new();
        let mut remaining_conversations = false;
        let mut conversations = conn.prepare(
            "SELECT id, channel, is_group, external_id FROM conversations",
        )?;
        let mut rows = conversations.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let channel = ChannelKind::from_db(&row.get::<_, String>(1)?);
            let is_group: bool = row.get(2)?;
            let external_id: Option<String> = row.get(3)?;
            let peer = external_id.as_deref().filter(|_| !is_group).and_then(|id| {
                let handle = match channel {
                    ChannelKind::Qq => id.strip_prefix("private:")?,
                    ChannelKind::Telegram => id,
                    ChannelKind::Web => return None,
                };
                stable_memory_handle(channel, handle)
            });
            if selected.contains(id.as_str()) {
                sources.insert(id);
                if let Some(handle) = peer {
                    selected_accounts.insert((channel, handle.to_owned()));
                }
            } else {
                remaining_conversations = true;
                if let Some(handle) = peer {
                    remaining_accounts.insert((channel, handle.to_owned()));
                } else if !is_group && channel != ChannelKind::Web {
                    uncertain_channels.insert(channel);
                }
            }
        }
        if sources.is_empty() {
            return Ok(RelatedMemoryIds::default());
        }

        let mut refs = std::collections::HashMap::<String, HashSet<String>>::new();
        let mut messages = conn.prepare(
            "SELECT m.conversation_id, c.channel, c.is_group, m.sender_role, m.sender_handle, m.memory_refs_json
             FROM messages m JOIN conversations c ON c.id = m.conversation_id
             WHERE m.sender_role = 'user' OR m.memory_refs_json <> '[]'",
        )?;
        let mut rows = messages.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let is_selected = sources.contains(&id);
            if row.get::<_, String>(3)? == "user" {
                let channel = ChannelKind::from_db(&row.get::<_, String>(1)?);
                let handle: Option<String> = row.get(4)?;
                if let Some(handle) = handle.as_deref().and_then(|h| stable_memory_handle(channel, h))
                {
                    let accounts = if is_selected {
                        &mut selected_accounts
                    } else {
                        &mut remaining_accounts
                    };
                    accounts.insert((channel, handle.to_owned()));
                } else if !is_selected && row.get::<_, bool>(2)? {
                    // Legacy group messages and Telegram usernames do not identify a stable account.
                    uncertain_channels.insert(channel);
                }
            }
            if !is_selected {
                let refs_json: String = row.get(5)?;
                let Ok(message_refs) = serde_json::from_str::<Vec<MemoryRefDto>>(&refs_json) else {
                    // A surviving message with unreadable references cannot rule out sharing.
                    return Ok(RelatedMemoryIds::default());
                };
                for reference in message_refs {
                    refs.entry(reference.kind).or_default().insert(reference.id);
                }
            }
        }
        let is_referenced =
            |kind: &str, id: &str| refs.get(kind).is_some_and(|ids| ids.contains(id));

        // A profile needs at least one stable account, and every linked account must be
        // exclusive to the selection. Name matches and retrieval refs cannot nominate it.
        let mut people = HashSet::new();
        let mut protected_people = HashSet::new();
        let mut identities =
            conn.prepare("SELECT person_id, channel, handle FROM person_identities")?;
        let mut rows = identities.query([])?;
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let channel = ChannelKind::from_db(&row.get::<_, String>(1)?);
            let handle: String = row.get(2)?;
            let is_exclusive = stable_memory_handle(channel, &handle).is_some_and(|handle| {
                let account = (channel, handle.to_owned());
                selected_accounts.contains(&account)
                    && !remaining_accounts.contains(&account)
                    && !uncertain_channels.contains(&channel)
                    && !(channel == ChannelKind::Web && remaining_conversations)
            });
            if is_exclusive {
                people.insert(id);
            } else {
                protected_people.insert(id);
            }
        }

        // Deleting a profile cascades to its events; preserve outside, unknown and shared sources.
        let mut events = conn.prepare("SELECT id, person_id, conversation_id FROM person_memories")?;
        let mut rows = events.query([])?;
        while let Some(row) = rows.next()? {
            let source: Option<String> = row.get(2)?;
            if !source.is_some_and(|id| sources.contains(&id))
                || is_referenced("person_event", &row.get::<_, String>(0)?)
            {
                protected_people.insert(row.get(1)?);
            }
        }
        let mut person_ids: Vec<_> = people
            .into_iter()
            .filter(|id| !protected_people.contains(id) && !is_referenced("person", id))
            .collect();
        person_ids.sort_unstable();

        let scoped_ids = |sql: &str, kind| -> AppResult<Vec<String>> {
            let mut stmt = conn.prepare(sql)?;
            let mut rows = stmt.query([])?;
            let mut ids = Vec::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let source: String = row.get(1)?;
                if sources.contains(&source) && !is_referenced(kind, &id) {
                    ids.push(id);
                }
            }
            Ok(ids)
        };
        Ok(RelatedMemoryIds {
            person_ids,
            lore_ids: scoped_ids(
                "SELECT id, conversation_id FROM group_lore WHERE conversation_id IS NOT NULL ORDER BY id",
                "lore",
            )?,
            episode_ids: scoped_ids(
                "SELECT id, conversation_id FROM episodes WHERE conversation_id IS NOT NULL ORDER BY id",
                "episode",
            )?,
        })
    }

    pub fn delete_conversations(
        &self,
        ids: &[String],
        delete_related_memory: bool,
    ) -> AppResult<DeleteConversationsResponse> {
        let selected = selected_conversation_ids(ids);
        if selected.is_empty() {
            return Err(AppError::BadRequest("请选择要删除的对话".to_string()));
        }

        self.with_conn(|conn| {
            // Reserve the SQLite writer before checking ownership, including against other connections.
            let tx =
                rusqlite::Transaction::new_unchecked(conn, rusqlite::TransactionBehavior::Immediate)?;
            let related = if delete_related_memory {
                Self::find_related_memory_ids_conn(&tx, &selected)?
            } else {
                RelatedMemoryIds::default()
            };
            let mut result = DeleteConversationsResponse {
                deleted_conversations: 0,
                deleted_people: 0,
                deleted_lore: 0,
                deleted_episodes: 0,
            };
            for conv_id in selected {
                result.deleted_conversations +=
                    tx.execute("DELETE FROM conversations WHERE id = ?1", params![conv_id])? as i32;
            }
            if result.deleted_conversations == 0 {
                return Err(AppError::NotFound("未找到要删除的对话".to_string()));
            }
            for pid in related.person_ids {
                result.deleted_people +=
                    tx.execute("DELETE FROM people WHERE id = ?1", params![pid])? as i32;
            }
            for lid in related.lore_ids {
                result.deleted_lore +=
                    tx.execute("DELETE FROM group_lore WHERE id = ?1", params![lid])? as i32;
            }
            for eid in related.episode_ids {
                result.deleted_episodes +=
                    tx.execute("DELETE FROM episodes WHERE id = ?1", params![eid])? as i32;
            }
            tx.commit()?;
            Ok(result)
        })
    }
}

fn transfer_text_media_names(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices(MEDIA_URL_PREFIX).filter_map(|(start, _)| {
        let before = &text[..start];
        // Only a root-relative URL, not the path of an external URL or a filesystem path.
        if before.chars().next_back().is_some_and(|c| {
            !c.is_whitespace() && !"([<{\"'`：，。！？；（【“‘、".contains(c)
        }) {
            return None;
        }
        let tail = &text[start + MEDIA_URL_PREFIX.len()..];
        let angle_url = before.ends_with('<');
        let markdown_url = before.trim_end().ends_with("](");
        let end = tail.find(|c: char| {
            c.is_whitespace() || match (angle_url, markdown_url) {
                (true, _) => ">?#".contains(c),
                (false, true) => ")?#".contains(c),
                (false, false) => "()[]<>\"'`/?#。，“”！；：）】".contains(c),
            }
        }).unwrap_or(tail.len());
        if tail[end..].starts_with(['/', '(']) {
            return None;
        }
        let mut name = &tail[..end];
        if !markdown_url && !angle_url {
            name = name.trim_end_matches(['.', ',', '!', ';', ':']);
        }
        (!name.is_empty()).then_some(name)
    })
}

fn selected_conversation_ids(ids: &[String]) -> HashSet<&str> {
    ids.iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .collect()
}

fn stable_memory_handle(channel: ChannelKind, handle: &str) -> Option<&str> {
    let stable = match channel {
        ChannelKind::Web => handle == "admin",
        // Telegram @usernames can change or be reassigned; only numeric user IDs are stable.
        ChannelKind::Qq | ChannelKind::Telegram => {
            !handle.is_empty() && !handle.starts_with('0') && handle.bytes().all(|b| b.is_ascii_digit())
        }
    };
    stable.then_some(handle)
}

fn truncate_preview(text: &str, max_chars: usize) -> String {
    let single_line = text.replace(['\r', '\n'], " ");
    let trimmed = single_line.trim();
    let mut chars = trimmed.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

/// Conversation preview of one message: `[图片]` for an image-only message, otherwise the
/// content cut to 64 characters. `append_message_full` and the preview rollback after a failed
/// delivery both use this rule, so rolling back shows exactly what the append would have shown.
fn message_preview(content: &str, has_attachments: bool) -> String {
    if content.trim().is_empty() && has_attachments {
        "[图片]".to_string()
    } else {
        truncate_preview(content, 64)
    }
}
