mod anthropic;
mod gemini;
pub mod models_dev;
mod openai;
mod openai_responses;
mod routing;
#[cfg(test)]
mod stream_regressions;

use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use reqwest::Client;
use serde_json::{Value, json};

use routing::{PreparedTurns, Route, commit_stream};
use crate::core::llm::{
    ChatTurn, GeneratedImage, LlmGateway, LlmRequest, LlmStream, LlmStreamEvent, LlmToolCall,
    LlmTurnOutput, PendingToolCall, SseFrame, SsePump,
};
use crate::db::{Db, ProviderRecord};
use crate::error::{AppError, AppResult};
use crate::types::{ModelConfigDto, ModelRole, ProviderProtocol, ReasoningEffort};

#[derive(Clone)]
pub struct HttpLlmGateway {
    db: Db,
    client: Client,
}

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
        ProviderProtocol::Anthropic => builder.header("x-api-key", key).header("anthropic-version", "2023-06-01"),
        ProviderProtocol::Gemini => builder.header("x-goog-api-key", key),
        ProviderProtocol::OpenaiCompletions | ProviderProtocol::OpenaiResponses => builder.bearer_auth(key),
    }
}

/// Send a JSON POST request with provider auth and convert non-2xx responses into `AppError::Upstream`.
pub(crate) async fn post_json_checked(
    client: &Client,
    protocol: ProviderProtocol,
    api_key: &str,
    url: &str,
    body: &Value,
    err_prefix: &str,
) -> AppResult<reqwest::Response> {
    let resp = apply_auth(client.post(url), protocol, api_key).json(body).send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!("{err_prefix}HTTP {status}: {}", extract_error_msg(&text))));
    }
    Ok(resp)
}

fn extract_error_msg(raw: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(raw)
        && let Some(msg) = val.pointer("/error/message").or_else(|| val.get("message")).and_then(Value::as_str)
    {
        return msg.to_string();
    }
    raw.chars().take(200).collect()
}

fn error_msg_or_json(val: &Value) -> String {
    val.get("message").and_then(Value::as_str).map(ToString::to_string).unwrap_or_else(|| val.to_string())
}

fn parse_sse_json(payload: &str, label: &str) -> AppResult<Value> {
    serde_json::from_str(payload)
        .map_err(|err| AppError::Upstream(format!("{label} 流数据不是有效的 JSON：{err}")))
}

fn sse_chat_stream<S, F, D, Fin>(
    resp: reqwest::Response,
    mut state: S,
    mut on_frame: F,
    is_done: D,
    finish: Fin,
) -> LlmStream
where
    S: Send + 'static,
    F: FnMut(&mut S, &SseFrame) -> AppResult<Vec<String>> + Send + 'static,
    D: Fn(&S) -> bool + Send + 'static,
    Fin: FnOnce(S) -> AppResult<Vec<LlmToolCall>> + Send + 'static,
{
    let mut pump = SsePump::new(resp.bytes_stream());
    Box::pin(async_stream::try_stream! {
        while let Some(frame) = pump.next_frame().await {
            let frame = frame?;
            for delta in on_frame(&mut state, &frame)? {
                yield LlmStreamEvent::TextDelta(delta);
            }
            if is_done(&state) { break; }
        }
        let calls = finish(state)?;
        if !calls.is_empty() {
            yield LlmStreamEvent::ToolCalls(calls);
        }
    })
}

fn finalize_pending_calls(
    calls: impl IntoIterator<Item = (usize, PendingToolCall)>,
    id_prefix: &str,
) -> AppResult<Vec<LlmToolCall>> {
    calls.into_iter().map(|(idx, p)| p.finish(format!("{id_prefix}_{idx}"))).collect()
}

fn req_tool_name<'a>(obj: &'a Value, missing_err: &str) -> AppResult<&'a str> {
    obj.get("name").and_then(Value::as_str).map(str::trim).filter(|n| !n.is_empty())
        .ok_or_else(|| AppError::Upstream(missing_err.to_string()))
}

fn parse_tool_args_field(
    field: Option<&Value>,
    name: &str,
    allow_json_string: bool,
    non_obj_err: &str,
) -> AppResult<Value> {
    match field {
        Some(Value::String(raw)) if allow_json_string => crate::core::llm::parse_tool_arguments(raw),
        Some(Value::Object(map)) => Ok(Value::Object(map.clone())),
        Some(_) => Err(AppError::Upstream(non_obj_err.to_string())),
        None => Err(AppError::Upstream(format!("工具调用 {name} 缺少参数"))),
    }
}

fn decode_base64_image(b64: &str, err_prefix: &str) -> AppResult<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| AppError::Upstream(format!("{err_prefix}: {e}")))
}

