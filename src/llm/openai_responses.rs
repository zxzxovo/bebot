use async_stream::try_stream;
use reqwest::Client;
use serde_json::{Value, json};

use super::{endpoint, extract_error_msg};
use crate::core::llm::{
    LlmRequest, LlmStream, LlmStreamEvent, LlmToolCall, LlmTurnOutput, PendingToolCall, SseFrame,
    SsePump, ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::{ModelConfigDto, ReasoningEffort};

fn build_input(req: &LlmRequest) -> Vec<Value> {
    let mut items = Vec::with_capacity(req.messages.len());
    for m in &req.messages {
        if m.role == "tool" {
            items.push(json!({
                "type": "function_call_output",
                "call_id": m.tool_call_id.as_deref().unwrap_or("call_0"),
                "output": m.content,
            }));
        } else if m.role == "assistant" && !m.tool_calls.is_empty() {
            if !m.content.trim().is_empty() {
                items.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": m.content,
                }));
            }
            for call in &m.tool_calls {
                items.push(json!({
                    "type": "function_call",
                    "call_id": call.id,
                    "name": call.name,
                    "arguments": call.arguments.to_string(),
                }));
            }
        } else {
            let role = if m.role == "assistant" {
                "assistant"
            } else {
                "user"
            };
            if role == "user" && !m.images.is_empty() {
                let mut content = Vec::new();
                if !m.content.trim().is_empty() {
                    content.push(json!({ "type": "input_text", "text": m.content }));
                }
                for img in &m.images {
                    content.push(json!({
                        "type": "input_image",
                        "image_url": img.data_url(),
                    }));
                }
                items.push(json!({
                    "type": "message",
                    "role": role,
                    "content": content,
                }));
            } else {
                items.push(json!({
                    "type": "message",
                    "role": role,
                    "content": m.content,
                }));
            }
        }
    }
    items
}

fn build_tools(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "name": t.name,
                "description": t.description,
                "parameters": t.parameters,
            })
        })
        .collect()
}

fn apply_model_options(body: &mut Value, cfg: Option<&ModelConfigDto>, has_tools: bool) {
    let Some(cfg) = cfg else {
        if has_tools {
            body["tool_choice"] = Value::String("auto".to_string());
        }
        return;
    };

    if has_tools && cfg.tool_call {
        body["tool_choice"] = Value::String("auto".to_string());
    } else if !cfg.tool_call
        && let Some(obj) = body.as_object_mut()
    {
        obj.remove("tools");
    }

    if cfg.reasoning
        && cfg.default_reasoning_effort != ReasoningEffort::None
        && let Some(effort) = cfg.default_reasoning_effort.as_api_str()
    {
        body["reasoning"] = json!({ "effort": effort });
    }

    if let Some(max_out) = cfg.max_output_tokens.filter(|&v| v > 0) {
        body["max_output_tokens"] = json!(max_out);
    }
}

/// The Responses request body. Streaming and completing share every field, so the two paths
/// differ only in the `stream` flag and cannot drift apart.
fn build_request_body(
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
    stream: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "input": build_input(req),
        "stream": stream,
    });
    if !req.system_prompt.trim().is_empty() {
        body["instructions"] = Value::String(req.system_prompt.clone());
    }
    let tools_allowed = model_cfg.map(|c| c.tool_call).unwrap_or(true);
    if tools_allowed && !req.tools.is_empty() {
        body["tools"] = Value::Array(build_tools(&req.tools));
    }
    apply_model_options(&mut body, model_cfg, !req.tools.is_empty());
    body
}

