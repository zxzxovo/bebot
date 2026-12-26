mod anthropic;
mod gemini;
pub mod models_dev;
mod openai;
mod openai_responses;
mod routing;
use routing::{PreparedTurns, Route, commit_stream};
#[cfg(test)]
mod stream_regressions;

use std::time::Duration;

use async_trait::async_trait;
use reqwest::Client;

use crate::core::llm::{
    ChatTurn, GeneratedImage, LlmGateway, LlmRequest, LlmStream, LlmTurnOutput,
};
use crate::db::{Db, ProviderRecord};
use crate::error::{AppError, AppResult};
use crate::types::{ModelRole, ProviderProtocol};

#[derive(Clone)]
pub struct HttpLlmGateway {
    db: Db,
    client: Client,
}

/// `{base_url}{path}` with any trailing slash on the base URL removed. The OpenAI-protocol
/// adapters share one URL shape; Anthropic and Gemini normalize their base URL their own way.
fn endpoint(base_url: &str, path: &str) -> String {
    format!("{}{}", base_url.trim_end_matches('/'), path)
}

/// Apply protocol-specific authentication headers to an outgoing HTTP request.
pub(crate) fn apply_auth(
    builder: reqwest::RequestBuilder,
    protocol: ProviderProtocol,
    api_key: &str,
) -> reqwest::RequestBuilder {
    let key = api_key.trim();
    if key.is_empty() && protocol != ProviderProtocol::Anthropic {
        return builder;
    }
    match protocol {
        ProviderProtocol::Anthropic => builder
            .header("x-api-key", key)
            .header("anthropic-version", "2023-06-01"),
        ProviderProtocol::Gemini => builder.header("x-goog-api-key", key),
        ProviderProtocol::OpenaiCompletions | ProviderProtocol::OpenaiResponses => {
            builder.bearer_auth(key)
        }
    }
}

/// Send a JSON POST request with provider auth and convert non-2xx responses into `AppError::Upstream`.
pub(crate) async fn post_json_checked(
    client: &Client,
    protocol: ProviderProtocol,
    api_key: &str,
    url: &str,
    body: &serde_json::Value,
    err_prefix: &str,
) -> AppResult<reqwest::Response> {
    let resp = apply_auth(client.post(url), protocol, api_key)
        .json(body)
        .send()
        .await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "{err_prefix}HTTP {status}: {}",
            extract_error_msg(&text)
        )));
    }
    Ok(resp)
}

/// The message to surface from a failed OpenAI/Anthropic/Gemini-style response:
/// `error.message`, then a top-level `message`, then the raw body trimmed to 200 characters.
fn extract_error_msg(raw: &str) -> String {
    if let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) {
        if let Some(msg) = val.pointer("/error/message").and_then(|v| v.as_str()) {
            return msg.to_string();
        }
        if let Some(msg) = val.get("message").and_then(|v| v.as_str()) {
            return msg.to_string();
        }
    }
    raw.chars().take(200).collect()
}

impl HttpLlmGateway {
    pub fn new(db: Db) -> Self {
        let client = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(120))
            .build()
            .expect("failed to build HTTP client");
        Self { db, client }
    }

    pub fn http_client(&self) -> &Client {
        &self.client
    }
}

impl HttpLlmGateway {
    async fn stream_once(
        &self,
        provider: ProviderRecord,
        model: String,
        req: LlmRequest,
    ) -> AppResult<LlmStream> {
        let model_cfg = provider.model_config(&model).cloned();
        match provider.protocol {
            ProviderProtocol::OpenaiCompletions => {
                openai::stream_chat(self.client.clone(), provider, model, model_cfg, req).await
            }
            ProviderProtocol::OpenaiResponses => {
                openai_responses::stream_chat(self.client.clone(), provider, model, model_cfg, req)
                    .await
            }
            ProviderProtocol::Anthropic => {
                anthropic::stream_chat(self.client.clone(), provider, model, model_cfg, req).await
            }
            ProviderProtocol::Gemini => {
                gemini::stream_chat(self.client.clone(), provider, model, model_cfg, req).await
            }
        }
    }

    async fn complete_once(
        &self,
        provider: &ProviderRecord,
        model: &str,
        req: &LlmRequest,
    ) -> AppResult<LlmTurnOutput> {
        let model_cfg = provider.model_config(model);
        match provider.protocol {
            ProviderProtocol::OpenaiCompletions => {
                openai::complete_turn(&self.client, provider, model, model_cfg, req).await
            }
            ProviderProtocol::OpenaiResponses => {
                openai_responses::complete_turn(&self.client, provider, model, model_cfg, req).await
            }
            ProviderProtocol::Anthropic => {
                anthropic::complete_turn(&self.client, provider, model, model_cfg, req).await
            }
            ProviderProtocol::Gemini => {
                gemini::complete_turn(&self.client, provider, model, model_cfg, req).await
            }
        }
    }

