use super::*;
use crate::core::llm::{GeneratedImage, LlmStream, LlmTurnOutput};
use crate::db::ProviderRecord;
use crate::types::UpdateChatPolicyRequest;
use async_trait::async_trait;
use rusqlite::params;
use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Barrier;

enum DigestReply {
    Text(String),
    Fail(String),
    Block(Arc<tokio::sync::Notify>),
}

struct ScriptedDigestLlm {
    replies: Mutex<VecDeque<DigestReply>>,
    requests: Mutex<Vec<LlmRequest>>,
    calls: AtomicUsize,
    on_call: Mutex<Box<dyn Fn(usize) + Send + Sync>>,
}

impl ScriptedDigestLlm {
    fn new(replies: Vec<DigestReply>) -> Self {
        Self::with_hook(replies, Box::new(|_| {}))
    }

    fn with_hook(replies: Vec<DigestReply>, hook: Box<dyn Fn(usize) + Send + Sync>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
            on_call: Mutex::new(hook),
        }
    }

    fn prompt_list(&self) -> Vec<String> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|req| {
                req.messages
                    .iter()
                    .map(|m| m.content.as_str())
                    .collect::<String>()
            })
            .collect()
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait]
impl LlmGateway for ScriptedDigestLlm {
    async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
        Err(AppError::BadRequest("not used".to_string()))
    }

    async fn chat_complete(&self, req: LlmRequest) -> AppResult<String> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests.lock().unwrap().push(req);
        {
            let hook = self.on_call.lock().unwrap();
            hook(call);
        }
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(DigestReply::Text(empty_digest()));
        match reply {
            DigestReply::Text(text) => Ok(text),
            DigestReply::Fail(message) => Err(AppError::Upstream(message)),
            DigestReply::Block(_) => unreachable!("only the retry mock supports blocking"),
        }
    }

    async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
        Err(AppError::BadRequest("not used".to_string()))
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

struct BarrierDigestLlm {
    barrier: Arc<Barrier>,
    payload: String,
}

#[async_trait]
impl LlmGateway for BarrierDigestLlm {
    async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
        Err(AppError::BadRequest("not used".to_string()))
    }

    async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
        self.barrier.wait().await;
        Ok(self.payload.clone())
    }

    async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
        Err(AppError::BadRequest("not used".to_string()))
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

struct BlockingDigestLlm {
    started: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
    calls: AtomicUsize,
    active: AtomicUsize,
    max_active: AtomicUsize,
}

#[async_trait]
impl LlmGateway for BlockingDigestLlm {
    async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
        Err(AppError::BadRequest("not used".to_string()))
    }

    async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        if call == 0 {
            self.started.notify_one();
            self.release.notified().await;
        }
        self.active.fetch_sub(1, Ordering::SeqCst);
        Ok(empty_digest())
    }

    async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
        Err(AppError::BadRequest("not used".to_string()))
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

struct ActiveCall<'a>(&'a AtomicUsize);

impl Drop for ActiveCall<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Scripted LLM for retry state-machine tests. Records model call times under Tokio's
/// (possibly paused) clock and tracks concurrent active calls so overlapping digest runs
/// are observable. Replies are consumed in order; script exhaustion fails the call.
struct RetryTraceLlm {
    replies: Mutex<VecDeque<DigestReply>>,
    calls: AtomicUsize,
    active: AtomicUsize,
    max_active: AtomicUsize,
    call_times: Mutex<Vec<tokio::time::Instant>>,
}

impl RetryTraceLlm {
    fn new(replies: Vec<DigestReply>) -> Self {
        Self {
            replies: Mutex::new(replies.into()),
            calls: AtomicUsize::new(0),
            active: AtomicUsize::new(0),
            max_active: AtomicUsize::new(0),
            call_times: Mutex::new(Vec::new()),
        }
    }

    fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    fn max_active(&self) -> usize {
        self.max_active.load(Ordering::SeqCst)
    }

    fn call_intervals(&self) -> Vec<Duration> {
        let times = self.call_times.lock().unwrap();
        times
            .windows(2)
            .map(|pair| pair[1].duration_since(pair[0]))
            .collect()
    }
}

#[async_trait]
impl LlmGateway for RetryTraceLlm {
    async fn chat_stream(&self, _req: LlmRequest) -> AppResult<LlmStream> {
        Err(AppError::BadRequest("not used".to_string()))
    }

    async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> {
        let active = self.active.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_active.fetch_max(active, Ordering::SeqCst);
        let _active = ActiveCall(&self.active);
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.call_times
            .lock()
            .unwrap()
            .push(tokio::time::Instant::now());
        // Yield while marked active so any overlapping digest task would be caught.
        tokio::task::yield_now().await;
        let reply = self
            .replies
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| DigestReply::Fail("script exhausted".to_string()));
        match reply {
            DigestReply::Text(text) => Ok(text),
            DigestReply::Fail(message) => Err(AppError::Upstream(message)),
            DigestReply::Block(release) => {
                release.notified().await;
                Ok(empty_digest())
            }
        }
    }

    async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
        Err(AppError::BadRequest("not used".to_string()))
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

fn configure_digest(db: &Db, max_messages_per_digest: i32, message_trigger_count: i32) {
    let cfg = MemoryDigestConfigDto {
        max_messages_per_digest,
        message_trigger_count,
        ..MemoryDigestConfigDto::default()
    };
    db.update_memory_digest_config(&cfg).unwrap();
}

fn cursor_seq(db: &Db, conversation_id: &str) -> i64 {
    db.get_conversation_digest_cursor(conversation_id)
        .unwrap()
        .map(|c| c.last_msg_seq)
        .unwrap_or(-1)
}

// A real group fixture keeps lore writes under test in rollback, retry and dedupe cases.
fn digest_group(db: &Db, title: &str) -> ConversationRecord {
    db.upsert_external_conversation_for_account(
        ChannelKind::Qq,
        None,
        "group:digest-tests",
        title,
        true,
        "你",
    )
    .unwrap()
}

fn seed_messages(db: &Db, total: usize, prefix: &str) -> ConversationRecord {
    let conv = digest_group(db, "提炼测试");
    for i in 0..total {
        db.append_message(&conv.id, None, "user", "你", &format!("{prefix}{i}"))
            .unwrap();
    }
    conv
}

fn last_seq(db: &Db, conversation_id: &str) -> i64 {
    db.list_messages_for_digest(conversation_id, 0, 100_000)
        .unwrap()
        .last()
        .unwrap()
        .seq
}

