use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use chrono::{DateTime, Utc};
use tokio::sync::Semaphore;
use tokio::task::JoinHandle;

use crate::channels::ChannelManager;
use crate::core::Brain;
use crate::core::channel::OutboundMessage;
use crate::db::Db;
use crate::db::soul::{RoutineRecord, RoutineRunResult};
use crate::error::AppResult;
use crate::types::{ChannelKind, ChatMessageDto, DeliveryStatus};

/// How often the scheduler looks for due routines.
const SCHEDULER_TICK: Duration = Duration::from_secs(15);
/// How many routine runs may be in flight at once.
const MAX_CONCURRENT_RUNS: usize = 4;
/// An expired claim is reconciled as unknown delivery, never retried for the same period.
/// Once reconciled, a late write-back loses the compare-and-swap just as after a crash.
const CLAIM_LEASE_SECONDS: i64 = 900;

/// Why a routine is being executed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoutineTrigger {
    /// Formal scheduled execution, claimed from the due list. Only this advances the plan.
    Scheduled,
    /// Manual trial run ("立即试跑"). Sends for real to the target conversation, but owns no
    /// plan period: `enabled`, `next_run_at`, `last_run_at`, `last_status` and `last_error`
    /// stay exactly as they were.
    Manual,
}

/// Start the lightweight background routine scheduler (checks due routines every 15s).
///
/// Any claim still in the DB at startup belongs to a run a dead process was executing, so it
/// is reconciled first as unknown delivery and never resent.
pub fn spawn_scheduler(db: Db, brain: Brain, channels: ChannelManager) {
    reconcile_interrupted_runs(&db);
    let runner = RoutineRunner::new(MAX_CONCURRENT_RUNS);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(SCHEDULER_TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            interval.tick().await;
            runner.start_due(&db, &brain, &channels, Utc::now()).await;
        }
    });
}

/// Record that a killed process left a routine run in flight: the delivery result is unknown
/// and is not repeated automatically. See `Db::recover_stale_routine_claims`.
fn reconcile_interrupted_runs(db: &Db) {
    match db.recover_stale_routine_claims(Utc::now()) {
        Ok(list) => {
            for routine in list {
                tracing::warn!(
                    routine_id = %routine.id,
                    last_run_at = ?routine.last_run_at,
                    "recovered an interrupted routine run: delivery unknown, not resent"
                );
            }
        }
        Err(err) => tracing::warn!(error = %err, "failed to reconcile interrupted routine runs"),
    }
}

/// Runs admitted routines off the scheduler tick with bounded concurrency.
///
/// Capacity is reserved before claiming. A claim is the execution boundary, not a durable
/// queue entry: its task starts without waiting for a permit. Overflow stays unclaimed in the
/// due list until a later tick. `in_flight` also excludes a run whose lease expired locally.
#[derive(Clone)]
pub struct RoutineRunner {
    in_flight: Arc<Mutex<HashSet<String>>>,
    permits: Arc<Semaphore>,
}

impl RoutineRunner {
    pub fn new(max_concurrency: usize) -> Self {
        let max = max_concurrency.max(1);
        Self {
            in_flight: Arc::new(Mutex::new(HashSet::new())),
            permits: Arc::new(Semaphore::new(max)),
        }
    }