    async fn image_once(
        &self,
        provider: ProviderRecord,
        model: String,
        prompt: &str,
        size: Option<&str>,
    ) -> AppResult<GeneratedImage> {
        match provider.protocol {
            ProviderProtocol::OpenaiCompletions | ProviderProtocol::OpenaiResponses => {
                openai::generate_image(&self.client, &provider, &model, prompt, size).await
            }
            ProviderProtocol::Gemini => {
                gemini::generate_image(&self.client, &provider, &model, prompt, size).await
            }
            ProviderProtocol::Anthropic => Err(AppError::BadRequest(
                "Anthropic 协议暂不支持直接生图，请在「连接」页面为「图片生成」指派 OpenAI 或 Gemini 生图模型。"
                    .to_string(),
            )),
        }
    }
}

#[async_trait]
impl LlmGateway for HttpLlmGateway {
    fn prefers_inbound_stream(&self) -> bool {
        true
    }

    async fn chat_stream(&self, req: LlmRequest) -> AppResult<LlmStream> {
        let route = Route::load(&self.db, req.role)?;
        let turns = &PreparedTurns::new(req, &route);
        route
            .run(|provider, model, until| async move {
                let req = turns.for_target(self, &provider, &model, until).await;
                let stream = self.stream_once(provider, model, req.clone()).await?;
                commit_stream(stream, until).await
            })
            .await
    }

    async fn chat_complete(&self, req: LlmRequest) -> AppResult<String> {
        Ok(self.chat_complete_turn(req).await?.text)
    }

    async fn chat_complete_turn(&self, req: LlmRequest) -> AppResult<LlmTurnOutput> {
        let route = Route::load(&self.db, req.role)?;
        let turns = &PreparedTurns::new(req, &route);
        route
            .run(|provider, model, until| async move {
                let req = turns.for_target(self, &provider, &model, until).await;
                let out = self.complete_once(&provider, &model, req).await?;
                if out.text.trim().is_empty() && out.tool_calls.is_empty() {
                    return Err(AppError::Upstream("模型未返回文字或工具调用".into()));
                }
                Ok(out)
            })
            .await
    }

    async fn complete_smart_gate(
        &self,
        system_prompt: &str,
        group_context: String,
    ) -> AppResult<Option<LlmTurnOutput>> {
        let db = self.db.clone();
        let target = tokio::task::spawn_blocking(move || routing::independent_memory_target(&db))
            .await
            .map_err(|_| AppError::Internal("无法读取 Smart 门控模型绑定".into()))??;
        let Some((provider, model)) = target else {
            return Ok(None);
        };
        let req = LlmRequest {
            role: ModelRole::Memory,
            system_prompt: system_prompt.to_owned(),
            messages: vec![ChatTurn::text("user", group_context)],
            tools: Vec::new(),
        };
        self.complete_once(&provider, &model, &req).await.map(Some)
    }

    async fn generate_image(&self, prompt: &str, size: Option<&str>) -> AppResult<GeneratedImage> {
        Route::load(&self.db, ModelRole::Image)?
            .run(|provider, model, _| self.image_once(provider, model, prompt, size))
            .await
    }