#[tokio::test]
async fn empty_digest_profiles_only_user_accounts_and_logs_committed_batches() {
    use crate::log_store::{LogStore, RingLogLayer};
    use tracing_subscriber::prelude::*;

    let logs = LogStore::new();
    // With only one dispatch, tracing caches the first registering thread's interest.
    // Another test may hit the same callsite first with no thread-local subscriber.
    let _other = tracing::Dispatch::new(tracing_subscriber::registry());
    let subscriber = tracing_subscriber::registry().with(RingLogLayer::new(logs.clone()));
    let _guard = tracing::subscriber::set_default(subscriber);
    let committed = || {
        logs.recent(20)
            .into_iter()
            .map(|entry| entry.message)
            .filter(|msg| msg.contains("memory digest batch committed"))
            .collect::<Vec<_>>()
    };
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let group = digest_group(&db, "基础档案");
    for (role, name, handle) in [
        ("user", "测试甲", " test-A "),
        ("user", "测试甲", "test-a"),
        ("user", "测试乙", "  "),
        ("user", "BeBot", "test-bot"),
        ("assistant", "测试助手", "test-assistant"),
    ] {
        db.append_message_with_handle(&group.id, None, role, name, Some(handle), "test-body")
            .unwrap();
    }
    let llm: Arc<dyn LlmGateway> = Arc::new(ScriptedDigestLlm::new(
        (0..5).map(|_| DigestReply::Text(empty_digest())).collect(),
    ));
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());
    db.with_conn(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail_cursor BEFORE UPDATE OF last_digest_msg_seq ON conversations
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )?;
        Ok(())
    })
    .unwrap();
    assert!(
        run_conversation_digest(&db, &digest_media(), &llm, &group.id, "manual")
            .await
            .is_err()
    );
    assert_eq!(cursor_seq(&db, &group.id), 0);
    assert!(db.list_people().unwrap().is_empty());
    assert!(committed().is_empty());
    db.with_conn(|conn| {
        conn.execute_batch("DROP TRIGGER fail_cursor;")?;
        Ok(())
    })
    .unwrap();

    let counts = run_conversation_digest(&db, &digest_media(), &llm, &group.id, "manual")
        .await
        .unwrap();
    assert_eq!(counts, (1, 0, 0));
    let seq = last_seq(&db, &group.id);
    assert_eq!(cursor_seq(&db, &group.id), seq);
    let first = db
        .find_person_by_identity(group.channel, "test-a")
        .unwrap()
        .unwrap();
    assert!(first.summary.is_empty() && first.traits.is_empty());
    assert_eq!(db.list_people().unwrap().len(), 1);
    assert_eq!(committed().len(), 1);
    let log = &committed()[0];
    for field in [
        "trigger=manual",
        "people_candidates=0",
        "people_created=1",
        "lore_candidates=0",
    ] {
        assert!(log.contains(field), "missing {field}");
    }
    assert!(!log.contains("测试甲") && !log.contains("test-"));

    db.append_message_with_handle(
        &group.id,
        None,
        "user",
        "测试甲",
        Some("test-b"),
        "test-body",
    )
    .unwrap();
    for expected in [1, 0] {
        let response = coord
            .backfill_range(&group.id, "2020-01-01T00:00:00Z", None)
            .await
            .unwrap();
        assert_eq!(response.people_updated, expected);
        assert_eq!(cursor_seq(&db, &group.id), seq);
    }
    assert_eq!(db.list_people().unwrap().len(), 2);
    assert_ne!(
        db.find_person_by_identity(group.channel, "test-b")
            .unwrap()
            .unwrap()
            .id,
        first.id
    );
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
        apply_backfill_payload(&db, &group, speakers, &cfg, "bebot", payload)
            .unwrap()
            .unwrap()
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
    let speakers =
        DigestSpeakers::from_messages(&[group_message("测试甲", Some("test-a"), "test")]);
    let cfg = MemoryDigestConfigDto::default();
    let apply = |conv: &ConversationRecord, config: &MemoryDigestConfigDto, raw: &str| {
        apply_backfill_payload(
            &db,
            conv,
            &speakers,
            config,
            "testbot",
            parse_digest_json(raw).unwrap(),
        )
        .unwrap()
        .unwrap()
    };
    let initial = r#"{
        "people_updates":[{"name":"测试甲","handle":"test-a","nickname":"别名","relationship":"群友","summary":"已有内容","traits":["标签"]}],
        "lore_updates":[{"phrase":"示例","meaning":"版本一","origin":"已有出处"},{"phrase":" ","meaning":"空词"},{"phrase":"缺释义","meaning":" "}],
        "episode_updates":[]
    }"#;
    let disabled = MemoryDigestConfigDto {
        extract_people: false,
        extract_lore: false,
        ..cfg.clone()
    };
    let stats = apply(&group, &disabled, initial);
    assert_eq!(stats.changed(), (0, 0, 0));
    assert!(db.list_people().unwrap().is_empty() && db.list_lore().unwrap().is_empty());
    let stats = apply(&group, &cfg, initial);
    assert_eq!(
        (
            stats.people.created,
            stats.people.updated,
            stats.people.skipped
        ),
        (1, 0, 0)
    );
    assert_eq!(
        (stats.lore.created, stats.lore.updated, stats.lore.skipped),
        (1, 0, 2)
    );
    let rejected = apply(&group, &cfg, r#"{
        "people_updates":[{"name":"测试甲","handle":"wrong","summary":"不能覆盖"},
                          {"name":"测试甲","summary":"仅凭姓名不能覆盖"}],
        "lore_updates":[],"episode_updates":[]
    }"#);
    // Two rejected proposals plus the already-existing account's skipped basic upsert.
    assert_eq!(rejected.people.skipped, 3);
    assert_eq!(rejected.changed(), (0, 0, 0));
    assert_eq!(db.find_person_by_identity(group.channel, "test-a").unwrap().unwrap().summary, "已有内容");
    assert!(
        db.find_person_by_identity(group.channel, "wrong")
            .unwrap()
            .is_none()
    );
    let update = r#"{
        "people_updates":[{"name":"测试甲","nickname":"  ","relationship":" ","summary":" ","traits":[" "],"handle":"test-a","memories":["新事件","新事件"]},{"name":"testbot"}],
        "lore_updates":[{"phrase":"示例","meaning":"版本二","origin":" "}],
        "episode_updates":[]
    }"#;
    let stats = apply(&group, &cfg, update);
    assert_eq!(
        (
            stats.people.updated,
            stats.people.skipped,
            stats.lore.updated
        ),
        (1, 1, 1)
    );
    let stats = apply(&group, &cfg, update);
    assert_eq!(stats.changed(), (0, 0, 0));
    assert_eq!((stats.people.skipped, stats.lore.skipped), (2, 1));
    let person = db
        .find_person_by_identity(group.channel, "test-a")
        .unwrap()
        .unwrap();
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
    let stats = apply(
        &private,
        &MemoryDigestConfigDto {
            extract_people: false,
            ..cfg
        },
        initial,
    );
    assert_eq!(stats.lore.skipped, 3);
    assert_eq!(db.list_lore().unwrap().len(), 1);
}

#[tokio::test]
async fn digest_failure_modes_keep_cursor_and_empty_result_advances_once() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 3, "m-");
    let end_seq = last_seq(&db, &conv.id);

    // A complete object with three empty arrays is the only legal empty result.
    assert!(parse_digest_json("{}").is_none());
    assert!(parse_digest_json(r#"{"people_updates":[]}"#).is_none());
    assert!(parse_digest_json(r#"{"people_updates":[],"episode_updates":[]}"#).is_none());
    assert!(
        parse_digest_json(r#"{"people_updates":[],"lore_updates":[],"episode_updates":[]}"#)
            .is_some()
    );

    // Invalid JSON output: error, cursor untouched, nothing written.
    let mock = Arc::new(ScriptedDigestLlm::new(vec![DigestReply::Text(
        "抱歉，我这次没法给出 JSON".to_string(),
    )]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let err = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Upstream(_)));
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());

    // Truncated JSON objects with missing required arrays are invalid output, not empty results.
    for truncated in ["{}", r#"{"people_updates":[]}"#] {
        let mock = Arc::new(ScriptedDigestLlm::new(vec![DigestReply::Text(
            truncated.to_string(),
        )]));
        let llm: Arc<dyn LlmGateway> = mock.clone();
        assert!(
            run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
                .await
                .is_err(),
            "truncated payload {truncated} must be rejected"
        );
        assert_eq!(cursor_seq(&db, &conv.id), 0);
        assert!(db.list_people().unwrap().is_empty());
        assert!(db.list_lore().unwrap().is_empty());
        assert!(db.list_episodes().unwrap().is_empty());
    }

    // Upstream failure: error, cursor untouched.
    let mock = Arc::new(ScriptedDigestLlm::new(vec![DigestReply::Fail(
        "timeout".to_string(),
    )]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    assert!(
        run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
            .await
            .is_err()
    );
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert_eq!(mock.call_count(), 1);

    // Legal empty result: success, cursor advances once, nothing written.
    let mock = Arc::new(ScriptedDigestLlm::new(vec![DigestReply::Text(
        empty_digest(),
    )]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    assert_eq!(cursor_seq(&db, &conv.id), end_seq);
    assert_eq!(mock.call_count(), 1);

    // Second run has no pending work and makes no extra model call.
    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    assert_eq!(mock.call_count(), 1);
    assert!(db.list_people().unwrap().is_empty());
}

#[tokio::test]
async fn digest_apply_is_atomic_and_retry_writes_once() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = digest_group(&db, "原子写入测试");
    for text in ["我和大家喝了手冲", "准备周日烘焙"] {
        db.append_message_with_handle(&conv.id, None, "user", "小李", Some("u-1"), text)
            .unwrap();
    }
    let payload = r#"{
      "people_updates": [{"name":"小李","nickname":"阿李","relationship":"朋友","summary":"喜欢手冲","traits":["手冲"],"handle":"u-1","memories":["2026-12-18 一起喝了手冲","2026-12-18 一起喝了手冲"]}],
      "lore_updates": [{"phrase":"冰美式续命","meaning":"靠冰美式撑过下午","origin":null}],
      "episode_updates": [{"title":"周末烘焙","scope_label":"测试群","summary":"准备周日烘焙","status":"open"}]
    }"#
    .to_string();

    // Fail on the final write (episode insert) so every earlier write must roll back.
    db.with_conn(|conn| {
        conn.execute_batch(
            "CREATE TRIGGER fail_episode_insert BEFORE INSERT ON episodes
             BEGIN SELECT RAISE(ABORT, 'simulated write failure'); END;",
        )?;
        Ok(())
    })
    .unwrap();

    let mock = Arc::new(ScriptedDigestLlm::new(vec![
        DigestReply::Text(payload.clone()),
        DigestReply::Text(payload.clone()),
    ]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    assert!(
        run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
            .await
            .is_err()
    );
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());

    db.with_conn(|conn| {
        conn.execute_batch("DROP TRIGGER fail_episode_insert;")?;
        Ok(())
    })
    .unwrap();

    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(counts, (1, 1, 1));
    let people = db.list_people().unwrap();
    assert_eq!(people.len(), 1);
    let memories = db.list_person_memories(&people[0].id).unwrap();
    assert_eq!(memories.len(), 1);
    assert_eq!(memories[0].event_text, "2026-12-18 一起喝了手冲");
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), last_seq(&db, &conv.id));
}

#[tokio::test]
async fn digest_stale_result_does_not_overwrite_cursor_or_resurrect_conversation() {
    // (a) Another run advances the cursor during the model call.
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 2, "m-");
    let end_seq = last_seq(&db, &conv.id);
    let hook_db = db.clone();
    let hook_conv = conv.id.clone();
    let mock = Arc::new(ScriptedDigestLlm::with_hook(
        vec![DigestReply::Text(payload_json("小王", "2026-12-18 事件甲"))],
        Box::new(move |_| {
            let seq = hook_db
                .list_messages_for_digest(&hook_conv, 0, 100)
                .unwrap()
                .last()
                .unwrap()
                .seq;
            hook_db.mark_conversation_digested(&hook_conv, seq).unwrap();
        }),
    ));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());
    assert_eq!(cursor_seq(&db, &conv.id), end_seq);

    // (b) The conversation is deleted while the model call is in flight.
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 1, "x-");
    let hook_db = db.clone();
    let hook_conv = conv.id.clone();
    let mock = Arc::new(ScriptedDigestLlm::with_hook(
        vec![DigestReply::Text(payload_json("小张", "2026-12-18 事件乙"))],
        Box::new(move |_| {
            hook_db
                .delete_conversations(std::slice::from_ref(&hook_conv), false)
                .unwrap();
        }),
    ));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());
    assert!(db.get_conversation(&conv.id).unwrap().is_none());
}

