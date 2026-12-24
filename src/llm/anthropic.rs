use std::collections::BTreeMap;

use async_stream::try_stream;
use reqwest::Client;
use serde_json::{Value, json};

use crate::core::llm::{
    LlmRequest, LlmStream, LlmStreamEvent, LlmToolCall, LlmTurnOutput, PendingToolCall, SseFrame,
    SsePump, ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::{ModelConfigDto, ReasoningEffort};

const ANTHROPIC_VERSION: &str = "2023-06-01";

fn messages_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/v1") {
        format!("{trimmed}/messages")
    } else {
        format!("{trimmed}/v1/messages")
    }
}

fn build_messages(req: &LlmRequest) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in &req.messages {
        if m.role == "tool" {
            let block = json!({
                "type": "tool_result",
                "tool_use_id": m.tool_call_id.as_deref().unwrap_or("call_0"),
                "content": m.content,
            });
            // Merge consecutive tool_result blocks into one user turn (required by Anthropic)
            if let Some(last) = out.last_mut()
                && last.get("role").and_then(|v| v.as_str()) == Some("user")
                && let Some(arr) = last.get_mut("content").and_then(|v| v.as_array_mut())
            {
                arr.push(block);
                continue;
            }
            out.push(json!({
                "role": "user",
                "content": [block],
            }));
            continue;
        }

        if m.role == "assistant" && !m.tool_calls.is_empty() {
            let mut blocks = Vec::new();
            if !m.content.trim().is_empty() {
                blocks.push(json!({
                    "type": "text",
                    "text": m.content,
                }));
            }
            for call in &m.tool_calls {
                blocks.push(json!({
                    "type": "tool_use",
                    "id": call.id,
                    "name": call.name,
                    "input": call.arguments,
                }));
            }
            out.push(json!({
                "role": "assistant",
                "content": blocks,
            }));
            continue;
        }

        let role = if m.role == "assistant" {
            "assistant"
        } else {
            "user"
        };
        if m.images.is_empty() {
            if let Some(last) = out.last_mut()
                && last.get("role").and_then(|v| v.as_str()) == Some(role)
                && let Some(prev_text) = last.get("content").and_then(|v| v.as_str())
            {
                let merged = format!("{prev_text}\n{}", m.content);
                last["content"] = Value::String(merged);
                continue;
            }
            out.push(json!({
                "role": role,
                "content": m.content,
            }));
            continue;
        }

        let mut blocks = Vec::new();
        for img in &m.images {
            blocks.push(json!({
                "type": "image",
                "source": {
                    "type": "base64",
                    "media_type": img.mime_type,
                    "data": img.data_base64,
                },
            }));
        }
        if !m.content.trim().is_empty() {
            blocks.push(json!({ "type": "text", "text": m.content }));
        }
        // Anthropic expects alternating roles: fold into a preceding same-role turn when present.
        if let Some(last) = out.last_mut()
            && last.get("role").and_then(|v| v.as_str()) == Some(role)
        {
            if let Some(arr) = last.get_mut("content").and_then(|v| v.as_array_mut()) {
                arr.extend(blocks);
                continue;
            }
            if let Some(prev) = last
                .get("content")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
            {
                let mut merged = vec![json!({ "type": "text", "text": prev })];
                merged.extend(blocks);
                last["content"] = Value::Array(merged);
                continue;
            }
        }
        out.push(json!({
            "role": role,
            "content": blocks,
        }));
    }
    out
}

fn build_tools(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "input_schema": t.parameters,
            })
        })
        .collect()
}

