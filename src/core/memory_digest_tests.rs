use super::*;
use crate::types::UpdateChatPolicyRequest;
use async_trait::async_trait;
use rusqlite::params;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::{Barrier, Notify};

enum DigestReply {
    Text(String),
    Fail(String),
    Block(Arc<Notify>),
    NotifyAndBlock { started: Arc<Notify>, release: Arc<Notify> },
    Barrier(Arc<Barrier>, String),
}

struct ActiveCall<'a>(&'a AtomicUsize);
impl Drop for ActiveCall<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct MockDigestLlm {
    replies: Mutex<VecDeque<DigestReply>>,
    requests: Mutex<Vec<LlmRequest>>,
    calls: AtomicUsize,
    active: AtomicUsize,
    max_active: AtomicUsize,
    call_times: Mutex<Vec<tokio::time::Instant>>,
    on_call: Option<Box<dyn Fn(usize) + Send + Sync>>,
    fail_on_empty: bool,
    yield_before_reply: bool,
}

impl MockDigestLlm {
    fn build(
        replies: Vec<DigestReply>,
        on_call: Option<Box<dyn Fn(usize) + Send + Sync>>,
        fail_on_empty: bool,
        yield_before_reply: bool,
    ) -> Arc<Self> {
        Arc::new(Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
            call_times: Mutex::new(Vec::new()),
            on_call,
            fail_on_empty,
            yield_before_reply,
        })
    }

    fn new(replies: Vec<DigestReply>) -> Arc<Self> {
        Self::build(replies, None, false, false)
    }

    fn with_hook(replies: Vec<DigestReply>, hook: impl Fn(usize) + Send + Sync + 'static) -> Arc<Self> {
        Self::build(replies, Some(Box::new(hook)), false, false)
    }

    fn retry(replies: Vec<DigestReply>) -> Arc<Self> {
        Self::build(replies, None, true, true)
    }

    fn blocking(started: Arc<Notify>, release: Arc<Notify>) -> Arc<Self> {
        Self::new(vec![DigestReply::NotifyAndBlock { started, release }])
    }

    fn barrier(barrier: Arc<Barrier>, payload: String) -> Arc<dyn LlmGateway> {
        Self::new(vec![DigestReply::Barrier(barrier, payload)])
    }

    fn prompt_list(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|req| req.messages.iter().map(|m| m.content.as_str()).collect())
            .collect()
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn max_active(&self) -> usize {
        self.max_active.load(Ordering::SeqCst)
    }

    fn call_intervals(&self) -> Vec<Duration> {
        let times = self.call_times.lock().unwrap();
        times.windows(2).map(|p| p[1].duration_since(p[0])).collect()
    }
}

#[async_trait]
impl LlmGateway for MockDigestLlm {
    async fn chat_complete(&self, req: LlmRequest) -> AppResult<String> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let _active = ActiveCall(&self.active);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(req);
        self.call_times.lock().unwrap().push(tokio::time::Instant::now());
        if let Some(hook) = &self.on_call {
            hook(call);
        }
        if self.yield_before_reply {
            tokio::task::yield_now().await;
        }
        let reply = self.replies.lock().unwrap().pop_front().unwrap_or_else(|| {
            if self.fail_on_empty {
                DigestReply::Fail("script exhausted".to_string())
            } else {
                DigestReply::Text(empty_digest())
            }
        });
        match reply {
            DigestReply::Text(text) => Ok(text),
            DigestReply::Fail(message) => Err(AppError::Upstream(message)),
            DigestReply::Block(release) => {
                release.notified().await;
                Ok(empty_digest())
            }
            DigestReply::NotifyAndBlock { started, release } => {
                started.notify_one();
                release.notified().await;
                Ok(empty_digest())
            }
            DigestReply::Barrier(barrier, payload) => {
                barrier.wait().await;
                Ok(payload)
            }
        }
    }
}

fn empty_digest() -> String {
    r#"{"people_updates":[],"lore_updates":[],"episode_updates":[]}"#.to_string()
}

fn payload_json(person: &str, memory: &str) -> String {
    format!(
        r#"{{
          "people_updates": [{{ "name": "{person}", "nickname": null, "relationship": "朋友", "summary": "测试摘要", "traits": ["测试"], "handle": null, "memories": ["{memory}"] }}],
          "lore_updates": [{{ "phrase": "冰美式续命", "meaning": "靠冰美式撑过下午", "origin": null }}],
          "episode_updates": [{{ "title": "周末烘焙", "scope_label": "测试群", "summary": "准备周日烘焙", "status": "open" }}]
        }}"#
    )
}

fn test_db(batch: i32, trigger: i32) -> Db {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, batch, trigger);
    db
}

fn configure_digest(db: &Db, max_messages_per_digest: i32, message_trigger_count: i32) {
    db.update_memory_digest_config(&MemoryDigestConfigDto {
        max_messages_per_digest,
        message_trigger_count,
        ..MemoryDigestConfigDto::default()
    })
    .unwrap();
}

fn cursor_seq(db: &Db, conversation_id: &str) -> i64 {
    db.get_conversation_digest_cursor(conversation_id)
        .unwrap()
        .map(|c| c.last_msg_seq)
        .unwrap_or(-1)
}

fn digest_group(db: &Db, title: &str) -> ConversationRecord {
    db.upsert_external_conversation_for_account(
        ChannelKind::Qq, None, "group:digest-tests", title, true, "你",
    )
    .unwrap()
}

fn seed_messages(db: &Db, total: usize, prefix: &str) -> ConversationRecord {
    let conv = digest_group(db, "提炼测试");
    for i in 0..total {
        db.append_message(&conv.id, None, "user", "你", &format!("{prefix}{i}")).unwrap();
    }
    conv
}

fn last_seq(db: &Db, conversation_id: &str) -> i64 {
    db.list_messages_for_digest(conversation_id, 0, 100_000).unwrap().last().unwrap().seq
}

fn db_exec(db: &Db, sql: &str) {
    db.with_conn(|conn| { conn.execute_batch(sql)?; Ok(()) }).unwrap();
}

fn assert_empty_memory(db: &Db) {
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());
}

fn assert_single_digest_records(db: &Db) {
    let people = db.list_people().unwrap();
    assert_eq!(people.len(), 1);
    assert_eq!(db.list_person_memories(&people[0].id).unwrap().len(), 1);
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
}

async fn run_manual(db: &Db, llm: &Arc<dyn LlmGateway>, conv_id: &str) -> AppResult<(usize, usize, usize)> {
    run_conversation_digest(db, &digest_media(), llm, conv_id, "manual").await
}

async fn run_manual_mock(db: &Db, mock: &Arc<MockDigestLlm>, conv_id: &str) -> AppResult<(usize, usize, usize)> {
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_manual(db, &llm, conv_id).await
}

fn apply_default(db: &Db, conv: &ConversationRecord, speakers: &DigestSpeakers, raw: &str) -> (usize, usize, usize) {
    apply_digest_payload_with_speakers(db, conv, speakers, &MemoryDigestConfigDto::default(), parse_digest_json(raw).unwrap())
        .unwrap()
}

fn set_legacy_cursor(db: &Db, conv_id: &str, ts: &str) {
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE conversations SET last_digest_msg_seq = NULL, last_digest_msg_created_at = ?1 WHERE id = ?2",
            params![ts, conv_id],
        )?;
        Ok(())
    })
    .unwrap();
}

async fn drain_digest_tasks() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

async fn settle() {
    drain_digest_tasks().await;
    tokio::time::sleep(Duration::from_millis(60)).await;
    drain_digest_tasks().await;
}

async fn wait_for_cursor_seq(db: &Db, conversation_id: &str, expected: i64) {
    for _ in 0..500 {
        tokio::task::yield_now().await;
        if cursor_seq(db, conversation_id) == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("cursor for {conversation_id} stayed at {} instead of {expected}", cursor_seq(db, conversation_id));
}

async fn wait_paused_cursor(db: &Db, conversation_id: &str, expected: i64, step_secs: u64, steps: usize) -> bool {
    for _ in 0..steps {
        if cursor_seq(db, conversation_id) == expected {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(step_secs)).await;
        tokio::task::yield_now().await;
    }
    cursor_seq(db, conversation_id) == expected
}

fn set_chat_policy(
    db: &Db,
    external_id: &str,
    is_group: bool,
    title: &str,
    enable_memory_digest: bool,
    allow_cross_chat_memory: bool,
) {
    let existing = db.get_chat_policy(ChannelKind::Telegram, external_id, is_group, title).unwrap();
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
        enable_memory_digest: Some(enable_memory_digest),
        allow_cross_chat_memory: Some(allow_cross_chat_memory),
    })
    .unwrap();
}

fn group_message(name: &str, handle: Option<&str>, content: &str) -> DigestMessageRow {
    DigestMessageRow {
        seq: 0,
        sender_role: "user".to_string(),
        sender_name: name.to_string(),
        sender_handle: handle.map(ToString::to_string),
        content: content.to_string(),
        attachments: vec![],
        created_at: "2026-12-18T10:00:00+00:00".to_string(),
    }
}