#[tokio::test]
async fn digest_batch_dedupes_events_per_speaker_and_keeps_attribution() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let group = db
        .upsert_external_conversation_for_account(
            ChannelKind::Qq,
            Some("ch-qq"),
            "group:4242",
            "桌游群",
            true,
            "阿强",
        )
        .unwrap();
    db.append_message_with_handle(
        &group.id,
        None,
        "user",
        "阿强",
        Some("10001"),
        "我周末带璀璨宝石",
    )
    .unwrap();
    db.append_message_with_handle(
        &group.id,
        None,
        "user",
        "小美",
        Some("10002"),
        "我带了热可可",
    )
    .unwrap();
    let payload = r#"{
      "people_updates": [
        {"name":"阿强","nickname":null,"relationship":"群友","summary":"爱带桌游","traits":["桌游"],"handle":"10001","memories":["2026-12-18 一起打桌游","2026-12-18 一起打桌游"]},
        {"name":"小美","nickname":null,"relationship":"群友","summary":"爱做甜点","traits":["甜点"],"handle":"10002","memories":["2026-12-18 一起打桌游"]}
      ],
      "lore_updates": [],
      "episode_updates": []
    }"#;
    let mock = Arc::new(ScriptedDigestLlm::new(vec![DigestReply::Text(
        payload.to_string(),
    )]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &group.id, "manual")
        .await
        .unwrap();

    let aqiang = db
        .find_person_by_identity(ChannelKind::Qq, "10001")
        .unwrap()
        .unwrap();
    let xiaomei = db
        .find_person_by_identity(ChannelKind::Qq, "10002")
        .unwrap()
        .unwrap();
    assert_ne!(aqiang.id, xiaomei.id);
    let aqiang_memories = db.list_person_memories(&aqiang.id).unwrap();
    assert_eq!(aqiang_memories.len(), 1);
    assert_eq!(aqiang_memories[0].event_text, "2026-12-18 一起打桌游");
    let xiaomei_memories = db.list_person_memories(&xiaomei.id).unwrap();
    assert_eq!(xiaomei_memories.len(), 1);
    assert_eq!(xiaomei_memories[0].event_text, "2026-12-18 一起打桌游");
}

async fn run_backlog_case(total: usize, batch: i32) {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, batch, 500);
    let conv = db.create_web_conversation(Some("积压")).unwrap();
    for i in 0..total {
        db.append_message(&conv.id, None, "user", "你", &format!("m-{i}"))
            .unwrap();
    }
    let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    let batch_size = batch as usize;
    assert_eq!(
        mock.call_count(),
        total.div_ceil(batch_size),
        "total={total} batch={batch}"
    );
    let prompts = mock.prompt_list();
    let mut seen = vec![0usize; total];
    for prompt in &prompts {
        for line in prompt.lines() {
            if let Some(rest) = line.strip_prefix("你: m-") {
                let index: usize = rest.trim().parse().unwrap();
                seen[index] += 1;
            }
        }
    }
    for (index, count) in seen.iter().enumerate() {
        assert_eq!(
            *count, 1,
            "message m-{index} covered {count} times (total={total} batch={batch})"
        );
    }
    let end_seq = last_seq(&db, &conv.id);
    assert_eq!(end_seq, total as i64);
    assert_eq!(cursor_seq(&db, &conv.id), end_seq);
    assert_eq!(
        db.count_pending_user_messages(&conv.id, end_seq).unwrap(),
        0
    );
}

#[tokio::test]
async fn digest_pages_forward_through_backlog_with_max_messages_per_digest() {
    for (total, batch) in [(1, 50), (50, 50), (51, 50), (1001, 50), (5000, 100)] {
        run_backlog_case(total, batch).await;
    }
}

#[tokio::test]
async fn digest_pages_forward_through_assistant_only_middle_pages() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = db.create_web_conversation(Some("中间页")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "u1")
        .unwrap();
    for i in 0..120 {
        db.append_message(&conv.id, None, "assistant", "BeBot", &format!("a{i}"))
            .unwrap();
    }
    db.append_message(&conv.id, None, "user", "你", "u2")
        .unwrap();
    // seq 1 = u1, seq 2..=121 = 120 assistant messages, seq 122 = u2.
    // Batches of 50: [1..=50] user page, [51..=100] assistant-only middle page,
    // [101..=122] assistant tail + u2.
    let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    // The assistant-only middle page must not reach the model at all.
    assert_eq!(mock.call_count(), 2);
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 2);
    assert!(prompts[0].contains("你: u1"));
    assert!(!prompts[0].contains("你: u2"));
    assert!(prompts[1].contains("你: u2"));
    assert!(!prompts[1].contains("你: u1"));
    // Every message through u2 must be behind the cursor (a stalled middle page would leave
    // the cursor at 50 and u2 undigested).
    assert_eq!(cursor_seq(&db, &conv.id), 122);
    assert_eq!(db.count_pending_user_messages(&conv.id, 122).unwrap(), 0);
    // Confirm the middle batch really contains zero user messages.
    let middle = db.list_messages_for_digest(&conv.id, 50, 50).unwrap();
    assert_eq!(middle.len(), 50);
    assert!(middle.iter().all(|m| m.sender_role == "assistant"));
    assert_eq!(middle.first().unwrap().seq, 51);
    assert_eq!(middle.last().unwrap().seq, 100);
}

#[tokio::test]
async fn digest_orders_identical_timestamp_messages_by_sequence() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 10, 500);
    let conv = db.create_web_conversation(Some("同时间")).unwrap();
    for i in 0..25 {
        db.append_message(&conv.id, None, "user", "你", &format!("t-{i}"))
            .unwrap();
    }
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:00+00:00' WHERE conversation_id = ?1",
            params![conv.id],
        )?;
        Ok(())
    })
    .unwrap();

    let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();

    assert_eq!(mock.call_count(), 3);
    let prompts = mock.prompt_list();
    let mut order: Vec<String> = Vec::new();
    for prompt in &prompts {
        for line in prompt.lines() {
            if let Some(rest) = line.strip_prefix("你: t-") {
                order.push(rest.trim().to_string());
            }
        }
    }
    let expected: Vec<String> = (0..25).map(|i| i.to_string()).collect();
    assert_eq!(order, expected);
    assert_eq!(cursor_seq(&db, &conv.id), 25);
}

#[tokio::test]
async fn digest_picks_up_messages_arriving_during_model_call_without_holding_db_lock() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 1, "m-");
    let hook_db = db.clone();
    let hook_conv = conv.id.clone();
    let mock = Arc::new(ScriptedDigestLlm::with_hook(
        Vec::new(),
        Box::new(move |call| {
            if call == 0 {
                // Would deadlock if a database lock were still held across the model await.
                hook_db
                    .append_message(&hook_conv, None, "user", "你", "m-1")
                    .unwrap();
            }
        }),
    ));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(mock.call_count(), 2);
    let prompts = mock.prompt_list();
    assert!(prompts[0].contains("你: m-0"));
    assert!(prompts[1].contains("你: m-1"));
    assert_eq!(cursor_seq(&db, &conv.id), 2);
    assert_eq!(db.count_pending_user_messages(&conv.id, 2).unwrap(), 0);
}

#[tokio::test]
async fn legacy_timestamp_cursor_is_resolved_by_sequence_order() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 3, "old-");
    let rows = db.list_messages_for_digest(&conv.id, 0, 10).unwrap();
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:00+00:00' WHERE seq = ?1",
            params![rows[0].seq],
        )?;
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:01+00:00' WHERE seq = ?1",
            params![rows[1].seq],
        )?;
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:02+00:00' WHERE seq = ?1",
            params![rows[2].seq],
        )?;
        // Pre-migration shape: timestamp cursor only, seq column empty.
        conn.execute(
            "UPDATE conversations SET last_digest_msg_seq = NULL, last_digest_msg_created_at = '2026-12-18T10:00:01+00:00' WHERE id = ?1",
            params![conv.id],
        )?;
        Ok(())
    })
    .unwrap();

    let cursor = db
        .get_conversation_digest_cursor(&conv.id)
        .unwrap()
        .unwrap();
    assert_eq!(cursor.last_msg_seq, rows[1].seq);
    assert_eq!(
        db.count_pending_user_messages(&conv.id, cursor.last_msg_seq)
            .unwrap(),
        1
    );

    let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("你: old-2"));
    assert!(!prompts[0].contains("你: old-0"));
    assert!(!prompts[0].contains("你: old-1"));
    assert_eq!(cursor_seq(&db, &conv.id), rows[2].seq);
}

#[tokio::test]
async fn legacy_cursor_with_out_of_order_timestamps_reincludes_ambiguous_messages() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 3, "old-");
    let rows = db.list_messages_for_digest(&conv.id, 0, 10).unwrap();
    db.with_conn(|conn| {
        // Insertion order disagrees with clock order: seq 1 is later than seq 2.
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:02+00:00' WHERE seq = ?1",
            params![rows[0].seq],
        )?;
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:00+00:00' WHERE seq = ?1",
            params![rows[1].seq],
        )?;
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:01+00:00' WHERE seq = ?1",
            params![rows[2].seq],
        )?;
        // Old-style timestamp cursor = 10:00:00. Naively mapping it to the greatest seq with
        // created_at <= 10:00:00 would pick seq 2 and silently skip seq 1 (created 10:00:02).
        conn.execute(
            "UPDATE conversations SET last_digest_msg_seq = NULL, last_digest_msg_created_at = '2026-12-18T10:00:00+00:00' WHERE id = ?1",
            params![conv.id],
        )?;
        Ok(())
    })
    .unwrap();

    let cursor = db
        .get_conversation_digest_cursor(&conv.id)
        .unwrap()
        .unwrap();
    // Conservative resolution: only a prefix that is entirely <= ts may be considered handled;
    // here seq 1 is > ts, so the resolved cursor is 0 and every message is re-included.
    assert_eq!(cursor.last_msg_seq, 0);
    assert_eq!(db.count_pending_user_messages(&conv.id, 0).unwrap(), 3);

    let mock = Arc::new(ScriptedDigestLlm::new(vec![DigestReply::Text(
        empty_digest(),
    )]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 1);
    // No message is skipped: the ambiguous message seq 1 is digested again.
    assert!(prompts[0].contains("你: old-0"));
    assert!(prompts[0].contains("你: old-1"));
    assert!(prompts[0].contains("你: old-2"));
    assert_eq!(cursor_seq(&db, &conv.id), rows[2].seq);
}

