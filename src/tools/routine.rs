use async_trait::async_trait;
use serde_json::{Value, json};

use crate::core::tool::{Tool, ToolConfig, ToolContext, ToolOutput, truncate_chars};
use crate::db::Db;
use crate::db::soul::TOOL_ROUTINE_OPS;
use crate::error::{AppError, AppResult};
use crate::types::{RoutineScheduleKind, UpsertRoutineRequest};

pub struct CreateRoutineTool {
    db: Db,
}

impl CreateRoutineTool {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl Tool for CreateRoutineTool {
    fn name(&self) -> &'static str {
        "create_routine"
    }

    fn label(&self) -> &'static str {
        "创建定时任务"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_ROUTINE_OPS
    }

    fn description(&self) -> &'static str {
        "为当前会话创建自然语言提醒或周期定时任务（如「10分钟后提醒我喝水」「每天早上9点汇总AI新闻」「每周五18点提醒写周报」）。"
    }

    /// A routine run must not schedule more routines, so only a chat turn may call this.
    fn allowed_in_routine(&self) -> bool {
        false
    }

    fn parameters_schema(&self, _config: &ToolConfig) -> Value {
        json!({
            "type": "object",
            "properties": {
                "name": {
                    "type": "string",
                    "description": "简短的任务名称，如「喝水提醒」「每日 AI 简报」"
                },
                "schedule_kind": {
                    "type": "string",
                    "enum": ["once", "daily", "weekly", "interval"],
                    "description": "触发类型：once（单次）、daily（每天）、weekly（每周）、interval（固定间隔分钟）"
                },
                "schedule_spec": {
                    "type": "string",
                    "description": "时间规格：once 用 'YYYY-MM-DD HH:MM' 或相对时间 '+15m'/' +2h'；daily 用 'HH:MM'；weekly 用 'MON,WED,FRI@09:00'；interval 用分钟整数如 '60'"
                },
                "prompt": {
                    "type": "string",
                    "description": "到点后 BeBot 需要执行或发送的内容说明"
                }
            },
            "required": ["name", "schedule_kind", "schedule_spec", "prompt"]
        })
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        _config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput> {
        let name = input
            .get("name")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少任务名称 name".to_string()))?;
        let kind_str = input
            .get("schedule_kind")
            .and_then(|v| v.as_str())
            .ok_or_else(|| AppError::BadRequest("缺少触发类型 schedule_kind".to_string()))?;
        let schedule_kind = match kind_str {
            "once" => RoutineScheduleKind::Once,
            "daily" => RoutineScheduleKind::Daily,
            "weekly" => RoutineScheduleKind::Weekly,
            "interval" => RoutineScheduleKind::Interval,
            other => return Err(AppError::BadRequest(format!("未知触发类型：{other}"))),
        };
        let schedule_spec = input
            .get("schedule_spec")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少时间规格 schedule_spec".to_string()))?;
        let prompt = input
            .get("prompt")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| AppError::BadRequest("缺少执行说明 prompt".to_string()))?;

        let created = self.db.create_routine(&UpsertRoutineRequest {
            name: name.to_string(),
            conversation_id: ctx.conversation_id.clone(),
            schedule_kind,
            schedule_spec: schedule_spec.to_string(),
            prompt: prompt.to_string(),
            enabled: Some(true),
        })?;
        let dto = created.to_dto();

        Ok(ToolOutput {
            content_for_llm: json!({
                "ok": true,
                "id": dto.id,
                "name": dto.name,
                "schedule": dto.schedule_label,
                "next_run_at": dto.next_run_at,
                "conversation": dto.conversation_title,
            }),
            summary: format!("创建定时任务「{}」", truncate_chars(&dto.name, 28)),
            result_snippet: format!(
                "{} · 下次 {}",
                dto.schedule_label,
                dto.next_run_at.as_deref().unwrap_or("待定")
            ),
            media_paths: Vec::new(),
        })
    }
}

pub struct ListRoutinesTool {
    db: Db,
}

impl ListRoutinesTool {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl Tool for ListRoutinesTool {
    fn name(&self) -> &'static str {
        "list_routines"
    }

