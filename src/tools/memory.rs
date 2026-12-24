use async_trait::async_trait;
use serde_json::{Value, json};

use crate::core::memory::{MemoryScope, PersonRecall, person_aliases};
use crate::core::tool::{
    Tool, ToolConfig, ToolContext, ToolInvocationSource, ToolOutput, truncate_chars,
};
use crate::db::soul::TOOL_MEMORY_OPS;
use crate::db::{ConversationRecord, Db};
use crate::error::{AppError, AppResult};
use crate::types::EpisodeStatus;

/// Newest events of a matched person the tool looks through for the query.
const MAX_PERSON_EVENTS_IN_TOOL: usize = 30;

fn memory_conversation(db: &Db, ctx: &ToolContext) -> AppResult<ConversationRecord> {
    db.get_conversation(&ctx.conversation_id)?
        .filter(|conv| conv.channel == ctx.channel && conv.is_group == ctx.is_group)
        .ok_or_else(|| AppError::NotFound("来源会话不存在".into()))
}

fn speaker_account(ctx: &ToolContext) -> Option<&str> {
    if ctx.invocation_source != ToolInvocationSource::Chat {
        return None;
    }
    ctx.speaker_handle.as_deref().map(str::trim).filter(|h| !h.is_empty())
}

pub struct SearchMemoryTool {
    db: Db,
}

impl SearchMemoryTool {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl Tool for SearchMemoryTool {
    fn name(&self) -> &'static str {
        "search_memory"
    }

    fn label(&self) -> &'static str {
        "检索记忆"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_MEMORY_OPS
    }

    fn description(&self) -> &'static str {
        "主动搜索三层记忆库（人物档案、群梗库、话题线索）。当用户追问某个人、某个群梗或以前聊过的话题，而当前上下文信息不够时调用。"
    }

    fn parameters_schema(&self, _config: &ToolConfig) -> Value {
        json!({
            "type": "object",
            "properties": {
                "query": {
                    "type": "string",
                    "description": "要查找的人名、关键词、梗或话题"
                }
            },
            "required": ["query"]
        })
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        _config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput> {
        let query = input
            .get("query")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少检索关键词 query".to_string()))?;
        let q = query.to_lowercase();

        // Same scope rule as the hot path and the digest prompt: a conversation with
        // `allow_cross_chat_memory` off can only find what belongs to that conversation.
        let conv = memory_conversation(&self.db, ctx)?;
        let scope = MemoryScope::resolve(&self.db, &conv)?;
        let local_accounts = self.db.memory_conversation_handles(&conv.id)?;
        let mut profiles = self.db.list_people()?;
        let recall = PersonRecall::new(
            &profiles,
            &conv,
            speaker_account(ctx),
            local_accounts.iter().map(String::as_str),
            [ctx.speaker_name.as_str()],
        );
        profiles.sort_by_key(|person| !recall.is_active(person));
        let people: Vec<Value> = profiles
            .into_iter()
            .filter(|p| recall.allows_search(p, &q, scope.allows_cross_chat()))
            .filter_map(|p| {
                let profile_hit = p.name.to_lowercase().contains(&q)
                    || p.nickname.as_deref().is_some_and(|n| n.to_lowercase().contains(&q))
                    || (scope.allows_cross_chat() && person_aliases(&p).any(|a| a.to_lowercase().contains(&q)))
                    || p.summary.to_lowercase().contains(&q)
                    || p.traits.iter().any(|t| t.to_lowercase().contains(&q));
                let events: Vec<Value> = self
                    .db
                    .list_recent_person_memories(&p.id, MAX_PERSON_EVENTS_IN_TOOL)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|event| scope.allows_person_event(event))
                    .filter(|event| event.event_text.to_lowercase().contains(&q))
                    .take(3)
                    .map(|event| {
                        json!({
                            "date": event.event_date,
                            "text": event.event_text,
                        })
                    })
                    .collect();
                // A person is a hit when their profile matches, or when one of their events
                // does: a remembered event is searchable too.
                if !profile_hit && events.is_empty() {
                    return None;
                }
                Some(json!({
                    "name": p.name,
                    "relationship": p.relationship,
                    "summary": p.summary,
                    "traits": p.traits,
                    "events": events,
                }))
            })
            .take(5)
            .collect();

        let lore: Vec<Value> = self
            .db
            .list_lore()?
            .into_iter()
            .filter(|l| scope.allows_lore(l))
            .filter(|l| {
                l.phrase.to_lowercase().contains(&q)
                    || l.meaning.to_lowercase().contains(&q)
                    || l.group_name.to_lowercase().contains(&q)
            })
            .take(5)
            .map(|l| {
                json!({
                    "group": l.group_name,
                    "phrase": l.phrase,
                    "meaning": l.meaning,
                    "origin": l.origin,
                })
            })
            .collect();

        let episodes: Vec<Value> = self
            .db
            .list_episodes()?
            .into_iter()
            .filter(|e| scope.allows_episode(e))
            .filter(|e| {
                e.title.to_lowercase().contains(&q)
                    || e.summary.to_lowercase().contains(&q)
                    || e.scope_label.to_lowercase().contains(&q)
            })
            .take(5)
            .map(|e| {
                json!({
                    "title": e.title,
                    "scope": e.scope_label,
                    "status": e.status.as_str(),
                    "summary": e.summary,
                })
            })
            .collect();

        let total = people.len() + lore.len() + episodes.len();
        Ok(ToolOutput {
            content_for_llm: json!({
                "query": query,
                "people": people,
                "lore": lore,
                "episodes": episodes,
            }),
            summary: format!("检索记忆「{}」", truncate_chars(query, 32)),
            result_snippet: if total == 0 {
                "三层记忆中暂无匹配记录".to_string()
            } else {
                format!(
                    "命中 {} 条（人物 {} / 群梗 {} / 话题 {}）",
                    total,
                    people.len(),
                    lore.len(),
                    episodes.len()
                )
            },
            media_paths: Vec::new(),
        })
    }
}