fn set_message_times(db: &Db, rows: &[DigestMessageRow], times: &[&str]) {
    db.with_conn(|conn| {
        for (row, ts) in rows.iter().zip(times) {
            conn.execute("UPDATE messages SET created_at = ?1 WHERE seq = ?2", params![ts, row.seq])?;
        }
        Ok(())
    })
    .unwrap();
}

#[tokio::test]
async fn empty_digest_profiles_only_user_accounts_and_logs_committed_batches() {
    use crate::log_store::{LogStore, RingLogLayer};
    use tracing_subscriber::prelude::*;

    let logs = LogStore::new();
    // With only one dispatch, tracing caches the first registering thread's interest.
    let _other = tracing::Dispatch::new(tracing_subscriber::registry());
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::registry().with(RingLogLayer::new(logs.clone())),
    );
    let committed = || {
        logs.recent(20)
            .into_iter()
            .map(|e| e.message)
            .filter(|m| m.contains("memory digest batch committed"))
            .collect::<Vec<_>>()
    };
    let db = test_db(50, 500);
    let group = digest_group(&db, "基础档案");
    for (role, name, handle) in [
        ("user", "测试甲", " test-A "),
        ("user", "测试甲", "test-a"),
        ("user", "测试乙", "  "),
        ("user", "BeBot", "test-bot"),
        ("assistant", "测试助手", "test-assistant"),
    ] {
        db.append_message_with_handle(&group.id, None, role, name, Some(handle), "test-body").unwrap();
    }
    let llm: Arc<dyn LlmGateway> = MockDigestLlm::new(vec![]);
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());
    db_exec(
        &db,
        "CREATE TRIGGER fail_cursor BEFORE UPDATE OF last_digest_msg_seq ON conversations
         BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
    );
    assert!(run_manual(&db, &llm, &group.id).await.is_err());
    assert_eq!(cursor_seq(&db, &group.id), 0);
    assert!(db.list_people().unwrap().is_empty());
    assert!(committed().is_empty());
    db_exec(&db, "DROP TRIGGER fail_cursor;");

    assert_eq!(run_manual(&db, &llm, &group.id).await.unwrap(), (1, 0, 0));
    let seq = last_seq(&db, &group.id);
    assert_eq!(cursor_seq(&db, &group.id), seq);
    let first = db.find_person_by_identity(group.channel, "test-a").unwrap().unwrap();
    assert!(first.summary.is_empty() && first.traits.is_empty());
    assert_eq!(db.list_people().unwrap().len(), 1);
    assert_eq!(committed().len(), 1);
    let log = &committed()[0];
    for field in ["trigger=manual", "people_candidates=0", "people_created=1", "lore_candidates=0"] {
        assert!(log.contains(field), "missing {field}");
    }
    assert!(!log.contains("测试甲") && !log.contains("test-"));

    db.append_message_with_handle(&group.id, None, "user", "测试甲", Some("test-b"), "test-body").unwrap();
    for expected in [1, 0] {
        let resp = coord.backfill_range(&group.id, "2020-01-01T00:00:00Z", None).await.unwrap();
        assert_eq!(resp.people_updated, expected);
        assert_eq!(cursor_seq(&db, &group.id), seq);
    }
    assert_eq!(db.list_people().unwrap().len(), 2);
    assert_ne!(db.find_person_by_identity(group.channel, "test-b").unwrap().unwrap().id, first.id);
    let entries = committed();
    assert_eq!(entries.len(), 3);
    assert!(entries[1].contains("trigger=backfill") && entries[1].contains("people_created=1"));
    assert!(entries[0].contains("people_created=0") && entries[0].contains("people_skipped=3"));
    assert!(entries[0].contains("lore_candidates=0") && entries[0].contains("lore_updated=0"));
    assert!(entries[0].contains("lore_skipped=1"));
}

#[test]
fn digest_skips_empty_categories_and_unverified_namesakes() {
    let db = Db::open_in_memory().unwrap();
    let group = digest_group(&db, "同名测试");
    let cfg = MemoryDigestConfigDto::default();
    let apply = |speakers: &DigestSpeakers, payload| {
        apply_backfill_payload(&db, &group, speakers, &cfg, "bebot", payload).unwrap().unwrap()
    };
    let empty = apply(&DigestSpeakers::default(), DigestPayload::default());
    assert_eq!((empty.people.skipped, empty.lore.skipped), (1, 1));
    let speakers = DigestSpeakers::from_messages(&[
        group_message("同名", Some("test-a"), "test"),
        group_message("同名", None, "test"),
    ]);
    let payload = parse_digest_json(r#"{
        "people_updates":[{"name":"同名","summary":"未知归属"},{"name":"同名","handle":"fake","memories":["未知事件"]}],
        "lore_updates":[],"episode_updates":[]
    }"#).unwrap();
    let stats = apply(&speakers, payload);
    assert_eq!((stats.people.created, stats.people.skipped), (1, 2));
    let people = db.list_people().unwrap();
    assert_eq!(people.len(), 1);
    assert_eq!(people[0].identities[0].handle, "test-a");
    assert!(people[0].summary.is_empty());
    assert!(db.list_person_memories(&people[0].id).unwrap().is_empty());
}

#[test]
fn digest_counts_profile_event_and_lore_changes_without_erasing_fields() {
    let db = Db::open_in_memory().unwrap();
    let group = digest_group(&db, "统计测试");
    let speakers = DigestSpeakers::from_messages(&[group_message("测试甲", Some("test-a"), "test")]);
    let cfg = MemoryDigestConfigDto::default();
    let apply = |conv: &ConversationRecord, config: &MemoryDigestConfigDto, raw: &str| {
        apply_backfill_payload(&db, conv, &speakers, config, "testbot", parse_digest_json(raw).unwrap())
            .unwrap()
            .unwrap()
    };
    let initial = r#"{
        "people_updates":[{"name":"测试甲","handle":"test-a","nickname":"别名","relationship":"群友","summary":"已有内容","traits":["标签"]}],
        "lore_updates":[{"phrase":"示例","meaning":"版本一","origin":"已有出处"},{"phrase":" ","meaning":"空词"},{"phrase":"缺释义","meaning":" "}],
        "episode_updates":[]
    }"#;
    let disabled = MemoryDigestConfigDto { extract_people: false, extract_lore: false, ..cfg.clone() };
    assert_eq!(apply(&group, &disabled, initial).changed(), (0, 0, 0));
    assert!(db.list_people().unwrap().is_empty() && db.list_lore().unwrap().is_empty());

    let stats = apply(&group, &cfg, initial);
    assert_eq!((stats.people.created, stats.people.updated, stats.people.skipped), (1, 0, 0));
    assert_eq!((stats.lore.created, stats.lore.updated, stats.lore.skipped), (1, 0, 2));

    let rejected = apply(&group, &cfg, r#"{
        "people_updates":[{"name":"测试甲","handle":"wrong","summary":"不能覆盖"},
                          {"name":"测试甲","summary":"仅凭姓名不能覆盖"}],
        "lore_updates":[],"episode_updates":[]
    }"#);
    assert_eq!(rejected.people.skipped, 3);
    assert_eq!(rejected.changed(), (0, 0, 0));
    assert_eq!(db.find_person_by_identity(group.channel, "test-a").unwrap().unwrap().summary, "已有内容");
    assert!(db.find_person_by_identity(group.channel, "wrong").unwrap().is_none());

    let update = r#"{
        "people_updates":[{"name":"测试甲","nickname":"  ","relationship":" ","summary":" ","traits":[" "],"handle":"test-a","memories":["新事件","新事件"]},{"name":"testbot"}],
        "lore_updates":[{"phrase":"示例","meaning":"版本二","origin":" "}],
        "episode_updates":[]
    }"#;
    let stats = apply(&group, &cfg, update);
    assert_eq!((stats.people.updated, stats.people.skipped, stats.lore.updated), (1, 1, 1));
    let stats = apply(&group, &cfg, update);
    assert_eq!(stats.changed(), (0, 0, 0));
    assert_eq!((stats.people.skipped, stats.lore.skipped), (2, 1));

    let person = db.find_person_by_identity(group.channel, "test-a").unwrap().unwrap();
    assert_eq!(person.nickname.as_deref(), Some("别名"));
    assert_eq!(person.relationship, "群友");
    assert_eq!(person.summary, "已有内容");
    assert_eq!(person.traits, ["标签"]);
    assert_eq!(db.list_person_memories(&person.id).unwrap().len(), 1);
    let lore = db.list_lore().unwrap();
    assert_eq!(lore.len(), 1);
    assert_eq!(lore[0].meaning, "版本二");
    assert_eq!(lore[0].origin.as_deref(), Some("已有出处"));

    let private = db.create_web_conversation(None).unwrap();
    let stats = apply(&private, &MemoryDigestConfigDto { extract_people: false, ..cfg }, initial);
    assert_eq!(stats.lore.skipped, 3);
    assert_eq!(db.list_lore().unwrap().len(), 1);
}

