use super::tests::{sample_policy, sample_soul};
use super::*;
use crate::core::llm::test_support::{MockResponse, MockServer};
use crate::db::Db;
use crate::llm::HttpLlmGateway;
use crate::types::{
    ChannelKind, ModelConfigDto, ModelRole, ModelRolePolicyDto, ModelTargetDto, ProviderProtocol,
    ReasoningEffort,
};
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize)]
struct QqCase {
    id: String,
    content: String,
    history: Vec<String>,
    expect_reply: bool,
    mentioned_or_replied: bool,
    mode: ChatReplyMode,
}

#[derive(Default)]
struct Count {
    matches: usize,
    total: usize,
}

impl Count {
    fn record(&mut self, hit: bool) {
        self.total += 1;
        self.matches += usize::from(hit);
    }

    fn print(&self, metric: &str) {
        if self.total == 0 {
            println!("{metric}: 0/0 (N/A)");
        } else {
            let rate = 100.0 * self.matches as f64 / self.total as f64;
            println!("{metric}: {}/{} ({rate:.1}%)", self.matches, self.total);
        }
    }
}

#[derive(Default)]
struct QqMetrics {
    direct_response: Count,
    muted_compliance: Count,
    proactive_false_positive: Count,
    proactive_recall: Count,
    candidates: usize,
    yes: usize,
    no: usize,
    errors: usize,
    timeouts: usize,
    rule_mode: usize,
    fail_open: usize,
    max_gate_time: Duration,
}

async fn replay_qq(llm: Option<&dyn LlmGateway>) -> QqMetrics {
    let label = if llm.is_some() {
        "real-model smoke"
    } else {
        "offline rules only (not model quality)"
    };
    let raw = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/eval/chat_policy_qq_smoke.json"
    ))
    .expect("eval/chat_policy_qq_smoke.json must exist");
    let cases: Vec<QqCase> =
        serde_json::from_str(&raw).expect("invalid eval/chat_policy_qq_smoke.json");
    assert!(!cases.is_empty(), "QQ smoke set is empty");
    for case in &cases {
        assert!(
            matches!(case.mode, ChatReplyMode::Smart | ChatReplyMode::Muted),
            "unsupported mode in case {}",
            case.id
        );
    }

    let soul = sample_soul(None, None);
    let mut metrics = QqMetrics::default();
    println!(
        "QQ chat policy: {label}, {} cases, gate budget {} ms",
        cases.len(),
        SMART_GATE_TIMEOUT.as_millis()
    );
    for case in cases {
        let mut policy = sample_policy(case.mode, 120, i32::MAX, None, None);
        policy.channel = ChannelKind::Qq;
        let mut decision = evaluate_chat_reply(&ChatReplyInput {
            is_group: true,
            mentioned_or_replied: case.mentioned_or_replied,
            content: &case.content,
            bot_name: &soul.bot_name,
            policy: Some(&policy),
            soul: &soul,
            group_lore_phrases: &[],
            seconds_since_last_reply: None,
            arrival_after_delivery: None,
            assistant_replies_today: 0,
            current_local_time: NaiveTime::from_hms_opt(12, 0, 0).unwrap(),
        });
        if let ChatReplyDecision::SmartCandidate(reason) = decision {
            metrics.candidates += 1;
            let outcome = if let Some(llm) = llm {
                let start = Instant::now();
                let outcome = run_smart_gate(llm, &soul.bot_name, &case.content, async {
                    Ok(case.history)
                })
                .await;
                metrics.max_gate_time = metrics.max_gate_time.max(start.elapsed());
                outcome
            } else {
                SmartGateOutcome::RuleMode
            };
            match outcome {
                SmartGateOutcome::Yes => metrics.yes += 1,
                SmartGateOutcome::No => metrics.no += 1,
                SmartGateOutcome::Error => metrics.errors += 1,
                SmartGateOutcome::Timeout => metrics.timeouts += 1,
                SmartGateOutcome::RuleMode => metrics.rule_mode += 1,
            }
            decision = outcome.decision(reason);
            if matches!(outcome, SmartGateOutcome::Error | SmartGateOutcome::Timeout)
                && matches!(decision, ChatReplyDecision::Reply(_))
            {
                metrics.fail_open += 1;
            }
        }
        let reply = matches!(decision, ChatReplyDecision::Reply(_));
        match (case.mode, case.mentioned_or_replied, case.expect_reply) {
            (ChatReplyMode::Muted, _, _) => metrics.muted_compliance.record(!reply),
            (_, true, _) => metrics.direct_response.record(reply),
            (_, false, true) => metrics.proactive_recall.record(reply),
            (_, false, false) => metrics.proactive_false_positive.record(reply),
        }
        if reply != case.expect_reply {
            println!(
                "mismatch {}: expected_reply={} decision={decision:?}",
                case.id, case.expect_reply
            );
        }
    }
    metrics
        .direct_response
        .print("explicit mention/reply response (non-muted)");
    metrics.muted_compliance.print("muted compliance");
    metrics
        .proactive_false_positive
        .print("proactive false positives");
    metrics.proactive_recall.print("proactive recall");
    println!(
        "Smart candidates: {}; model decisions: yes={} no={}; gate errors={} timeouts={}; rules-only={}; proactive replies after gate failure={}",
        metrics.candidates,
        metrics.yes,
        metrics.no,
        metrics.errors,
        metrics.timeouts,
        metrics.rule_mode,
        metrics.fail_open,
    );
    if llm.is_some() && metrics.candidates > 0 {
        println!(
            "max observed gate wall time: {:.1} ms",
            metrics.max_gate_time.as_secs_f64() * 1000.0
        );
    }
    metrics
}