pub struct SaveMemoryTool {
    db: Db,
}

impl SaveMemoryTool {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl Tool for SaveMemoryTool {
    fn name(&self) -> &'static str {
        "save_memory"
    }

    fn label(&self) -> &'static str {
        "写入记忆"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_MEMORY_OPS
    }

    fn description(&self) -> &'static str {
        "主动把重要信息立即写入三层记忆库（人物档案 person、群梗 lore 或近期话题 episode）。当用户明确说「记住…」「帮我记一下…」或透露重要偏好/计划/群梗时调用。"
    }

    fn parameters_schema(&self, _config: &ToolConfig) -> Value {
        json!({
            "type": "object",
            "properties": {
                "kind": {
                    "type": "string",
                    "enum": ["person", "lore", "episode"],
                    "description": "记忆类型：person（人物偏好/特点）、lore（群梗/黑话）、episode（近期未完话题/计划）"
                },
                "title": {
                    "type": "string",
                    "description": "person 第三方新记录填人名，当前发言人用 person_target；lore 填梗词；episode 填话题标题"
                },
                "person_target": {
                    "type": "string",
                    "enum": ["speaker"],
                    "description": "仅当记忆明确属于当前发言人时填 speaker；账号由系统确定。不要用同名、外号或自报账号指定其他档案。"
                },
                "detail": {
                    "type": "string",
                    "description": "具体内容说明（如人物印象、梗的含义、话题进展）"
                },
                "traits": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "仅 person 可选：1-4 个简短标签"
                },
                "status": {
                    "type": "string",
                    "enum": ["open", "stale", "resolved"],
                    "description": "仅 episode 可选：进行中 open、沉寂待确认 stale 或已完结 resolved"
                }
            },
            "required": ["kind", "title", "detail"]
        })
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        _config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput> {
        let kind = input
            .get("kind")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::BadRequest("缺少记忆类型 kind".to_string()))?;
        let title = input
            .get("title")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少标题/名称 title".to_string()))?;
        let detail = input
            .get("detail")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少记忆内容 detail".to_string()))?;

        match kind {
            "person" => {
                let traits: Vec<String> = input
                    .get("traits")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str().map(|s| s.trim().to_string()))
                            .filter(|s| !s.is_empty())
                            .collect()
                    })
                    .unwrap_or_default();
                let conv = memory_conversation(&self.db, ctx)?;
                let scope = MemoryScope::resolve(&self.db, &conv)?;
                let (name, identity) = match input.get("person_target") {
                    Some(target) if target.as_str() == Some("speaker") => {
                        let handle = speaker_account(ctx).ok_or_else(|| {
                            AppError::BadRequest("当前发言人没有可信账号，不能更新人物档案".into())
                        })?;
                        let name = ctx.speaker_name.trim();
                        if name.is_empty() {
                            return Err(AppError::BadRequest("缺少当前发言人的称呼".into()));
                        }
                        (name, Some((conv.channel, handle, name)))
                    }
                    Some(_) => return Err(AppError::BadRequest("不支持的人物记忆目标".into())),
                    None if !scope.allows_cross_chat() => {
                        return Err(AppError::BadRequest("此会话只允许按可信发言人账号写入人物记忆".into()));
                    }
                    None if title.to_lowercase() == ctx.speaker_name.trim().to_lowercase() => {
                        return Err(AppError::BadRequest("发言人记忆请指定 person_target 为 speaker".into()));
                    }
                    None => (title, None),
                };
                let saved = self.db.upsert_person_from_digest(
                    name,
                    None,
                    None,
                    Some(detail),
                    &traits,
                    identity,
                )?;
                Ok(ToolOutput {
                    content_for_llm: json!({
                        "ok": true,
                        "kind": "person",
                        "id": saved.id,
                        "name": saved.name,
                    }),
                    summary: format!("更新人物记忆「{}」", saved.name),
                    result_snippet: truncate_chars(detail, 70),
                    media_paths: Vec::new(),
                })
            }
            "lore" => {
                let conv = memory_conversation(&self.db, ctx)?;
                if !conv.is_group {
                    return Err(AppError::BadRequest("私聊不能写入群梗".into()));
                }
                let saved = self.db.upsert_lore_from_digest(
                    &conv.title,
                    conv.channel,
                    title,
                    detail,
                    Some(&format!("由 {} 在对话中提到", ctx.speaker_name)),
                    &ctx.conversation_id,
                )?;
                Ok(ToolOutput {
                    content_for_llm: json!({
                        "ok": true,
                        "kind": "lore",
                        "id": saved.id,
                        "phrase": saved.phrase,
                    }),
                    summary: format!("记住群梗「{}」", saved.phrase),
                    result_snippet: truncate_chars(detail, 70),
                    media_paths: Vec::new(),
                })
            }
            "episode" => {
                let status = match input.get("status").and_then(|v| v.as_str()) {
                    Some("stale") => EpisodeStatus::Stale,
                    Some("resolved") => EpisodeStatus::Resolved,
                    _ => EpisodeStatus::Open,
                };
                let saved = self.db.upsert_episode_from_digest(
                    title,
                    &ctx.conversation_title,
                    ctx.channel,
                    status,
                    detail,
                    &ctx.conversation_id,
                )?;
                Ok(ToolOutput {
                    content_for_llm: json!({
                        "ok": true,
                        "kind": "episode",
                        "id": saved.id,
                        "title": saved.title,
                    }),
                    summary: format!("记下话题「{}」", saved.title),
                    result_snippet: truncate_chars(detail, 70),
                    media_paths: Vec::new(),
                })
            }
            other => Err(AppError::BadRequest(format!("不支持的记忆类型：{other}"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{ChannelKind, UpdateChatPolicyRequest};

    fn tool_context(
        conversation_id: &str,
        title: &str,
        channel: ChannelKind,
        is_group: bool,
        speaker: &str,
    ) -> ToolContext {
        ToolContext {
            conversation_id: conversation_id.to_string(),
            conversation_title: title.to_string(),
            channel,
            is_group,
            speaker_name: speaker.to_string(),
            speaker_handle: None,
            invocation_source: crate::core::tool::ToolInvocationSource::Chat,
        }
    }

    fn allow_cross_chat(db: &Db, external_id: &str, is_group: bool, title: &str, allowed: bool) {
        let existing = db
            .get_chat_policy(ChannelKind::Telegram, external_id, is_group, title)
            .unwrap();
        db.update_chat_policy(&UpdateChatPolicyRequest {
            channel: ChannelKind::Telegram,
            external_id: external_id.to_string(),
            is_group,
            reply_mode: existing.reply_mode,
            cooldown_seconds: existing.cooldown_seconds,
            daily_proactive_limit: existing.daily_proactive_limit,
            quiet_hours_start: existing.quiet_hours_start,
            quiet_hours_end: existing.quiet_hours_end,
            trigger_keywords: Some(existing.trigger_keywords),
            context_history_limit: Some(existing.context_history_limit),
            reply_length: Some(existing.reply_length),
            custom_instruction: Some(existing.custom_instruction),
            allow_tools: Some(existing.allow_tools),
            allow_image_gen: Some(existing.allow_image_gen),
            allow_routine_tools: Some(existing.allow_routine_tools),
            enable_memory_digest: Some(existing.enable_memory_digest),
            allow_cross_chat_memory: Some(allowed),
        })
        .unwrap();
    }

    #[tokio::test]
    async fn search_namesakes_only_returns_the_verified_profile_and_visible_events() {
        let db = Db::open_in_memory().unwrap();
        let channel = ChannelKind::Telegram;
        let local = db.upsert_external_conversation(channel, "scope-local", "本群", true, "同名").unwrap();
        let other = db.upsert_external_conversation(channel, "scope-other", "外群", true, "同名").unwrap();
        let own = db.create_person("同名", None, "群友", "本群摘要", &[]).unwrap();
        let namesake = db.create_person("同名", None, "群友", "外群摘要", &[]).unwrap();
        db.link_person_identity(&own.id, channel, "local-account", "同名").unwrap();
        db.link_person_identity(&own.id, ChannelKind::Qq, "off-platform", "平台私有别名").unwrap();
        db.link_person_identity(&namesake.id, channel, "other-account", "同名").unwrap();
        db.append_message_with_handle(&other.id, None, "user", "同名", Some("other-account"), "消息").unwrap();
        db.append_message_with_handle(&local.id, None, "assistant", "同名", Some("other-account"), "消息").unwrap();
        for (person, event, owner) in [
            (&own, "露营本群事件", Some(local.id.as_str())),
            (&own, "露营其他会话事件", Some(other.id.as_str())),
            (&own, "露营人工事件", None),
            (&namesake, "露营同名事件", Some(other.id.as_str())),
        ] {
            db.append_person_memory(&person.id, "2026-12-01", event, None, owner).unwrap();
        }
        allow_cross_chat(&db, "scope-local", true, "本群", false);
        let tool = SearchMemoryTool::new(db.clone());
        let mut ctx = tool_context(&local.id, &local.title, channel, true, "同名");
        let cfg = ToolConfig::default();
        for query in ["同名", "外群摘要", "露营"] {
            let out = tool.execute(&ctx, &cfg, json!({"query": query})).await.unwrap();
            assert_eq!(out.content_for_llm["people"], json!([]));
        }
        ctx.speaker_handle = Some("local-account".into());
        let exact = tool.execute(&ctx, &cfg, json!({"query": "同名"})).await.unwrap();
        assert_eq!(exact.content_for_llm["people"].as_array().unwrap().len(), 1);
        assert_eq!(exact.content_for_llm["people"][0]["summary"], "本群摘要");
        let events = tool.execute(&ctx, &cfg, json!({"query": "露营"})).await.unwrap();
        let events = events.content_for_llm["people"][0]["events"].as_array().unwrap();
        assert_eq!(events.len(), 2);
        for expected in ["露营本群事件", "露营人工事件"] {
            assert!(events.iter().any(|event| event["text"] == expected));
        }
        let external_alias = tool.execute(&ctx, &cfg, json!({"query": "平台私有别名"})).await.unwrap();
        assert_eq!(external_alias.content_for_llm["people"], json!([]));

        // A name in the participant list alone can neither grant local visibility nor turn
        // an explicitly cross-chat search into the wrong person's profile.
        db.upsert_external_conversation(channel, "scope-local", "本群", true, "阿岚").unwrap();
        let participant = db.create_person("阿岚", None, "群友", "找到已验证的组员", &[]).unwrap();
        db.link_person_identity(&participant.id, channel, "participant-account", "阿岚").unwrap();
        allow_cross_chat(&db, "scope-local", true, "本群", true);
        let unverified = tool.execute(&ctx, &cfg, json!({"query": "阿岚"})).await.unwrap();
        assert_eq!(unverified.content_for_llm["people"], json!([]));
        db.append_message_with_handle(&local.id, None, "user", "阿岚", Some("participant-account"), "消息").unwrap();
        allow_cross_chat(&db, "scope-local", true, "本群", false);
        let verified = tool.execute(&ctx, &cfg, json!({"query": "阿岚"})).await.unwrap();
        assert_eq!(verified.content_for_llm["people"].as_array().unwrap().len(), 1);
        assert_eq!(verified.content_for_llm["people"][0]["summary"], "找到已验证的组员");

        db.with_conn(|conn| {
            conn.execute_batch("ALTER TABLE chat_policies RENAME COLUMN allow_cross_chat_memory TO unavailable")?;
            Ok(())
        }).unwrap();
        assert!(tool.execute(&ctx, &cfg, json!({"query": "同名"})).await.is_err());
    }

    #[tokio::test]
    async fn save_namesakes_uses_internal_speaker_account_and_never_overwrites_by_name() {
        let db = Db::open_in_memory().unwrap();
        let channel = ChannelKind::Telegram;
        let conv = db.upsert_external_conversation(channel, "save-local", "本群", true, "同名").unwrap();
        let namesake = db.create_person("同名", Some("手工别名"), "群友", "原始摘要", &[]).unwrap();
        db.link_person_identity(&namesake.id, channel, "other-account", "同名").unwrap();
        let manual = db.create_person("手工记录", None, "朋友", "人工摘要", &[]).unwrap();
        let tool = SaveMemoryTool::new(db.clone());
        let cfg = ToolConfig::default();
        let mut ctx = tool_context(&conv.id, &conv.title, channel, true, "同名");
        for title in ["同名", "手工别名", "手工记录"] {
            let args = json!({"kind":"person", "title":title, "detail":"不能覆盖", "handle":"other-account"});
            assert!(tool.execute(&ctx, &cfg, args).await.is_err());
        }
        allow_cross_chat(&db, "save-local", true, "本群", false);
        let request = |detail| json!({"kind":"person", "title":"同名", "detail":detail, "person_target":"speaker", "handle":"other-account"});
        assert!(tool.execute(&ctx, &cfg, request("未验证")).await.is_err());
        ctx.speaker_handle = Some("local-account".into());
        let first = tool.execute(&ctx, &cfg, request("新建本人")).await.unwrap();
        let update = tool.execute(&ctx, &cfg, request("更新本人")).await.unwrap();
        let own = db.find_person_by_identity(channel, "local-account").unwrap().unwrap();
        assert_eq!(first.content_for_llm["id"], own.id);
        assert_eq!(update.content_for_llm["id"], own.id);
        assert_ne!(own.id, namesake.id);
        assert_eq!(own.summary, "更新本人");
        assert_eq!(db.get_person(&namesake.id).unwrap().unwrap().summary, "原始摘要");
        assert_eq!(db.get_person(&manual.id).unwrap().unwrap().summary, "人工摘要");
        assert_eq!(db.list_people().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn private_lore_is_neither_written_nor_recalled_by_memory_tools() {
        let db = Db::open_in_memory().unwrap();
        let ch = ChannelKind::Telegram;
        let private = db
            .upsert_external_conversation(ch, "12001", "Tea room", false, "Peer")
            .unwrap();
        let group = db
            .upsert_external_conversation(ch, "-12001", "Tea room", true, "Peer")
            .unwrap();
        db.with_conn(|conn| {
            conn.execute(
                "INSERT INTO group_lore (id, group_name, channel, phrase, meaning, conversation_id, created_at, updated_at)
                 VALUES ('old-private', 'Former title', 'telegram', 'test phrase', 'private detail', ?1, '2026-01-01', '2026-01-01'),
                        ('old-unbound', 'Tea room', 'telegram', 'test phrase', 'unbound private detail', NULL, '2026-01-01', '2026-01-01')",
                [&private.id],
            )?;
            Ok(())
        }).unwrap();
        let save = SaveMemoryTool::new(db.clone());
        let search = SearchMemoryTool::new(db.clone());
        let cfg = ToolConfig::default();
        let mut private_ctx = tool_context(&private.id, &private.title, ch, false, "Peer");
        let group_ctx = tool_context(&group.id, &group.title, ch, true, "Peer");
        let args = |title, detail| json!({"kind":"lore", "title":title, "detail":detail});
        for title in ["new phrase", "test phrase"] {
            assert!(save.execute(&private_ctx, &cfg, args(title, "rejected")).await.is_err());
        }
        private_ctx.is_group = true;
        assert!(save.execute(&private_ctx, &cfg, args("new phrase", "rejected")).await.is_err());
        private_ctx.is_group = false;
        assert_eq!(db.get_lore("old-private").unwrap().unwrap().meaning, "private detail");
        assert!(db.list_lore().unwrap().is_empty());

        let created = save.execute(&group_ctx, &cfg, args("test phrase", "group detail")).await.unwrap();
        let updated = save.execute(&group_ctx, &cfg, args("test phrase", "updated group detail")).await.unwrap();
        assert_eq!(created.content_for_llm["id"], updated.content_for_llm["id"]);
        assert_eq!(db.list_lore().unwrap().len(), 1);
        for (conv, ctx) in [(&private, &private_ctx), (&group, &group_ctx)] {
            allow_cross_chat(&db, conv.external_id.as_deref().unwrap(), conv.is_group, &conv.title, true);
            let found = search.execute(ctx, &cfg, json!({"query": "test phrase"})).await.unwrap();
            let lore = found.content_for_llm["lore"].as_array().unwrap();
            assert_eq!(lore.len(), 1);
            assert_eq!(lore[0]["meaning"], "updated group detail");
            let scope = MemoryScope::new(&db, conv, true).unwrap();
            let recalled = crate::core::memory::retrieve_hot_context(&db, conv, "Peer", None, "test phrase", &scope).unwrap();
            assert!(recalled.prompt_block.contains("updated group detail"));
            assert!(!recalled.prompt_block.contains("private detail"));
        }
        db.delete_conversations(std::slice::from_ref(&private.id), false).unwrap();
        let found = search.execute(&group_ctx, &cfg, json!({"query": "test phrase"})).await.unwrap();
        assert_eq!(found.content_for_llm["lore"].as_array().unwrap().len(), 1);
        assert!(db.get_lore("old-private").unwrap().unwrap().source_missing);
    }

    /// `search_memory` applies the same conversation scope as the chat hot path: with
    /// cross-chat memory off, another chat's lore, episodes and people stay hidden.
    #[tokio::test]
    async fn search_memory_respects_the_conversation_scope() {
        let db = Db::open_in_memory().unwrap();
        let conv_a = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "group:-1001",
                "周五下班喝一杯",
                true,
                "小满",
            )
            .unwrap();
        let conv_b = db
            .upsert_external_conversation_for_account(
                ChannelKind::Telegram,
                None,
                "group:-1002",
                "周五下班喝一杯",
                true,
                "小满",
            )
            .unwrap();

        db.create_lore(
            "周五小组旧名",
            ChannelKind::Telegram,
            "续命液",
            "靠冰美式撑过下午",
            None,
            Some(&conv_a.id),
        )
        .unwrap();
        db.create_lore(
            "周五下班喝一杯",
            ChannelKind::Telegram,
            "战术猫车",
            "被怪物打回营地",
            None,
            Some(&conv_b.id),
        )
        .unwrap();
        db.create_episode(
            "周六 21:00 怪猎发车",
            "周五下班喝一杯",
            ChannelKind::Telegram,
            EpisodeStatus::Open,
            "老周约好周六晚九点发车联机",
            Some(&conv_b.id),
        )
        .unwrap();
        db.create_episode(
            "周五咖啡馆",
            "周五小组旧名",
            ChannelKind::Telegram,
            EpisodeStatus::Open,
            "下班后一起喝续命液",
            Some(&conv_a.id),
        )
        .unwrap();
        let lin = db
            .create_person("林澄", None, "主人", "写 Rust", &["Rust".into()])
            .unwrap();
        db.append_person_memory(&lin.id, "2025-11-02", "和主人在手冲馆试豆", None, None)
            .unwrap();
        db.create_person(
            "阿哲",
            Some("熬夜冠军"),
            "常驻群友",
            "爱熬夜",
            &["熬夜".into()],
        )
        .unwrap();

        let tool = SearchMemoryTool::new(db.clone());
        let ctx = tool_context(
            &conv_a.id,
            &conv_a.title,
            ChannelKind::Telegram,
            true,
            "小满",
        );

        // Cross-chat memory allowed (the policy default): every chat's records are findable.
        let open = tool
            .execute(&ctx, &ToolConfig::default(), json!({ "query": "战术猫车" }))
            .await
            .unwrap();
        assert_eq!(open.content_for_llm["lore"].as_array().unwrap().len(), 1);
        let people = tool
            .execute(&ctx, &ToolConfig::default(), json!({ "query": "熬夜" }))
            .await
            .unwrap();
        assert_eq!(people.content_for_llm["people"][0]["name"], "阿哲");
        // Person events are searchable too.
        let events = tool
            .execute(&ctx, &ToolConfig::default(), json!({ "query": "手冲馆" }))
            .await
            .unwrap();
        assert_eq!(
            events.content_for_llm["people"][0]["events"][0]["text"],
            "和主人在手冲馆试豆"
        );

        // Cross-chat memory off for this conversation: other chats' records are filtered out.
        allow_cross_chat(&db, "group:-1001", true, "周五下班喝一杯", false);

        let other_lore = tool
            .execute(&ctx, &ToolConfig::default(), json!({ "query": "战术猫车" }))
            .await
            .unwrap();
        assert!(
            other_lore.content_for_llm["lore"]
                .as_array()
                .unwrap()
                .is_empty(),
            "another group's lore must not be searchable: {other_lore:?}",
            other_lore = other_lore.content_for_llm
        );
        let own_lore = tool
            .execute(&ctx, &ToolConfig::default(), json!({ "query": "续命液" }))
            .await
            .unwrap();
        assert_eq!(
            own_lore.content_for_llm["lore"].as_array().unwrap().len(),
            1
        );
        assert_eq!(
            own_lore.content_for_llm["episodes"][0]["title"],
            "周五咖啡馆"
        );

        let other_episode = tool
            .execute(&ctx, &ToolConfig::default(), json!({ "query": "怪猎发车" }))
            .await
            .unwrap();
        assert!(
            other_episode.content_for_llm["episodes"]
                .as_array()
                .unwrap()
                .is_empty(),
            "another group's episode must not be searchable"
        );

        let other_person = tool
            .execute(&ctx, &ToolConfig::default(), json!({ "query": "阿哲" }))
            .await
            .unwrap();
        assert!(
            other_person.content_for_llm["people"]
                .as_array()
                .unwrap()
                .is_empty(),
            "a person this conversation never met must not surface"
        );
    }
}