pub async fn stream_chat(
    client: Client,
    provider: ProviderRecord,
    model: String,
    model_cfg: Option<ModelConfigDto>,
    req: LlmRequest,
) -> AppResult<LlmStream> {
    let url = endpoint(&provider.base_url, "/responses");
    let body = build_request_body(&model, model_cfg.as_ref(), &req, true);

    let mut builder = client.post(&url).json(&body);
    if !provider.api_key.trim().is_empty() {
        builder = builder.bearer_auth(provider.api_key.trim());
    }

    let resp = builder.send().await?;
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
        let mut state = ResponsesStreamState::default();

        while let Some(frame) = pump.next_frame().await {
            let frame = frame?;
            for delta in apply_responses_frame(&mut state, &frame)? {
                yield LlmStreamEvent::TextDelta(delta);
            }
            if state.saw_terminal {
                break;
            }
        }

        if !state.saw_terminal {
            Err(AppError::Upstream(
                "Responses 流在 response.completed 之前中断".to_string(),
            ))?;
        }

        let mut finalized = Vec::with_capacity(state.calls.len());
        for (idx, call) in state.calls.into_iter().enumerate() {
            finalized.push(call.pending.finish(format!("call_{idx}"))?);
        }
        if !finalized.is_empty() {
            yield LlmStreamEvent::ToolCalls(finalized);
        }
    };

    Ok(Box::pin(stream))
}

struct ResponsesCall {
    item_id: String,
    call_id: String,
    pending: PendingToolCall,
}

#[derive(Default)]
struct ResponsesStreamState {
    calls: Vec<ResponsesCall>,
    saw_terminal: bool,
}

fn find_call_index(state: &ResponsesStreamState, key: &str) -> Option<usize> {
    if key.is_empty() {
        return None;
    }
    state
        .calls
        .iter()
        .position(|call| call.item_id == key || call.call_id == key || call.pending.id == key)
}

fn event_call_key(val: &Value) -> &str {
    val.get("item_id")
        .or_else(|| val.get("call_id"))
        .and_then(|v| v.as_str())
        .unwrap_or_default()
}

/// Register or update a `function_call` item. `authoritative` marks events that carry the
/// complete arguments (`output_item.done`, `response.completed`): their value replaces the
/// streamed deltas instead of being appended to them.
fn register_function_call(
    state: &mut ResponsesStreamState,
    item: &Value,
    authoritative: bool,
) -> AppResult<()> {
    let item_id = item
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let call_id = item
        .get("call_id")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let name = item
        .get("name")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let existing = find_call_index(state, &item_id).or_else(|| find_call_index(state, &call_id));
    let index = match existing {
        Some(index) => index,
        None => {
            state.calls.push(ResponsesCall {
                item_id: item_id.clone(),
                call_id: call_id.clone(),
                pending: PendingToolCall::default(),
            });
            state.calls.len() - 1
        }
    };
    let call = &mut state.calls[index];
    if call.item_id.is_empty() && !item_id.is_empty() {
        call.item_id = item_id;
    }
    if !call_id.is_empty() {
        call.call_id = call_id.clone();
        call.pending.id = call_id;
    }
    if !name.is_empty() {
        call.pending.name = name;
    }
    match item.get("arguments") {
        Some(Value::String(raw)) if authoritative => call.pending.set_final_arguments(raw),
        Some(Value::String(raw)) if !raw.is_empty() => call.pending.push_arguments(raw),
        Some(Value::String(_)) => call.pending.mark_arguments_present(),
        Some(Value::Object(map)) => call
            .pending
            .set_final_arguments(&Value::Object(map.clone()).to_string()),
        None => {}
        Some(_) => {
            return Err(AppError::Upstream(
                "Responses 工具调用参数不是字符串或 JSON 对象".to_string(),
            ));
        }
    }
    Ok(())
}