    /// Reserve available capacity, claim at most that many due routines and start them now.
    /// Remaining routines keep their due times, so later ticks serve the oldest waiting ones
    /// first. Handles may be dropped without cancelling the admitted tasks.
    pub async fn start_due(
        &self,
        db: &Db,
        brain: &Brain,
        channels: &ChannelManager,
        now_utc: DateTime<Utc>,
    ) -> Vec<JoinHandle<()>> {
        let mut permits = Vec::new();
        while let Ok(permit) = self.permits.clone().try_acquire_owned() {
            permits.push(permit);
        }
        if permits.is_empty() {
            return Vec::new();
        }
        let running: Vec<String> = match self.in_flight.lock() {
            Ok(set) => set.iter().cloned().collect(),
            Err(_) => return Vec::new(),
        };
        let claimed = match db.claim_due_routines(
            now_utc, chrono::Duration::seconds(CLAIM_LEASE_SECONDS), &running, permits.len(),
        ) {
            Ok(list) => list,
            Err(err) => {
                tracing::warn!(error = %err, "failed to claim due routines");
                return Vec::new();
            }
        };

        let mut handles = Vec::with_capacity(claimed.len());
        for (routine, permit) in claimed.into_iter().zip(permits) {
            if let Ok(mut set) = self.in_flight.lock() {
                set.insert(routine.id.clone());
            }
            let guard = InFlightGuard { in_flight: self.in_flight.clone(), routine_id: routine.id.clone() };
            let (db, brain, channels) = (db.clone(), brain.clone(), channels.clone());
            // No await between admission and spawn, and no permit wait in the task.
            handles.push(tokio::spawn(async move {
                let (_guard, _permit) = (guard, permit);
                if execute_and_deliver_routine(&db, &brain, &channels, &routine, RoutineTrigger::Scheduled)
                    .await
                    .is_err()
                {
                    tracing::warn!(routine_id = %routine.id, "routine execution failed");
                }
            }));
        }
        handles
    }
}

/// Removes a routine from the in-flight set when its task ends, a panic included.
struct InFlightGuard {
    in_flight: Arc<Mutex<HashSet<String>>>,
    routine_id: String,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = self.in_flight.lock() {
            set.remove(&self.routine_id);
        }
    }
}

/// Execute a routine once: generate, persist the message, deliver it to an external channel
/// when the conversation is not a web one, and — for a formal run only — write the result back
/// to the routine row.
///
/// A scheduled run must come from `Db::claim_due_routines`; its claim token and version make
/// the write-back a compare-and-swap, so a routine disabled, edited or deleted while the run
/// was in flight keeps its newer state and the stale completion is dropped. The message that
/// was already produced is returned either way, carrying its real delivery result.
pub async fn execute_and_deliver_routine(
    db: &Db,
    brain: &Brain,
    channels: &ChannelManager,
    routine: &RoutineRecord,
    trigger: RoutineTrigger,
) -> AppResult<ChatMessageDto> {
    let now = Utc::now();
    if trigger == RoutineTrigger::Scheduled
        && !db.routine_claim_is_current(routine, now, chrono::Duration::seconds(CLAIM_LEASE_SECONDS))?
    {
        return Err(crate::error::AppError::BadRequest("定时任务领取已失效，未开始执行".to_string()));
    }
    // A delayed scheduler still owns its original local calendar day. A manual run
    // previews yesterday relative to now, never relative to the next scheduled date.
    let generate = async {
        let anchor = match trigger {
            RoutineTrigger::Manual => now,
            RoutineTrigger::Scheduled => routine.next_run_at.as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok()).map(|d| d.to_utc())
                .ok_or_else(|| crate::error::AppError::BadRequest("无法确定定时任务的计划日期".into()))?,
        };
        brain.run_routine(routine, anchor).await
    };
    // Stop slow generations before the 15-minute claim expires; reserve time for delivery.
    let elapsed = routine.claimed_at.as_deref().and_then(|s| DateTime::parse_from_rfc3339(s).ok())
        .filter(|_| trigger == RoutineTrigger::Scheduled).map_or(0, |d| (now - d.to_utc()).num_seconds().max(0));
    let budget = Duration::from_secs((CLAIM_LEASE_SECONDS - 90 - elapsed).max(0) as u64);
    let generated = tokio::time::timeout(budget, generate).await.unwrap_or_else(|_| {
        Err(crate::error::AppError::Upstream("定时任务生成超时，未发送；请缩小历史范围或稍后试跑".into()))
    });
    let (mut msg, media_paths) = match generated {
        Ok(produced) => produced,
        Err(err) => {
            record_run_result(db, routine, trigger, now, RoutineRunResult::Error, Some(&err.to_string()));
            return Err(err);
        }
    };

    let (result, detail) = deliver_routine_message(db, channels, routine, &mut msg, media_paths).await;
    record_run_result(db, routine, trigger, now, result, detail.as_deref());

    tracing::info!(
        routine_id = %routine.id, conversation_id = %routine.conversation_id,
        trigger = ?trigger, result = result.as_str(), "routine executed"
    );
    Ok(msg)
}

