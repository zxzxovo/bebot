//! Offline integration checks: real SQLite, tool registry, routine runner and media store.
use super::llm::{GeneratedImage, LlmToolCall, LlmTurnOutput};
use super::routine::{RoutineTrigger, execute_and_deliver_routine};
use super::*;
use crate::channels::ChannelManager;
use crate::db::soul::TOOL_CHAT_HISTORY;
use crate::types::{RoutineScheduleKind, UpdateToolSettingRequest, UpsertRoutineRequest};
use async_trait::async_trait;
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use std::sync::Mutex;

#[derive(Default)]
struct ComicGateway {
    extracts: Mutex<Vec<String>>,
    chats: Mutex<Vec<LlmRequest>>,
    fail: bool,
}

#[async_trait]
impl LlmGateway for ComicGateway {
    async fn chat_complete(&self, request: LlmRequest) -> AppResult<String> {
        assert_eq!(request.role, ModelRole::Memory);
        assert!(request.tools.is_empty());
        let text = request.messages.iter().map(|m| m.content.as_str()).collect::<String>();
        self.extracts.lock().unwrap().push(text);
        if self.fail { return Err(AppError::Upstream("模拟提炼失败".into())); }
        Ok("角色反转：小猫给闹钟定了闹钟。".into())
    }

    async fn chat_complete_turn(&self, request: LlmRequest) -> AppResult<LlmTurnOutput> {
        let done = request.messages.iter().any(|m| m.role == "tool");
        self.chats.lock().unwrap().push(request);
        if done { return Ok(LlmTurnOutput { text: "闹钟也要早起啦".into(), tool_calls: vec![] }); }
        Ok(LlmTurnOutput { text: String::new(), tool_calls: vec![LlmToolCall {
            id: "draw".into(), name: "generate_image".into(), arguments: json!({"prompt":"小猫和闹钟，四格"}),
        }] })
    }

    async fn generate_image(&self, _: &str, _: Option<&str>) -> AppResult<GeneratedImage> {
        Ok(GeneratedImage { bytes: vec![4, 3, 2, 1], mime_type: "image/png".into(), revised_prompt: None })
    }
}

fn stack(db: &Db, model: Arc<ComicGateway>) -> Brain {
    let media = MediaStore::new(std::env::temp_dir().join(format!("bebot-history-{}", uuid::Uuid::new_v4())));
    let registry = crate::tools::build_default_registry(db.clone(), model.clone(), media.clone());
    Brain::new(db.clone(), model, registry, media)
}

fn seed(db: &Db, conv: &ConversationRecord, day: u32, hour: u32, text: &str) {
    let msg = db.append_message(&conv.id, None, "user", "小猫", text).unwrap();
    let time = Local.with_ymd_and_hms(2025, 1, day, hour, 0, 0).unwrap().to_utc().to_rfc3339();
    db.with_conn(|conn| {
        conn.execute("UPDATE messages SET created_at=?1 WHERE id=?2", [&time, &msg.id])?;
        Ok(())
    }).unwrap();
}

fn request(conv: &ConversationRecord) -> UpsertRoutineRequest {
    UpsertRoutineRequest {
        name: "每日漫画".into(), prompt: "找出昨天的反转，画四格漫画".into(),
        schedule_kind: RoutineScheduleKind::Daily, schedule_spec: "00:01".into(),
        conversation_id: conv.id.clone(), history_yesterday: true, history_sources: vec![], enabled: Some(true),
    }
}

#[tokio::test]
async fn delayed_history_report_uses_planned_day_only_and_persists_image_and_coverage() {
    let db = Db::open_in_memory().unwrap();
    let model = Arc::new(ComicGateway::default());
    let brain = stack(&db, model.clone());
    let web = db.create_web_conversation(Some("收件箱")).unwrap();
    let group = db.upsert_external_conversation(ChannelKind::Qq, "group:1", "A 群", true, "小猫").unwrap();
    let other = db.upsert_external_conversation(ChannelKind::Qq, "group:2", "B 群", true, "小猫").unwrap();
    seed(&db, &group, 1, 0, "零点铺垫");
    seed(&db, &group, 1, 23, "晚间笑点");
    seed(&db, &group, 2, 0, "次日不应入选");
    seed(&db, &other, 1, 12, "未授权的另一群");
    seed(&db, &web, 1, 12, "当前网页记录也不应入选");
    let mut req = request(&web);
    req.history_sources.push(group.id.clone());
    let routine = db.create_routine(&req).unwrap();
    let plan = Local.with_ymd_and_hms(2025, 1, 2, 0, 1, 0).unwrap().to_utc().to_rfc3339();
    db.with_conn(|conn| {
        conn.execute("UPDATE routines SET next_run_at=?1 WHERE id=?2", [&plan, &routine.id])?;
        Ok(())
    }).unwrap();
    let claimed = db.claim_due_routines(Utc::now(), chrono::Duration::minutes(15), &[], 1).unwrap().pop().unwrap();
    let channels = ChannelManager::new(db.clone(), brain.clone());
    let message = execute_and_deliver_routine(&db, &brain, &channels, &claimed, RoutineTrigger::Scheduled).await.unwrap();
    let extracts = model.extracts.lock().unwrap();
    assert_eq!(extracts.len(), 1);
    assert!(extracts[0].contains("零点铺垫") && extracts[0].contains("晚间笑点") && extracts[0].contains("四格漫画"));
    assert!(!extracts[0].contains("不应入选") && !extracts[0].contains("未授权"));
    let chats = model.chats.lock().unwrap();
    assert!(chats[0].messages[0].content.contains("小猫给闹钟定了闹钟"));
    assert_eq!(chats[0].tools.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["generate_image"]);
    assert_eq!(message.tool_calls[0].tool_name, "summarize_chat_history");
    assert!(message.tool_calls[0].result_snippet.contains("2 条") && message.tool_calls[0].result_snippet.contains("2025-01-01"));
    assert_eq!(message.tool_calls[1].tool_name, "generate_image");
    assert_eq!(message.attachments.len(), 1);
    let saved = db.list_messages(&web.id, 1).unwrap().pop().unwrap();
    assert_eq!(saved.id, message.id);
    assert_eq!(std::fs::read(brain.media.path_for(&saved.attachments[0]).unwrap()).unwrap(), [4, 3, 2, 1]);
    assert_eq!(db.get_routine(&routine.id).unwrap().unwrap().last_status, "ok");
    assert_eq!(db.list_messages(&group.id, 10).unwrap().len(), 3);
    std::fs::remove_dir_all(brain.media.dir()).unwrap();
}