#[tokio::test]
async fn digest_failure_modes_keep_cursor_and_empty_result_advances_once() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 3, "m-");
    let end_seq = last_seq(&db, &conv.id);

    assert!(parse_digest_json("{}").is_none());
    assert!(parse_digest_json(r#"{"people_updates":[]}"#).is_none());
    assert!(parse_digest_json(r#"{"people_updates":[],"episode_updates":[]}"#).is_none());
    assert!(parse_digest_json(&empty_digest()).is_some());

    // Invalid and truncated JSON outputs: error, cursor untouched, nothing written.
    for bad in ["抱歉，我这次没法给出 JSON", "{}", r#"{"people_updates":[]}"#] {
        let llm: Arc<dyn LlmGateway> = MockDigestLlm::new(vec![DigestReply::Text(bad.to_string())]);
        let err = run_manual(&db, &llm, &conv.id).await.unwrap_err();
        assert!(matches!(err, AppError::Upstream(_)), "bad payload {bad} must fail");
        assert_eq!(cursor_seq(&db, &conv.id), 0);
        assert_empty_memory(&db);
    }

    // Upstream failure: error, cursor untouched.
    let mock = MockDigestLlm::new(vec![DigestReply::Fail("timeout".to_string())]);
    assert!(run_manual_mock(&db, &mock, &conv.id).await.is_err());
    assert_eq!((cursor_seq(&db, &conv.id), mock.call_count()), (0, 1));

    // Legal empty result: success, cursor advances once; second run makes no extra model call.
    let mock = MockDigestLlm::new(vec![DigestReply::Text(empty_digest())]);
    assert_eq!(run_manual_mock(&db, &mock, &conv.id).await.unwrap(), (0, 0, 0));
    assert_eq!((cursor_seq(&db, &conv.id), mock.call_count()), (end_seq, 1));
    assert_eq!(run_manual_mock(&db, &mock, &conv.id).await.unwrap(), (0, 0, 0));
    assert_eq!(mock.call_count(), 1);
    assert!(db.list_people().unwrap().is_empty());
}

#[tokio::test]
async fn digest_apply_is_atomic_and_retry_writes_once() {
    let db = test_db(50, 500);
    let conv = digest_group(&db, "原子写入测试");
    for text in ["我和大家喝了手冲", "准备周日烘焙"] {
        db.append_message_with_handle(&conv.id, None, "user", "小李", Some("u-1"), text).unwrap();
    }
    let payload = r#"{
      "people_updates": [{"name":"小李","nickname":"阿李","relationship":"朋友","summary":"喜欢手冲","traits":["手冲"],"handle":"u-1","memories":["2026-12-18 一起喝了手冲","2026-12-18 一起喝了手冲"]}],
      "lore_updates": [{"phrase":"冰美式续命","meaning":"靠冰美式撑过下午","origin":null}],
      "episode_updates": [{"title":"周末烘焙","scope_label":"测试群","summary":"准备周日烘焙","status":"open"}]
    }"#.to_string();

    db_exec(
        &db,
        "CREATE TRIGGER fail_episode_insert BEFORE INSERT ON episodes
         BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
    );
    let llm: Arc<dyn LlmGateway> = MockDigestLlm::new(vec![
        DigestReply::Text(payload.clone()),
        DigestReply::Text(payload),
    ]);
    assert!(run_manual(&db, &llm, &conv.id).await.is_err());
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert_empty_memory(&db);

    db_exec(&db, "DROP TRIGGER fail_episode_insert;");
    assert_eq!(run_manual(&db, &llm, &conv.id).await.unwrap(), (1, 1, 1));
    assert_single_digest_records(&db);
    let person_id = db.list_people().unwrap()[0].id.clone();
    assert_eq!(db.list_person_memories(&person_id).unwrap()[0].event_text, "2026-12-18 一起喝了手冲");
    assert_eq!(cursor_seq(&db, &conv.id), last_seq(&db, &conv.id));
}

#[tokio::test]
async fn digest_stale_result_does_not_overwrite_cursor_or_resurrect_conversation() {
    // (a) Another run advances the cursor during the model call.
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 2, "m-");
    let end_seq = last_seq(&db, &conv.id);
    let (hook_db, hook_conv) = (db.clone(), conv.id.clone());
    let llm: Arc<dyn LlmGateway> = MockDigestLlm::with_hook(
        vec![DigestReply::Text(payload_json("小王", "2026-12-18 事件甲"))],
        move |_| {
            let seq = last_seq(&hook_db, &hook_conv);
            hook_db.mark_conversation_digested(&hook_conv, seq).unwrap();
        },
    );
    assert_eq!(run_manual(&db, &llm, &conv.id).await.unwrap(), (0, 0, 0));
    assert_empty_memory(&db);
    assert_eq!(cursor_seq(&db, &conv.id), end_seq);

    // (b) The conversation is deleted while the model call is in flight.
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 1, "x-");
    let (hook_db, hook_conv) = (db.clone(), conv.id.clone());
    let llm: Arc<dyn LlmGateway> = MockDigestLlm::with_hook(
        vec![DigestReply::Text(payload_json("小张", "2026-12-18 事件乙"))],
        move |_| {
            hook_db.delete_conversations(std::slice::from_ref(&hook_conv), false).unwrap();
        },
    );
    assert_eq!(run_manual(&db, &llm, &conv.id).await.unwrap(), (0, 0, 0));
    assert_empty_memory(&db);
    assert!(db.get_conversation(&conv.id).unwrap().is_none());
}

#[tokio::test]
async fn digest_batch_dedupes_events_per_speaker_and_keeps_attribution() {
    let db = test_db(50, 500);
    let group = db
        .upsert_external_conversation_for_account(ChannelKind::Qq, Some("ch-qq"), "group:4242", "桌游群", true, "阿强")
        .unwrap();
    db.append_message_with_handle(&group.id, None, "user", "阿强", Some("10001"), "我周末带璀璨宝石").unwrap();
    db.append_message_with_handle(&group.id, None, "user", "小美", Some("10002"), "我带了热可可").unwrap();
    let payload = r#"{
      "people_updates": [
        {"name":"阿强","nickname":null,"relationship":"群友","summary":"爱带桌游","traits":["桌游"],"handle":"10001","memories":["2026-12-18 一起打桌游","2026-12-18 一起打桌游"]},
        {"name":"小美","nickname":null,"relationship":"群友","summary":"爱做甜点","traits":["甜点"],"handle":"10002","memories":["2026-12-18 一起打桌游"]}
      ],
      "lore_updates": [],
      "episode_updates": []
    }"#;
    let llm: Arc<dyn LlmGateway> = MockDigestLlm::new(vec![DigestReply::Text(payload.to_string())]);
    run_manual(&db, &llm, &group.id).await.unwrap();

    let aqiang = db.find_person_by_identity(ChannelKind::Qq, "10001").unwrap().unwrap();
    let xiaomei = db.find_person_by_identity(ChannelKind::Qq, "10002").unwrap().unwrap();
    assert_ne!(aqiang.id, xiaomei.id);
    for pid in [&aqiang.id, &xiaomei.id] {
        let memories = db.list_person_memories(pid).unwrap();
        assert_eq!(memories.len(), 1);
        assert_eq!(memories[0].event_text, "2026-12-18 一起打桌游");
    }
}

async fn run_backlog_case(total: usize, batch: i32) {
    let db = test_db(batch, 500);
    let conv = db.create_web_conversation(Some("积压")).unwrap();
    for i in 0..total {
        db.append_message(&conv.id, None, "user", "你", &format!("m-{i}")).unwrap();
    }
    let mock = MockDigestLlm::new(Vec::new());
    assert_eq!(run_manual_mock(&db, &mock, &conv.id).await.unwrap(), (0, 0, 0));
    assert_eq!(mock.call_count(), total.div_ceil(batch as usize), "total={total} batch={batch}");

    let mut seen = vec![0usize; total];
    for prompt in &mock.prompt_list() {
        for line in prompt.lines() {
            if let Some(rest) = line.strip_prefix("你: m-") {
                seen[rest.trim().parse::<usize>().unwrap()] += 1;
            }
        }
    }
    for (index, count) in seen.iter().enumerate() {
        assert_eq!(*count, 1, "message m-{index} covered {count} times (total={total} batch={batch})");
    }
    let end_seq = last_seq(&db, &conv.id);
    assert_eq!((end_seq, cursor_seq(&db, &conv.id), db.count_pending_user_messages(&conv.id, end_seq).unwrap()), (total as i64, end_seq, 0));
}

#[tokio::test]
async fn digest_pages_forward_through_backlog_with_max_messages_per_digest() {
    for (total, batch) in [(1, 50), (50, 50), (51, 50), (1001, 50), (5000, 100)] {
        run_backlog_case(total, batch).await;
    }
}