/// Deliver the routine's message to its target conversation and record the real result.
///
/// Returns the run result for the routine row together with the note to store with it. A web
/// conversation publishes nothing externally, so it records no delivery status and counts as
/// delivered. For an external conversation the attempt's outcome lands on the message row
/// first, so a later failure to write the routine row can never lose it.
async fn deliver_routine_message(
    db: &Db,
    channels: &ChannelManager,
    routine: &RoutineRecord,
    msg: &mut ChatMessageDto,
    media_paths: Vec<String>,
) -> (RoutineRunResult, Option<String>) {
    let Ok(Some(conv)) = db.get_conversation(&routine.conversation_id) else {
        return (RoutineRunResult::Ok, None);
    };
    if conv.channel == ChannelKind::Web {
        return (RoutineRunResult::Ok, None);
    }
    let Some(external_chat_id) = conv.external_id.clone() else {
        return (RoutineRunResult::Ok, None);
    };

    let mentions = crate::core::resolve_conversation_mentions(db, &conv, None)
        .map(|resolved| crate::core::extract_matched_mentions(&msg.content, &resolved.outbound_candidates))
        .unwrap_or_default();

    let outcome = channels
        .send_external(
            conv.channel,
            conv.channel_account_id.as_deref(),
            OutboundMessage {
                external_chat_id,
                reply_to_message_id: None,
                content: msg.content.clone(),
                media_paths,
                mentions,
            },
        )
        .await;

    if let Err(err) = db.set_message_delivery_status(
        &msg.id, outcome.status, outcome.platform_message_id.as_deref(), outcome.detail.as_deref(),
    ) {
        tracing::warn!(message_id = %msg.id, error = %err, "failed to record routine message delivery status");
    }
    msg.delivery_status = Some(outcome.status);

    let reason = outcome.detail.clone().unwrap_or_else(|| outcome.error_text());
    if outcome.is_failed() {
        return (RoutineRunResult::Error, Some(format!("已生成消息但渠道推送失败：{reason}")));
    }
    match outcome.status {
        DeliveryStatus::Sent => (RoutineRunResult::Ok, None),
        DeliveryStatus::Partial => (RoutineRunResult::Error, Some(format!("渠道部分送达，消息不完整：{reason}"))),
        _ => (RoutineRunResult::Unknown, Some(format!("渠道送达结果未知，未自动重发：{reason}"))),
    }
}