#[tokio::test]
async fn history_empty_disabled_and_failed_have_distinct_outcomes_without_fake_comics() {
    let db = Db::open_in_memory().unwrap();
    let model = Arc::new(ComicGateway { fail: true, ..Default::default() });
    let brain = stack(&db, model.clone());
    let web = db.create_web_conversation(None).unwrap();
    let routine = db.create_routine(&request(&web)).unwrap();
    let anchor = Local.with_ymd_and_hms(2025, 1, 2, 0, 1, 0).unwrap().to_utc();
    let (empty, files) = brain.run_routine(&routine, anchor).await.unwrap();
    assert!(empty.content.contains("2025-01-01") && empty.tool_calls[0].result_snippet.contains("0 条") && files.is_empty());
    seed(&db, &web, 1, 18, "测试消息");
    assert!(matches!(brain.run_routine(&routine, anchor).await, Err(AppError::Upstream(_))));
    tool::update_tool_setting(&db, &brain.tools, TOOL_CHAT_HISTORY, &UpdateToolSettingRequest { enabled: Some(false), config: None }).unwrap();
    assert!(matches!(brain.run_routine(&routine, anchor).await, Err(AppError::BadRequest(_))));
    assert!(!brain.tools.enabled_specs(&db).iter().any(|s| s.name.ends_with("chat_history")));
    assert_eq!(db.list_messages(&web.id, 10).unwrap().len(), 2);
    assert_eq!(model.extracts.lock().unwrap().len(), 1);
    assert!(model.chats.lock().unwrap().is_empty());
}

#[tokio::test]
async fn chat_history_tools_page_long_messages_isolate_groups_and_never_write_memory() {
    let db = Db::open_in_memory().unwrap();
    let model = Arc::new(ComicGateway::default());
    let brain = stack(&db, model.clone());
    let group = db.upsert_external_conversation(ChannelKind::Telegram, "group:1", "A", true, "小猫").unwrap();
    let other = db.upsert_external_conversation(ChannelKind::Telegram, "group:2", "B", true, "小猫").unwrap();
    let long = "鱼🐟".repeat(4500);
    seed(&db, &group, 1, 0, &long);
    seed(&db, &group, 1, 21, "晚安");
    seed(&db, &other, 1, 22, "隔壁消息");
    let ctx = Brain::build_tool_ctx(&group, "小猫".into(), None, ToolInvocationSource::Chat);
    let run = |name: &'static str, args: Value| brain.tools.execute_call(&db, &ctx, name, args);
    let range = json!({"start_time":"2025-01-01", "end_time":"2025-01-02"});
    let mut args = range.clone();
    let mut text = String::new();
    for _ in 0..5 {
        let (page, log, _) = run("search_chat_history", args.clone()).await;
        assert_eq!(page["total"], 2);
        assert!(!log.result_snippet.contains("鱼"));
        for item in page["messages"].as_array().unwrap() { text.push_str(item["content"].as_str().unwrap()); }
        if page["next_cursor"].is_null() { break; }
        args["cursor"] = page["next_cursor"].clone();
    }
    assert_eq!(text, format!("{long}晚安"));
    let mut forged = range.clone();
    forged["conversation_id"] = json!(other.id);
    for name in ["search_chat_history", "summarize_chat_history"] {
        assert!(run(name, forged.clone()).await.0.get("error").is_some());
    }
    let before = db.get_conversation_digest_cursor(&group.id).unwrap().unwrap().last_msg_seq;
    let (summary, _, _) = run("summarize_chat_history", range).await;
    assert_eq!(summary["messages"], 2);
    assert_eq!(summary["complete"], true);
    assert!(summary["chunks"].as_u64().unwrap() > 1);
    assert!(!model.extracts.lock().unwrap().iter().any(|s| s.contains("隔壁消息")));
    assert_eq!(db.get_conversation_digest_cursor(&group.id).unwrap().unwrap().last_msg_seq, before);
    assert!(db.list_episodes().unwrap().is_empty());
}