fn apply_model_options(body: &mut Value, cfg: Option<&ModelConfigDto>) {
    let Some(cfg) = cfg else {
        return;
    };
    if !cfg.tool_call
        && let Some(obj) = body.as_object_mut()
    {
        obj.remove("tools");
    }
    let mut max_tokens = cfg.max_output_tokens.filter(|&v| v > 0).unwrap_or(4096);
    if cfg.reasoning && cfg.default_reasoning_effort != ReasoningEffort::None {
        let budget = cfg
            .reasoning_budget_tokens
            .filter(|&v| v >= 1024)
            .unwrap_or(match cfg.default_reasoning_effort {
                ReasoningEffort::Low => 2048,
                ReasoningEffort::Medium => 4096,
                ReasoningEffort::High | ReasoningEffort::Xhigh | ReasoningEffort::Max => 8192,
                ReasoningEffort::None => 0,
            });
        if budget >= 1024 {
            if max_tokens <= budget {
                max_tokens = budget + 2048;
            }
            body["thinking"] = json!({
                "type": "enabled",
                "budget_tokens": budget,
            });
        }
    }
    body["max_tokens"] = json!(max_tokens);
}

/// The Messages request body. Streaming and completing share every field, so the two paths
/// differ only in the `stream` flag and cannot drift apart. `max_tokens` starts at 4096 and
/// `apply_model_options` raises it when a config asks for more or needs room for thinking.
fn build_request_body(
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
    stream: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "max_tokens": 4096,
        "messages": build_messages(req),
        "stream": stream,
    });
    if !req.system_prompt.trim().is_empty() {
        body["system"] = Value::String(req.system_prompt.clone());
    }
    let tools_allowed = model_cfg.map(|c| c.tool_call).unwrap_or(true);
    if tools_allowed && !req.tools.is_empty() {
        body["tools"] = Value::Array(build_tools(&req.tools));
    }
    apply_model_options(&mut body, model_cfg);
    body
}

pub async fn stream_chat(
    client: Client,
    provider: ProviderRecord,
    model: String,
    model_cfg: Option<ModelConfigDto>,
    req: LlmRequest,
) -> AppResult<LlmStream> {
    if req.messages.is_empty() {
        return Err(AppError::BadRequest(
            "Anthropic 请求缺少消息内容".to_string(),
        ));
    }
    let url = messages_endpoint(&provider.base_url);
    let body = build_request_body(&model, model_cfg.as_ref(), &req, true);

    let resp = client
        .post(&url)
        .header("x-api-key", provider.api_key.trim())
        .header("anthropic-version", ANTHROPIC_VERSION)
        .json(&body)
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "HTTP {status}: {}",
            extract_error_msg(&text)
        )));
    }

    let mut pump = SsePump::new(resp.bytes_stream());
    let stream = try_stream! {
        let mut state = AnthropicStreamState::default();

        while let Some(frame) = pump.next_frame().await {
            let frame = frame?;
            for delta in apply_anthropic_frame(&mut state, &frame)? {
                yield LlmStreamEvent::TextDelta(delta);
            }
            if state.saw_message_stop {
                break;
            }
        }

        if !state.saw_message_stop {
            Err(AppError::Upstream(
                "Anthropic 流在 message_stop 之前中断".to_string(),
            ))?;
        }
        validate_anthropic_stop_reason(state.stop_reason.as_deref())?;

        let mut calls = Vec::with_capacity(state.tool_blocks.len());
        for (idx, pending) in state.tool_blocks {
            calls.push(pending.finish(format!("toolu_{idx}"))?);
        }
        if !calls.is_empty() {
            yield LlmStreamEvent::ToolCalls(calls);
        }
    };

    Ok(Box::pin(stream))
}

#[derive(Default)]
struct AnthropicStreamState {
    tool_blocks: BTreeMap<usize, PendingToolCall>,
    stop_reason: Option<String>,
    saw_message_stop: bool,
}

