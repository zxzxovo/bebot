use super::*;
use crate::core::llm::test_support::{MockResponse, MockServer};
use crate::core::llm::{LlmGateway, TurnImage};
use crate::types::{ModelConfigDto, ProviderProtocol};
use serde_json::{Value, json};

fn reply(text: &str) -> MockResponse {
    MockResponse::json(
        &json!({"choices":[{"message":{"role":"assistant","content":text},"finish_reason":"stop"}]}),
    )
}

fn request(role: ModelRole) -> LlmRequest {
    LlmRequest {
        role,
        system_prompt: "main-instruction".into(),
        messages: vec![ChatTurn::text("user", "private-context")],
        tools: vec![],
    }
}

fn picture(role: ModelRole) -> LlmRequest {
    let mut req = request(role);
    req.messages[0].images.push(TurnImage {
        mime_type: "image/png".into(),
        data_base64: "QUJD".into(),
    });
    req
}

fn gateway(
    server: &MockServer,
    role: ModelRole,
    chain: &[&str],
    retries: u32,
    describe: bool,
) -> HttpLlmGateway {
    let db = Db::open_in_memory().unwrap();
    let p = server.provider(ProviderProtocol::OpenaiCompletions);
    let models: Vec<_> = ["a", "b", "vision", "image-one", "image-two"]
        .into_iter()
        .map(|name| {
            let mut cfg = ModelConfigDto::conservative_gpt56_sol(name, "test");
            if name != "vision" {
                cfg.input_modalities = vec![InputModality::Text];
            }
            cfg
        })
        .collect();
    let provider = db
        .create_provider("fixture", p.protocol, &p.base_url, &p.api_key, &models)
        .unwrap();
    let target = |id: &str| ModelTargetDto {
        provider_id: provider.id.clone(),
        model: id.to_string(),
    };
    let policy = ModelRolePolicyDto {
        retry_count: retries,
        retry_delay_ms: 0,
        fallbacks: chain.iter().skip(1).map(|name| target(name)).collect(),
        vision_model: describe.then(|| target("vision")),
        ..Default::default()
    };
    db.update_model_role_with_policy(role, Some(&provider.id), Some(chain[0]), Some(&policy))
        .unwrap();
    HttpLlmGateway::new(db)
}