#[tokio::test]
async fn rewound_cursor_redigest_dedupes_existing_records() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 2, "m-");
    let payload = payload_json("小李", "2026-12-18 一起喝了手冲");
    let mock = Arc::new(ScriptedDigestLlm::new(vec![
        DigestReply::Text(payload.clone()),
        DigestReply::Text(payload),
    ]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();
    assert_eq!(db.list_people().unwrap().len(), 1);
    let person_id = db.list_people().unwrap()[0].id.clone();
    assert_eq!(db.list_person_memories(&person_id).unwrap().len(), 1);
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
    let saved_cursor = cursor_seq(&db, &conv.id);

    // Manual backfill: rewind the cursor for this conversation only (operator keeps the
    // saved cursor values for rollback), then trigger digest again.
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE conversations SET last_digest_msg_seq = 0, last_digest_msg_created_at = NULL WHERE id = ?1",
            params![conv.id],
        )?;
        Ok(())
    })
    .unwrap();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();

    assert_eq!(db.list_people().unwrap().len(), 1);
    assert_eq!(db.list_person_memories(&person_id).unwrap().len(), 1);
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), saved_cursor);
}

#[tokio::test]
async fn concurrent_digest_runs_commit_only_once() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 2, "m-");
    let barrier = Arc::new(Barrier::new(2));
    let payload = payload_json("并发人物", "2026-12-18 并发事件");
    let llm_a: Arc<dyn LlmGateway> = Arc::new(BarrierDigestLlm {
        barrier: barrier.clone(),
        payload: payload.clone(),
    });
    let llm_b: Arc<dyn LlmGateway> = Arc::new(BarrierDigestLlm {
        barrier: barrier.clone(),
        payload,
    });
    let media = digest_media();
    let (res_a, res_b) = tokio::join!(
        run_conversation_digest(&db, &media, &llm_a, &conv.id, "manual"),
        run_conversation_digest(&db, &media, &llm_b, &conv.id, "timed")
    );
    let total_people = res_a.unwrap().0 + res_b.unwrap().0;
    assert_eq!(total_people, 1);
    let people = db.list_people().unwrap();
    assert_eq!(people.len(), 1);
    assert_eq!(db.list_person_memories(&people[0].id).unwrap().len(), 1);
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 2);
}

#[test]
fn digest_retry_delay_is_bounded_exponential() {
    assert_eq!(digest_retry_delay(1), Duration::from_secs(30));
    assert_eq!(digest_retry_delay(2), Duration::from_secs(60));
    assert_eq!(digest_retry_delay(3), Duration::from_secs(120));
    assert_eq!(digest_retry_delay(4), Duration::from_secs(240));
    assert_eq!(digest_retry_delay(5), Duration::from_secs(480));
    assert_eq!(digest_retry_delay(6), Duration::from_secs(900));
    assert_eq!(digest_retry_delay(50), Duration::from_secs(900));
}

#[tokio::test]
async fn coordinator_does_not_lose_trigger_arriving_while_in_flight() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = db.create_web_conversation(Some("重触发")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "first")
        .unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let llm = Arc::new(BlockingDigestLlm {
        started: started.clone(),
        release: release.clone(),
        calls: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
    });
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    started.notified().await;

    // Arrive while the first digest is in flight.
    db.append_message(&conv.id, None, "user", "你", "second")
        .unwrap();
    coord.notify_user_message(&conv.id);
    release.notify_one();

    let mut caught_up = false;
    for _ in 0..300 {
        let cursor = db
            .get_conversation_digest_cursor(&conv.id)
            .unwrap()
            .unwrap();
        if cursor.last_msg_seq == 2 && db.count_pending_user_messages(&conv.id, 2).unwrap() == 0 {
            caught_up = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        caught_up,
        "trigger arriving during in-flight digest was lost"
    );
    // First message + the one that arrived while in flight, processed sequentially.
    assert_eq!(llm.calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        llm.max_active.load(Ordering::SeqCst),
        1,
        "same conversation must never have two active digest model calls"
    );
}

#[tokio::test]
async fn coordinator_coalesces_repeated_triggers_into_single_active_digest() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = db.create_web_conversation(Some("合并触发")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "only-message")
        .unwrap();
    let started = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let llm = Arc::new(BlockingDigestLlm {
        started: started.clone(),
        release: release.clone(),
        calls: AtomicUsize::new(0),
        active: AtomicUsize::new(0),
        max_active: AtomicUsize::new(0),
    });
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    started.notified().await;

    // More triggers arrive while the one digest task is blocked inside the model call.
    coord.notify_user_message(&conv.id);
    coord.notify_user_message(&conv.id);
    assert_eq!(llm.calls.load(Ordering::SeqCst), 1);

    release.notify_one();
    let mut idle = false;
    for _ in 0..300 {
        let cursor = db
            .get_conversation_digest_cursor(&conv.id)
            .unwrap()
            .unwrap();
        if cursor.last_msg_seq == 1 {
            idle = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(idle, "recorded retrigger was never consumed");
    assert_eq!(llm.max_active.load(Ordering::SeqCst), 1);
    // The recorded trigger is merged into a single digest run: no extra concurrent task and
    // no extra model call when there is no new message to digest.
    assert_eq!(llm.calls.load(Ordering::SeqCst), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 1);
}

#[tokio::test(start_paused = true)]
async fn coordinator_hands_off_pending_manual_trigger_after_stale_completion() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 1, "first");
    let release = Arc::new(tokio::sync::Notify::new());
    let mock = Arc::new(RetryTraceLlm::new(vec![
        DigestReply::Block(release.clone()),
        DigestReply::Text(payload_json("小李", "2026-12-18 后续手动提炼")),
    ]));
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 1);
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    // The first result will be stale and exit without draining the newly appended message.
    db.mark_conversation_digested(&conv.id, 1).unwrap();
    db.append_message(&conv.id, None, "user", "你", "second")
        .unwrap();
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
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = digest_group(&db, "退避重试");
    db.append_message(&conv.id, None, "user", "你", "需要重试的消息")
        .unwrap();
    let mock = Arc::new(ScriptedDigestLlm::new(vec![
        DigestReply::Fail("temporary upstream failure".to_string()),
        DigestReply::Text(payload_json("小李", "2026-12-18 重试成功")),
    ]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());
    coord.notify_user_message(&conv.id);

    let mut saw_first_attempt = false;
    for _ in 0..100 {
        tokio::task::yield_now().await;
        if mock.call_count() >= 1 {
            saw_first_attempt = true;
            break;
        }
    }
    assert!(saw_first_attempt);

    // Still inside the backoff window: cursor unchanged, no second model call.
    tokio::time::sleep(Duration::from_secs(1)).await;
    tokio::task::yield_now().await;
    assert_eq!(mock.call_count(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert_eq!(db.list_people().unwrap().len(), 0);

    // A new message trigger during backoff must not bypass it and busy-loop the model.
    coord.notify_user_message(&conv.id);
    tokio::task::yield_now().await;
    assert_eq!(mock.call_count(), 1);

    // Auto-advance the paused clock past the 30s backoff: the scheduled retry runs and commits once.
    let mut caught_up = false;
    for _ in 0..45 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        if cursor_seq(&db, &conv.id) == 1 {
            caught_up = true;
            break;
        }
    }
    assert!(caught_up, "scheduled retry did not run after backoff");
    assert_eq!(mock.call_count(), 2);
    let people = db.list_people().unwrap();
    assert_eq!(people.len(), 1);
    assert_eq!(db.list_person_memories(&people[0].id).unwrap().len(), 1);
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
}

#[tokio::test]
async fn digest_and_backfill_keep_speakers_captions_and_image_order() {
    use crate::types::{
        InputModality, ModelConfigDto, ModelRolePolicyDto, ModelTargetDto, ProviderProtocol,
    };
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = digest_group(&db, "发图测试");
    let media = digest_media();
    let image = |data: &[u8]| media.save_image(data, Some("image/png"), None).unwrap();
    let missing = image(b"gone");
    std::fs::remove_file(media.path_for(&missing).unwrap()).unwrap();
    db.append_message_with_attachments(
        &conv.id,
        None,
        "user",
        "小蓝",
        Some("one"),
        "先看这两张",
        &[image(b"a"), missing, image(b"b")],
        None,
    )
    .unwrap();
    db.append_message(&conv.id, None, "assistant", "Bot", "中间文字")
        .unwrap();
    db.append_message_with_attachments(
        &conv.id,
        None,
        "user",
        "小蓝",
        Some("two"),
        "",
        &[image(b"c")],
        None,
    )
    .unwrap();
    db.append_message(&conv.id, None, "user", "小白", "保留尾句")
        .unwrap();
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE messages SET attachments_json = 'broken' WHERE sender_name = '小白'",
            [],
        )?;
        Ok(())
    })
    .unwrap();
    let mock = Arc::new(ScriptedDigestLlm::new(vec![]));
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), media.clone());
    let from = "2000-01-01T00:00:00Z";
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
    db.update_model_role(ModelRole::Chat, Some(&provider.id), Some("text"))
        .unwrap();
    coord.backfill_range(&conv.id, from, None).await.unwrap();
    assert_eq!(media.image_reads.load(Ordering::Relaxed), 0);
    let plain = &mock.prompt_list()[0];
    assert!(plain.contains("先看这两张 [图片] [图片] [图片]"));
    assert!(plain.contains("小白: 保留尾句 [图片]"));
    let target = ModelTargetDto {
        provider_id: provider.id.clone(),
        model: "vision".into(),
    };
    let policy = ModelRolePolicyDto {
        vision_model: Some(target),
        ..Default::default()
    };
    db.update_model_role_with_policy(ModelRole::Memory, None, None, Some(&policy))
        .unwrap();
    coord.backfill_range(&conv.id, from, None).await.unwrap();
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    db.update_model_role_with_policy(ModelRole::Memory, None, None, Some(&Default::default()))
        .unwrap();
    db.update_model_role(ModelRole::Chat, Some(&provider.id), Some("vision"))
        .unwrap();
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 1);
    wait_for_cursor_seq(&db, &conv.id, last_seq(&db, &conv.id)).await;
    let requests = mock.requests.lock().unwrap();
    assert_eq!(requests.len(), 3);
    for req in &requests[1..] {
        assert_eq!(req.role, ModelRole::Memory);
        let turns = &req.messages;
        assert_eq!(turns.len(), 5);
        assert!(
            turns[1]
                .content
                .contains("小蓝 (handle: one): 先看这两张 [附图1] [图片] [附图2]")
        );
        assert_eq!(turns[1].images.len(), 2);
        assert_eq!(turns[1].images[0].data_base64, "YQ==");
        assert_eq!(turns[1].images[1].data_base64, "Yg==");
        assert!(turns[2].content.contains("Bot: 中间文字"));
        assert!(turns[3].content.contains("小蓝 (handle: two):"));
        assert!(turns[3].content.contains("[附图3]"));
        assert_eq!(turns[3].images[0].data_base64, "Yw==");
        assert!(turns[4].content.contains("保留尾句 [图片]"));
    }
    let _ = std::fs::remove_dir_all(media.dir());
}