    fn label(&self) -> &'static str {
        "查看定时任务"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_ROUTINE_OPS
    }

    fn description(&self) -> &'static str {
        "查看当前会话已经设置的提醒与周期定时任务列表（不含其他会话的任务）。当用户问「我设了哪些提醒」「有哪些定时任务」时调用；取消任务前也可先用它确认 id。"
    }

    fn parameters_schema(&self, _config: &ToolConfig) -> Value {
        json!({
            "type": "object",
            "properties": {}
        })
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        _config: &ToolConfig,
        _input: Value,
    ) -> AppResult<ToolOutput> {
        let routines = self
            .db
            .list_routines_in_conversation(&ctx.conversation_id)?;
        let list: Vec<Value> = routines
            .iter()
            .map(|r| {
                let dto = r.to_dto();
                json!({
                    "id": dto.id,
                    "name": dto.name,
                    "schedule": dto.schedule_label,
                    "enabled": dto.enabled,
                    "next_run_at": dto.next_run_at,
                    "prompt": dto.prompt,
                })
            })
            .collect();

        Ok(ToolOutput {
            content_for_llm: json!({
                "count": list.len(),
                "routines": list,
            }),
            summary: "查看定时任务列表".to_string(),
            result_snippet: format!("当前会话共有 {} 个定时任务", routines.len()),
            media_paths: Vec::new(),
        })
    }
}

pub struct DeleteRoutineTool {
    db: Db,
}

impl DeleteRoutineTool {
    pub fn new(db: Db) -> Self {
        Self { db }
    }
}