fn apply_openai_options(body: &mut Value, cfg: Option<&ModelConfigDto>, has_tools: bool, responses_api: bool) {
    let Some(cfg) = cfg else {
        if has_tools { body["tool_choice"] = Value::String("auto".into()); }
        return;
    };
    if has_tools && cfg.tool_call {
        body["tool_choice"] = Value::String("auto".into());
    } else if !cfg.tool_call && let Some(obj) = body.as_object_mut() {
        obj.remove("tools");
    }
    if cfg.reasoning
        && cfg.default_reasoning_effort != ReasoningEffort::None
        && let Some(effort) = cfg.default_reasoning_effort.as_api_str()
    {
        if responses_api {
            body["reasoning"] = json!({ "effort": effort });
        } else {
            body["reasoning_effort"] = Value::String(effort.into());
        }
    }
    if let Some(max_out) = cfg.max_output_tokens.filter(|&v| v > 0) {
        body[if responses_api { "max_output_tokens" } else { "max_tokens" }] = json!(max_out);
    }
}

async fn probe_openai_connection(
    client: &Client,
    provider: &ProviderRecord,
    models_ok: &str,
    probe_path: &str,
    probe_body: impl FnOnce(&str) -> Value,
    probe_ok: impl FnOnce(&str) -> String,
) -> AppResult<String> {
    let models_url = endpoint(&provider.base_url, "/models");
    let resp = apply_auth(client.get(&models_url), provider.protocol, &provider.api_key).send().await?;
    if resp.status().is_success() {
        return Ok(models_ok.to_string());
    }
    if let Some(first_model) = provider.models.first() {
        let probe_url = endpoint(&provider.base_url, probe_path);
        post_json_checked(client, provider.protocol, &provider.api_key, &probe_url, &probe_body(first_model), "").await?;
        return Ok(probe_ok(first_model));
    }
    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    Err(AppError::Upstream(format!("HTTP {status}: {}", extract_error_msg(&text))))
}

async fn dispatch_stream(
    client: Client,
    provider: ProviderRecord,
    model: String,
    cfg: Option<ModelConfigDto>,
    req: LlmRequest,
) -> AppResult<LlmStream> {
    match provider.protocol {
        ProviderProtocol::OpenaiCompletions => openai::stream_chat(client, provider, model, cfg, req).await,
        ProviderProtocol::OpenaiResponses => openai_responses::stream_chat(client, provider, model, cfg, req).await,
        ProviderProtocol::Anthropic => anthropic::stream_chat(client, provider, model, cfg, req).await,
        ProviderProtocol::Gemini => gemini::stream_chat(client, provider, model, cfg, req).await,
    }
}