#[tokio::test(start_paused = true)]
async fn gateway_retry_policy_only_cools_down_and_merges_real_triggers() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = seed_messages(&db, 1, "retry");
    let policy = crate::types::ModelRolePolicyDto {
        retry_count: 1,
        ..Default::default()
    };
    db.update_model_role_with_policy(ModelRole::Memory, None, None, Some(&policy))
        .unwrap();
    let mock = Arc::new(ScriptedDigestLlm::new(vec![
        DigestReply::Fail("backfill".into()),
        DigestReply::Fail("exhausted".into()),
        DigestReply::Fail("exhausted".into()),
        DigestReply::Text(empty_digest()),
    ]));
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    assert!(
        coord
            .backfill_range(&conv.id, "2000-01-01T00:00:00Z", None)
            .await
            .is_err()
    );
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    tokio::time::sleep(Duration::from_secs(3600)).await;
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 2);
    assert_eq!(cursor_seq(&db, &conv.id), 0);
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
    assert_eq!(mock.call_count(), 4);
    assert_eq!(cursor_seq(&db, &conv.id), 1);
}

#[tokio::test]
async fn backfill_range_only_digests_selected_conversation_and_time_window() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv_a = digest_group(&db, "补提炼A");
    let conv_b = db.create_web_conversation(Some("补提炼B")).unwrap();
    db.append_message(&conv_a.id, None, "user", "你", "a-before")
        .unwrap();
    db.append_message(&conv_a.id, None, "user", "你", "a-in-1")
        .unwrap();
    db.append_message(&conv_a.id, None, "user", "你", "a-in-2")
        .unwrap();
    db.append_message(&conv_a.id, None, "user", "你", "a-after")
        .unwrap();
    db.append_message(&conv_b.id, None, "user", "你", "b-in")
        .unwrap();
    let rows_a = db.list_messages_for_digest(&conv_a.id, 0, 10).unwrap();
    db.with_conn(|conn| {
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T09:00:00+00:00' WHERE seq = ?1",
            params![rows_a[0].seq],
        )?;
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T10:00:00+00:00' WHERE seq = ?1",
            params![rows_a[1].seq],
        )?;
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T11:00:00+00:00' WHERE seq = ?1",
            params![rows_a[2].seq],
        )?;
        conn.execute(
            "UPDATE messages SET created_at = '2026-12-18T12:00:00+00:00' WHERE seq = ?1",
            params![rows_a[3].seq],
        )?;
        Ok(())
    })
    .unwrap();

    let mock = Arc::new(ScriptedDigestLlm::new(vec![
        DigestReply::Text(payload_json("补提炼人物", "2026-12-18 补提炼事件")),
        DigestReply::Text(payload_json("补提炼人物", "2026-12-18 补提炼事件")),
    ]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());

    let response = coord
        .backfill_range(
            &conv_a.id,
            "2026-12-18T17:30:00+08:00",
            Some("2026-12-18T19:30:00+08:00"),
        )
        .await
        .unwrap();
    // Window 17:30..19:30 +08:00 == 09:30..11:30 UTC picks only a-in-1 (10:00) and a-in-2 (11:00).
    assert_eq!(response.messages_scanned, 2);
    assert_eq!(response.batches, 1);
    assert_eq!(response.model_calls, 1);
    assert_eq!(response.people_updated, 1);
    assert_eq!(response.lore_updated, 1);
    assert_eq!(response.episodes_updated, 1);
    let prompts = mock.prompt_list();
    assert_eq!(prompts.len(), 1);
    assert!(prompts[0].contains("你: a-in-1"));
    assert!(prompts[0].contains("你: a-in-2"));
    assert!(!prompts[0].contains("a-before"));
    assert!(!prompts[0].contains("a-after"));
    assert!(!prompts[0].contains("b-in"));

    // Production cursors of both conversations are untouched by backfill.
    assert_eq!(cursor_seq(&db, &conv_a.id), 0);
    assert_eq!(cursor_seq(&db, &conv_b.id), 0);
    let people = db.list_people().unwrap();
    assert_eq!(people.len(), 1);
    assert_eq!(db.list_person_memories(&people[0].id).unwrap().len(), 1);
    assert_eq!(
        db.list_person_memories(&people[0].id).unwrap()[0]
            .conversation_id
            .as_deref(),
        Some(conv_a.id.as_str())
    );
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);

    // Re-running the same window is idempotent (dedupe/upsert) and still leaves cursors alone.
    let response2 = coord
        .backfill_range(
            &conv_a.id,
            "2026-12-18T17:30:00+08:00",
            Some("2026-12-18T19:30:00+08:00"),
        )
        .await
        .unwrap();
    assert_eq!(response2.model_calls, 1);
    assert_eq!((response2.people_updated, response2.lore_updated), (0, 0));
    assert_eq!(db.list_people().unwrap().len(), 1);
    let person_id = db.list_people().unwrap()[0].id.clone();
    assert_eq!(db.list_person_memories(&person_id).unwrap().len(), 1);
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
    assert_eq!(cursor_seq(&db, &conv_a.id), 0);
}

#[tokio::test]
async fn backfill_range_validates_input_and_handles_empty_window() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 1, "m-");
    let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());

    assert!(matches!(
        coord
            .backfill_range(&conv.id, "not-a-time", None)
            .await
            .unwrap_err(),
        AppError::BadRequest(_)
    ));
    assert!(matches!(
        coord
            .backfill_range(&conv.id, "2026-12-18T00:00:00+08:00", Some("not-a-time"))
            .await
            .unwrap_err(),
        AppError::BadRequest(_)
    ));
    assert!(matches!(
        coord
            .backfill_range(
                &conv.id,
                "2026-12-18T12:00:00+08:00",
                Some("2026-12-18T10:00:00+08:00")
            )
            .await
            .unwrap_err(),
        AppError::BadRequest(_)
    ));
    assert!(matches!(
        coord
            .backfill_range("conv-missing", "2026-12-18T00:00:00+08:00", None)
            .await
            .unwrap_err(),
        AppError::NotFound(_)
    ));

    let empty = coord
        .backfill_range(&conv.id, "2030-01-01T00:00:00+00:00", None)
        .await
        .unwrap();
    assert_eq!(empty.messages_scanned, 0);
    assert_eq!(empty.model_calls, 0);
    assert!(mock.prompt_list().is_empty());
    assert_eq!(cursor_seq(&db, &conv.id), 0);
}

async fn wait_for_cursor(db: &Db, conversation_id: &str, expected_cursor: i64) -> bool {
    for _ in 0..2500 {
        if cursor_seq(db, conversation_id) == expected_cursor {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(30)).await;
        tokio::task::yield_now().await;
    }
    false
}