#[tokio::test]
async fn chat_policy_qq_smoke_offline() {
    let metrics = replay_qq(None).await;
    assert_eq!(
        metrics.direct_response.matches,
        metrics.direct_response.total
    );
    assert_eq!(
        metrics.muted_compliance.matches,
        metrics.muted_compliance.total
    );
}

#[tokio::test]
#[ignore = "requires explicit BEBOT_POLICY_EVAL_BASE_URL and BEBOT_POLICY_EVAL_MODEL"]
async fn chat_policy_qq_smoke_real_model() {
    let base_url = required_env("BEBOT_POLICY_EVAL_BASE_URL");
    let url = reqwest::Url::parse(&base_url).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.host().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    });
    assert!(
        url.is_some(),
        "BEBOT_POLICY_EVAL_BASE_URL must be an HTTP(S) API base without credentials, query or fragment"
    );
    let model = required_env("BEBOT_POLICY_EVAL_MODEL");
    let key = std::env::var("BEBOT_POLICY_EVAL_API_KEY").unwrap_or_default();
    let db = Db::open_in_memory().unwrap();
    db.update_model_role(ModelRole::Chat, None, None).unwrap();
    let provider = db
        .create_provider(
            "policy-eval",
            ProviderProtocol::OpenaiCompletions,
            &base_url,
            &key,
            &[lightweight_model(&model)],
        )
        .expect("could not create isolated eval provider");
    db.update_model_role(ModelRole::Memory, Some(&provider.id), Some(&model))
        .unwrap();
    let metrics = replay_qq(Some(&HttpLlmGateway::new(db))).await;

    assert!(
        metrics.yes + metrics.no > 0,
        "no valid real-model gate decisions; quality was not measured"
    );
    assert_eq!(
        metrics.rule_mode, 0,
        "real-model eval must not use rule fallback"
    );
    assert_eq!(
        metrics.fail_open, 0,
        "a gate failure allowed a proactive reply"
    );
    assert!(
        [
            metrics.direct_response.total,
            metrics.muted_compliance.total,
            metrics.proactive_false_positive.total,
            metrics.proactive_recall.total,
        ]
        .into_iter()
        .all(|n| n > 0),
        "insufficient sample coverage to assess all quality thresholds"
    );
    assert_eq!(
        metrics.direct_response.matches,
        metrics.direct_response.total
    );
    assert_eq!(
        metrics.muted_compliance.matches,
        metrics.muted_compliance.total
    );
    assert!(
        metrics.proactive_false_positive.matches * 10 <= metrics.proactive_false_positive.total,
        "proactive false-positive rate exceeds 10%"
    );
    assert!(
        metrics.proactive_recall.matches * 4 >= metrics.proactive_recall.total * 3,
        "proactive recall is below 75%"
    );
}

fn required_env(name: &str) -> String {
    std::env::var(name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| panic!("set {name} explicitly"))
}

fn lightweight_model(id: &str) -> ModelConfigDto {
    let mut config = ModelConfigDto::conservative_gpt56_sol(id, "policy-eval");
    config.default_reasoning_effort = ReasoningEffort::None;
    config.max_output_tokens = Some(32);
    config
}

fn openai_reply(content: &str) -> MockResponse {
    MockResponse::json(&json!({
        "choices": [{"finish_reason": "stop", "message": {"content": content}}]
    }))
}