async fn order(server: &MockServer) -> Vec<String> {
    server
        .request_bodies()
        .await
        .iter()
        .map(|s| {
            serde_json::from_str::<Value>(s).unwrap()["model"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[tokio::test]
async fn every_model_once_before_repeating_and_no_extra_attempts() {
    let server = MockServer::start(vec![MockResponse::text(503, "busy")]).await;
    let gw = gateway(&server, ModelRole::Chat, &["a", "b", "vision"], 1, false);
    assert!(gw.chat_complete(request(ModelRole::Chat)).await.is_err());
    assert_eq!(
        order(&server).await,
        ["a", "b", "vision", "a", "b", "vision"]
    );
}

#[tokio::test]
async fn memory_text_reuses_caption_without_sharing_chat_with_helper() {
    let server = MockServer::start(vec![
        reply("1. 蓝色水杯"),
        MockResponse::text(429, "limit"),
        reply("完成"),
    ])
    .await;
    let gw = gateway(&server, ModelRole::Memory, &["a", "b"], 0, true);
    assert_eq!(
        gw.chat_complete(picture(ModelRole::Memory)).await.unwrap(),
        "完成"
    );
    assert_eq!(order(&server).await, ["vision", "a", "b"]);
    let bodies = server.request_bodies().await;
    assert!(!bodies[0].contains("private-context") && !bodies[0].contains("main-instruction"));
    assert!(bodies[0].contains("QUJD"));
    for b in &bodies[1..] {
        assert!(b.contains("蓝色水杯") && b.contains("private-context") && !b.contains("QUJD"));
    }
}

#[tokio::test]
async fn native_vision_bypasses_helper_and_caption_failure_is_nonfatal() {
    let server = MockServer::start(vec![
        reply(""),
        MockResponse::text(500, "oops"),
        reply("完成"),
    ])
    .await;
    let gw = gateway(&server, ModelRole::Chat, &["vision", "a"], 0, true);
    assert_eq!(
        gw.chat_complete(picture(ModelRole::Chat)).await.unwrap(),
        "完成"
    );
    assert_eq!(order(&server).await, ["vision", "vision", "a"]);
    let bodies = server.request_bodies().await;
    assert!(bodies[0].contains("private-context") && bodies[0].contains("QUJD"));
    assert!(!bodies[1].contains("private-context"));
    assert!(bodies[2].contains("private-context") && !bodies[2].contains("QUJD"));
}

#[tokio::test]
async fn stream_switches_only_before_first_output_and_restores_original_image() {
    let server = MockServer::start(vec![
        MockResponse::sse(&["data: {bad}\n\n"]),
        MockResponse::sse(&[
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n",
            "data: {bad}\n\n",
        ]),
    ])
    .await;
    let gw = gateway(&server, ModelRole::Chat, &["a", "vision"], 2, false);
    let mut stream = gw.chat_stream(picture(ModelRole::Chat)).await.unwrap();
    assert!(
        matches!(stream.next().await, Some(Ok(LlmStreamEvent::TextDelta(text))) if text == "hello")
    );
    assert!(matches!(stream.next().await, Some(Err(_))));
    assert!(stream.next().await.is_none());
    assert_eq!(order(&server).await, ["a", "vision"]);
    let bodies = server.request_bodies().await;
    assert!(!bodies[0].contains("QUJD") && bodies[1].contains("QUJD"));
}

#[tokio::test]
async fn image_generation_respects_order_and_stops_at_success() {
    let server = MockServer::start(vec![
        MockResponse::text(502, "busy"),
        MockResponse::json(&json!({"data":[{"b64_json":"QUJD"}]})),
    ])
    .await;
    let gw = gateway(
        &server,
        ModelRole::Image,
        &["image-one", "image-two"],
        2,
        false,
    );
    assert_eq!(gw.generate_image("test", None).await.unwrap().bytes, b"ABC");
    assert_eq!(order(&server).await, ["image-one", "image-two"]);
}

#[tokio::test]
async fn image_tool_cannot_multiply_the_role_attempt_budget() {
    use crate::core::media::MediaStore;
    use crate::core::tool::{Tool, ToolConfig, ToolContext, ToolInvocationSource};
    use crate::tools::image::GenerateImageTool;
    use crate::types::ChannelKind;

    let server = MockServer::start(vec![MockResponse::text(503, "busy")]).await;
    let gateway = gateway(
        &server,
        ModelRole::Image,
        &["image-one", "image-two"],
        1,
        false,
    );
    let tool = GenerateImageTool::new(
        std::sync::Arc::new(gateway),
        MediaStore::new(std::path::PathBuf::new()),
    );
    let ctx = ToolContext {
        conversation_id: "test".into(),
        conversation_title: "test".into(),
        channel: ChannelKind::Web,
        is_group: false,
        speaker_name: "user".into(),
        speaker_handle: None,
        invocation_source: ToolInvocationSource::Chat,
    };
    let result = tool
        .execute(
            &ctx,
            &ToolConfig::from_value(&json!({"retries": 3})),
            json!({"prompt": "fixture", "retries": 5}),
        )
        .await;
    assert!(matches!(result, Err(AppError::Upstream(_))));
    assert_eq!(
        order(&server).await,
        ["image-one", "image-two", "image-one", "image-two"]
    );
}

#[tokio::test(start_paused = true)]
async fn deadline_includes_backoff_and_cuts_off_in_flight_attempt() {
    let server = MockServer::start(vec![]).await;
    let gw = gateway(&server, ModelRole::Chat, &["a", "b"], 2, false);
    let mut route = Route::load(&gw.db, ModelRole::Chat).unwrap();
    route.policy.total_timeout_secs = 6;
    route.policy.attempt_timeout_secs = 2;
    route.policy.retry_delay_ms = 1000;
    let mut calls = Vec::new();
    let start = Instant::now();
    let result = route
        .run(|_, name, _| {
            calls.push(name);
            std::future::pending::<AppResult<()>>()
        })
        .await;
    assert!(result.unwrap_err().to_string().contains("总时限"));
    assert_eq!(calls, ["a", "b", "a"]);
    assert_eq!(start.elapsed(), Duration::from_secs(6));
}