fn assert_single_digest_records(db: &Db) {
    let people = db.list_people().unwrap();
    assert_eq!(people.len(), 1);
    assert_eq!(db.list_person_memories(&people[0].id).unwrap().len(), 1);
    assert_eq!(db.list_lore().unwrap().len(), 1);
    assert_eq!(db.list_episodes().unwrap().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn stale_delayed_retry_cannot_fire_after_manual_retry_failure() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = digest_group(&db, "旧延迟任务");
    db.append_message(&conv.id, None, "user", "你", "需要重试的消息")
        .unwrap();
    let mock = Arc::new(RetryTraceLlm::new(vec![
        DigestReply::Fail("首次自动失败".to_string()),
        DigestReply::Fail("手动立即尝试失败".to_string()),
        DigestReply::Text(payload_json("小李", "2026-12-18 重试成功")),
    ]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());
    coord.notify_user_message(&conv.id);

    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 0);

    // 5s into the first 30s backoff window: user triggers a manual immediate attempt.
    tokio::time::sleep(Duration::from_secs(5)).await;
    tokio::task::yield_now().await;
    assert_eq!(mock.call_count(), 1);
    let manual = coord.trigger_manual_all().unwrap();
    assert_eq!(manual.queued, 1);

    // Manual attempt fails immediately and arms a fresh retry generation.
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 2);
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());

    // Past the old retry A's deadline (t0+30s) but before the new retry B (t0+35s).
    tokio::time::sleep(Duration::from_secs(26)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        mock.call_count(),
        2,
        "stale delayed task A must not trigger a model call"
    );
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());

    // Retry B still runs at its own backoff deadline and succeeds once.
    let mut done = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        if cursor_seq(&db, &conv.id) == 1 {
            done = true;
            break;
        }
    }
    assert!(done, "new retry B did not run at its own backoff deadline");
    assert_eq!(mock.call_count(), 3, "A and B together must not add calls");
    assert_eq!(mock.max_active(), 1);
    assert_single_digest_records(&db);
    assert_eq!(cursor_seq(&db, &conv.id), 1);
}

async fn drain_digest_tasks() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

async fn retry_waits_for_backfill(cancel: bool) {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = seed_messages(&db, 1, "retry after backfill");
    let release = Arc::new(tokio::sync::Notify::new());
    let mock = Arc::new(RetryTraceLlm::new(vec![
        DigestReply::Fail("first failure".to_string()),
        DigestReply::Block(release.clone()),
        DigestReply::Fail("retry failure".to_string()),
        DigestReply::Text(payload_json("小李", "2026-12-18 重试成功")),
    ]));
    let coord = MemoryDigestCoordinator::new(db.clone(), mock.clone(), digest_media());
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    tokio::time::sleep(Duration::from_secs(5)).await;
    let backfill = tokio::spawn({
        let coord = coord.clone();
        let id = conv.id.clone();
        async move {
            coord
                .backfill_range(&id, "2000-01-01T00:00:00Z", None)
                .await
        }
    });
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 2);
    tokio::time::sleep(Duration::from_secs(35)).await;
    drain_digest_tasks().await;
    assert_eq!(
        mock.call_count(),
        2,
        "expired retry must not overlap backfill"
    );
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
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());

    tokio::time::sleep(Duration::from_secs(59)).await;
    drain_digest_tasks().await;
    assert_eq!(
        mock.call_count(),
        3,
        "retry failure must retain its failure streak"
    );
    tokio::time::sleep(Duration::from_secs(2)).await;
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 4);
    assert_eq!(mock.max_active(), 1);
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

/// Let every spawned background task run before asserting it did nothing.
async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    tokio::time::sleep(Duration::from_millis(60)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

async fn wait_for_cursor_seq(db: &Db, conversation_id: &str, expected: i64) {
    for _ in 0..500 {
        tokio::task::yield_now().await;
        if cursor_seq(db, conversation_id) == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "cursor for {conversation_id} stayed at {} instead of {expected}",
        cursor_seq(db, conversation_id)
    );
}

/// Save a chat policy for one external conversation. `enable_memory_digest` is the
/// per-conversation switch the digest triggers read.
fn set_chat_policy(
    db: &Db,
    external_id: &str,
    is_group: bool,
    title: &str,
    enable_memory_digest: bool,
    allow_cross_chat_memory: bool,
) {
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
        enable_memory_digest: Some(enable_memory_digest),
        allow_cross_chat_memory: Some(allow_cross_chat_memory),
    })
    .unwrap();
}

#[tokio::test]
async fn backfill_batches_follow_max_messages_per_digest() {
    for (total, batch, expected_batches) in [(30usize, 10i32, 3usize), (30, 50, 1), (25, 10, 3)] {
        let db = Db::open_in_memory().unwrap();
        configure_digest(&db, batch, 500);
        let conv = db.create_web_conversation(Some("补提炼批次")).unwrap();
        for i in 0..total {
            db.append_message(&conv.id, None, "user", "你", &format!("bf-{i}"))
                .unwrap();
        }
        let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
        let llm: Arc<dyn LlmGateway> = mock.clone();
        let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());

        let response = coord
            .backfill_range(&conv.id, "2000-01-01T00:00:00+00:00", None)
            .await
            .unwrap();
        assert_eq!(
            response.batches as usize, expected_batches,
            "total={total} batch={batch}"
        );
        assert_eq!(response.model_calls as usize, expected_batches);
        assert_eq!(mock.call_count(), expected_batches);
        assert_eq!(response.messages_scanned as usize, total);
        assert_eq!(
            mock.prompt_list().len(),
            expected_batches,
            "one prompt per backfill batch"
        );
        assert_eq!(
            cursor_seq(&db, &conv.id),
            0,
            "backfill must never move the production cursor"
        );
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
    db.append_message(&conv.id, None, "user", "你", "第一条")
        .unwrap();
    let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());

    // Manual trigger digests now, so `last_digest_at` is "just now".
    assert_eq!(coord.trigger_manual_all().unwrap().queued, 1);
    wait_for_cursor_seq(&db, &conv.id, 1).await;
    assert_eq!(mock.call_count(), 1);

    // A new message arrives inside the dedup window. The timer fires but is suppressed.
    db.append_message(&conv.id, None, "user", "你", "第二条")
        .unwrap();
    db.set_memory_digest_last_timer_at("2020-01-01T00:00:00+00:00")
        .unwrap();
    coord.run_timer_check();
    settle().await;
    assert_eq!(
        mock.call_count(),
        1,
        "timer dedup window must suppress the timer trigger"
    );
    assert_eq!(cursor_seq(&db, &conv.id), 1);

    // The message-count trigger ignores the timer window: it is not a timer trigger.
    cfg.message_trigger_count = 1;
    db.update_memory_digest_config(&cfg).unwrap();
    coord.notify_user_message(&conv.id);
    wait_for_cursor_seq(&db, &conv.id, 2).await;
    assert_eq!(mock.call_count(), 2);

    // With the window turned off the timer digests the next message normally.
    cfg.timer_dedup_hours = 0;
    db.update_memory_digest_config(&cfg).unwrap();
    db.append_message(&conv.id, None, "user", "你", "第三条")
        .unwrap();
    db.set_memory_digest_last_timer_at("2020-01-01T00:00:00+00:00")
        .unwrap();
    coord.run_timer_check();
    wait_for_cursor_seq(&db, &conv.id, 3).await;
    assert_eq!(mock.call_count(), 3);
}

#[tokio::test]
async fn enable_memory_digest_false_blocks_every_trigger_path() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let mut cfg = db.get_memory_digest_config().unwrap();
    cfg.timer_trigger_enabled = true;
    cfg.timer_interval_value = 1;
    cfg.timer_dedup_hours = 0;
    db.update_memory_digest_config(&cfg).unwrap();

    let conv = db
        .upsert_external_conversation_for_account(
            ChannelKind::Telegram,
            None,
            "chat-opt-out",
            "不总结的群",
            true,
            "小明",
        )
        .unwrap();
    set_chat_policy(&db, "chat-opt-out", true, "不总结的群", false, true);
    db.append_message(&conv.id, None, "user", "小明", "不想被记住的一句话")
        .unwrap();

    let mock = Arc::new(ScriptedDigestLlm::new(Vec::new()));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm.clone(), digest_media());

    // Message-count trigger, timer trigger and the manual trigger-for-all all stay quiet.
    coord.notify_user_message(&conv.id);
    db.set_memory_digest_last_timer_at("2020-01-01T00:00:00+00:00")
        .unwrap();
    coord.run_timer_check();
    assert_eq!(
        coord.trigger_manual_all().unwrap().queued,
        0,
        "a policy-opted-out conversation must not be queued by a manual trigger"
    );
    settle().await;
    assert_eq!(mock.call_count(), 0);
    assert_eq!(cursor_seq(&db, &conv.id), 0);

    // A run that was already queued (the retry and pending-retrigger paths) re-checks the
    // policy at the single choke point and stops before the model call.
    let counts = run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "timer")
        .await
        .unwrap();
    assert_eq!(counts, (0, 0, 0));
    assert_eq!(mock.call_count(), 0);
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());

    // Explicit backfill of that conversation is refused with a clear message.
    let err = coord
        .backfill_range(&conv.id, "2000-01-01T00:00:00+00:00", None)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::BadRequest(_)), "got {err:?}");
    assert_eq!(mock.call_count(), 0);

    // Turning the switch back on restores the same triggers.
    set_chat_policy(&db, "chat-opt-out", true, "不总结的群", true, true);
    coord.notify_user_message(&conv.id);
    wait_for_cursor_seq(&db, &conv.id, 1).await;
    assert_eq!(mock.call_count(), 1);
}

// ── P2-05: speaker identity pairing ──────────────────────────────────────────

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