#[tokio::test]
async fn digest_pages_forward_through_assistant_only_middle_pages() {
    let db = test_db(50, 500);
    let conv = db.create_web_conversation(Some("中间页")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "u1").unwrap();
    for i in 0..120 {
        db.append_message(&conv.id, None, "assistant", "BeBot", &format!("a{i}")).unwrap();
    }
    db.append_message(&conv.id, None, "user", "你", "u2").unwrap();

    let mock = MockDigestLlm::new(Vec::new());
    run_manual_mock(&db, &mock, &conv.id).await.unwrap();

    assert_eq!(mock.call_count(), 2);
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains("你: u1") && !prompts[0].contains("你: u2"));
    assert!(prompts[1].contains("你: u2") && !prompts[1].contains("你: u1"));
    assert_eq!((cursor_seq(&db, &conv.id), db.count_pending_user_messages(&conv.id, 122).unwrap()), (122, 0));
    let middle = db.list_messages_for_digest(&conv.id, 50, 50).unwrap();
    assert_eq!(middle.len(), 50);
    assert!(middle.iter().all(|m| m.sender_role == "assistant"));
    assert_eq!((middle.first().unwrap().seq, middle.last().unwrap().seq), (51, 100));
}

#[tokio::test]
async fn digest_orders_identical_timestamp_messages_by_sequence() {
    let db = test_db(10, 500);
    let conv = db.create_web_conversation(Some("同时间")).unwrap();
    for i in 0..25 {
        db.append_message(&conv.id, None, "user", "你", &format!("t-{i}")).unwrap();
    }
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:00+00:00' WHERE conversation_id = ?1",
            params![conv.id],
        )?;
        Ok(())
    })
    .unwrap();

    let mock = MockDigestLlm::new(Vec::new());
    run_manual_mock(&db, &mock, &conv.id).await.unwrap();

    assert_eq!(mock.call_count(), 3);
    let order: Vec<String> = mock
        .prompt_list()
        .iter()
        .flat_map(|p| p.lines().filter_map(|l| l.strip_prefix("你: t-")).map(|s| s.trim().to_string()))
        .collect();
    let expected: Vec<String> = (0..25).map(|i| i.to_string()).collect();
    assert_eq!((order, cursor_seq(&db, &conv.id)), (expected, 25));
}

#[tokio::test]
async fn digest_picks_up_messages_arriving_during_model_call_without_holding_db_lock() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 1, "m-");
    let (hook_db, hook_conv) = (db.clone(), conv.id.clone());
    let mock = MockDigestLlm::with_hook(Vec::new(), move |call| {
        if call == 0 {
            hook_db.append_message(&hook_conv, None, "user", "你", "m-1").unwrap();
        }
    });
    run_manual_mock(&db, &mock, &conv.id).await.unwrap();

    assert_eq!(mock.call_count(), 2);
    let prompts = mock.prompt_list();
    assert!(prompts[0].contains("你: m-0") && prompts[1].contains("你: m-1"));
    assert_eq!((cursor_seq(&db, &conv.id), db.count_pending_user_messages(&conv.id, 2).unwrap()), (2, 0));
}

#[tokio::test]
async fn legacy_timestamp_cursor_is_resolved_by_sequence_order() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 3, "old-");
    let rows = db.list_messages_for_digest(&conv.id, 0, 10).unwrap();
    set_message_times(&db, &rows, &[
        "2026-12-18T10:00:00+00:00",
        "2026-12-18T10:00:01+00:00",
        "2026-12-18T10:00:02+00:00",
    ]);
    set_legacy_cursor(&db, &conv.id, "2026-12-18T10:00:01+00:00");

    let cursor = db.get_conversation_digest_cursor(&conv.id).unwrap().unwrap();
    assert_eq!((cursor.last_msg_seq, db.count_pending_user_messages(&conv.id, cursor.last_msg_seq).unwrap()), (rows[1].seq, 1));

    let mock = MockDigestLlm::new(Vec::new());
    run_manual_mock(&db, &mock, &conv.id).await.unwrap();
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("你: old-2") && !prompts[0].contains("你: old-0") && !prompts[0].contains("你: old-1"));
    assert_eq!(cursor_seq(&db, &conv.id), rows[2].seq);
}

#[tokio::test]
async fn legacy_cursor_with_out_of_order_timestamps_reincludes_ambiguous_messages() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 3, "old-");
    let rows = db.list_messages_for_digest(&conv.id, 0, 10).unwrap();
    set_message_times(&db, &rows, &[
        "2026-12-18T10:00:02+00:00",
        "2026-12-18T10:00:00+00:00",
        "2026-12-18T10:00:01+00:00",
    ]);
    set_legacy_cursor(&db, &conv.id, "2026-12-18T10:00:00+00:00");

    let cursor = db.get_conversation_digest_cursor(&conv.id).unwrap().unwrap();
    assert_eq!((cursor.last_msg_seq, db.count_pending_user_messages(&conv.id, 0).unwrap()), (0, 3));

    let mock = MockDigestLlm::new(vec![DigestReply::Text(empty_digest())]);
    run_manual_mock(&db, &mock, &conv.id).await.unwrap();
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 1);
    for msg in ["你: old-0", "你: old-1", "你: old-2"] {
        assert!(prompts[0].contains(msg));
    }
    assert_eq!(cursor_seq(&db, &conv.id), rows[2].seq);
}

#[tokio::test]
async fn rewound_cursor_redigest_dedupes_existing_records() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 2, "m-");
    let payload = payload_json("小李", "2026-12-18 一起喝了手冲");
    let llm: Arc<dyn LlmGateway> = MockDigestLlm::new(vec![
        DigestReply::Text(payload.clone()),
        DigestReply::Text(payload),
    ]);
    run_manual(&db, &llm, &conv.id).await.unwrap();
    assert_single_digest_records(&db);
    let saved_cursor = cursor_seq(&db, &conv.id);

    db.with_conn(|conn| {
        conn.execute(
            "UPDATE conversations SET last_digest_msg_seq = 0, last_digest_msg_created_at = NULL WHERE id = ?1",
            params![conv.id],
        )?;
        Ok(())
    })
    .unwrap();
    run_manual(&db, &llm, &conv.id).await.unwrap();
    assert_single_digest_records(&db);
    assert_eq!(cursor_seq(&db, &conv.id), saved_cursor);
}

#[tokio::test]
async fn concurrent_digest_runs_commit_only_once() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 2, "m-");
    let barrier = Arc::new(Barrier::new(2));
    let payload = payload_json("并发人物", "2026-12-18 并发事件");
    let llm_a = MockDigestLlm::barrier(barrier.clone(), payload.clone());
    let llm_b = MockDigestLlm::barrier(barrier, payload);
    let media = digest_media();
    let (res_a, res_b) = tokio::join!(
        run_conversation_digest(&db, &media, &llm_a, &conv.id, "manual"),
        run_conversation_digest(&db, &media, &llm_b, &conv.id, "timed")
    );
    assert_eq!(res_a.unwrap().0 + res_b.unwrap().0, 1);
    assert_single_digest_records(&db);
    assert_eq!(cursor_seq(&db, &conv.id), 2);
}

#[test]
fn digest_retry_delay_is_bounded_exponential() {
    for (n, secs) in [(1, 30), (2, 60), (3, 120), (4, 240), (5, 480), (6, 900), (50, 900)] {
        assert_eq!(digest_retry_delay(n), Duration::from_secs(secs));
    }
}

#[tokio::test]
async fn coordinator_does_not_lose_trigger_arriving_while_in_flight() {
    let db = test_db(50, 1);
    let conv = db.create_web_conversation(Some("重触发")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "first").unwrap();
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let llm = MockDigestLlm::blocking(started.clone(), release.clone());
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    started.notified().await;

    db.append_message(&conv.id, None, "user", "你", "second").unwrap();
    coord.notify_user_message(&conv.id);
    release.notify_one();

    wait_for_cursor_seq(&db, &conv.id, 2).await;
    assert_eq!(db.count_pending_user_messages(&conv.id, 2).unwrap(), 0);
    assert_eq!(llm.call_count(), 2);
    assert_eq!(llm.max_active(), 1, "same conversation must never have two active digest model calls");
}

#[tokio::test]
async fn coordinator_coalesces_repeated_triggers_into_single_active_digest() {
    let db = test_db(50, 1);
    let conv = db.create_web_conversation(Some("合并触发")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "only-message").unwrap();
    let (started, release) = (Arc::new(Notify::new()), Arc::new(Notify::new()));
    let llm = MockDigestLlm::blocking(started.clone(), release.clone());
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    started.notified().await;

    coord.notify_user_message(&conv.id);
    coord.notify_user_message(&conv.id);
    assert_eq!(llm.call_count(), 1);

    release.notify_one();
    wait_for_cursor_seq(&db, &conv.id, 1).await;
    assert_eq!(llm.max_active(), 1);
    assert_eq!(llm.call_count(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 1);
}

#[tokio::test(start_paused = true)]
async fn coordinator_hands_off_pending_manual_trigger_after_stale_completion() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 1, "first");
    let release = Arc::new(Notify::new());
    let mock = MockDigestLlm::retry(vec![
        DigestReply::Block(release.clone()),
        DigestReply::Text(payload_json("小李", "2026-12-18 后续手动提炼")),
    ]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 1);
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    db.mark_conversation_digested(&conv.id, 1).unwrap();
    db.append_message(&conv.id, None, "user", "你", "second").unwrap();
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 0);
    assert_eq!(mock.call_count(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 1);

    release.notify_one();
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 2);
    assert_eq!(mock.max_active(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 2);
    assert_single_digest_records(&db);
}