fn apply_responses_frame(
    state: &mut ResponsesStreamState,
    frame: &SseFrame,
) -> AppResult<Vec<String>> {
    let payload = frame.data.trim();
    if payload.is_empty() || payload == "[DONE]" {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(payload)
        .map_err(|err| AppError::Upstream(format!("Responses 流数据不是有效的 JSON：{err}")))?;
    let ev_type = val
        .get("type")
        .and_then(|v| v.as_str())
        .filter(|event| !event.is_empty())
        .ok_or_else(|| AppError::Upstream("Responses 流事件缺少字符串 type".to_string()))?;
    if let Some(event) = frame.event.as_deref().filter(|event| !event.is_empty())
        && event != ev_type
    {
        return Err(AppError::Upstream(format!(
            "Responses SSE event 与 type 不一致：event={event}, type={ev_type}"
        )));
    }
    match ev_type {
        "response.output_text.delta" => {
            let delta = val
                .get("delta")
                .and_then(|v| v.as_str())
                .unwrap_or_default();
            Ok(if delta.is_empty() {
                Vec::new()
            } else {
                vec![delta.to_string()]
            })
        }
        "response.output_item.added" => {
            if let Some(item) = function_call_item(&val) {
                register_function_call(state, item, false)?;
            }
            Ok(Vec::new())
        }
        "response.output_item.done" => {
            if let Some(item) = function_call_item(&val) {
                register_function_call(state, item, true)?;
            }
            Ok(Vec::new())
        }
        "response.function_call_arguments.delta" => {
            let key = event_call_key(&val);
            let index = find_call_index(state, key).ok_or_else(|| {
                AppError::Upstream(format!("Responses 流收到未知工具调用的参数增量：{key}"))
            })?;
            let delta = val.get("delta").and_then(|v| v.as_str()).ok_or_else(|| {
                AppError::Upstream("Responses 工具参数 delta 缺失或不是字符串".to_string())
            })?;
            state.calls[index].pending.push_arguments(delta);
            Ok(Vec::new())
        }
        "response.function_call_arguments.done" => {
            let key = event_call_key(&val);
            let index = find_call_index(state, key).ok_or_else(|| {
                AppError::Upstream(format!("Responses 流收到未知工具调用的参数结果：{key}"))
            })?;
            let arguments = val
                .get("arguments")
                .and_then(|v| v.as_str())
                .ok_or_else(|| {
                    AppError::Upstream("Responses 工具参数 arguments 缺失或不是字符串".to_string())
                })?;
            state.calls[index].pending.set_final_arguments(arguments);
            Ok(Vec::new())
        }
        "response.completed" => {
            let response = val
                .get("response")
                .ok_or_else(|| AppError::Upstream("Responses 完成事件缺少 response".to_string()))?;
            validate_responses_status(response)?;
            if let Some(items) = response.get("output").and_then(|v| v.as_array()) {
                for item in items {
                    if item.get("type").and_then(|v| v.as_str()) == Some("function_call") {
                        register_function_call(state, item, true)?;
                    }
                }
            }
            state.saw_terminal = true;
            Ok(Vec::new())
        }
        "response.incomplete" => {
            let reason = val
                .pointer("/response/incomplete_details/reason")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            Err(AppError::Upstream(format!(
                "Responses 回复不完整（reason={reason}）"
            )))
        }
        "response.failed" => {
            let msg = val
                .pointer("/response/error/message")
                .or_else(|| val.pointer("/error/message"))
                .or_else(|| val.pointer("/message"))
                .and_then(|v| v.as_str())
                .unwrap_or("Responses 回复失败");
            Err(AppError::Upstream(format!("Responses 返回失败：{msg}")))
        }
        "error" => {
            let msg = val
                .pointer("/error/message")
                .or_else(|| val.pointer("/message"))
                .and_then(|v| v.as_str())
                .unwrap_or("Responses 流返回错误");
            Err(AppError::Upstream(format!("Responses 流返回错误：{msg}")))
        }
        _ => Ok(Vec::new()),
    }
}

fn function_call_item(val: &Value) -> Option<&Value> {
    val.get("item")
        .filter(|item| item.get("type").and_then(|v| v.as_str()) == Some("function_call"))
}

pub async fn complete_turn(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
) -> AppResult<LlmTurnOutput> {
    let url = endpoint(&provider.base_url, "/responses");
    let body = build_request_body(model, model_cfg, req, false);

    let mut builder = client.post(&url).json(&body);
    if !provider.api_key.trim().is_empty() {
        builder = builder.bearer_auth(provider.api_key.trim());
    }

    let resp = builder.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "HTTP {status}: {}",
            extract_error_msg(&text)
        )));
    }

    let val: Value = resp.json().await?;
    parse_responses_completion(&val)
}