#[test]
fn speakers_without_a_handle_never_inherit_the_previous_speakers_identity() {
    let speakers = DigestSpeakers::from_messages(&[
        group_message("阿强", Some("10001"), "我周末带璀璨宝石"),
        group_message("小美", None, "我带了桌游和热可可"),
    ]);
    assert_eq!(speakers.handles_for("阿强"), vec!["10001".to_string()]);
    assert!(
        speakers.handles_for("小美").is_empty(),
        "a display name must not borrow another speaker's handle"
    );
    assert_eq!(
        speakers.last_user_handle(),
        None,
        "the last user message carried no handle, so its identity is unknown"
    );
    assert_eq!(speakers.last_user_name(), Some("小美"));

    // The same batch applied to a payload attaches an identity only to the speaker who had one.
    let db = Db::open_in_memory().unwrap();
    let group = db
        .upsert_external_conversation_for_account(
            ChannelKind::Qq,
            Some("ch-qq"),
            "group:777",
            "桌游群",
            true,
            "阿强",
        )
        .unwrap();
    let payload = parse_digest_json(
        r#"{
          "people_updates": [
            { "name": "阿强", "nickname": null, "relationship": "群友", "summary": "爱带桌游", "traits": ["桌游"], "handle": "10001", "memories": [] },
            { "name": "小美", "nickname": null, "relationship": "群友", "summary": "爱做甜点", "traits": ["甜点"], "handle": null, "memories": [] }
          ],
          "lore_updates": [],
          "episode_updates": []
        }"#,
    )
    .unwrap();
    apply_digest_payload_with_speakers(
        &db,
        &group,
        &speakers,
        &MemoryDigestConfigDto::default(),
        payload,
    )
    .unwrap();

    let aqiang = db
        .find_person_by_identity(ChannelKind::Qq, "10001")
        .unwrap()
        .expect("阿强 keeps his own handle");
    assert_eq!(aqiang.name, "阿强");
    let xiaomei = db
        .list_people()
        .unwrap()
        .into_iter()
        .find(|p| p.name == "小美")
        .expect("小美 is still recorded");
    assert!(
        xiaomei.identities.is_empty(),
        "小美 must not be linked to 阿强's handle, got {:?}",
        xiaomei.identities
    );
    assert!(
        db.find_person_by_identity(ChannelKind::Qq, "10001")
            .unwrap()
            .is_some_and(|p| p.name == "阿强")
    );
}

#[test]
fn same_name_speakers_keep_separate_handles_and_an_ambiguous_name_stays_unlinked() {
    let speakers = DigestSpeakers::from_messages(&[
        group_message("小满", Some("10001"), "我接了插画的活"),
        group_message("小满", Some("10002"), "我这边也在画插画"),
    ]);
    assert_eq!(
        speakers.handles_for("小满"),
        vec!["10001".to_string(), "10002".to_string()],
        "both handles are recorded for the shared display name"
    );
    assert_eq!(speakers.last_user_handle(), Some("10002"));

    let db = Db::open_in_memory().unwrap();
    let group = db
        .upsert_external_conversation_for_account(
            ChannelKind::Qq,
            Some("ch-qq"),
            "group:888",
            "同名声聊群",
            true,
            "小满",
        )
        .unwrap();

    // No handle from the model and two candidates in the batch: no guess is made.
    let ambiguous = parse_digest_json(
        r#"{
          "people_updates": [
            { "name": "小满", "nickname": null, "relationship": "群友", "summary": "会画插画", "traits": ["插画"], "handle": null, "memories": [] }
          ],
          "lore_updates": [],
          "episode_updates": []
        }"#,
    )
    .unwrap();
    apply_digest_payload_with_speakers(
        &db,
        &group,
        &speakers,
        &MemoryDigestConfigDto::default(),
        ambiguous,
    )
    .unwrap();
    let lookup = |handle| {
        db.find_person_by_identity(ChannelKind::Qq, handle)
            .unwrap()
            .unwrap()
    };
    let first = lookup("10001");
    let second = lookup("10002");
    assert_ne!(first.id, second.id);
    assert_eq!(db.list_people().unwrap().len(), 2);
    for person in [&first, &second] {
        assert_eq!(person.identities.len(), 1);
        assert!(person.summary.is_empty() && person.traits.is_empty());
    }

    // When the model names the handle, the right person is picked.
    let explicit = parse_digest_json(
        r#"{
          "people_updates": [
            { "name": "小满", "nickname": null, "relationship": "群友", "summary": "会画插画", "traits": ["插画"], "handle": "10001", "memories": [] }
          ],
          "lore_updates": [],
          "episode_updates": []
        }"#,
    )
    .unwrap();
    apply_digest_payload_with_speakers(
        &db,
        &group,
        &speakers,
        &MemoryDigestConfigDto::default(),
        explicit,
    )
    .unwrap();
    assert_eq!(
        db.find_person_by_identity(ChannelKind::Qq, "10001")
            .unwrap()
            .expect("10001 was linked")
            .name,
        "小满"
    );
    assert_eq!(lookup("10001").id, first.id);
    assert_eq!(lookup("10001").summary, "会画插画");
    assert_eq!(lookup("10002").id, second.id);
    assert!(lookup("10002").summary.is_empty());
    assert_eq!(db.list_people().unwrap().len(), 2);
}

#[test]
fn the_same_display_name_on_two_channels_links_each_platform_identity_separately() {
    let db = Db::open_in_memory().unwrap();
    let person = db
        .create_person("阿强", None, "常驻群友", "爱带桌游", &["桌游".into()])
        .unwrap();
    db.link_person_identity(&person.id, ChannelKind::Qq, "10001", "阿强")
        .unwrap();

    // A display name alone is insufficient to join accounts across channels.
    let telegram_group = db
        .upsert_external_conversation_for_account(
            ChannelKind::Telegram,
            None,
            "group:-100999",
            "TG 桌游群",
            true,
            "阿强",
        )
        .unwrap();
    let speakers = DigestSpeakers::from_messages(&[group_message(
        "阿强",
        Some("@aqiang"),
        "我周末带璀璨宝石",
    )]);
    let payload = parse_digest_json(
        r#"{
          "people_updates": [
            { "name": "阿强", "nickname": null, "relationship": null, "summary": null, "traits": [], "handle": null, "memories": [] }
          ],
          "lore_updates": [],
          "episode_updates": []
        }"#,
    )
    .unwrap();
    apply_digest_payload_with_speakers(
        &db,
        &telegram_group,
        &speakers,
        &MemoryDigestConfigDto::default(),
        payload,
    )
    .unwrap();

    let tg_person = db
        .find_person_by_identity(ChannelKind::Telegram, "@aqiang")
        .unwrap()
        .expect("telegram handle linked");
    assert_ne!(tg_person.id, person.id);
    assert!(tg_person.summary.is_empty());
    assert_eq!(db.list_people().unwrap().len(), 2);
    // Once explicitly merged, both accounts must continue resolving to the same profile.
    db.merge_people(&person.id, &tg_person.id).unwrap();
    let changes = apply_digest_payload_with_speakers(
        &db,
        &telegram_group,
        &speakers,
        &MemoryDigestConfigDto::default(),
        DigestPayload::default(),
    )
    .unwrap();
    assert_eq!(changes, (0, 0, 0));
    let merged = db
        .find_person_by_identity(ChannelKind::Telegram, "@aqiang")
        .unwrap()
        .unwrap();
    assert_eq!(merged.id, person.id);
    assert_eq!(merged.summary, person.summary);
    let identities = db.get_person(&person.id).unwrap().unwrap().identities;
    assert_eq!(identities.len(), 2);
    assert!(
        identities
            .iter()
            .any(|i| i.channel == ChannelKind::Qq && i.handle == "10001")
    );
    assert!(
        identities
            .iter()
            .any(|i| i.channel == ChannelKind::Telegram && i.handle == "@aqiang")
    );
    assert_eq!(db.list_people().unwrap().len(), 1);
}

// ── P2-05: conversation deletion during an in-flight backfill ────────────────