#[tokio::test(start_paused = true)]
async fn coordinator_failure_backoff_retries_after_delay_and_commits_once() {
    let db = test_db(50, 1);
    let conv = digest_group(&db, "退避重试");
    db.append_message(&conv.id, None, "user", "你", "需要重试的消息").unwrap();
    let mock = MockDigestLlm::new(vec![
        DigestReply::Fail("temporary upstream failure".to_string()),
        DigestReply::Text(payload_json("小李", "2026-12-18 重试成功")),
    ]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    coord.notify_user_message(&conv.id);

    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    // Still inside the backoff window: cursor unchanged, no second model call.
    tokio::time::sleep(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(mock.call_count(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());

    // A new message trigger during backoff must not bypass it and busy-loop the model.
    coord.notify_user_message(&conv.id);
    tokio::task::yield_now().await;
    assert_eq!(mock.call_count(), 1);

    assert!(wait_paused_cursor(&db, &conv.id, 1, 1, 45).await, "scheduled retry did not run after backoff");
    assert_eq!(mock.call_count(), 2);
    assert_single_digest_records(&db);
}

#[tokio::test]
async fn digest_and_backfill_keep_speakers_captions_and_image_order() {
    use crate::types::{InputModality, ModelConfigDto, ModelRolePolicyDto, ModelTargetDto, ProviderProtocol};
    let db = test_db(50, 500);
    let conv = digest_group(&db, "发图测试");
    let media = digest_media();
    let image = |data: &[u8]| media.save_image(data, Some("image/png"), None).unwrap();
    let missing = image(b"gone");
    std::fs::remove_file(media.path_for(&missing).unwrap()).unwrap();
    db.append_message_with_attachments(
        &conv.id, None, "user", "小蓝", Some("one"), "先看这两张", &[image(b"a"), missing, image(b"b")], None,
    )
    .unwrap();
    db.append_message(&conv.id, None, "assistant", "Bot", "中间文字").unwrap();
    db.append_message_with_attachments(&conv.id, None, "user", "小蓝", Some("two"), "", &[image(b"c")], None).unwrap();
    db.append_message(&conv.id, None, "user", "小白", "保留尾句").unwrap();
    db_exec(&db, "UPDATE messages SET attachments_json = 'broken' WHERE sender_name = '小白'");

    let mock = MockDigestLlm::new(vec![]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), media.clone());
    let from = "2000-01-01T00:00:00Z";
    let mut text = ModelConfigDto::conservative_gpt56_sol("text", "test");
    text.input_modalities = vec![InputModality::Text];
    let vision = ModelConfigDto::conservative_gpt56_sol("vision", "test");
    let provider = db
        .create_provider("test", ProviderProtocol::OpenaiCompletions, "http://127.0.0.1:1", "test-key", &[text, vision])
        .unwrap();
    db.update_model_role(ModelRole::Chat, Some(&provider.id), Some("text")).unwrap();
    coord.backfill_range(&conv.id, from, None).await.unwrap();
    assert_eq!(media.image_reads.load(Ordering::Relaxed), 0);
    let plain = &mock.prompt_list()[0];
    assert!(plain.contains("先看这两张 [图片] [图片] [图片]") && plain.contains("小白: 保留尾句 [图片]"));

    let policy = ModelRolePolicyDto {
        vision_model: Some(ModelTargetDto { provider_id: provider.id.clone(), model: "vision".into() }),
        ..Default::default()
    };
    db.update_model_role_with_policy(ModelRole::Memory, None, None, Some(&policy)).unwrap();
    coord.backfill_range(&conv.id, from, None).await.unwrap();
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    db.update_model_role_with_policy(ModelRole::Memory, None, None, Some(&Default::default())).unwrap();
    db.update_model_role(ModelRole::Chat, Some(&provider.id), Some("vision")).unwrap();
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 1);
    wait_for_cursor_seq(&db, &conv.id, last_seq(&db, &conv.id)).await;

    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for req in &requests[1..] {
        assert_eq!(req.role, ModelRole::Memory);
        let turns = &req.messages;
        assert_eq!(turns.len(), 5);
        assert!(turns[1].content.contains("小蓝 (handle: one): 先看这两张 [附图1] [图片] [附图2]"));
        assert_eq!(turns[1].images.len(), 2);
        assert_eq!((turns[1].images[0].data_base64.as_str(), turns[1].images[1].data_base64.as_str()), ("YQ==", "Yg=="));
        assert!(turns[2].content.contains("Bot: 中间文字"));
        assert!(turns[3].content.contains("小蓝 (handle: two):") && turns[3].content.contains("[附图3]"));
        assert_eq!(turns[3].images[0].data_base64, "Yw==");
        assert!(turns[4].content.contains("保留尾句 [图片]"));
    }
    let _ = std::fs::remove_dir_all(media.dir());
}

#[tokio::test(start_paused = true)]
async fn gateway_retry_policy_only_cools_down_and_merges_real_triggers() {
    let db = test_db(50, 1);
    let conv = seed_messages(&db, 1, "retry");
    let policy = crate::types::ModelRolePolicyDto { retry_count: 1, ..Default::default() };
    db.update_model_role_with_policy(ModelRole::Memory, None, None, Some(&policy)).unwrap();
    let mock = MockDigestLlm::new(vec![
        DigestReply::Fail("backfill".into()),
        DigestReply::Fail("exhausted".into()),
        DigestReply::Fail("exhausted".into()),
        DigestReply::Text(empty_digest()),
    ]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    assert!(coord.backfill_range(&conv.id, "2000-01-01T00:00:00Z", None).await.is_err());
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    tokio::time::sleep(Duration::from_secs(3600)).await;
    drain_digest_tasks().await;
    assert_eq!((mock.call_count(), cursor_seq(&db, &conv.id)), (2, 0));
    assert!(coord.schedule.lock().unwrap().sessions.is_empty());
    coord.trigger_manual_all().unwrap();
    drain_digest_tasks().await;
    for _ in 0..3 {
        coord.notify_user_message(&conv.id);
    }
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 3);
    tokio::time::sleep(Duration::from_secs(31)).await;
    drain_digest_tasks().await;
    assert_eq!((mock.call_count(), cursor_seq(&db, &conv.id)), (4, 1));
}

#[tokio::test]
async fn backfill_range_only_digests_selected_conversation_and_time_window() {
    let db = test_db(50, 500);
    let conv_a = digest_group(&db, "补提炼A");
    let conv_b = db.create_web_conversation(Some("补提炼B")).unwrap();
    for text in ["a-before", "a-in-1", "a-in-2", "a-after"] {
        db.append_message(&conv_a.id, None, "user", "你", text).unwrap();
    }
    db.append_message(&conv_b.id, None, "user", "你", "b-in").unwrap();
    let rows_a = db.list_messages_for_digest(&conv_a.id, 0, 10).unwrap();
    set_message_times(&db, &rows_a, &[
        "2026-12-18T09:00:00+00:00",
        "2026-12-18T10:00:00+00:00",
        "2026-12-18T11:00:00+00:00",
        "2026-12-18T12:00:00+00:00",
    ]);

    let payload = payload_json("补提炼人物", "2026-12-18 补提炼事件");
    let mock = MockDigestLlm::new(vec![DigestReply::Text(payload.clone()), DigestReply::Text(payload)]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());

    let response = coord
        .backfill_range(&conv_a.id, "2026-12-18T17:30:00+08:00", Some("2026-12-18T19:30:00+08:00"))
        .await
        .unwrap();
    assert_eq!(
        (response.messages_scanned, response.batches, response.model_calls, response.people_updated, response.lore_updated, response.episodes_updated),
        (2, 1, 1, 1, 1, 1)
    );
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("你: a-in-1") && prompts[0].contains("你: a-in-2"));
    for excluded in ["a-before", "a-after", "b-in"] {
        assert!(!prompts[0].contains(excluded));
    }

    assert_eq!((cursor_seq(&db, &conv_a.id), cursor_seq(&db, &conv_b.id)), (0, 0));
    assert_single_digest_records(&db);
    let pid = db.list_people().unwrap()[0].id.clone();
    assert_eq!(db.list_person_memories(&pid).unwrap()[0].conversation_id.as_deref(), Some(conv_a.id.as_str()));

    let response2 = coord
        .backfill_range(&conv_a.id, "2026-12-18T17:30:00+08:00", Some("2026-12-18T19:30:00+08:00"))
        .await
        .unwrap();
    assert_eq!((response2.model_calls, response2.people_updated, response2.lore_updated), (1, 0, 0));
    assert_single_digest_records(&db);
    assert_eq!(cursor_seq(&db, &conv_a.id), 0);
}