fn apply_anthropic_frame(
    state: &mut AnthropicStreamState,
    frame: &SseFrame,
) -> AppResult<Vec<String>> {
    let payload = frame.data.trim();
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(payload)
        .map_err(|err| AppError::Upstream(format!("Anthropic 流数据不是有效的 JSON：{err}")))?;
    let ev_type = val.get("type").and_then(|v| v.as_str()).unwrap_or_default();
    match ev_type {
        "content_block_start" => {
            let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            if let Some(block) = val.get("content_block")
                && block.get("type").and_then(|v| v.as_str()) == Some("tool_use")
            {
                let mut pending = PendingToolCall::new(
                    block.get("id").and_then(|v| v.as_str()).unwrap_or_default(),
                    block
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or_default(),
                );
                match block.get("input") {
                    Some(Value::Object(map)) if map.is_empty() => {
                        pending.mark_arguments_present();
                    }
                    Some(Value::Object(map)) => {
                        pending.set_final_arguments(&Value::Object(map.clone()).to_string());
                    }
                    Some(Value::Null) | None => {}
                    Some(_) => {
                        return Err(AppError::Upstream(
                            "Anthropic 工具输入不是 JSON 对象".to_string(),
                        ));
                    }
                }
                state.tool_blocks.insert(idx, pending);
            }
            Ok(Vec::new())
        }
        "content_block_delta" => {
            let idx = val.get("index").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
            let delta = val.get("delta");
            let delta_type = delta.and_then(|d| d.get("type")).and_then(|v| v.as_str());
            match delta_type {
                Some("text_delta") => {
                    let text = delta
                        .and_then(|d| d.get("text"))
                        .and_then(|v| v.as_str())
                        .unwrap_or_default();
                    Ok(if text.is_empty() {
                        Vec::new()
                    } else {
                        vec![text.to_string()]
                    })
                }
                Some("input_json_delta") => {
                    let part = delta
                        .and_then(|d| d.get("partial_json"))
                        .and_then(|v| v.as_str())
                        .ok_or_else(|| {
                            AppError::Upstream(
                                "Anthropic 工具参数 partial_json 缺失或不是字符串".to_string(),
                            )
                        })?;
                    let pending = state.tool_blocks.get_mut(&idx).ok_or_else(|| {
                        AppError::Upstream(format!("Anthropic 增量对应未知的工具块 {idx}"))
                    })?;
                    pending.push_arguments(part);
                    Ok(Vec::new())
                }
                _ => Ok(Vec::new()),
            }
        }
        "message_delta" => {
            if let Some(reason) = val.pointer("/delta/stop_reason").and_then(|v| v.as_str()) {
                state.stop_reason = Some(reason.to_string());
            }
            Ok(Vec::new())
        }
        "message_stop" => {
            state.saw_message_stop = true;
            Ok(Vec::new())
        }
        "error" => {
            let msg = val
                .pointer("/error/message")
                .or_else(|| val.get("message"))
                .and_then(|v| v.as_str())
                .unwrap_or("Anthropic 流返回错误");
            Err(AppError::Upstream(msg.to_string()))
        }
        _ => Ok(Vec::new()),
    }
}

fn validate_anthropic_stop_reason(reason: Option<&str>) -> AppResult<()> {
    match reason {
        Some("end_turn") | Some("tool_use") | Some("stop_sequence") => Ok(()),
        Some("max_tokens") => Err(AppError::Upstream(
            "Anthropic 回复被截断（stop_reason=max_tokens）".to_string(),
        )),
        Some(other) => Err(AppError::Upstream(format!(
            "Anthropic 回复异常结束（stop_reason={other}）"
        ))),
        None => Err(AppError::Upstream(
            "Anthropic 回复缺少 stop_reason".to_string(),
        )),
    }
}

pub async fn complete_turn(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
) -> AppResult<LlmTurnOutput> {
    if req.messages.is_empty() {
        return Err(AppError::BadRequest(
            "Anthropic 请求缺少消息内容".to_string(),
        ));
    }
    let url = messages_endpoint(&provider.base_url);
    let body = build_request_body(model, model_cfg, req, false);

    let resp = client
        .post(&url)
        .header("x-api-key", provider.api_key.trim())
        .header("anthropic-version", ANTHROPIC_VERSION)
        .json(&body)
        .send()
        .await?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "HTTP {status}: {}",
            extract_error_msg(&text)
        )));
    }

    let val: Value = resp.json().await?;
    parse_anthropic_message(&val)
}