#[tokio::test]
async fn digest_dedupes_against_manual_events_and_keeps_them() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    // Only a trusted account may associate this batch with the existing manual record.
    let conv = digest_group(&db, "人工去重");
    db.append_message_with_handle(&conv.id, None, "user", "小李", Some("manual-account"), "我又来手冲馆试豆了")
        .unwrap();
    let person = db
        .create_person("小李", None, "群友", "爱喝手冲", &["手冲".into()])
        .unwrap();
    db.link_person_identity(&person.id, conv.channel, "manual-account", "小李").unwrap();
    db.append_person_memory(
        &person.id,
        "2026-12-18",
        "2026-12-18 手冲馆试豆",
        Some("手动记录"),
        None,
    )
    .unwrap();

    // The digest reports the same event with different spacing plus one genuinely new event.
    let payload = r#"{
      "people_updates": [
        { "name": "小李", "nickname": null, "relationship": "群友", "summary": "爱喝手冲", "traits": ["手冲"], "handle": "manual-account",
          "memories": ["2026-12-18   手冲馆试豆", "2026-12-19 买了一只新滤杯"] }
      ],
      "lore_updates": [],
      "episode_updates": []
    }"#;
    let mock = Arc::new(ScriptedDigestLlm::new(vec![DigestReply::Text(
        payload.to_string(),
    )]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    run_conversation_digest(&db, &digest_media(), &llm, &conv.id, "manual")
        .await
        .unwrap();

    let events = db.list_person_memories(&person.id).unwrap();
    let texts: Vec<&str> = events.iter().map(|e| e.event_text.as_str()).collect();
    assert_eq!(
        texts,
        vec!["2026-12-18 手冲馆试豆", "2026-12-19 买了一只新滤杯"],
        "the manual event is kept once and only the new event is added"
    );
    assert_eq!(
        events[0].source_label.as_deref(),
        Some("手动记录"),
        "the digest must not rewrite the manual record it deduped against"
    );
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
    let payload = parse_digest_json(r#"{
        "people_updates":[{"name":"同名","summary":"只按名字不安全"},
                          {"name":"同名","handle":"outside-account","memories":["伪造事件"]}],
        "lore_updates":[],"episode_updates":[]
    }"#).unwrap();
    apply_digest_payload_with_speakers(&db, &conv, &unknown_only.speakers, &MemoryDigestConfigDto::default(), payload).unwrap();
    let new_person = db.find_person_by_identity(channel, "new-account").unwrap().unwrap();
    assert!(new_person.summary.is_empty(), "only the trusted basic profile is created");

    let known = group_message("同名", Some("local-account"), "我还带了露营炉");
    let verified = build_digest_prompt(&db, &digest_media(), &conv, &[known, unknown], true, None).unwrap();
    let prompt = &verified.request.messages[0].content;
    assert!(prompt.contains("本群档案；本会话账号：local-account"));
    assert!(prompt.contains("露营本群事件"));
    for forbidden in ["同名他人档案", "other-platform", "露营私下事件", "露营同名事件"] {
        assert!(!prompt.contains(forbidden), "unexpected {forbidden}: {prompt}");
    }
    let payload = parse_digest_json(r#"{
        "people_updates":[{"name":"同名","handle":"local-account","summary":"带露营炉","memories":["带了露营炉"]}],
        "lore_updates":[],"episode_updates":[]
    }"#).unwrap();
    apply_digest_payload_with_speakers(&db, &conv, &verified.speakers, &MemoryDigestConfigDto::default(), payload).unwrap();
    assert_eq!(db.get_person(&own.id).unwrap().unwrap().summary, "带露营炉");
    assert!(db.list_person_memories(&own.id).unwrap().iter().any(|event| event.event_text == "带了露营炉" && event.conversation_id.as_deref() == Some(conv.id.as_str())));
    assert!(db.get_person(&new_person.id).unwrap().unwrap().summary.is_empty());
    assert_eq!(db.get_person(&other.id).unwrap().unwrap().summary, "同名他人档案");
    assert_eq!(db.list_person_memories(&other.id).unwrap().len(), 1);
}

#[tokio::test]
async fn digest_prompt_applies_the_conversations_memory_scope() {
    let db = Db::open_in_memory().unwrap();
    let conv_a = db
        .upsert_external_conversation_for_account(
            ChannelKind::Telegram,
            None,
            "group:-2001",
            "周五下班喝一杯",
            true,
            "小满",
        )
        .unwrap();
    let conv_b = db
        .upsert_external_conversation_for_account(
            ChannelKind::Telegram,
            None,
            "group:-2002",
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
    db.append_message(&conv_a.id, None, "user", "小满", "昨天又战术猫车了")
        .unwrap();
    let rows = db.list_messages_for_digest(&conv_a.id, 0, 10).unwrap();

    // Default policy allows cross-chat memory, so the other group's lore is referenced.
    let open = build_digest_prompt(&db, &digest_media(), &conv_a, &rows, true, None).unwrap();
    assert!(
        open.request.messages[0].content.contains("群梗与默契"),
        "cross-chat memory is on by default"
    );

    // With cross-chat memory off, the digest of this group stays inside this group. The
    // recent message itself still mentions the phrase, so the check is on the memory block.
    set_chat_policy(&db, "group:-2001", true, "周五下班喝一杯", true, false);
    let scoped = build_digest_prompt(&db, &digest_media(), &conv_a, &rows, true, None).unwrap();
    assert!(
        !scoped.request.messages[0].content.contains("群梗与默契"),
        "another group's lore must not enter this group's digest prompt"
    );
    assert!(
        !scoped.request.messages[0]
            .content
            .contains("被怪物打回营地")
    );
}

#[tokio::test]
async fn backfill_of_a_conversation_deleted_mid_run_commits_nothing() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 500);
    let conv = seed_messages(&db, 2, "del-");
    let hook_db = db.clone();
    let hook_conv = conv.id.clone();
    let mock = Arc::new(ScriptedDigestLlm::with_hook(
        vec![DigestReply::Text(payload_json(
            "小张",
            "2026-12-18 删除中的事件",
        ))],
        Box::new(move |_| {
            hook_db
                .delete_conversations(std::slice::from_ref(&hook_conv), false)
                .unwrap();
        }),
    ));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());

    let response = coord
        .backfill_range(&conv.id, "2000-01-01T00:00:00+00:00", None)
        .await
        .unwrap();
    assert_eq!(response.model_calls, 1, "the model call did happen");
    assert_eq!(response.people_updated, 0);
    assert_eq!(response.lore_updated, 0);
    assert_eq!(response.episodes_updated, 0);
    assert!(db.get_conversation(&conv.id).unwrap().is_none());
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());
    let orphan_events: i64 = db
        .with_conn(|conn| {
            Ok(conn.query_row("SELECT COUNT(*) FROM person_memories", [], |r| r.get(0))?)
        })
        .unwrap();
    assert_eq!(
        orphan_events, 0,
        "no person event may outlive the conversation"
    );
}

#[tokio::test(start_paused = true)]
async fn repeated_manual_triggers_merge_and_stale_retry_cannot_fire() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = digest_group(&db, "重复手动");
    db.append_message(&conv.id, None, "user", "你", "重复手动触发")
        .unwrap();
    let mock = Arc::new(RetryTraceLlm::new(vec![
        DigestReply::Fail("首次自动失败".to_string()),
        DigestReply::Fail("手动尝试失败".to_string()),
        DigestReply::Text(payload_json("小李", "2026-12-18 最终成功")),
    ]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    tokio::time::sleep(Duration::from_secs(5)).await;
    // Repeated manual clicks while the immediate manual run is already in flight.
    let first_manual = coord.trigger_manual_all().unwrap();
    assert_eq!(first_manual.queued, 1);
    let second_manual = coord.trigger_manual_all().unwrap();
    assert_eq!(
        second_manual.queued, 0,
        "second trigger must merge into the in-flight digest"
    );

    // The single manual attempt fails; its pending retrigger flag is cleared and a new backoff arms.
    drain_digest_tasks().await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mock.call_count(), 2);
    assert_eq!(mock.max_active(), 1);
    assert_eq!(cursor_seq(&db, &conv.id), 0);
    assert!(db.list_people().unwrap().is_empty());

    // Old backoff A deadline passes (t0+30s) before new retry B (t0+35s).
    tokio::time::sleep(Duration::from_secs(26)).await;
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mock.call_count(), 2);
    assert_eq!(cursor_seq(&db, &conv.id), 0);

    let mut done = false;
    for _ in 0..80 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        if cursor_seq(&db, &conv.id) == 1 {
            done = true;
            break;
        }
    }
    assert!(
        done,
        "new retry B did not run after repeated manual triggers"
    );
    assert_eq!(mock.call_count(), 3);
    assert_eq!(mock.max_active(), 1);
    assert_single_digest_records(&db);
    assert_eq!(cursor_seq(&db, &conv.id), 1);
}

#[tokio::test(start_paused = true)]
async fn delayed_retry_after_conversation_deletion_exits_cleanly() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = db.create_web_conversation(Some("删除会话")).unwrap();
    db.append_message(&conv.id, None, "user", "你", "随后会话会被删除")
        .unwrap();
    let mock = Arc::new(RetryTraceLlm::new(vec![DigestReply::Fail(
        "首次失败".to_string(),
    )]));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());
    coord.notify_user_message(&conv.id);
    drain_digest_tasks().await;
    assert_eq!(mock.call_count(), 1);

    db.delete_conversations(std::slice::from_ref(&conv.id), false)
        .unwrap();
    assert!(db.get_conversation(&conv.id).unwrap().is_none());

    // Advance well past the delayed retry deadline.
    tokio::time::sleep(Duration::from_secs(90)).await;
    for _ in 0..40 {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        mock.call_count(),
        1,
        "deleted conversation must not call the model"
    );
    assert_eq!(mock.max_active(), 1);
    assert!(db.list_people().unwrap().is_empty());
    assert!(db.list_lore().unwrap().is_empty());
    assert!(db.list_episodes().unwrap().is_empty());
}

#[tokio::test(start_paused = true)]
async fn repeated_failures_grow_backoff_to_cap_without_busy_loop() {
    let db = Db::open_in_memory().unwrap();
    configure_digest(&db, 50, 1);
    let conv = digest_group(&db, "连续失败");
    db.append_message(&conv.id, None, "user", "你", "连续失败后成功")
        .unwrap();
    let mut replies: Vec<DigestReply> = (0..8)
        .map(|i| DigestReply::Fail(format!("连续失败 {}", i + 1)))
        .collect();
    replies.push(DigestReply::Text(payload_json(
        "小李",
        "2026-12-18 多次重试后成功",
    )));
    let mock = Arc::new(RetryTraceLlm::new(replies));
    let llm: Arc<dyn LlmGateway> = mock.clone();
    let coord = MemoryDigestCoordinator::new(db.clone(), llm, digest_media());
    coord.notify_user_message(&conv.id);

    let settled = wait_for_cursor(&db, &conv.id, 1).await;
    assert!(settled, "repeated failures never reached the final success");
    assert_eq!(mock.call_count(), 9, "8 failures + 1 success, no busy loop");
    assert_eq!(mock.max_active(), 1);

    let intervals = mock.call_intervals();
    assert_eq!(intervals.len(), 8);
    let expected = [30.0_f64, 60.0, 120.0, 240.0, 480.0, 900.0, 900.0, 900.0];
    for (index, expected_secs) in expected.iter().enumerate() {
        let actual = intervals[index].as_secs_f64();
        assert!(
            actual >= *expected_secs,
            "retry {} fired before its backoff: {actual}s < {expected_secs}s",
            index + 1
        );
        assert!(
            actual <= *expected_secs + 2.0,
            "retry {} fired long after its backoff: {actual}s vs {expected_secs}s",
            index + 1
        );
    }

    // Nothing else fires even after a very long idle period; old generations cannot revive.
    tokio::time::sleep(Duration::from_secs(10_000)).await;
    for _ in 0..40 {
        tokio::task::yield_now().await;
    }
    assert_eq!(mock.call_count(), 9);
    assert_eq!(mock.max_active(), 1);
    assert_single_digest_records(&db);
    assert_eq!(cursor_seq(&db, &conv.id), 1);
}