/// Validate a non-streaming Responses payload: top-level status must be `completed`, an
/// `error` object is an upstream failure and `incomplete` is a truncated reply.
pub fn parse_responses_completion(val: &Value) -> AppResult<LlmTurnOutput> {
    validate_responses_status(val)?;
    parse_responses_output(val)
}

fn validate_responses_status(val: &Value) -> AppResult<()> {
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        let msg = error
            .get("message")
            .and_then(|v| v.as_str())
            .map(ToString::to_string)
            .unwrap_or_else(|| error.to_string());
        return Err(AppError::Upstream(format!("Responses 返回错误：{msg}")));
    }
    match val.get("status").and_then(|v| v.as_str()) {
        Some("completed") => {}
        Some("incomplete") => {
            let reason = val
                .pointer("/incomplete_details/reason")
                .and_then(|v| v.as_str())
                .unwrap_or("unknown");
            return Err(AppError::Upstream(format!(
                "Responses 回复被截断（reason={reason}）"
            )));
        }
        Some("failed") => {
            let msg = val
                .pointer("/error/message")
                .and_then(|v| v.as_str())
                .unwrap_or("Responses 回复失败");
            return Err(AppError::Upstream(format!("Responses 回复失败：{msg}")));
        }
        Some(other) => {
            return Err(AppError::Upstream(format!(
                "Responses 回复异常结束（status={other}）"
            )));
        }
        None => {
            return Err(AppError::Upstream("Responses 响应缺少 status".to_string()));
        }
    }
    Ok(())
}