#[tokio::test]
async fn backfill_range_validates_input_and_handles_empty_window() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 1, "m-");
    let mock = MockDigestLlm::new(Vec::new());
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());

    for (from, to) in [
        ("not-a-time", None),
        ("2026-12-18T00:00:00+08:00", Some("not-a-time")),
        ("2026-12-18T12:00:00+08:00", Some("2026-12-18T10:00:00+08:00")),
    ] {
        assert!(matches!(coord.backfill_range(&conv.id, from, to).await.unwrap_err(), AppError::BadRequest(_)));
    }
    assert!(matches!(
        coord.backfill_range("conv-missing", "2026-12-18T00:00:00+08:00", None).await.unwrap_err(),
        AppError::NotFound(_)
    ));

    let empty = coord.backfill_range(&conv.id, "2030-01-01T00:00:00+00:00", None).await.unwrap();
    assert_eq!((empty.messages_scanned, empty.model_calls), (0, 0));
    assert!(mock.prompt_list().is_empty());
    assert_eq!(cursor_seq(&db, &conv.id), 0);
}

async fn run_manual_retry_supersedes_stale(double_manual: bool) {
    let db = test_db(50, 1);
    let conv = digest_group(&db, if double_manual { "重复手动" } else { "旧延迟任务" });
    db.append_message(&conv.id, None, "user", "你", if double_manual { "重复手动触发" } else { "需要重试的消息" }).unwrap();
    let mock = MockDigestLlm::retry(vec![
        DigestReply::Fail("首次自动失败".to_string()),
        DigestReply::Fail("手动尝试失败".to_string()),
        DigestReply::Text(payload_json("小李", "2026-12-18 重试成功")),
    ]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    assert_eq!((mock.call_count(), cursor_seq(&db, &conv.id)), (1, 0));

    tokio::time::sleep(Duration::from_secs(5)).await;
    tokio::task::yield_now().await;
    assert_eq!(mock.call_count(), 1);
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 1);
    if double_manual {
        assert_eq!(coord.trigger_manual_all().unwrap().queued, 0, "second trigger must merge into the in-flight digest");
    }

    drain_digest_tasks().await;
    drain_digest_tasks().await;
    assert_eq!((mock.call_count(), mock.max_active(), cursor_seq(&db, &conv.id)), (2, 1, 0));
    assert!(db.list_people().unwrap().is_empty());

    // Past the old retry A's deadline (t0+30s) but before the new retry B (t0+35s).
    tokio::time::sleep(Duration::from_secs(26)).await;
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 2, "stale delayed task A must not trigger a model call");
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());

    assert!(wait_paused_cursor(&db, &conv.id, 1, 1, 80).await, "new retry B did not run at its own backoff deadline");
    assert_eq!(mock.call_count(), 3, "A and B together must not add calls");
    assert_eq!(mock.max_active(), 1);
    assert_single_digest_records(&db);
    assert_eq!(cursor_seq(&db, &conv.id), 1);
}

#[tokio::test(start_paused = true)]
async fn stale_delayed_retry_cannot_fire_after_manual_retry_failure() {
    run_manual_retry_supersedes_stale(false).await;
}

async fn retry_waits_for_backfill(cancel: bool) {
    let db = test_db(50, 1);
    let conv = seed_messages(&db, 1, "retry after backfill");
    let release = Arc::new(Notify::new());
    let mock = MockDigestLlm::retry(vec![
        DigestReply::Fail("first failure".to_string()),
        DigestReply::Block(release.clone()),
        DigestReply::Fail("retry failure".to_string()),
        DigestReply::Text(payload_json("小李", "2026-12-18 重试成功")),
    ]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    tokio::time::sleep(Duration::from_secs(5)).await;
    let backfill = tokio::spawn({
        let (coord, id) = (coord.clone(), conv.id.clone());
        async move { coord.backfill_range(&id, "2000-01-01T00:00:00Z", None).await }
    });
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 2);
    tokio::time::sleep(Duration::from_secs(35)).await;
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 2, "expired retry must not overlap backfill");
    assert_eq!(cursor_seq(&db, &conv.id), 0);

    if cancel {
        backfill.abort();
        assert!(backfill.await.unwrap_err().is_cancelled());
    } else {
        release.notify_one();
        assert_eq!(backfill.await.unwrap().unwrap().model_calls, 1);
    }
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 3, "release must start the expired retry");
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert_empty_memory(&db);

    tokio::time::sleep(Duration::from_secs(59)).await;
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 3, "retry failure must retain its failure streak");
    tokio::time::sleep(Duration::from_secs(2)).await;
    drain_digest_tasks().await;
    assert_eq!((mock.call_count(), mock.max_active()), (4, 1));
    let intervals = mock.call_intervals();
    assert!((Duration::from_secs(35)..Duration::from_secs(36)).contains(&intervals[1]));
    assert!((Duration::from_secs(60)..Duration::from_secs(61)).contains(&intervals[2]));
    assert_eq!(cursor_seq(&db, &conv.id), last_seq(&db, &conv.id));
    assert_single_digest_records(&db);

    tokio::time::sleep(Duration::from_secs(900)).await;
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 4);
}

#[tokio::test(start_paused = true)]
async fn expired_retry_resumes_when_backfill_finishes() {
    retry_waits_for_backfill(false).await;
}

#[tokio::test(start_paused = true)]
async fn expired_retry_resumes_when_backfill_is_cancelled() {
    retry_waits_for_backfill(true).await;
}

// ── P2-01: batch cap, timer dedup, enable_memory_digest ──────────────────────

#[tokio::test]
async fn backfill_batches_follow_max_messages_per_digest() {
    for (total, batch, expected_batches) in [(30usize, 10i32, 3usize), (30, 50, 1), (25, 10, 3)] {
        let db = test_db(batch, 500);
        let conv = db.create_web_conversation(Some("补提炼批次")).unwrap();
        for i in 0..total {
            db.append_message(&conv.id, None, "user", "你", &format!("bf-{i}")).unwrap();
        }
        let mock = MockDigestLlm::new(Vec::new());
        let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());

        let resp = coord.backfill_range(&conv.id, "2000-01-01T00:00:00+00:00", None).await.unwrap();
        assert_eq!(resp.batches as usize, expected_batches, "total={total} batch={batch}");
        assert_eq!((resp.model_calls as usize, mock.call_count(), mock.prompt_list().len()), (expected_batches, expected_batches, expected_batches));
        assert_eq!(resp.messages_scanned as usize, total);
        assert_eq!(cursor_seq(&db, &conv.id), 0, "backfill must never move the production cursor");
    }
}

#[tokio::test]
async fn timer_dedup_hours_only_suppresses_the_timer_trigger() {
    let db = Db::open_in_memory().unwrap();
    let mut cfg = MemoryDigestConfigDto {
        message_trigger_count: 500,
        timer_trigger_enabled: true,
        timer_interval_value: 1,
        timer_dedup_hours: 5,
        ..MemoryDigestConfigDto::default()
    };
    db.update_memory_digest_config(&cfg).unwrap();
    let conv = db.create_web_conversation(Some("定时去重")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "第一条").unwrap();
    let mock = MockDigestLlm::new(Vec::new());
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());

    assert_eq!(coord.trigger_manual_all().unwrap().queued, 1);
    wait_for_cursor_seq(&db, &conv.id, 1).await;
    assert_eq!(mock.call_count(), 1);

    db.append_message(&conv.id, None, "user", "你", "第二条").unwrap();
    db.set_memory_digest_last_timer_at("2020-01-01T00:00:00+00:00").unwrap();
    coord.run_timer_check();
    settle().await;
    assert_eq!(mock.call_count(), 1, "timer dedup window must suppress the timer trigger");
    assert_eq!(cursor_seq(&db, &conv.id), 1);

    cfg.message_trigger_count = 1;
    db.update_memory_digest_config(&cfg).unwrap();
    coord.notify_user_message(&conv.id);
    wait_for_cursor_seq(&db, &conv.id, 2).await;
    assert_eq!(mock.call_count(), 2);

    cfg.timer_dedup_hours = 0;
    db.update_memory_digest_config(&cfg).unwrap();
    db.append_message(&conv.id, None, "user", "你", "第三条").unwrap();
    db.set_memory_digest_last_timer_at("2020-01-01T00:00:00+00:00").unwrap();
    coord.run_timer_check();
    wait_for_cursor_seq(&db, &conv.id, 3).await;
    assert_eq!(mock.call_count(), 3);
}