async fn dispatch_complete(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
) -> AppResult<LlmTurnOutput> {
    match provider.protocol {
        ProviderProtocol::OpenaiCompletions => openai::complete_turn(client, provider, model, cfg, req).await,
        ProviderProtocol::OpenaiResponses => openai_responses::complete_turn(client, provider, model, cfg, req).await,
        ProviderProtocol::Anthropic => anthropic::complete_turn(client, provider, model, cfg, req).await,
        ProviderProtocol::Gemini => gemini::complete_turn(client, provider, model, cfg, req).await,
    }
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

    async fn complete_once(&self, provider: &ProviderRecord, model: &str, req: &LlmRequest) -> AppResult<LlmTurnOutput> {
        dispatch_complete(&self.client, provider, model, provider.model_config(model), req).await
    }

    async fn image_once(&self, provider: ProviderRecord, model: String, prompt: &str, size: Option<&str>) -> AppResult<GeneratedImage> {
        match provider.protocol {
            ProviderProtocol::OpenaiCompletions | ProviderProtocol::OpenaiResponses => {
                openai::generate_image(&self.client, &provider, &model, prompt, size).await
            }
            ProviderProtocol::Gemini => gemini::generate_image(&self.client, &provider, &model, prompt, size).await,
            ProviderProtocol::Anthropic => Err(AppError::BadRequest(
                "Anthropic 协议暂不支持直接生图，请在「连接」页面为「图片生成」指派 OpenAI 或 Gemini 生图模型。".into(),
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
        route.run(|provider, model, until| async move {
            let req = turns.for_target(self, &provider, &model, until).await;
            let cfg = provider.model_config(&model).cloned();
            let stream = dispatch_stream(self.client.clone(), provider, model, cfg, req.clone()).await?;
            commit_stream(stream, until).await
        }).await
    }

    async fn chat_complete(&self, req: LlmRequest) -> AppResult<String> {
        Ok(self.chat_complete_turn(req).await?.text)
    }

    async fn chat_complete_turn(&self, req: LlmRequest) -> AppResult<LlmTurnOutput> {
        let route = Route::load(&self.db, req.role)?;
        let turns = &PreparedTurns::new(req, &route);
        route.run(|provider, model, until| async move {
            let req = turns.for_target(self, &provider, &model, until).await;
            let out = self.complete_once(&provider, &model, req).await?;
            if out.text.trim().is_empty() && out.tool_calls.is_empty() {
                return Err(AppError::Upstream("模型未返回文字或工具调用".into()));
            }
            Ok(out)
        }).await
    }

    async fn complete_smart_gate(&self, system_prompt: &str, group_context: String) -> AppResult<Option<LlmTurnOutput>> {
        let db = self.db.clone();
        let target = tokio::task::spawn_blocking(move || routing::independent_memory_target(&db))
            .await
            .map_err(|_| AppError::Internal("无法读取 Smart 门控模型绑定".into()))??;
        let Some((provider, model)) = target else { return Ok(None); };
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
            ProviderProtocol::OpenaiCompletions => openai::test_connection(&self.client, provider).await,
            ProviderProtocol::OpenaiResponses => openai_responses::test_connection(&self.client, provider).await,
            ProviderProtocol::Anthropic => anthropic::test_connection(&self.client, provider).await,
            ProviderProtocol::Gemini => gemini::test_connection(&self.client, provider).await,
        }
    }
}

#[cfg(test)]
mod test_util {
    use super::*;
    use crate::core::llm::test_support::{MockResponse, MockServer, StreamOutcome, chat_request, collect_stream};
    use crate::types::ReasoningRequestFormat;

    pub(super) fn sse(payload: &Value) -> String {
        format!("data: {payload}\n\n")
    }

    pub(super) fn sse_resp(events: &[Value]) -> MockResponse {
        MockResponse::sse_bytes(events.iter().map(|v| sse(v).into_bytes()).collect())
    }

    pub(super) async fn run_stream(protocol: ProviderProtocol, response: MockResponse) -> StreamOutcome {
        let server = MockServer::start(vec![response]).await;
        let stream = dispatch_stream(Client::new(), server.provider(protocol), "mock-model".into(), None, chat_request("你好"))
            .await.expect("stream request should be accepted");
        collect_stream(stream).await
    }

    pub(super) async fn run_complete(protocol: ProviderProtocol, response: MockResponse) -> AppResult<LlmTurnOutput> {
        let server = MockServer::start(vec![response]).await;
        dispatch_complete(&Client::new(), &server.provider(protocol), "mock-model", None, &chat_request("你好")).await
    }

    pub(super) fn assert_reasoning_format_ignored(model: &str, build: impl Fn(&ModelConfigDto) -> Value) -> Value {
        let bodies: Vec<Value> = [
            ReasoningRequestFormat::Auto,
            ReasoningRequestFormat::ReasoningEffort,
            ReasoningRequestFormat::Thinking,
        ].into_iter().map(|format| {
            let mut cfg = ModelConfigDto::conservative_gpt56_sol(model, "test");
            cfg.reasoning_request_format = format;
            build(&cfg)
        }).collect();
        assert_eq!(bodies[0], bodies[1]);
        assert_eq!(bodies[0], bodies[2]);
        bodies.into_iter().next().unwrap()
    }

    pub(super) async fn assert_empty_messages_rejected(protocol: ProviderProtocol, expected_err: &str) {
        let server = MockServer::start(vec![MockResponse::json(&json!({}))]).await;
        let req = LlmRequest { role: ModelRole::Chat, system_prompt: String::new(), messages: Vec::new(), tools: Vec::new() };
        let err = dispatch_stream(Client::new(), server.provider(protocol), "mock-model".into(), None, req.clone())
            .await.err().expect("empty messages must be rejected");
        assert_eq!(err.to_string(), expected_err);
        assert!(server.request_bodies().await.is_empty());
        assert!(dispatch_complete(&Client::new(), &server.provider(protocol), "mock-model", None, &req).await.is_err());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::TurnImage;
    use crate::core::llm::test_support::{MockResponse, MockServer, collect_stream, tool_spec};
    use ProviderProtocol::{Anthropic, Gemini, OpenaiCompletions, OpenaiResponses};

    const PROTOCOLS: [ProviderProtocol; 4] = [OpenaiCompletions, OpenaiResponses, Anthropic, Gemini];

    fn sample_request() -> LlmRequest {
        LlmRequest {
            role: ModelRole::Chat,
            system_prompt: "你是测试助手".into(),
            messages: vec![
                ChatTurn::with_images("user", "看看这张图", vec![TurnImage { mime_type: "image/png".into(), data_base64: "QUJD".into() }]),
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

    fn scripted_replies(protocol: ProviderProtocol) -> (MockResponse, MockResponse) {
        match protocol {
            OpenaiCompletions => (
                MockResponse::sse(&["data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\n", "data: [DONE]\n\n"]),
                MockResponse::json(&json!({"choices":[{"finish_reason":"stop","message":{"content":"ok"}}]})),
            ),
            OpenaiResponses => (
                test_util::sse_resp(&[
                    json!({"type":"response.output_text.delta","delta":"ok"}),
                    json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
                ]),
                MockResponse::json(&json!({"status":"completed","output":[{"type":"message","content":[{"text":"ok"}]}]})),
            ),
            Anthropic => (
                test_util::sse_resp(&[
                    json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"ok"}}),
                    json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
                    json!({"type":"message_stop"}),
                ]),
                MockResponse::json(&json!({"stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]})),
            ),
            Gemini => (
                test_util::sse_resp(&[json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"ok"}]}}]})]),
                MockResponse::json(&json!({"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"ok"}]}}]})),
            ),
        }
    }

    async fn captured_request_bodies(protocol: ProviderProtocol, cfg: Option<ModelConfigDto>) -> (Value, Value) {
        let (s_rep, c_rep) = scripted_replies(protocol);
        let server = MockServer::start(vec![s_rep, c_rep]).await;
        let (client, provider, req) = (Client::new(), server.provider(protocol), sample_request());

        let stream = dispatch_stream(client.clone(), provider.clone(), "mock-model".into(), cfg.clone(), req.clone())
            .await.expect("the streaming request is accepted");
        let streamed = collect_stream(stream).await;
        assert!(streamed.error.is_none(), "{protocol:?} stream failed: {:?}", streamed.error);
        assert_eq!(streamed.text, "ok");

        let completed = dispatch_complete(&client, &provider, "mock-model", cfg.as_ref(), &req)
            .await.expect("the completing request is accepted");
        assert_eq!(completed.text, "ok");

        let bodies = server.request_bodies().await;
        assert_eq!(bodies.len(), 2, "one request per path");
        (serde_json::from_str(&bodies[0]).unwrap(), serde_json::from_str(&bodies[1]).unwrap())
    }

    #[tokio::test]
    async fn stream_and_complete_bodies_differ_only_in_the_stream_flag() {
        for protocol in PROTOCOLS {
            let (mut s_body, mut c_body) = captured_request_bodies(protocol, Some(sample_config())).await;
            if protocol == Gemini {
                assert!(s_body.get("stream").is_none(), "Gemini body carries no stream flag: {s_body}");
                assert_eq!(s_body, c_body);
                continue;
            }
            assert_eq!(s_body["stream"], json!(true), "{protocol:?}");
            assert_eq!(c_body["stream"], json!(false), "{protocol:?}");
            s_body.as_object_mut().unwrap().remove("stream");
            c_body.as_object_mut().unwrap().remove("stream");
            assert_eq!(s_body, c_body, "{protocol:?}");
        }
    }

    #[tokio::test]
    async fn sample_bodies_carry_tools_reasoning_and_images() {
        for protocol in PROTOCOLS {
            let (s_body, c_body) = captured_request_bodies(protocol, Some(sample_config())).await;
            let checks: Vec<(&str, Value)> = match protocol {
                OpenaiCompletions => vec![
                    ("/model", json!("mock-model")), ("/messages/0/role", json!("system")),
                    ("/messages/1/content/1/image_url/url", json!("data:image/png;base64,QUJD")),
                    ("/tools/0/function/name", json!("web_search")), ("/tool_choice", json!("auto")),
                    ("/reasoning_effort", json!("medium")), ("/max_tokens", json!(128_000)),
                ],
                OpenaiResponses => vec![
                    ("/model", json!("mock-model")), ("/instructions", json!("你是测试助手")),
                    ("/input/0/content/1/image_url", json!("data:image/png;base64,QUJD")),
                    ("/tools/0/name", json!("web_search")), ("/tool_choice", json!("auto")),
                    ("/reasoning/effort", json!("medium")), ("/max_output_tokens", json!(128_000)),
                ],
                Anthropic => vec![
                    ("/model", json!("mock-model")), ("/system", json!("你是测试助手")),
                    ("/messages/0/content/0/type", json!("image")), ("/messages/0/content/0/source/data", json!("QUJD")),
                    ("/tools/0/name", json!("web_search")), ("/thinking/budget_tokens", json!(4096)),
                    ("/max_tokens", json!(128_000)),
                ],
                Gemini => vec![
                    ("/systemInstruction/parts/0/text", json!("你是测试助手")),
                    ("/contents/0/parts/0/inlineData/data", json!("QUJD")),
                    ("/tools/0/functionDeclarations/0/name", json!("web_search")),
                    ("/generationConfig/thinkingConfig/thinkingBudget", json!(4096)),
                    ("/generationConfig/maxOutputTokens", json!(128_000)),
                ],
            };
            for body in [&s_body, &c_body] {
                for (ptr, expected) in &checks {
                    assert_eq!(body.pointer(ptr), Some(expected), "{protocol:?} {ptr}");
                }
            }
        }
    }
}