fn mock_gateway(server: &MockServer) -> (Db, String, HttpLlmGateway) {
    let db = Db::open_in_memory().unwrap();
    let mock = server.provider(ProviderProtocol::OpenaiCompletions);
    let provider = db
        .create_provider(
            "mock",
            mock.protocol,
            &mock.base_url,
            &mock.api_key,
            &[
                lightweight_model("chat-main"),
                lightweight_model("memory-light"),
            ],
        )
        .unwrap();
    (db.clone(), provider.id, HttpLlmGateway::new(db))
}

#[tokio::test]
async fn smart_gate_uses_only_independent_memory_and_fails_closed() {
    let server = MockServer::start(vec![
        openai_reply(" YES\n"),
        openai_reply("no"),
        openai_reply("yes, definitely"),
        MockResponse::text(503, "mock upstream failure"),
        MockResponse::json(&json!({"choices": [{
            "finish_reason": "tool_calls", "message": {"content": "yes", "tool_calls": [
                {"id": "tool-1", "function": {"name": "ignored", "arguments": "{}"}}
            ]}
        }]})),
    ])
    .await;
    let (db, provider, gateway) = mock_gateway(&server);
    let policy = ModelRolePolicyDto {
        fallbacks: vec![ModelTargetDto {
            provider_id: provider.clone(),
            model: "chat-main".into(),
        }],
        retry_count: 1,
        ..Default::default()
    };
    let history: Vec<_> = (0..8)
        .map(|i| format!("message-{i}{}", "字".repeat(500)))
        .collect();
    let current = "问".repeat(500);
    let run = || run_smart_gate(&gateway, "BeBot", &current, async { Ok(history.clone()) });
    assert_eq!(run().await, SmartGateOutcome::RuleMode);
    db.update_model_role(ModelRole::Memory, Some(&provider), Some("chat-main"))
        .unwrap();
    assert_eq!(run().await, SmartGateOutcome::RuleMode);
    assert!(server.request_bodies().await.is_empty());

    db.update_model_role_with_policy(
        ModelRole::Memory,
        Some(&provider),
        Some("memory-light"),
        Some(&policy),
    )
    .unwrap();
    for expected in [
        SmartGateOutcome::Yes,
        SmartGateOutcome::No,
        SmartGateOutcome::Error,
        SmartGateOutcome::Error,
        SmartGateOutcome::Error,
    ] {
        let outcome = run().await;
        assert_eq!(outcome, expected);
        assert_eq!(
            matches!(outcome.decision("candidate"), ChatReplyDecision::Reply(_)),
            expected == SmartGateOutcome::Yes
        );
    }
    let requests = server.request_bodies().await;
    assert_eq!(
        requests.len(),
        5,
        "one request per candidate, no retries or fallback"
    );
    for raw in requests {
        let request: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(request["model"], "memory-light");
        assert!(request.get("tools").is_none());
        let context: Value =
            serde_json::from_str(request["messages"][1]["content"].as_str().unwrap()).unwrap();
        let history = context["history"].as_array().unwrap();
        assert_eq!(history.len(), 5);
        for (i, entry) in history.iter().enumerate() {
            let entry = entry.as_str().unwrap();
            assert!(entry.starts_with(&format!("message-{}", i + 3)));
            assert_eq!(entry.chars().count(), 300);
        }
        assert_eq!(
            context["current_message"].as_str().unwrap().chars().count(),
            300
        );
    }
}

#[tokio::test(start_paused = true)]
async fn smart_gate_times_out_closed_at_four_seconds() {
    let server = MockServer::start(vec![openai_reply("yes").keep_open()]).await;
    let (db, provider, gateway) = mock_gateway(&server);
    db.update_model_role(ModelRole::Memory, Some(&provider), Some("memory-light"))
        .unwrap();

    let start = Instant::now();
    let gate = run_smart_gate(&gateway, "BeBot", "能解释一下吗？", async {
        Ok(vec![])
    });
    tokio::pin!(gate);
    tokio::select! {
        outcome = &mut gate => panic!("gate completed before the mock request arrived: {outcome:?}"),
        () = async {
            while server.request_bodies().await.is_empty() {
                tokio::task::yield_now().await;
            }
        } => {}
    }
    tokio::time::advance(Duration::from_millis(3999)).await;
    assert!(futures_util::poll!(&mut gate).is_pending());
    tokio::time::advance(Duration::from_millis(1)).await;
    let outcome = gate.await;
    assert_eq!(start.elapsed(), Duration::from_secs(4));
    assert_eq!(outcome, SmartGateOutcome::Timeout);
    assert!(matches!(
        outcome.decision("candidate"),
        ChatReplyDecision::Skip(_)
    ));
    assert_eq!(server.request_bodies().await.len(), 1);
}