#[tokio::test]
async fn enable_memory_digest_false_blocks_every_trigger_path() {
    let db = test_db(50, 1);
    let mut cfg = db.get_memory_digest_config().unwrap();
    cfg.timer_trigger_enabled = true;
    cfg.timer_interval_value = 1;
    cfg.timer_dedup_hours = 0;
    db.update_memory_digest_config(&cfg).unwrap();

    let conv = db
        .upsert_external_conversation_for_account(ChannelKind::Telegram, None, "chat-opt-out", "不总结的群", true, "小明")
        .unwrap();
    set_chat_policy(&db, "chat-opt-out", true, "不总结的群", false, true);
    db.append_message(&conv.id, None, "user", "小明", "不想被记住的一句话").unwrap();

    let mock = MockDigestLlm::new(Vec::new());
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());

    coord.notify_user_message(&conv.id);
    db.set_memory_digest_last_timer_at("2020-01-01T00:00:00+00:00").unwrap();
    coord.run_timer_check();
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 0, "a policy-opted-out conversation must not be queued");
    settle().await;
    assert_eq!((mock.call_count(), cursor_seq(&db, &conv.id)), (0, 0));

    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "timer").await.unwrap();
    assert_eq!(counts, (0, 0, 0));
    assert_eq!((mock.call_count(), cursor_seq(&db, &conv.id)), (0, 0));
    assert_empty_memory(&db);

    let err = coord.backfill_range(&conv.id, "2000-01-01T00:00:00+00:00", None).await.unwrap_err();
    assert!(matches!(err, AppError::BadRequest(_)), "got {err:?}");
    assert_eq!(mock.call_count(), 0);

    set_chat_policy(&db, "chat-opt-out", true, "不总结的群", true, true);
    coord.notify_user_message(&conv.id);
    wait_for_cursor_seq(&db, &conv.id, 1).await;
    assert_eq!(mock.call_count(), 1);
}

// ── P2-05: speaker identity pairing ──────────────────────────────────────────

#[test]
fn speakers_without_a_handle_never_inherit_the_previous_speakers_identity() {
    let speakers = DigestSpeakers::from_messages(&[
        group_message("阿强", Some("10001"), "我周末带璀璨宝石"),
        group_message("小美", None, "我带了桌游和热可可"),
    ]);
    assert_eq!(speakers.handles_for("阿强"), vec!["10001".to_string()]);
    assert!(speakers.handles_for("小美").is_empty(), "a display name must not borrow another speaker's handle");
    assert_eq!(speakers.last_user_handle(), None, "the last user message carried no handle");
    assert_eq!(speakers.last_user_name(), Some("小美"));

    let db = Db::open_in_memory().unwrap();
    let group = db
        .upsert_external_conversation_for_account(ChannelKind::Qq, Some("ch-qq"), "group:777", "桌游群", true, "阿强")
        .unwrap();
    apply_default(&db, &group, &speakers, r#"{
      "people_updates": [
        { "name": "阿强", "nickname": null, "relationship": "群友", "summary": "爱带桌游", "traits": ["桌游"], "handle": "10001", "memories": [] },
        { "name": "小美", "nickname": null, "relationship": "群友", "summary": "爱做甜点", "traits": ["甜点"], "handle": null, "memories": [] }
      ],
      "lore_updates": [], "episode_updates": []
    }"#);

    let aqiang = db.find_person_by_identity(ChannelKind::Qq, "10001").unwrap().expect("阿强 keeps his own handle");
    assert_eq!(aqiang.name, "阿强");
    let xiaomei = db.list_people().unwrap().into_iter().find(|p| p.name == "小美").expect("小美 is still recorded");
    assert!(xiaomei.identities.is_empty(), "小美 must not be linked to 阿强's handle, got {:?}", xiaomei.identities);
}

#[test]
fn same_name_speakers_keep_separate_handles_and_an_ambiguous_name_stays_unlinked() {
    let speakers = DigestSpeakers::from_messages(&[
        group_message("小满", Some("10001"), "我接了插画的活"),
        group_message("小满", Some("10002"), "我这边也在画插画"),
    ]);
    assert_eq!(speakers.handles_for("小满"), vec!["10001".to_string(), "10002".to_string()]);
    assert_eq!(speakers.last_user_handle(), Some("10002"));

    let db = Db::open_in_memory().unwrap();
    let group = db
        .upsert_external_conversation_for_account(ChannelKind::Qq, Some("ch-qq"), "group:888", "同名声聊群", true, "小满")
        .unwrap();

    apply_default(&db, &group, &speakers, r#"{
      "people_updates": [{ "name": "小满", "nickname": null, "relationship": "群友", "summary": "会画插画", "traits": ["插画"], "handle": null, "memories": [] }],
      "lore_updates": [], "episode_updates": []
    }"#);
    let lookup = |handle| db.find_person_by_identity(ChannelKind::Qq, handle).unwrap().unwrap();
    let (first, second) = (lookup("10001"), lookup("10002"));
    assert_ne!(first.id, second.id);
    assert_eq!(db.list_people().unwrap().len(), 2);
    for person in [&first, &second] {
        assert_eq!(person.identities.len(), 1);
        assert!(person.summary.is_empty() && person.traits.is_empty());
    }

    apply_default(&db, &group, &speakers, r#"{
      "people_updates": [{ "name": "小满", "nickname": null, "relationship": "群友", "summary": "会画插画", "traits": ["插画"], "handle": "10001", "memories": [] }],
      "lore_updates": [], "episode_updates": []
    }"#);
    assert_eq!((lookup("10001").id, lookup("10001").name, lookup("10001").summary), (first.id, "小满".into(), "会画插画".into()));
    assert_eq!(lookup("10002").id, second.id);
    assert!(lookup("10002").summary.is_empty());
    assert_eq!(db.list_people().unwrap().len(), 2);
}

#[test]
fn the_same_display_name_on_two_channels_links_each_platform_identity_separately() {
    let db = Db::open_in_memory().unwrap();
    let person = db.create_person("阿强", None, "常驻群友", "爱带桌游", &["桌游".into()]).unwrap();
    db.link_person_identity(&person.id, ChannelKind::Qq, "10001", "阿强").unwrap();

    let tg_group = db
        .upsert_external_conversation_for_account(ChannelKind::Telegram, None, "group:-100999", "TG 桌游群", true, "阿强")
        .unwrap();
    let speakers = DigestSpeakers::from_messages(&[group_message("阿强", Some("@aqiang"), "我周末带璀璨宝石")]);
    apply_default(&db, &tg_group, &speakers, r#"{
      "people_updates": [{ "name": "阿强", "nickname": null, "relationship": null, "summary": null, "traits": [], "handle": null, "memories": [] }],
      "lore_updates": [], "episode_updates": []
    }"#);

    let tg_person = db.find_person_by_identity(ChannelKind::Telegram, "@aqiang").unwrap().expect("telegram handle linked");
    assert_ne!(tg_person.id, person.id);
    assert!(tg_person.summary.is_empty());
    assert_eq!(db.list_people().unwrap().len(), 2);

    db.merge_people(&person.id, &tg_person.id).unwrap();
    let changes = apply_digest_payload_with_speakers(&db, &tg_group, &speakers, &MemoryDigestConfigDto::default(), DigestPayload::default()).unwrap();
    assert_eq!(changes, (0, 0, 0));
    let merged = db.find_person_by_identity(ChannelKind::Telegram, "@aqiang").unwrap().unwrap();
    assert_eq!((merged.id, merged.summary), (person.id.clone(), person.summary));
    let identities = db.get_person(&person.id).unwrap().unwrap().identities;
    assert_eq!(identities.len(), 2);
    assert!(identities.iter().any(|i| i.channel == ChannelKind::Qq && i.handle == "10001"));
    assert!(identities.iter().any(|i| i.channel == ChannelKind::Telegram && i.handle == "@aqiang"));
    assert_eq!(db.list_people().unwrap().len(), 1);
}

#[tokio::test]
async fn digest_dedupes_against_manual_events_and_keeps_them() {
    let db = test_db(50, 500);
    let conv = digest_group(&db, "人工去重");
    db.append_message_with_handle(&conv.id, None, "user", "小李", Some("manual-account"), "我又来手冲馆试豆了").unwrap();
    let person = db.create_person("小李", None, "群友", "爱喝手冲", &["手冲".into()]).unwrap();
    db.link_person_identity(&person.id, conv.channel, "manual-account", "小李").unwrap();
    db.append_person_memory(&person.id, "2026-12-18", "2026-12-18 手冲馆试豆", Some("手动记录"), None).unwrap();

    let payload = r#"{
      "people_updates": [
        { "name": "小李", "nickname": null, "relationship": "群友", "summary": "爱喝手冲", "traits": ["手冲"], "handle": "manual-account",
          "memories": ["2026-12-18   手冲馆试豆", "2026-12-19 买了一只新滤杯"] }
      ],
      "lore_updates": [], "episode_updates": []
    }"#;
    let llm: Arc<dyn LlmGateway> = MockDigestLlm::new(vec![DigestReply::Text(payload.to_string())]);
    run_manual(&db, &llm, &conv.id).await.unwrap();

    let events = db.list_person_memories(&person.id).unwrap();
    let texts: Vec<&str> = events.iter().map(|e| e.event_text.as_str()).collect();
    assert_eq!(texts, vec!["2026-12-18 手冲馆试豆", "2026-12-19 买了一只新滤杯"]);
    assert_eq!(events[0].source_label.as_deref(), Some("手动记录"));
}