/// Validate a non-streaming Anthropic message: an `error` payload, a missing or truncated
/// `stop_reason` and malformed `tool_use` input are all explicit errors.
pub fn parse_anthropic_message(val: &Value) -> AppResult<LlmTurnOutput> {
    if val.get("type").and_then(|v| v.as_str()) == Some("error") {
        let msg = val
            .pointer("/error/message")
            .or_else(|| val.get("message"))
            .and_then(|v| v.as_str())
            .unwrap_or("Anthropic 返回错误");
        return Err(AppError::Upstream(msg.to_string()));
    }
    validate_anthropic_stop_reason(val.get("stop_reason").and_then(|v| v.as_str()))?;

    let blocks = val
        .get("content")
        .and_then(|v| v.as_array())
        .ok_or_else(|| AppError::Upstream("Anthropic 响应缺少 content".to_string()))?;

    let mut text = String::new();
    let mut tool_calls = Vec::new();
    for (idx, block) in blocks.iter().enumerate() {
        match block.get("type").and_then(|v| v.as_str()) {
            Some("text") => {
                if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                    text.push_str(t);
                }
            }
            Some("tool_use") => {
                let name = block
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| AppError::Upstream("Anthropic 工具调用缺少名称".to_string()))?;
                let id = block
                    .get("id")
                    .and_then(|v| v.as_str())
                    .map(ToString::to_string)
                    .unwrap_or_else(|| format!("toolu_{idx}"));
                let arguments = match block.get("input") {
                    Some(Value::Object(map)) => Value::Object(map.clone()),
                    Some(_) => {
                        return Err(AppError::Upstream(
                            "Anthropic 工具输入必须是 JSON 对象".to_string(),
                        ));
                    }
                    None => {
                        return Err(AppError::Upstream(format!("工具调用 {name} 缺少参数")));
                    }
                };
                tool_calls.push(LlmToolCall {
                    id,
                    name: name.to_string(),
                    arguments,
                });
            }
            _ => {}
        }
    }
    Ok(LlmTurnOutput { text, tool_calls })
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    let model = provider
        .models
        .first()
        .cloned()
        .unwrap_or_else(|| "claude-sonnet-4-5".to_string());
    let url = messages_endpoint(&provider.base_url);
    let body = json!({
        "model": model,
        "max_tokens": 8,
        "messages": [{ "role": "user", "content": "ping" }],
    });

    let resp = client
        .post(&url)
        .header("x-api-key", provider.api_key.trim())
        .header("anthropic-version", ANTHROPIC_VERSION)
        .json(&body)
        .send()
        .await?;

    if resp.status().is_success() {
        return Ok(format!("模型 {model} 连通测试通过"));
    }

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    Err(AppError::Upstream(format!(
        "HTTP {status}: {}",
        extract_error_msg(&text)
    )))
}