    async fn test_provider(&self, provider: &ProviderRecord) -> AppResult<String> {
        match provider.protocol {
            ProviderProtocol::OpenaiCompletions => {
                openai::test_connection(&self.client, provider).await
            }
            ProviderProtocol::OpenaiResponses => {
                openai_responses::test_connection(&self.client, provider).await
            }
            ProviderProtocol::Anthropic => anthropic::test_connection(&self.client, provider).await,
            ProviderProtocol::Gemini => gemini::test_connection(&self.client, provider).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::test_support::{MockResponse, MockServer, collect_stream, tool_spec};
    use crate::core::llm::{ChatTurn, LlmRequest, TurnImage};
    use crate::types::{ModelConfigDto, ReasoningEffort};

    const PROTOCOLS: [ProviderProtocol; 4] = [
        ProviderProtocol::OpenaiCompletions,
        ProviderProtocol::OpenaiResponses,
        ProviderProtocol::Anthropic,
        ProviderProtocol::Gemini,
    ];

    /// One sample request that exercises every body-shaping rule: a system prompt, an image turn,
    /// and a tool list under a model config with tools and reasoning enabled.
    fn sample_request() -> LlmRequest {
        LlmRequest {
            role: ModelRole::Chat,
            system_prompt: "你是测试助手".to_string(),
            messages: vec![
                ChatTurn::with_images(
                    "user",
                    "看看这张图",
                    vec![TurnImage {
                        mime_type: "image/png".to_string(),
                        data_base64: "QUJD".to_string(),
                    }],
                ),
                ChatTurn::text("user", "再补充一句"),
            ],
            tools: vec![tool_spec("web_search")],
        }
    }

    fn sample_config() -> ModelConfigDto {
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("mock-model", "test");
        cfg.tool_call = true;
        cfg.reasoning = true;
        cfg.default_reasoning_effort = ReasoningEffort::Medium;
        cfg
    }

    /// Scripted replies: the first answers the streaming request, the second the completing one.
    fn scripted_replies(protocol: ProviderProtocol) -> (MockResponse, MockResponse) {
        match protocol {
            ProviderProtocol::OpenaiCompletions => (
                MockResponse::sse(&[
                    "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n",
                    "data: [DONE]\n\n",
                ]),
                MockResponse::json(&serde_json::json!({
                    "choices": [{ "finish_reason": "stop", "message": { "content": "ok" } }]
                })),
            ),
            ProviderProtocol::OpenaiResponses => (
                MockResponse::sse(&[
                    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
                    "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\",\"output\":[]}}\n\n",
                ]),
                MockResponse::json(&serde_json::json!({
                    "status": "completed",
                    "output": [{ "type": "message", "content": [{ "text": "ok" }] }]
                })),
            ),
            ProviderProtocol::Anthropic => (
                MockResponse::sse(&[
                    "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
                    "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
                    "data: {\"type\":\"message_stop\"}\n\n",
                ]),
                MockResponse::json(&serde_json::json!({
                    "stop_reason": "end_turn",
                    "content": [{ "type": "text", "text": "ok" }]
                })),
            ),
            ProviderProtocol::Gemini => (
                MockResponse::sse(&[
                    "data: {\"candidates\":[{\"finishReason\":\"STOP\",\"content\":{\"parts\":[{\"text\":\"ok\"}]}}]}\n\n",
                ]),
                MockResponse::json(&serde_json::json!({
                    "candidates": [{
                        "finishReason": "STOP",
                        "content": { "parts": [{ "text": "ok" }] }
                    }]
                })),
            ),
        }
    }

    /// Send one sample request through both paths of a protocol and return the two request bodies
    /// exactly as they arrived over HTTP.
    async fn captured_request_bodies(
        protocol: ProviderProtocol,
        cfg: Option<ModelConfigDto>,
    ) -> (serde_json::Value, serde_json::Value) {
        let (stream_reply, complete_reply) = scripted_replies(protocol);
        let server = MockServer::start(vec![stream_reply, complete_reply]).await;
        let client = reqwest::Client::new();
        let provider = server.provider(protocol);
        let model = "mock-model".to_string();
        let req = sample_request();

        let stream = match protocol {
            ProviderProtocol::OpenaiCompletions => {
                openai::stream_chat(
                    client.clone(),
                    provider.clone(),
                    model.clone(),
                    cfg.clone(),
                    req.clone(),
                )
                .await
            }
            ProviderProtocol::OpenaiResponses => {
                openai_responses::stream_chat(
                    client.clone(),
                    provider.clone(),
                    model.clone(),
                    cfg.clone(),
                    req.clone(),
                )
                .await
            }
            ProviderProtocol::Anthropic => {
                anthropic::stream_chat(
                    client.clone(),
                    provider.clone(),
                    model.clone(),
                    cfg.clone(),
                    req.clone(),
                )
                .await
            }
            ProviderProtocol::Gemini => {
                gemini::stream_chat(
                    client.clone(),
                    provider.clone(),
                    model.clone(),
                    cfg.clone(),
                    req.clone(),
                )
                .await
            }
        }
        .expect("the streaming request is accepted");
        let streamed = collect_stream(stream).await;
        assert!(
            streamed.error.is_none(),
            "{protocol:?} stream failed: {:?}",
            streamed.error
        );
        assert_eq!(streamed.text, "ok");

        let completed = match protocol {
            ProviderProtocol::OpenaiCompletions => {
                openai::complete_turn(&client, &provider, &model, cfg.as_ref(), &req).await
            }
            ProviderProtocol::OpenaiResponses => {
                openai_responses::complete_turn(&client, &provider, &model, cfg.as_ref(), &req)
                    .await
            }
            ProviderProtocol::Anthropic => {
                anthropic::complete_turn(&client, &provider, &model, cfg.as_ref(), &req).await
            }
            ProviderProtocol::Gemini => {
                gemini::complete_turn(&client, &provider, &model, cfg.as_ref(), &req).await
            }
        }
        .expect("the completing request is accepted");
        assert_eq!(completed.text, "ok");

        let bodies = server.request_bodies().await;
        assert_eq!(bodies.len(), 2, "one request per path");
        (
            serde_json::from_str(&bodies[0]).expect("stream body is JSON"),
            serde_json::from_str(&bodies[1]).expect("complete body is JSON"),
        )
    }

    /// Streaming and completing a request must put the same body on the wire: only the streaming
    /// flag differs, never the tools, reasoning or image configuration.
    #[tokio::test]
    async fn stream_and_complete_bodies_differ_only_in_the_stream_flag() {
        for protocol in PROTOCOLS {
            let (mut stream_body, mut complete_body) =
                captured_request_bodies(protocol, Some(sample_config())).await;

            if protocol == ProviderProtocol::Gemini {
                // Gemini selects streaming through the endpoint, so one body serves both paths.
                assert!(
                    stream_body.get("stream").is_none(),
                    "Gemini body carries no stream flag: {stream_body}"
                );
                assert_eq!(stream_body, complete_body);
                continue;
            }

            assert_eq!(
                stream_body["stream"],
                serde_json::json!(true),
                "{protocol:?}"
            );
            assert_eq!(
                complete_body["stream"],
                serde_json::json!(false),
                "{protocol:?}"
            );
            stream_body
                .as_object_mut()
                .expect("body is an object")
                .remove("stream");
            complete_body
                .as_object_mut()
                .expect("body is an object")
                .remove("stream");
            assert_eq!(stream_body, complete_body, "{protocol:?}");
        }
    }

    /// The sample request's tools, reasoning and image config must reach the wire on both paths,
    /// in the field shape each protocol defines.
    #[tokio::test]
    async fn sample_bodies_carry_tools_reasoning_and_images() {
        for protocol in PROTOCOLS {
            let (stream_body, complete_body) =
                captured_request_bodies(protocol, Some(sample_config())).await;
            for body in [&stream_body, &complete_body] {
                match protocol {
                    ProviderProtocol::OpenaiCompletions => {
                        assert_eq!(body["model"], "mock-model");
                        assert_eq!(body["messages"][0]["role"], "system");
                        assert_eq!(
                            body["messages"][1]["content"][1]["image_url"]["url"],
                            "data:image/png;base64,QUJD"
                        );
                        assert_eq!(body["tools"][0]["function"]["name"], "web_search");
                        assert_eq!(body["tool_choice"], "auto");
                        assert_eq!(body["reasoning_effort"], "medium");
                        assert_eq!(body["max_tokens"], 128_000);
                    }
                    ProviderProtocol::OpenaiResponses => {
                        assert_eq!(body["model"], "mock-model");
                        assert_eq!(body["instructions"], "你是测试助手");
                        assert_eq!(
                            body["input"][0]["content"][1]["image_url"],
                            "data:image/png;base64,QUJD"
                        );
                        assert_eq!(body["tools"][0]["name"], "web_search");
                        assert_eq!(body["tool_choice"], "auto");
                        assert_eq!(body["reasoning"]["effort"], "medium");
                        assert_eq!(body["max_output_tokens"], 128_000);
                    }
                    ProviderProtocol::Anthropic => {
                        assert_eq!(body["model"], "mock-model");
                        assert_eq!(body["system"], "你是测试助手");
                        assert_eq!(body["messages"][0]["content"][0]["type"], "image");
                        assert_eq!(body["messages"][0]["content"][0]["source"]["data"], "QUJD");
                        assert_eq!(body["tools"][0]["name"], "web_search");
                        assert_eq!(body["thinking"]["budget_tokens"], 4096);
                        assert_eq!(body["max_tokens"], 128_000);
                    }
                    ProviderProtocol::Gemini => {
                        assert_eq!(
                            body["systemInstruction"]["parts"][0]["text"],
                            "你是测试助手"
                        );
                        assert_eq!(
                            body["contents"][0]["parts"][0]["inlineData"]["data"],
                            "QUJD"
                        );
                        assert_eq!(
                            body["tools"][0]["functionDeclarations"][0]["name"],
                            "web_search"
                        );
                        assert_eq!(
                            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
                            4096
                        );
                        assert_eq!(
                            body["generationConfig"]["maxOutputTokens"],
                            serde_json::json!(128_000)
                        );
                    }
                }
            }
        }
    }
}