/// Apply the run outcome to the routine row when this run owns a plan period.
///
/// A manual trial run owns none, so it records nothing: neither a success nor a failure can
/// consume a one-shot routine, move `next_run_at`, or overwrite the last formal result.
fn record_run_result(
    db: &Db,
    routine: &RoutineRecord,
    trigger: RoutineTrigger,
    now: DateTime<Utc>,
    result: RoutineRunResult,
    detail: Option<&str>,
) {
    if trigger != RoutineTrigger::Scheduled {
        return;
    }
    match db.complete_routine_run(routine, now, result, detail) {
        Ok(true) => {}
        Ok(false) => tracing::warn!(
            routine_id = %routine.id,
            result = result.as_str(),
            "stale routine completion rejected: the routine was disabled, edited or deleted while this run was in flight"
        ),
        Err(err) => tracing::warn!(
            routine_id = %routine.id,
            error = %err,
            "failed to write back routine run result"
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::{LlmGateway, LlmRequest, LlmTurnOutput};
    use crate::core::media::MediaStore;
    use crate::db::ConversationRecord;
    use crate::db::soul::compute_next_run_at;
    use crate::error::AppError;
    use crate::types::{RoutineScheduleKind, UpsertRoutineRequest};
    use async_trait::async_trait;
    use chrono::Duration as ChronoDuration;
    use tokio::sync::Barrier;

    const REPLY_TEXT: &str = "定时消息已生成";

    /// Answers every routine prompt with a fixed line, optionally blocking a matching prompt on `gate`.
    struct GatedLlm {
        slow_needle: Option<String>,
        gate: Option<Arc<Barrier>>,
        entered: Option<Arc<Semaphore>>,
    }

    impl GatedLlm {
        fn fast() -> Arc<dyn LlmGateway> {
            Arc::new(Self { slow_needle: None, gate: None, entered: None })
        }

        fn gated(needle: &str, gate: Arc<Barrier>, entered: Option<Arc<Semaphore>>) -> Arc<dyn LlmGateway> {
            Arc::new(Self { slow_needle: Some(needle.to_string()), gate: Some(gate), entered })
        }
    }

    #[async_trait]
    impl LlmGateway for GatedLlm {
        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> { Ok("{}".to_string()) }
        async fn chat_complete_turn(&self, req: LlmRequest) -> AppResult<LlmTurnOutput> {
            if let Some(needle) = self.slow_needle.as_deref()
                && req.messages.iter().any(|m| m.content.contains(needle))
                && let Some(gate) = &self.gate
            {
                if let Some(entered) = &self.entered {
                    entered.add_permits(1);
                }
                gate.wait().await;
            }
            Ok(LlmTurnOutput { text: REPLY_TEXT.to_string(), tool_calls: Vec::new() })
        }
    }

    struct FailingLlm;

    #[async_trait]
    impl LlmGateway for FailingLlm {
        async fn chat_complete(&self, _req: LlmRequest) -> AppResult<String> { Ok("{}".to_string()) }
        async fn chat_complete_turn(&self, _req: LlmRequest) -> AppResult<LlmTurnOutput> {
            Err(AppError::Upstream("模型不可用".to_string()))
        }
    }

    fn test_stack(db: &Db, llm: Arc<dyn LlmGateway>, tag: &str) -> (Brain, ChannelManager) {
        let media = MediaStore::new(std::env::temp_dir().join(format!(
            "bebot-routine-{tag}-{}",
            uuid::Uuid::new_v4().simple()
        )));
        let tools = crate::tools::build_default_registry(db.clone(), llm.clone(), media.clone());
        let brain = Brain::new(db.clone(), llm, tools, media);
        let channels = ChannelManager::new(db.clone(), brain.clone());
        (brain, channels)
    }

    fn routine_request(
        conversation_id: &str,
        kind: RoutineScheduleKind,
        spec: &str,
        prompt: &str,
    ) -> UpsertRoutineRequest {
        UpsertRoutineRequest {
            name: "提醒".to_string(),
            conversation_id: conversation_id.to_string(),
            schedule_kind: kind,
            schedule_spec: spec.to_string(),
            prompt: prompt.to_string(),
            history_yesterday: false, history_sources: Vec::new(),
            enabled: Some(true),
        }
    }

    fn seed_web_routine(
        db: &Db,
        title: &str,
        kind: RoutineScheduleKind,
        spec: &str,
        prompt: &str,
    ) -> (ConversationRecord, RoutineRecord) {
        let conv = db.create_web_conversation(Some(title)).unwrap();
        let routine = db.create_routine(&routine_request(&conv.id, kind, spec, prompt)).unwrap();
        (conv, routine)
    }

    fn assert_plan_unchanged(after: &RoutineRecord, before: &RoutineRecord, ctx: &str) {
        assert_eq!(after.enabled, before.enabled, "{ctx}: enabled");
        assert_eq!(after.next_run_at, before.next_run_at, "{ctx}: next_run_at");
        assert_eq!(after.last_run_at, before.last_run_at, "{ctx}: last_run_at");
        assert_eq!(after.last_status, before.last_status, "{ctx}: last_status");
        assert_eq!(after.last_error, before.last_error, "{ctx}: last_error");
        assert_eq!(after.run_version, before.run_version, "{ctx}: run_version");
    }

    async fn wait_entered(sem: &Semaphore) {
        tokio::time::timeout(Duration::from_secs(10), sem.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
    }

    fn temp_db_path(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("bebot-{tag}-{}.db", uuid::Uuid::new_v4().simple()))
    }

    // ── P1-11: a manual trial run consumes no plan period ────────────────────

    #[tokio::test]
    async fn manual_trial_leaves_the_formal_plan_untouched_for_every_schedule_kind() {
        let cases = [
            (RoutineScheduleKind::Once, "+30m"),
            (RoutineScheduleKind::Daily, "09:00"),
            (RoutineScheduleKind::Weekly, "MON,WED@18:30"),
            (RoutineScheduleKind::Interval, "30"),
        ];
        for (kind, spec) in cases {
            let db = Db::open_in_memory().unwrap();
            let (conv, routine) = seed_web_routine(&db, "试跑", kind, spec, "提醒我喝水");
            let (brain, channels) = test_stack(&db, GatedLlm::fast(), "manual");

            let msg = execute_and_deliver_routine(&db, &brain, &channels, &routine, RoutineTrigger::Manual)
                .await
                .unwrap();
            assert!(msg.content.contains(REPLY_TEXT), "{kind:?}: {}", msg.content);
            assert!(msg.delivery_status.is_none(), "{kind:?}: a web conversation tracks no delivery status");
            assert_eq!(db.list_messages(&conv.id, 10).unwrap().len(), 1, "{kind:?}: the trial really produced the message");

            let after = db.get_routine(&routine.id).unwrap().unwrap();
            assert_plan_unchanged(&after, &routine, &format!("{kind:?}"));
            assert!(after.claim_token.is_none(), "{kind:?}: the trial owns no claim");
        }
    }

    #[tokio::test]
    async fn a_one_shot_routine_still_fires_at_its_original_time_after_a_trial() {
        let db = Db::open_in_memory().unwrap();
        let (_conv, routine) = seed_web_routine(&db, "一次性", RoutineScheduleKind::Once, "+30m", "提醒我喝水");
        let (brain, channels) = test_stack(&db, GatedLlm::fast(), "once");

        execute_and_deliver_routine(&db, &brain, &channels, &routine, RoutineTrigger::Manual)
            .await
            .unwrap();

        let due_at = Utc::now() + ChronoDuration::minutes(31);
        let claimed = db
            .claim_due_routines(due_at, ChronoDuration::minutes(15), &[], MAX_CONCURRENT_RUNS)
            .unwrap();
        assert_eq!(claimed.len(), 1, "the trial did not consume the one-shot plan");
        assert_eq!(claimed[0].next_run_at, routine.next_run_at);
        assert!(db.complete_routine_run(&claimed[0], due_at, RoutineRunResult::Ok, None).unwrap());
        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert!(!after.enabled && after.next_run_at.is_none() && after.last_status == "ok");
    }

    #[tokio::test]
    async fn a_failed_trial_leaves_the_formal_plan_untouched() {
        let db = Db::open_in_memory().unwrap();
        let (conv, routine) = seed_web_routine(&db, "试跑失败", RoutineScheduleKind::Daily, "09:00", "提醒我喝水");
        let (brain, channels) = test_stack(&db, Arc::new(FailingLlm), "manual-fail");

        let failed = execute_and_deliver_routine(&db, &brain, &channels, &routine, RoutineTrigger::Manual).await;
        assert!(failed.is_err(), "the trial reports the generation failure");

        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_plan_unchanged(&after, &routine, "failed-trial");
        assert!(db.list_messages(&conv.id, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_trial_during_an_active_claim_leaves_the_plan_alone() {
        let db = Db::open_in_memory().unwrap();
        let (_conv, routine) = seed_web_routine(&db, "试跑与正式并发", RoutineScheduleKind::Interval, "30", "提醒我喝水");
        let (brain, channels) = test_stack(&db, GatedLlm::fast(), "trial-vs-claim");

        let due = Utc::now() + ChronoDuration::minutes(31);
        let claimed = db
            .claim_due_routines(due, ChronoDuration::minutes(15), &[], MAX_CONCURRENT_RUNS)
            .unwrap();
        assert_eq!(claimed.len(), 1);

        // Worst case: the trial is handed the claimed snapshot itself.
        let msg = execute_and_deliver_routine(&db, &brain, &channels, &claimed[0], RoutineTrigger::Manual)
            .await
            .unwrap();
        assert!(msg.delivery_status.is_none());

        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(after.next_run_at, claimed[0].next_run_at);
        assert_eq!(after.last_status, "idle");
        assert_eq!(after.claim_token, claimed[0].claim_token);
        assert_eq!(after.run_version, claimed[0].run_version);

        assert!(db.complete_routine_run(&claimed[0], due, RoutineRunResult::Ok, None).unwrap());
        let done = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(done.last_status, "ok");
        assert!(done.next_run_at.as_deref().unwrap() > claimed[0].next_run_at.as_deref().unwrap());
    }

    // ── P1-12: bounded concurrency and no double advance ─────────────────────

    #[tokio::test]
    async fn a_slow_routine_does_not_block_a_fast_one() {
        let db = Db::open_in_memory().unwrap();
        let (slow_conv, slow) = seed_web_routine(&db, "慢任务", RoutineScheduleKind::Interval, "1", "慢任务：写一份长报告");
        let (fast_conv, fast) = seed_web_routine(&db, "快任务", RoutineScheduleKind::Interval, "1", "快任务：提醒喝水");

        let gate = Arc::new(Barrier::new(2));
        let (brain, channels) = test_stack(&db, GatedLlm::gated("慢任务", gate.clone(), None), "concurrency");

        let due = Utc::now() + ChronoDuration::minutes(2);
        let handles = RoutineRunner::new(MAX_CONCURRENT_RUNS)
            .start_due(&db, &brain, &channels, due)
            .await;
        assert_eq!(handles.len(), 2, "both due routines were claimed in one tick");

        // While the slow routine is still blocked on the gate, the fast one finishes.
        let fast_done = tokio::time::timeout(Duration::from_secs(10), async {
            while db.list_messages(&fast_conv.id, 10).unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        assert!(fast_done.is_ok(), "the fast routine finishes while the slow one is blocked");
        assert!(db.list_messages(&slow_conv.id, 10).unwrap().is_empty(), "the slow routine has not produced anything yet");

        let _ = tokio::time::timeout(Duration::from_secs(10), gate.wait()).await;
        for handle in handles {
            tokio::time::timeout(Duration::from_secs(10), handle)
                .await
                .expect("routine task finishes")
                .unwrap();
        }
        for id in [&slow.id, &fast.id] {
            let row = db.get_routine(id).unwrap().unwrap();
            assert_eq!(row.last_status, "ok");
            assert!(row.claim_token.is_none());
        }
    }

    #[tokio::test]
    async fn due_once_routines_beyond_capacity_survive_recovery_and_eventually_run() {
        let db = Db::open_in_memory().unwrap();
        let routines: Vec<_> = (0..3)
            .map(|i| seed_web_routine(&db, &format!("容量 {i}"), RoutineScheduleKind::Once, "+15m", "阻塞任务").1)
            .collect();
        let gate = Arc::new(Barrier::new(2));
        let entered = Arc::new(Semaphore::new(0));
        let (brain, channels) = test_stack(&db, GatedLlm::gated("阻塞任务", gate, Some(entered.clone())), "once-capacity");
        let runner = RoutineRunner::new(1);
        let due = Utc::now() + ChronoDuration::minutes(16);
        let handles = runner.start_due(&db, &brain, &channels, due).await;
        assert_eq!(handles.len(), 1, "only a run with capacity may own a period");
        assert!(runner.start_due(&db, &brain, &channels, due).await.is_empty());
        wait_entered(&entered).await;

        let recovered = db.recover_stale_routine_claims(due).unwrap();
        assert_eq!(recovered.len(), 1, "only the admitted attempt is unknown");
        let interrupted = recovered[0].id.clone();
        for routine in &routines {
            let row = db.get_routine(&routine.id).unwrap().unwrap();
            if row.id == interrupted {
                assert!(!row.enabled && row.last_status == "unknown");
            } else {
                assert!(row.enabled, "a waiting once was never attempted");
                assert_eq!(row.next_run_at, routine.next_run_at);
                assert_eq!(row.last_status, "idle");
                assert!(row.last_run_at.is_none() && row.claim_token.is_none());
            }
        }
        // Abort the blocked attempt, as process shutdown would do.
        for handle in handles {
            handle.abort();
            let _ = handle.await;
        }
        let (brain, channels) = test_stack(&db, GatedLlm::fast(), "once-drain");
        for _ in 0..2 {
            let handles = runner.start_due(&db, &brain, &channels, due).await;
            assert_eq!(handles.len(), 1, "the next waiting routine gets capacity");
            for handle in handles {
                handle.await.unwrap();
            }
        }
        assert!(runner.start_due(&db, &brain, &channels, due).await.is_empty());
        for routine in routines {
            let row = db.get_routine(&routine.id).unwrap().unwrap();
            assert!(!row.enabled && row.claim_token.is_none());
            assert_eq!(db.list_messages(&row.conversation_id, 10).unwrap().len(), usize::from(row.id != interrupted));
            assert_eq!(row.last_status, if row.id == interrupted { "unknown" } else { "ok" });
        }
    }

    #[tokio::test]
    async fn scheduled_snapshots_invalidated_before_start_produce_no_message() {
        for edit in [false, true] {
            let db = Db::open_in_memory().unwrap();
            let (conv, routine) = seed_web_routine(&db, "启动前变更", RoutineScheduleKind::Once, "+15m", "旧任务");
            let due = Utc::now() + ChronoDuration::minutes(16);
            let (brain, channels) = test_stack(&db, GatedLlm::fast(), "invalidated-start");
            let handles = RoutineRunner::new(1).start_due(&db, &brain, &channels, due).await;
            assert_eq!(handles.len(), 1);
            // This current-thread runtime cannot poll the spawned task until we yield below.
            let current = if edit {
                db.update_routine(&routine.id, &routine_request(&conv.id, RoutineScheduleKind::Interval, "120", "新任务")).unwrap()
            } else {
                db.toggle_routine(&routine.id, false).unwrap()
            };
            for handle in handles {
                handle.await.unwrap();
            }
            assert!(db.list_messages(&conv.id, 10).unwrap().is_empty());
            let after = db.get_routine(&routine.id).unwrap().unwrap();
            assert_plan_unchanged(&after, &current, "invalidated-before-start");
            assert_eq!(after.last_status, "idle");
        }
    }

    #[tokio::test]
    async fn an_already_started_run_keeps_its_message_but_cannot_overwrite_a_new_plan() {
        for edit in [false, true] {
            let db = Db::open_in_memory().unwrap();
            let (conv, routine) = seed_web_routine(&db, "执行中变更", RoutineScheduleKind::Once, "+15m", "阻塞任务");
            let entered = Arc::new(Semaphore::new(0));
            let gate = Arc::new(Barrier::new(2));
            let (brain, channels) = test_stack(&db, GatedLlm::gated("阻塞任务", gate.clone(), Some(entered.clone())), "invalidated-running");
            let due = Utc::now() + ChronoDuration::minutes(16);
            let handles = RoutineRunner::new(1).start_due(&db, &brain, &channels, due).await;
            assert_eq!(handles.len(), 1);
            wait_entered(&entered).await;
            let current = if edit {
                db.update_routine(&routine.id, &routine_request(&conv.id, RoutineScheduleKind::Interval, "120", "新任务")).unwrap()
            } else {
                db.toggle_routine(&routine.id, false).unwrap()
            };
            gate.wait().await;
            for handle in handles {
                handle.await.unwrap();
            }
            assert_eq!(db.list_messages(&conv.id, 10).unwrap().len(), 1, "effects of an already started attempt stay real");
            let after = db.get_routine(&routine.id).unwrap().unwrap();
            assert_plan_unchanged(&after, &current, "invalidated-running");
            assert_eq!(after.schedule_spec, current.schedule_spec);
            assert_eq!(after.prompt, current.prompt);
            assert!(after.claim_token.is_none());
        }
    }

    #[tokio::test]
    async fn two_concurrent_scheduler_ticks_advance_a_routine_once() {
        let path = temp_db_path("routine-ticks");
        let setup = Db::open(&path).unwrap();
        let (conv, routine) = seed_web_routine(&setup, "双调度", RoutineScheduleKind::Interval, "30", "提醒我喝水");
        let due = Utc::now() + ChronoDuration::minutes(31);

        // Two scheduler instances, as two processes would run them.
        let (db_a, db_b) = (Db::open(&path).unwrap(), Db::open(&path).unwrap());
        let llm = GatedLlm::fast();
        let (brain_a, channels_a) = test_stack(&db_a, llm.clone(), "tick-a");
        let (brain_b, channels_b) = test_stack(&db_b, llm, "tick-b");
        let (runner_a, runner_b) = (RoutineRunner::new(MAX_CONCURRENT_RUNS), RoutineRunner::new(MAX_CONCURRENT_RUNS));

        let started = Utc::now();
        let (handles_a, handles_b) = tokio::join!(
            runner_a.start_due(&db_a, &brain_a, &channels_a, due),
            runner_b.start_due(&db_b, &brain_b, &channels_b, due),
        );
        for handle in handles_a.into_iter().chain(handles_b) {
            handle.await.unwrap();
        }

        assert_eq!(setup.list_messages(&conv.id, 10).unwrap().len(), 1, "the formal period is served exactly once");
        let after = setup.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(after.last_status, "ok");
        assert_eq!(after.run_version, 2, "one winning claim and one completion");
        let earliest = compute_next_run_at(RoutineScheduleKind::Interval, "30", started + ChronoDuration::seconds(1)).unwrap().unwrap();
        let latest = compute_next_run_at(RoutineScheduleKind::Interval, "30", Utc::now() + ChronoDuration::seconds(1)).unwrap().unwrap();
        let next = after.next_run_at.expect("a recurring routine keeps a next run");
        assert!(next >= earliest && next <= latest, "exactly one period was advanced: {next} not in [{earliest}, {latest}]");

        drop((channels_a, channels_b, brain_a, brain_b, db_a, db_b, setup));
        for suffix in ["", "-wal", "-shm"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", path.display()));
        }
    }

    // ── P1-08: the routine side records the real delivery result ─────────────

    #[tokio::test]
    async fn a_routine_to_an_external_conversation_records_a_failed_delivery() {
        let db = Db::open_in_memory().unwrap();
        let conv = db
            .upsert_external_conversation(ChannelKind::Qq, "private:88888", "阿明", false, "阿明")
            .unwrap();
        let routine = db
            .create_routine(&routine_request(&conv.id, RoutineScheduleKind::Interval, "30", "提醒我喝水"))
            .unwrap();
        let (brain, channels) = test_stack(&db, GatedLlm::fast(), "external");
        let due = Utc::now() + ChronoDuration::minutes(31);
        let claimed = db
            .claim_due_routines(due, ChronoDuration::minutes(15), &[], MAX_CONCURRENT_RUNS)
            .unwrap();
        assert_eq!(claimed.len(), 1);

        let msg = execute_and_deliver_routine(&db, &brain, &channels, &claimed[0], RoutineTrigger::Scheduled)
            .await
            .unwrap();
        assert_eq!(msg.delivery_status, Some(DeliveryStatus::Failed));

        let stored = db.list_messages(&conv.id, 10).unwrap();
        assert_eq!(stored.len(), 1, "the message is kept, never deleted");
        assert_eq!(stored[0].delivery_status, Some(DeliveryStatus::Failed));

        let after = db.get_routine(&routine.id).unwrap().unwrap();
        assert_eq!(after.last_status, "error");
        assert!(after.last_error.as_deref().unwrap_or_default().contains("渠道推送失败"), "{:?}", after.last_error);
    }
}