#[test]
fn scoped_digest_recalls_only_batch_accounts_and_rejects_forged_namesake_writes() {
    let db = Db::open_in_memory().unwrap();
    let channel = ChannelKind::Telegram;
    let conv = db.upsert_external_conversation(channel, "digest-local", "露营群", true, "同名").unwrap();
    let outside = db.upsert_external_conversation(channel, "digest-outside", "外群", true, "同名").unwrap();
    set_chat_policy(&db, "digest-local", true, "露营群", true, false);
    let own = db.create_person("同名", None, "群友", "本群档案", &[]).unwrap();
    let other = db.create_person("同名", None, "群友", "同名他人档案", &[]).unwrap();
    db.link_person_identity(&own.id, channel, "local-account", "同名").unwrap();
    db.link_person_identity(&own.id, ChannelKind::Qq, "other-platform", "平台别名").unwrap();
    db.link_person_identity(&other.id, channel, "outside-account", "同名").unwrap();
    for (person, text, owner) in [
        (&own, "露营本群事件", Some(conv.id.as_str())),
        (&own, "露营私下事件", Some(outside.id.as_str())),
        (&other, "露营同名事件", Some(outside.id.as_str())),
    ] {
        db.append_person_memory(&person.id, "2026-12-01", text, None, owner).unwrap();
    }
    let unknown = group_message("同名", Some("new-account"), "我是同名，又去露营");
    let unknown_only = build_digest_prompt(&db, &digest_media(), &conv, std::slice::from_ref(&unknown), true, None).unwrap();
    let prompt = &unknown_only.request.messages[0].content;
    for forbidden in ["本群档案", "同名他人档案", "other-platform", "露营本群事件", "露营私下事件", "露营同名事件"] {
        assert!(!prompt.contains(forbidden), "unexpected {forbidden}: {prompt}");
    }
    apply_default(&db, &conv, &unknown_only.speakers, r#"{
        "people_updates":[{"name":"同名","summary":"只按名字不安全"},
                          {"name":"同名","handle":"outside-account","memories":["伪造事件"]}],
        "lore_updates":[],"episode_updates":[]
    }"#);
    let new_person = db.find_person_by_identity(channel, "new-account").unwrap().unwrap();
    assert!(new_person.summary.is_empty(), "only the trusted basic profile is created");

    let known = group_message("同名", Some("local-account"), "我还带了露营炉");
    let verified = build_digest_prompt(&db, &digest_media(), &conv, &[known, unknown], true, None).unwrap();
    let prompt = &verified.request.messages[0].content;
    assert!(prompt.contains("本群档案；本会话账号：local-account") && prompt.contains("露营本群事件"));
    for forbidden in ["同名他人档案", "other-platform", "露营私下事件", "露营同名事件"] {
        assert!(!prompt.contains(forbidden), "unexpected {forbidden}: {prompt}");
    }
    apply_default(&db, &conv, &verified.speakers, r#"{
        "people_updates":[{"name":"同名","handle":"local-account","summary":"带露营炉","memories":["带了露营炉"]}],
        "lore_updates":[],"episode_updates":[]
    }"#);
    assert_eq!(db.get_person(&own.id).unwrap().unwrap().summary, "带露营炉");
    assert!(db.list_person_memories(&own.id).unwrap().iter().any(|e| e.event_text == "带了露营炉" && e.conversation_id.as_deref() == Some(conv.id.as_str())));
    assert!(db.get_person(&new_person.id).unwrap().unwrap().summary.is_empty());
    assert_eq!(db.get_person(&other.id).unwrap().unwrap().summary, "同名他人档案");
    assert_eq!(db.list_person_memories(&other.id).unwrap().len(), 1);
}

#[tokio::test]
async fn digest_prompt_applies_the_conversations_memory_scope() {
    let db = Db::open_in_memory().unwrap();
    let conv_a = db
        .upsert_external_conversation_for_account(ChannelKind::Telegram, None, "group:-2001", "周五下班喝一杯", true, "小满")
        .unwrap();
    let conv_b = db
        .upsert_external_conversation_for_account(ChannelKind::Telegram, None, "group:-2002", "周末怪猎小分队", true, "老周")
        .unwrap();
    db.create_lore("周末怪猎小分队", ChannelKind::Telegram, "战术猫车", "被怪物打回营地", None, Some(&conv_b.id)).unwrap();
    db.append_message(&conv_a.id, None, "user", "小满", "昨天又战术猫车了").unwrap();
    let rows = db.list_messages_for_digest(&conv_a.id, 0, 10).unwrap();

    let open = build_digest_prompt(&db, &digest_media(), &conv_a, &rows, true, None).unwrap();
    assert!(open.request.messages[0].content.contains("群梗与默契"), "cross-chat memory is on by default");

    set_chat_policy(&db, "group:-2001", true, "周五下班喝一杯", true, false);
    let scoped = build_digest_prompt(&db, &digest_media(), &conv_a, &rows, true, None).unwrap();
    assert!(!scoped.request.messages[0].content.contains("群梗与默契"));
    assert!(!scoped.request.messages[0].content.contains("被怪物打回营地"));
}

#[tokio::test]
async fn backfill_of_a_conversation_deleted_mid_run_commits_nothing() {
    let db = test_db(50, 500);
    let conv = seed_messages(&db, 2, "del-");
    let (hook_db, hook_conv) = (db.clone(), conv.id.clone());
    let mock = MockDigestLlm::with_hook(
        vec![DigestReply::Text(payload_json("小张", "2026-12-18 删除中的事件"))],
        move |_| {
            hook_db.delete_conversations(std::slice::from_ref(&hook_conv), false).unwrap();
        },
    );
    let coord = MemoryDigestCoordinator::new(db.clone(), mock, digest_media());

    let resp = coord.backfill_range(&conv.id, "2000-01-01T00:00:00+00:00", None).await.unwrap();
    assert_eq!((resp.model_calls, resp.people_updated, resp.lore_updated, resp.episodes_updated), (1, 0, 0, 0));
    assert!(db.get_conversation(&conv.id).unwrap().is_none());
    assert_empty_memory(&db);
    let orphan_events: i64 = db
        .with_conn(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM person_memories", [], |r| r.get(0))?))
        .unwrap();
    assert_eq!(orphan_events, 0, "no person event may outlive the conversation");
}

#[tokio::test(start_paused = true)]
async fn repeated_manual_triggers_merge_and_stale_retry_cannot_fire() {
    run_manual_retry_supersedes_stale(true).await;
}

#[tokio::test(start_paused = true)]
async fn delayed_retry_after_conversation_deletion_exits_cleanly() {
    let db = test_db(50, 1);
    let conv = db.create_web_conversation(Some("删除会话")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "随后会话会被删除").unwrap();
    let mock = MockDigestLlm::retry(vec![DigestReply::Fail("首次失败".to_string())]);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    db.delete_conversations(std::slice::from_ref(&conv.id), false).unwrap();
    assert!(db.get_conversation(&conv.id).unwrap().is_none());

    tokio::time::sleep(Duration::from_secs(90)).await;
    drain_digest_tasks().await;
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1, "deleted conversation must not call the model");
    assert_eq!(mock.max_active(), 1);
    assert_empty_memory(&db);
}

#[tokio::test(start_paused = true)]
async fn repeated_failures_grow_backoff_to_cap_without_busy_loop() {
    let db = test_db(50, 1);
    let conv = digest_group(&db, "连续失败");
    db.append_message(&conv.id, None, "user", "你", "连续失败后成功").unwrap();
    let mut replies: Vec<DigestReply> = (0..8).map(|i| DigestReply::Fail(format!("连续失败 {}", i + 1))).collect();
    replies.push(DigestReply::Text(payload_json("小李", "2026-12-18 多次重试后成功")));
    let mock = MockDigestLlm::retry(replies);
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    coord.notify_user_message(&conv.id);

    assert!(wait_paused_cursor(&db, &conv.id, 1, 30, 2500).await, "repeated failures never reached the final success");
    assert_eq!(mock.call_count(), 9, "8 failures + 1 success, no busy loop");
    assert_eq!(mock.max_active(), 1);

    let intervals = mock.call_intervals();
    assert_eq!(intervals.len(), 8);
    let expected = [30.0_f64, 60.0, 120.0, 240.0, 480.0, 900.0, 900.0, 900.0];
    for (index, expected_secs) in expected.iter().enumerate() {
        let actual = intervals[index].as_secs_f64();
        assert!(actual >= *expected_secs, "retry {} fired before its backoff: {actual}s < {expected_secs}s", index + 1);
        assert!(actual <= *expected_secs + 2.0, "retry {} fired long after its backoff: {actual}s vs {expected_secs}s", index + 1);
    }

    tokio::time::sleep(Duration::from_secs(10_000)).await;
    drain_digest_tasks().await;
    drain_digest_tasks().await;
    assert_eq!((mock.call_count(), mock.max_active(), cursor_seq(&db, &conv.id)), (9, 1, 1));
    assert_single_digest_records(&db);
}