fn extract_error_msg(raw: &str) -> String {
    if let Ok(val) = serde_json::from_str::<Value>(raw)
        && let Some(msg) = val.pointer("/error/message").and_then(|v| v.as_str())
    {
        return msg.to_string();
    }
    raw.chars().take(200).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::test_support::{
        MockResponse, MockServer, StreamOutcome, bytes_split, chat_request, collect_stream,
    };
    use crate::core::llm::{ChatTurn, TurnImage};
    use crate::types::{ProviderProtocol, ReasoningRequestFormat};

    /// Anthropic always uses the `thinking` shape; `reasoning_effort` is not an Anthropic
    /// field, so the stored format is ignored. All three settings must build one body.
    #[test]
    fn reasoning_request_format_does_not_change_the_request_body() {
        let mut bodies = Vec::new();
        for format in [
            ReasoningRequestFormat::Auto,
            ReasoningRequestFormat::ReasoningEffort,
            ReasoningRequestFormat::Thinking,
        ] {
            let mut cfg = ModelConfigDto::conservative_gpt56_sol("claude-opus-4-1", "test");
            cfg.reasoning_request_format = format;
            let mut body = json!({ "model": "claude-opus-4-1", "messages": [] });
            apply_model_options(&mut body, Some(&cfg));
            bodies.push(body);
        }
        assert_eq!(bodies[0], bodies[1]);
        assert_eq!(bodies[0], bodies[2]);
        assert_eq!(bodies[0]["thinking"]["type"], "enabled");
        assert_eq!(bodies[0]["thinking"]["budget_tokens"], 4096);
    }

    /// `tool_call = false` must remove the tool list. Anthropic takes no `tool_choice` here.
    #[test]
    fn tool_call_false_removes_tools() {
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("claude-opus-4-1", "test");

        cfg.tool_call = true;
        let mut body = json!({ "model": "claude-opus-4-1", "messages": [], "tools": [{}] });
        apply_model_options(&mut body, Some(&cfg));
        assert!(body.get("tools").is_some());

        cfg.tool_call = false;
        let mut body = json!({ "model": "claude-opus-4-1", "messages": [], "tools": [{}] });
        apply_model_options(&mut body, Some(&cfg));
        assert!(body.get("tools").is_none());
    }

    fn sse(payload: &Value) -> String {
        format!("data: {}\n\n", payload)
    }

    async fn start_and_collect(response: MockResponse) -> StreamOutcome {
        let server = MockServer::start(vec![response]).await;
        let stream = stream_chat(
            reqwest::Client::new(),
            server.provider(ProviderProtocol::Anthropic),
            "mock-model".to_string(),
            None,
            chat_request("你好"),
        )
        .await
        .expect("stream request should be accepted");
        collect_stream(stream).await
    }

    async fn complete(response: MockResponse) -> AppResult<LlmTurnOutput> {
        let server = MockServer::start(vec![response]).await;
        complete_turn(
            &reqwest::Client::new(),
            &server.provider(ProviderProtocol::Anthropic),
            "mock-model",
            None,
            &chat_request("你好"),
        )
        .await
    }

    #[tokio::test]
    async fn stream_reads_text_and_tool_blocks_across_chunks() {
        let body = [
            sse(&json!({"type":"message_start","message":{"id":"msg_1"}})),
            sse(&json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"我先看一"}})),
            sse(&json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"下。"}})),
            sse(&json!({"type":"content_block_start","index":1,"content_block":{
                "type":"tool_use","id":"toolu_1","name":"web_search","input":{}
            }})),
            sse(&json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}})),
            sse(&json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"\"深圳天气\"}"}})),
            sse(&json!({"type":"content_block_stop","index":1})),
            sse(&json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}})),
            sse(&json!({"type":"message_stop"})),
        ]
        .concat();
        let cut = body.find('看').unwrap() + 1;
        let outcome = start_and_collect(MockResponse::sse_bytes(bytes_split(&body, cut))).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.text, "我先看一下。");
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].id, "toolu_1");
        assert_eq!(outcome.tool_calls[0].name, "web_search");
        assert_eq!(outcome.tool_calls[0].arguments["query"], "深圳天气");
    }

    #[tokio::test]
    async fn stream_accepts_argument_less_tool_use() {
        let outcome = start_and_collect(MockResponse::sse(&[
            &sse(
                &json!({"type":"content_block_start","index":0,"content_block":{
                    "type":"tool_use","id":"toolu_1","name":"get_time","input":{}
                }}),
            ),
            &sse(&json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}})),
            &sse(&json!({"type":"message_stop"})),
        ]))
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].arguments, json!({}));
    }

    #[tokio::test]
    async fn stream_reports_error_events_and_truncation() {
        let error_event = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"type":"message_start","message":{"id":"msg_1"}})),
            &sse(
                &json!({"type":"error","error":{"type":"overloaded_error","message":"overloaded"}}),
            ),
        ]))
        .await;
        assert!(error_event.error.unwrap().contains("overloaded"));
        assert!(error_event.tool_calls.is_empty());

        let max_tokens = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"半截"}})),
            &sse(&json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}})),
            &sse(&json!({"type":"message_stop"})),
        ]))
        .await;
        assert_eq!(max_tokens.text, "半截");
        assert!(max_tokens.error.unwrap().contains("max_tokens"));
        assert!(max_tokens.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_requires_message_stop_and_valid_tool_arguments() {
        let no_stop = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"半截"}})),
            &sse(&json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}})),
        ]))
        .await;
        assert_eq!(no_stop.text, "半截");
        assert!(
            no_stop.error.is_some(),
            "EOF without message_stop must fail"
        );

        let truncated_tool = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"type":"content_block_start","index":0,"content_block":{
                "type":"tool_use","id":"toolu_1","name":"web_search","input":{}
            }})),
            &sse(&json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}})),
            &sse(&json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}})),
            &sse(&json!({"type":"message_stop"})),
        ]))
        .await;
        assert!(truncated_tool.error.is_some());
        assert!(truncated_tool.tool_calls.is_empty());

        let wrong_type = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"type":"content_block_start","index":0,"content_block":{
                "type":"tool_use","id":"toolu_1","name":"web_search","input":{}
            }})),
            &sse(&json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"[1]"}})),
            &sse(&json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}})),
            &sse(&json!({"type":"message_stop"})),
        ]))
        .await;
        assert!(wrong_type.error.is_some());
        assert!(wrong_type.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn complete_turn_validates_stop_reason_and_tool_input() {
        let ok = complete(MockResponse::json(&json!({
            "stop_reason": "tool_use",
            "content": [
                {"type":"text","text":"查一下"},
                {"type":"tool_use","id":"toolu_1","name":"get_time","input":{}}
            ]
        })))
        .await
        .unwrap();
        assert_eq!(ok.text, "查一下");
        assert_eq!(ok.tool_calls[0].arguments, json!({}));

        let truncated = complete(MockResponse::json(&json!({
            "stop_reason": "max_tokens",
            "content": [{"type":"text","text":"半截"}]
        })))
        .await;
        assert!(truncated.is_err());

        let missing_stop = complete(MockResponse::json(&json!({
            "content": [{"type":"text","text":"没有终止原因"}]
        })))
        .await;
        assert!(missing_stop.is_err());

        let bad_input = complete(MockResponse::json(&json!({
            "stop_reason": "tool_use",
            "content": [{"type":"tool_use","id":"toolu_1","name":"web_search","input":"oops"}]
        })))
        .await;
        assert!(bad_input.is_err());

        let missing_name = complete(MockResponse::json(&json!({
            "stop_reason": "tool_use",
            "content": [{"type":"tool_use","id":"toolu_1","input":{}}]
        })))
        .await;
        assert!(missing_name.is_err());
    }

    #[tokio::test]
    async fn empty_message_list_is_rejected_instead_of_sending_hi() {
        let server = MockServer::start(vec![MockResponse::json(&json!({}))]).await;
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: String::new(),
            messages: Vec::new(),
            tools: Vec::new(),
        };
        let err = match stream_chat(
            reqwest::Client::new(),
            server.provider(ProviderProtocol::Anthropic),
            "mock-model".to_string(),
            None,
            req.clone(),
        )
        .await
        {
            Ok(_) => panic!("empty messages must be rejected"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "Anthropic 请求缺少消息内容");
        assert!(server.request_bodies().await.is_empty());
        assert!(
            complete_turn(
                &reqwest::Client::new(),
                &server.provider(ProviderProtocol::Anthropic),
                "mock-model",
                None,
                &req,
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn build_messages_uses_image_blocks_and_keeps_alternation() {
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: String::new(),
            messages: vec![
                ChatTurn::text("user", "第一句"),
                ChatTurn::with_images(
                    "user",
                    "第二句带图",
                    vec![TurnImage {
                        mime_type: "image/png".to_string(),
                        data_base64: "QUJD".to_string(),
                    }],
                ),
            ],
            tools: Vec::new(),
        };
        let out = build_messages(&req);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0]["role"], "user");
        let blocks = out[0]["content"].as_array().unwrap();
        assert_eq!(blocks[0]["type"], "text");
        assert_eq!(blocks[0]["text"], "第一句");
        assert_eq!(blocks[1]["type"], "image");
        assert_eq!(blocks[1]["source"]["type"], "base64");
        assert_eq!(blocks[1]["source"]["media_type"], "image/png");
        assert_eq!(blocks[1]["source"]["data"], "QUJD");
        assert_eq!(blocks[2]["type"], "text");
        assert_eq!(blocks[2]["text"], "第二句带图");
    }
}