pub fn parse_responses_output(val: &Value) -> AppResult<LlmTurnOutput> {
    let mut text = String::new();
    let mut tool_calls = Vec::new();

    if let Some(items) = val.get("output").and_then(|v| v.as_array()) {
        for (idx, item) in items.iter().enumerate() {
            match item.get("type").and_then(|v| v.as_str()) {
                Some("message") => {
                    if let Some(blocks) = item.get("content").and_then(|v| v.as_array()) {
                        for block in blocks {
                            if let Some(t) = block.get("text").and_then(|v| v.as_str()) {
                                text.push_str(t);
                            }
                        }
                    }
                }
                Some("function_call") => {
                    let name = item
                        .get("name")
                        .and_then(|v| v.as_str())
                        .map(str::trim)
                        .filter(|n| !n.is_empty())
                        .ok_or_else(|| {
                            AppError::Upstream("Responses 工具调用缺少名称".to_string())
                        })?;
                    let id = item
                        .get("call_id")
                        .or_else(|| item.get("id"))
                        .and_then(|v| v.as_str())
                        .map(ToString::to_string)
                        .unwrap_or_else(|| format!("call_{idx}"));
                    let arguments = match item.get("arguments") {
                        Some(Value::String(raw)) => crate::core::llm::parse_tool_arguments(raw)?,
                        Some(Value::Object(map)) => Value::Object(map.clone()),
                        Some(_) => {
                            return Err(AppError::Upstream(
                                "Responses 工具调用参数必须是 JSON 对象".to_string(),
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
    } else if let Some(output_text) = val.get("output_text").and_then(|v| v.as_str()) {
        text.push_str(output_text);
    }

    Ok(LlmTurnOutput { text, tool_calls })
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    let models_url = endpoint(&provider.base_url, "/models");
    let mut builder = client.get(&models_url);
    if !provider.api_key.trim().is_empty() {
        builder = builder.bearer_auth(provider.api_key.trim());
    }

    let resp = builder.send().await?;
    if resp.status().is_success() {
        return Ok("接口连通正常（/models）".to_string());
    }

    if let Some(first_model) = provider.models.first() {
        let probe_url = endpoint(&provider.base_url, "/responses");
        let body = json!({
            "model": first_model,
            "input": "ping",
            "max_output_tokens": 16,
            "stream": false,
        });
        let mut probe = client.post(&probe_url).json(&body);
        if !provider.api_key.trim().is_empty() {
            probe = probe.bearer_auth(provider.api_key.trim());
        }
        let probe_resp = probe.send().await?;
        if probe_resp.status().is_success() {
            return Ok(format!("模型 {first_model} Responses 接口测试通过"));
        }
        let status = probe_resp.status();
        let text = probe_resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "HTTP {status}: {}",
            extract_error_msg(&text)
        )));
    }

    let status = resp.status();
    let text = resp.text().await.unwrap_or_default();
    Err(AppError::Upstream(format!(
        "HTTP {status}: {}",
        extract_error_msg(&text)
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::test_support::{
        MockResponse, MockServer, StreamOutcome, bytes_split, chat_request, collect_stream,
    };
    use crate::types::{ProviderProtocol, ReasoningRequestFormat};

    /// `reasoning_request_format` has no Responses counterpart for the `thinking` shape, so
    /// this adapter ignores it. All three settings must build one body.
    #[test]
    fn reasoning_request_format_does_not_change_the_request_body() {
        let mut bodies = Vec::new();
        for format in [
            ReasoningRequestFormat::Auto,
            ReasoningRequestFormat::ReasoningEffort,
            ReasoningRequestFormat::Thinking,
        ] {
            let mut cfg = ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "test");
            cfg.reasoning_request_format = format;
            let mut body = json!({ "model": "gpt-5.6-sol", "input": [] });
            apply_model_options(&mut body, Some(&cfg), false);
            bodies.push(body);
        }
        assert_eq!(bodies[0], bodies[1]);
        assert_eq!(bodies[0], bodies[2]);
        assert_eq!(bodies[0]["reasoning"]["effort"], "medium");
    }

    /// `tool_call = false` must remove the tool list and stop asking for tool use.
    #[test]
    fn tool_call_false_removes_tools_and_tool_choice() {
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "test");

        cfg.tool_call = true;
        let mut body = json!({ "model": "gpt-5.6-sol", "input": [], "tools": [{}] });
        apply_model_options(&mut body, Some(&cfg), true);
        assert!(body.get("tools").is_some());
        assert_eq!(body["tool_choice"], "auto");

        cfg.tool_call = false;
        let mut body = json!({ "model": "gpt-5.6-sol", "input": [], "tools": [{}] });
        apply_model_options(&mut body, Some(&cfg), true);
        assert!(body.get("tools").is_none());
        assert!(body.get("tool_choice").is_none());
    }

    #[test]
    fn parses_responses_output_message_and_tool_calls() {
        let sample = json!({
            "output": [
                {
                    "type": "message",
                    "role": "assistant",
                    "content": [{ "type": "output_text", "text": "先帮你查一下天气。" }]
                },
                {
                    "type": "function_call",
                    "call_id": "fc_123",
                    "name": "web_search",
                    "arguments": "{\"query\":\"深圳天气\"}"
                }
            ]
        });
        let parsed = parse_responses_output(&sample).unwrap();
        assert_eq!(parsed.text, "先帮你查一下天气。");
        assert_eq!(parsed.tool_calls.len(), 1);
        assert_eq!(parsed.tool_calls[0].id, "fc_123");
        assert_eq!(parsed.tool_calls[0].name, "web_search");
        assert_eq!(parsed.tool_calls[0].arguments["query"], "深圳天气");
    }

    fn sse(payload: &Value) -> String {
        format!("data: {}\n\n", payload)
    }

    async fn start_and_collect(response: MockResponse) -> StreamOutcome {
        let server = MockServer::start(vec![response]).await;
        let stream = stream_chat(
            reqwest::Client::new(),
            server.provider(ProviderProtocol::OpenaiResponses),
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
            &server.provider(ProviderProtocol::OpenaiResponses),
            "mock-model",
            None,
            &chat_request("你好"),
        )
        .await
    }

    #[tokio::test]
    async fn stream_streams_text_and_reconciles_arguments_once() {
        let body = [
            sse(&json!({"type":"response.output_text.delta","delta":"我先查一"})),
            sse(&json!({"type":"response.output_text.delta","delta":"下。"})),
            sse(&json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fc_1","call_id":"call_1","name":"web_search","arguments":""
            }})),
            sse(
                &json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"query\":"}),
            ),
            sse(
                &json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"\"深圳天气\"}"}),
            ),
            sse(&json!({"type":"response.output_item.done","item":{
                "type":"function_call","id":"fc_1","call_id":"call_1","name":"web_search",
                "arguments":"{\"query\":\"深圳天气\"}"
            }})),
            sse(&json!({"type":"response.completed","response":{
                "status":"completed",
                "output":[{"type":"function_call","id":"fc_1","call_id":"call_1","name":"web_search",
                    "arguments":"{\"query\":\"深圳天气\"}"}]
            }})),
        ];
        let chunks: Vec<&str> = body.iter().map(String::as_str).collect();
        let outcome = start_and_collect(MockResponse::sse(&chunks)).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.text, "我先查一下。");
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].id, "call_1");
        assert_eq!(outcome.tool_calls[0].name, "web_search");
        assert_eq!(
            outcome.tool_calls[0].arguments,
            json!({"query": "深圳天气"})
        );
    }

    #[tokio::test]
    async fn stream_keeps_delta_arguments_when_terminal_events_omit_them() {
        let body = [
            sse(&json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fc_1","call_id":"call_1","name":"get_time","arguments":""
            }})),
            sse(
                &json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
            ),
        ];
        let chunks: Vec<&str> = body.iter().map(String::as_str).collect();
        let outcome = start_and_collect(MockResponse::sse(&chunks)).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].arguments, json!({}));
    }

    #[tokio::test]
    async fn stream_survives_split_inside_multibyte_char_and_isolates_calls() {
        let body = [
            sse(&json!({"type":"response.output_text.delta","delta":"你好"})),
            sse(&json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fc_a","call_id":"call_a","name":"web_search","arguments":""
            }})),
            sse(&json!({"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"{\"query\":\"天气\"}"})),
            sse(&json!({"type":"response.completed","response":{"status":"completed","output":[]}})),
        ]
        .concat();
        let cut = body.find('你').unwrap() + 1;
        let outcome = start_and_collect(MockResponse::sse_bytes(bytes_split(&body, cut))).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.text, "你好");
        assert_eq!(outcome.tool_calls[0].arguments["query"], "天气");
    }

    #[tokio::test]
    async fn stream_isolates_interleaved_calls_by_item_id() {
        let body = [
            sse(&json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fc_a","call_id":"call_a","name":"web_search","arguments":""
            }})),
            sse(&json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fc_b","call_id":"call_b","name":"fetch_url","arguments":""
            }})),
            sse(
                &json!({"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"{\"query\":"}),
            ),
            sse(
                &json!({"type":"response.function_call_arguments.delta","item_id":"fc_b","delta":"{\"url\":"}),
            ),
            sse(
                &json!({"type":"response.function_call_arguments.delta","item_id":"fc_b","delta":"\"https://a.test\"}"}),
            ),
            sse(
                &json!({"type":"response.function_call_arguments.delta","item_id":"fc_a","delta":"\"天气\"}"}),
            ),
            sse(
                &json!({"type":"response.completed","response":{"status":"completed","output":[]}}),
            ),
        ];
        let chunks: Vec<&str> = body.iter().map(String::as_str).collect();
        let outcome = start_and_collect(MockResponse::sse(&chunks)).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.tool_calls.len(), 2);
        assert_eq!(outcome.tool_calls[0].name, "web_search");
        assert_eq!(outcome.tool_calls[0].arguments["query"], "天气");
        assert_eq!(outcome.tool_calls[1].name, "fetch_url");
        assert_eq!(outcome.tool_calls[1].arguments["url"], "https://a.test");
    }

    #[tokio::test]
    async fn stream_reports_failed_incomplete_error_and_eof() {
        let failed = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "type":"response.failed","response":{"error":{"message":"server exploded"}}
        }))]))
        .await;
        assert!(failed.error.unwrap().contains("server exploded"));
        assert!(failed.tool_calls.is_empty());

        let incomplete = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}
        }))]))
        .await;
        assert!(incomplete.error.unwrap().contains("max_output_tokens"));

        let error_event = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "type":"error","message":"bad things"
        }))]))
        .await;
        assert!(error_event.error.unwrap().contains("bad things"));

        let partial = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "type":"response.output_text.delta","delta":"半截"
        }))]))
        .await;
        assert_eq!(partial.text, "半截");
        assert!(
            partial.error.is_some(),
            "EOF without response.completed must fail"
        );
        assert!(partial.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_reports_interrupted_tool_arguments() {
        let outcome = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fc_1","call_id":"call_1","name":"web_search","arguments":""
            }})),
            &sse(&json!({"type":"response.function_call_arguments.delta","item_id":"fc_1","delta":"{\"query\":\"半"})),
            &sse(&json!({"type":"response.completed","response":{"status":"completed","output":[]}})),
        ]))
        .await;
        assert!(outcome.error.is_some());
        assert!(outcome.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn complete_turn_validates_status_and_arguments() {
        let ok = complete(MockResponse::json(&json!({
            "status": "completed",
            "output": [
                {"type":"message","content":[{"type":"output_text","text":"你好"}]},
                {"type":"function_call","call_id":"call_1","name":"get_time","arguments":""}
            ]
        })))
        .await
        .unwrap();
        assert_eq!(ok.text, "你好");
        assert_eq!(ok.tool_calls[0].arguments, json!({}));

        let incomplete = complete(MockResponse::json(&json!({
            "status": "incomplete",
            "incomplete_details": {"reason": "max_output_tokens"},
            "output": [{"type":"message","content":[{"type":"output_text","text":"半截"}]}]
        })))
        .await;
        assert!(incomplete.is_err());

        let failed = complete(MockResponse::json(&json!({
            "status": "failed",
            "error": {"message": "boom"},
            "output": []
        })))
        .await;
        assert!(failed.is_err());

        let missing_status = complete(MockResponse::json(&json!({
            "output": [{"type":"message","content":[{"type":"output_text","text":"没有状态"}]}]
        })))
        .await;
        assert!(missing_status.is_err());

        let bad_arguments = complete(MockResponse::json(&json!({
            "status": "completed",
            "output": [
                {"type":"function_call","call_id":"call_1","name":"web_search","arguments":"{oops"}
            ]
        })))
        .await;
        assert!(bad_arguments.is_err());

        let missing_arguments = complete(MockResponse::json(&json!({
            "status": "completed",
            "output": [
                {"type":"function_call","call_id":"call_1","name":"web_search"}
            ]
        })))
        .await;
        assert!(missing_arguments.is_err());

        let missing_name = complete(MockResponse::json(&json!({
            "status": "completed",
            "output": [
                {"type":"function_call","call_id":"call_1","arguments":"{}"}
            ]
        })))
        .await;
        assert!(missing_name.is_err());
    }

    #[test]
    fn build_input_serializes_images_as_input_image_parts() {
        use crate::core::llm::{ChatTurn, TurnImage};
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: String::new(),
            messages: vec![
                ChatTurn::with_images(
                    "user",
                    "图里是什么",
                    vec![TurnImage {
                        mime_type: "image/jpeg".to_string(),
                        data_base64: "QUJD".to_string(),
                    }],
                ),
                ChatTurn::text("user", "再来一句"),
            ],
            tools: Vec::new(),
        };
        let items = build_input(&req);
        let content = items[0]["content"].as_array().unwrap();
        assert_eq!(content[0]["type"], "input_text");
        assert_eq!(content[0]["text"], "图里是什么");
        assert_eq!(content[1]["type"], "input_image");
        assert_eq!(content[1]["image_url"], "data:image/jpeg;base64,QUJD");
        assert_eq!(items[1]["content"], "再来一句");
    }
}