#[async_trait]
impl Tool for DeleteRoutineTool {
    fn name(&self) -> &'static str {
        "delete_routine"
    }

    fn label(&self) -> &'static str {
        "取消定时任务"
    }

    fn setting_key(&self) -> &'static str {
        TOOL_ROUTINE_OPS
    }

    fn description(&self) -> &'static str {
        "取消当前会话里的提醒或周期定时任务。用户说「不用提醒我了」「把那个提醒取消掉」时调用。可用 list_routines 给出的 id，或用当前会话里唯一的任务名称。"
    }

    /// Deleting routines from inside a routine run is never allowed.
    fn allowed_in_routine(&self) -> bool {
        false
    }

    fn parameters_schema(&self, _config: &ToolConfig) -> Value {
        json!({
            "type": "object",
            "properties": {
                "id": {
                    "type": "string",
                    "description": "定时任务 id（优先使用，从 list_routines 结果中获得）"
                },
                "name": {
                    "type": "string",
                    "description": "任务名称，仅当该名称在当前会话里唯一时可用"
                }
            }
        })
    }

    async fn execute(
        &self,
        ctx: &ToolContext,
        _config: &ToolConfig,
        input: Value,
    ) -> AppResult<ToolOutput> {
        let text = |key: &str| {
            input
                .get(key)
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
        };
        // Only this conversation's routines are visible here, so an id taken from another
        // conversation reads as missing rather than as something this caller can remove.
        let owned = self
            .db
            .list_routines_in_conversation(&ctx.conversation_id)?;
        let target = match (text("id"), text("name")) {
            (Some(id), _) => owned
                .iter()
                .find(|r| r.id == id)
                .cloned()
                .ok_or_else(|| AppError::NotFound("当前会话没有找到这个定时任务".to_string()))?,
            (None, Some(name)) => {
                let matched: Vec<_> = owned.iter().filter(|r| r.name == name).collect();
                match matched.len() {
                    0 => {
                        return Err(AppError::NotFound(format!(
                            "当前会话没有名为「{name}」的定时任务"
                        )));
                    }
                    1 => matched[0].clone(),
                    count => {
                        return Err(AppError::BadRequest(format!(
                            "当前会话有 {count} 个同名任务「{name}」，请先用 list_routines 确认 id，再按 id 取消"
                        )));
                    }
                }
            }
            (None, None) => {
                return Err(AppError::BadRequest(
                    "需要提供要取消任务的 id 或 name".to_string(),
                ));
            }
        };

        self.db
            .delete_routine_in_conversation(&target.id, &ctx.conversation_id)?;
        let dto = target.to_dto();

        Ok(ToolOutput {
            content_for_llm: json!({
                "ok": true,
                "id": dto.id,
                "name": dto.name,
                "schedule": dto.schedule_label,
            }),
            summary: format!("取消定时任务「{}」", truncate_chars(&dto.name, 28)),
            result_snippet: format!("已取消 · {}", dto.schedule_label),
            media_paths: Vec::new(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::tool::ToolInvocationSource;
    use crate::types::ChannelKind;

    fn conversation(db: &Db, external_id: &str, title: &str) -> String {
        db.upsert_external_conversation_for_account(
            ChannelKind::Telegram,
            None,
            external_id,
            title,
            true,
            "小满",
        )
        .unwrap()
        .id
    }

    /// A chat turn in the given conversation, the only source that may change routines.
    fn chat_ctx(conversation_id: &str) -> ToolContext {
        ToolContext {
            conversation_id: conversation_id.to_string(),
            conversation_title: "群".to_string(),
            channel: ChannelKind::Telegram,
            is_group: true,
            speaker_name: "小满".to_string(),
            speaker_handle: None,
            invocation_source: ToolInvocationSource::Chat,
        }
    }

    async fn create(db: &Db, ctx: &ToolContext, name: &str) -> String {
        let tool = CreateRoutineTool::new(db.clone());
        let out = tool
            .execute(
                ctx,
                &ToolConfig::default(),
                json!({
                    "name": name,
                    "schedule_kind": "daily",
                    "schedule_spec": "09:00",
                    "prompt": "提醒我看今天的日程"
                }),
            )
            .await
            .unwrap();
        out.content_for_llm["id"].as_str().unwrap().to_string()
    }

    async fn list(db: &Db, ctx: &ToolContext) -> Value {
        ListRoutinesTool::new(db.clone())
            .execute(ctx, &ToolConfig::default(), json!({}))
            .await
            .unwrap()
            .content_for_llm
    }

    async fn delete(db: &Db, ctx: &ToolContext, input: Value) -> AppResult<ToolOutput> {
        DeleteRoutineTool::new(db.clone())
            .execute(ctx, &ToolConfig::default(), input)
            .await
    }

    /// The whole chat loop for one conversation, and the counterexample: another
    /// conversation sees nothing of it and cannot cancel it even with the right id.
    #[tokio::test]
    async fn routines_and_their_removal_stay_inside_one_conversation() {
        let db = Db::open_in_memory().unwrap();
        let conv_a = conversation(&db, "group:-1001", "周五下班喝一杯");
        let conv_b = conversation(&db, "group:-1002", "周末怪猎小分队");
        let ctx_a = chat_ctx(&conv_a);
        let ctx_b = chat_ctx(&conv_b);

        let id = create(&db, &ctx_a, "喝水提醒").await;

        let own = list(&db, &ctx_a).await;
        assert_eq!(own["count"], 1);
        assert_eq!(own["routines"][0]["id"], id.as_str());
        assert_eq!(own["routines"][0]["name"], "喝水提醒");

        // Conversation B does not see it at all, and its payload carries nothing of A.
        let other = list(&db, &ctx_b).await;
        assert_eq!(other["count"], 0);
        assert!(!other.to_string().contains("喝水提醒"));

        // A known id from another conversation is refused, at the tool and in the SQL.
        assert!(matches!(
            delete(&db, &ctx_b, json!({ "id": id })).await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            db.delete_routine_in_conversation(&id, &conv_b),
            Err(AppError::NotFound(_))
        ));
        assert!(db.get_routine(&id).unwrap().is_some());

        // The owning conversation cancels it by its unique name.
        let out = delete(&db, &ctx_a, json!({ "name": "喝水提醒" }))
            .await
            .unwrap();
        assert_eq!(out.content_for_llm["ok"], true);
        assert_eq!(out.content_for_llm["id"], id.as_str());
        assert_eq!(list(&db, &ctx_a).await["count"], 0);
    }

    /// A name that matches more than one routine in the conversation cannot be used to
    /// cancel, so the model has to confirm the id first; the id path still works.
    #[tokio::test]
    async fn a_duplicate_name_must_be_resolved_by_id_before_cancelling() {
        let db = Db::open_in_memory().unwrap();
        let conv = conversation(&db, "group:-1001", "周五下班喝一杯");
        let ctx = chat_ctx(&conv);

        let first = create(&db, &ctx, "喝水提醒").await;
        create(&db, &ctx, "喝水提醒").await;

        let err = delete(&db, &ctx, json!({ "name": "喝水提醒" }))
            .await
            .err()
            .unwrap();
        assert!(
            matches!(&err, AppError::BadRequest(msg) if msg.contains("同名") && msg.contains("list_routines")),
            "unexpected error: {err}"
        );
        assert_eq!(list(&db, &ctx).await["count"], 2);

        delete(&db, &ctx, json!({ "id": first })).await.unwrap();
        assert_eq!(list(&db, &ctx).await["count"], 1);

        // With one match left the name resolves on its own.
        delete(&db, &ctx, json!({ "name": "喝水提醒" }))
            .await
            .unwrap();
        assert_eq!(list(&db, &ctx).await["count"], 0);

        // Nothing to cancel is reported, never a silent success.
        assert!(matches!(
            delete(&db, &ctx, json!({ "name": "喝水提醒" })).await,
            Err(AppError::NotFound(_))
        ));
        assert!(matches!(
            delete(&db, &ctx, json!({})).await,
            Err(AppError::BadRequest(_))
        ));
    }
}
