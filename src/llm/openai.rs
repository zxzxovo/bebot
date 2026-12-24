use std::collections::BTreeMap;

use async_stream::try_stream;
use base64::Engine;
use reqwest::Client;
use serde_json::{Value, json};

use super::{endpoint, extract_error_msg};
use crate::core::llm::{
    GeneratedImage, LlmRequest, LlmStream, LlmStreamEvent, LlmToolCall, LlmTurnOutput,
    PendingToolCall, SseFrame, SsePump, ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::{ModelConfigDto, ReasoningEffort};

fn build_messages(req: &LlmRequest) -> Vec<Value> {
    let mut out = Vec::with_capacity(req.messages.len() + 1);
    if !req.system_prompt.trim().is_empty() {
        out.push(json!({
            "role": "system",
            "content": req.system_prompt,
        }));
    }
    for m in &req.messages {
        if m.role == "tool" {
            out.push(json!({
                "role": "tool",
                "tool_call_id": m.tool_call_id.as_deref().unwrap_or("call_0"),
                "content": m.content,
            }));
        } else if m.role == "assistant" && !m.tool_calls.is_empty() {
            let calls: Vec<Value> = m
                .tool_calls
                .iter()
                .map(|c| {
                    json!({
                        "id": c.id,
                        "type": "function",
                        "function": {
                            "name": c.name,
                            "arguments": c.arguments.to_string(),
                        }
                    })
                })
                .collect();
            let mut msg = json!({
                "role": "assistant",
                "tool_calls": calls,
            });
            if !m.content.is_empty() {
                msg["content"] = Value::String(m.content.clone());
            } else {
                msg["content"] = Value::Null;
            }
            out.push(msg);
        } else if m.role == "user" && !m.images.is_empty() {
            let mut parts = Vec::new();
            if !m.content.trim().is_empty() {
                parts.push(json!({ "type": "text", "text": m.content }));
            }
            for img in &m.images {
                parts.push(json!({
                    "type": "image_url",
                    "image_url": { "url": img.data_url() },
                }));
            }
            out.push(json!({
                "role": "user",
                "content": parts,
            }));
        } else {
            out.push(json!({
                "role": m.role,
                "content": m.content,
            }));
        }
    }
    out
}

fn build_tools(tools: &[ToolSpec]) -> Vec<Value> {
    tools
        .iter()
        .map(|t| {
            json!({
                "type": "function",
                "function": {
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.parameters,
                }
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
        body["reasoning_effort"] = Value::String(effort.to_string());
    }

    if let Some(max_out) = cfg.max_output_tokens.filter(|&v| v > 0) {
        body["max_tokens"] = json!(max_out);
    }
}

/// The Chat Completions request body. Streaming and completing share every field, so the two
/// paths differ only in the `stream` flag and cannot drift apart.
fn build_request_body(
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
    stream: bool,
) -> Value {
    let mut body = json!({
        "model": model,
        "messages": build_messages(req),
        "stream": stream,
    });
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
    let url = endpoint(&provider.base_url, "/chat/completions");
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
        let mut partial_calls: BTreeMap<usize, PendingToolCall> = BTreeMap::new();
        let mut finish_reason: Option<String> = None;
        let mut saw_done = false;

        while let Some(frame) = pump.next_frame().await {
            let frame = frame?;
            for delta in apply_openai_frame(
                &frame,
                &mut partial_calls,
                &mut finish_reason,
                &mut saw_done,
            )? {
                yield LlmStreamEvent::TextDelta(delta);
            }
            if finish_reason.is_some() || saw_done {
                break;
            }
        }

        validate_openai_finish_reason(finish_reason.as_deref(), saw_done)?;

        let mut finalized = Vec::with_capacity(partial_calls.len());
        for (idx, pending) in partial_calls {
            finalized.push(pending.finish(format!("call_{idx}"))?);
        }
        if !finalized.is_empty() {
            yield LlmStreamEvent::ToolCalls(finalized);
        }
    };

    Ok(Box::pin(stream))
}

/// Consume one SSE frame, returning the text deltas it carries. `[DONE]` is the completion
/// sentinel, an `error` object is an upstream failure and malformed JSON is an error.
fn apply_openai_frame(
    frame: &SseFrame,
    partial_calls: &mut BTreeMap<usize, PendingToolCall>,
    finish_reason: &mut Option<String>,
    saw_done: &mut bool,
) -> AppResult<Vec<String>> {
    let payload = frame.data.trim();
    if payload.is_empty() {
        return Ok(Vec::new());
    }
    if payload == "[DONE]" {
        *saw_done = true;
        return Ok(Vec::new());
    }
    if *saw_done {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(payload)
        .map_err(|err| AppError::Upstream(format!("OpenAI 流数据不是有效的 JSON：{err}")))?;
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Upstream(format!(
            "OpenAI 流返回错误：{}",
            error_message(error)
        )));
    }

    let mut deltas = Vec::new();
    if let Some(delta) = val
        .pointer("/choices/0/delta/content")
        .and_then(|v| v.as_str())
        && !delta.is_empty()
    {
        deltas.push(delta.to_string());
    }
    if let Some(reason) = val
        .pointer("/choices/0/finish_reason")
        .and_then(|v| v.as_str())
    {
        *finish_reason = Some(reason.to_string());
    }
    if let Some(tcs) = val
        .pointer("/choices/0/delta/tool_calls")
        .and_then(|v| v.as_array())
    {
        for (fallback_idx, tc) in tcs.iter().enumerate() {
            let idx = tc
                .get("index")
                .and_then(|v| v.as_u64())
                .map(|n| n as usize)
                .unwrap_or(fallback_idx);
            let entry = partial_calls.entry(idx).or_default();
            if let Some(id) = tc.get("id").and_then(|v| v.as_str())
                && !id.is_empty()
            {
                entry.id = id.to_string();
            }
            if let Some(name) = tc.pointer("/function/name").and_then(|v| v.as_str())
                && !name.is_empty()
            {
                entry.name.push_str(name);
            }
            match tc.pointer("/function/arguments") {
                Some(Value::String(part)) => entry.push_arguments(part),
                Some(Value::Null) | None => {}
                Some(_) => {
                    return Err(AppError::Upstream(
                        "OpenAI 工具调用参数不是字符串".to_string(),
                    ));
                }
            }
        }
    }
    Ok(deltas)
}

fn validate_openai_finish_reason(reason: Option<&str>, saw_done: bool) -> AppResult<()> {
    match reason {
        Some("stop") | Some("tool_calls") | Some("function_call") => Ok(()),
        Some("length") => Err(AppError::Upstream(
            "OpenAI 回复被截断（finish_reason=length）".to_string(),
        )),
        Some("content_filter") => Err(AppError::Upstream(
            "OpenAI 回复被内容过滤中断（finish_reason=content_filter）".to_string(),
        )),
        Some(other) => Err(AppError::Upstream(format!(
            "OpenAI 回复异常结束（finish_reason={other}）"
        ))),
        None if saw_done => Ok(()),
        None => Err(AppError::Upstream(
            "OpenAI 流在收到 finish_reason 或 [DONE] 之前中断".to_string(),
        )),
    }
}

fn error_message(value: &Value) -> String {
    value
        .get("message")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .unwrap_or_else(|| value.to_string())
}

pub async fn complete_turn(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
) -> AppResult<LlmTurnOutput> {
    let url = endpoint(&provider.base_url, "/chat/completions");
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
    parse_chat_completion(&val)
}

/// Validate a non-streaming Chat Completions payload: an upstream `error` object, a missing
/// or non-success `finish_reason`, and tool calls whose arguments are missing or invalid are
/// all explicit errors so partial output is never treated as a complete reply.
pub fn parse_chat_completion(val: &Value) -> AppResult<LlmTurnOutput> {
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Upstream(format!(
            "OpenAI 响应返回错误：{}",
            error_message(error)
        )));
    }
    let choice = val
        .pointer("/choices/0")
        .ok_or_else(|| AppError::Upstream("OpenAI 响应缺少 choices".to_string()))?;
    let finish_reason = choice
        .get("finish_reason")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Upstream("OpenAI 响应缺少 finish_reason".to_string()))?;
    validate_openai_finish_reason(Some(finish_reason), false)?;

    let text = choice
        .pointer("/message/content")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();

    let mut tool_calls = Vec::new();
    if let Some(arr) = choice
        .pointer("/message/tool_calls")
        .and_then(|v| v.as_array())
    {
        for (idx, tc) in arr.iter().enumerate() {
            let function = tc
                .get("function")
                .ok_or_else(|| AppError::Upstream("OpenAI 工具调用缺少 function".to_string()))?;
            let name = function
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|n| !n.is_empty())
                .ok_or_else(|| AppError::Upstream("OpenAI 工具调用缺少名称".to_string()))?;
            let id = tc
                .get("id")
                .and_then(|v| v.as_str())
                .map(ToString::to_string)
                .unwrap_or_else(|| format!("call_{idx}"));
            let arguments = match function.get("arguments") {
                Some(Value::String(raw)) => crate::core::llm::parse_tool_arguments(raw)?,
                Some(Value::Object(map)) => Value::Object(map.clone()),
                Some(_) => {
                    return Err(AppError::Upstream(
                        "OpenAI 工具调用参数必须是 JSON 对象".to_string(),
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
    }

    Ok(LlmTurnOutput { text, tool_calls })
}

pub async fn generate_image(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    prompt: &str,
    size: Option<&str>,
) -> AppResult<GeneratedImage> {
    let url = endpoint(&provider.base_url, "/images/generations");
    let mut body = json!({
        "model": model,
        "prompt": prompt,
        "n": 1,
        "size": size.unwrap_or("1024x1024"),
    });
    // Many OpenAI-compatible image providers accept response_format; omit if model is gpt-image-*
    if !model.to_lowercase().contains("gpt-image") {
        body["response_format"] = Value::String("b64_json".to_string());
    }

    let mut builder = client.post(&url).json(&body);
    if !provider.api_key.trim().is_empty() {
        builder = builder.bearer_auth(provider.api_key.trim());
    }

    let resp = builder.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "生图接口 HTTP {status}: {}",
            extract_error_msg(&text)
        )));
    }

    let val: Value = resp.json().await?;
    let first = val
        .pointer("/data/0")
        .ok_or_else(|| AppError::Upstream("生图接口未返回图片数据".to_string()))?;

    let revised_prompt = first
        .get("revised_prompt")
        .and_then(|v| v.as_str())
        .map(ToString::to_string);

    if let Some(b64) = first.get("b64_json").and_then(|v| v.as_str()) {
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(b64.trim())
            .map_err(|e| AppError::Upstream(format!("图片 Base64 解码失败: {e}")))?;
        return Ok(GeneratedImage {
            bytes,
            mime_type: "image/png".to_string(),
            revised_prompt,
        });
    }

    if let Some(img_url) = first.get("url").and_then(|v| v.as_str()) {
        let img_resp = client.get(img_url).send().await?;
        if !img_resp.status().is_success() {
            return Err(AppError::Upstream(format!(
                "下载生成图片失败: HTTP {}",
                img_resp.status()
            )));
        }
        let mime_type = img_resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("image/png")
            .split(';')
            .next()
            .unwrap_or("image/png")
            .to_string();
        let bytes = img_resp.bytes().await?.to_vec();
        return Ok(GeneratedImage {
            bytes,
            mime_type,
            revised_prompt,
        });
    }

    Err(AppError::Upstream(
        "生图返回中缺少 b64_json 或 url".to_string(),
    ))
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    let models_url = endpoint(&provider.base_url, "/models");
    let mut builder = client.get(&models_url);
    if !provider.api_key.trim().is_empty() {
        builder = builder.bearer_auth(provider.api_key.trim());
    }

    let resp = builder.send().await?;
    if resp.status().is_success() {
        return Ok("接口连通正常".to_string());
    }

    // Fallback: try minimal chat completion if /models is unsupported
    if let Some(first_model) = provider.models.first() {
        let probe_url = endpoint(&provider.base_url, "/chat/completions");
        let body = json!({
            "model": first_model,
            "messages": [{ "role": "user", "content": "ping" }],
            "max_tokens": 4,
            "stream": false,
        });
        let mut probe = client.post(&probe_url).json(&body);
        if !provider.api_key.trim().is_empty() {
            probe = probe.bearer_auth(provider.api_key.trim());
        }
        let probe_resp = probe.send().await?;
        if probe_resp.status().is_success() {
            return Ok(format!("模型 {first_model} 调用测试通过"));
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
    use crate::core::llm::{ChatTurn, TurnImage};
    use crate::types::{ProviderProtocol, ReasoningRequestFormat};

    /// `reasoning_request_format` has no OpenAI Chat Completions counterpart for the
    /// `thinking` shape, so this adapter ignores it. All three settings must build one body.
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
            let mut body = json!({ "model": "gpt-5.6-sol", "messages": [] });
            apply_model_options(&mut body, Some(&cfg), false);
            bodies.push(body);
        }
        assert_eq!(bodies[0], bodies[1]);
        assert_eq!(bodies[0], bodies[2]);
        assert_eq!(bodies[0]["reasoning_effort"], "medium");
    }

    /// `tool_call = false` must remove the tool list and stop asking for tool use.
    #[test]
    fn tool_call_false_removes_tools_and_tool_choice() {
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "test");

        cfg.tool_call = true;
        let mut body = json!({ "model": "gpt-5.6-sol", "messages": [], "tools": [{}] });
        apply_model_options(&mut body, Some(&cfg), true);
        assert!(body.get("tools").is_some());
        assert_eq!(body["tool_choice"], "auto");

        cfg.tool_call = false;
        let mut body = json!({ "model": "gpt-5.6-sol", "messages": [], "tools": [{}] });
        apply_model_options(&mut body, Some(&cfg), true);
        assert!(body.get("tools").is_none());
        assert!(body.get("tool_choice").is_none());
    }

    fn sse(payload: &Value) -> String {
        format!("data: {}\n\n", payload)
    }

    async fn start_and_collect(response: MockResponse) -> StreamOutcome {
        let server = MockServer::start(vec![response]).await;
        let stream = stream_chat(
            reqwest::Client::new(),
            server.provider(ProviderProtocol::OpenaiCompletions),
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
            &server.provider(ProviderProtocol::OpenaiCompletions),
            "mock-model",
            None,
            &chat_request("你好"),
        )
        .await
    }

    #[tokio::test]
    async fn stream_parses_text_and_survives_a_split_inside_a_multibyte_char() {
        let body = format!(
            "{}data: [DONE]\n\n",
            sse(&json!({"choices":[{"delta":{"content":"你好世界"},"finish_reason":"stop"}]}))
        );
        // Split in the middle of the UTF-8 encoding of 好.
        let cut = body.find('好').unwrap() + 1;
        let outcome = start_and_collect(MockResponse::sse_bytes(bytes_split(&body, cut))).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.text, "你好世界");
        assert!(outcome.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_accumulates_tool_call_arguments_across_chunks() {
        let chunks = [
            sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"name":"web_search","arguments":"{\"que"}}
            ]}}]})),
            sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"function":{"arguments":"ry\":\"天气\"}"}}
            ]}}]})),
            sse(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
            "data: [DONE]\n\n".to_string(),
        ];
        let outcome = start_and_collect(MockResponse::sse(
            &chunks.iter().map(String::as_str).collect::<Vec<_>>(),
        ))
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].id, "call_a");
        assert_eq!(outcome.tool_calls[0].name, "web_search");
        assert_eq!(outcome.tool_calls[0].arguments["query"], "天气");
    }

    #[tokio::test]
    async fn stream_isolates_interleaved_tool_calls_by_index() {
        let chunks = [
            sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"name":"web_search","arguments":"{\"query\":"}},
                {"index":1,"id":"call_b","function":{"name":"fetch_url","arguments":"{\"url\":"}}
            ]}}]})),
            sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":1,"function":{"arguments":"\"https://a.test\"}"}},
                {"index":0,"function":{"arguments":"\"天气\"}"}}
            ]}}]})),
            sse(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ];
        let outcome = start_and_collect(MockResponse::sse(
            &chunks.iter().map(String::as_str).collect::<Vec<_>>(),
        ))
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.tool_calls.len(), 2);
        assert_eq!(outcome.tool_calls[0].name, "web_search");
        assert_eq!(outcome.tool_calls[0].arguments["query"], "天气");
        assert_eq!(outcome.tool_calls[1].name, "fetch_url");
        assert_eq!(outcome.tool_calls[1].arguments["url"], "https://a.test");
    }

    #[tokio::test]
    async fn stream_reports_upstream_error_object() {
        let outcome = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "error": {"message": "rate limited"}
        }))]))
        .await;
        let error = outcome.error.expect("should fail");
        assert!(error.contains("rate limited"), "{error}");
        assert!(outcome.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_reports_truncated_text_without_terminal_event() {
        let outcome = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "choices": [{"delta": {"content": "只写了一半"}}]
        }))]))
        .await;
        assert_eq!(outcome.text, "只写了一半");
        assert!(
            outcome.error.is_some(),
            "EOF without finish_reason must fail"
        );
        assert!(outcome.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_reports_length_and_content_filter_as_errors() {
        for reason in ["length", "content_filter"] {
            let outcome = start_and_collect(MockResponse::sse(&[
                &sse(&json!({"choices":[{"delta":{"content":"半截"}}]})),
                &sse(&json!({"choices":[{"delta":{},"finish_reason":reason}]})),
            ]))
            .await;
            assert!(outcome.error.is_some(), "{reason} must fail");
            assert!(outcome.tool_calls.is_empty());
        }
    }

    #[tokio::test]
    async fn stream_reports_interrupted_tool_arguments_and_empty_name() {
        let truncated = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"name":"web_search","arguments":"{\"query\":\"半"}}
            ]}}]})),
            &sse(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ]))
        .await;
        assert!(truncated.error.is_some());
        assert!(truncated.tool_calls.is_empty());

        let missing_name = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"arguments":"{}"}}
            ]}}]})),
            &sse(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ]))
        .await;
        assert!(missing_name.error.is_some());
        assert!(missing_name.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_distinguishes_empty_arguments_missing_arguments_and_wrong_type() {
        let empty_object = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"name":"get_time","arguments":""}}
            ]}}]})),
            &sse(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ]))
        .await;
        assert!(empty_object.error.is_none(), "{:?}", empty_object.error);
        assert_eq!(empty_object.tool_calls.len(), 1);
        assert_eq!(empty_object.tool_calls[0].arguments, json!({}));

        let missing = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"name":"get_time"}}
            ]}}]})),
            &sse(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ]))
        .await;
        assert!(missing.error.is_some(), "missing arguments must fail");
        assert!(missing.tool_calls.is_empty());

        let wrong_type = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"choices":[{"delta":{"tool_calls":[
                {"index":0,"id":"call_a","function":{"name":"get_time","arguments":"[1,2]"}}
            ]}}]})),
            &sse(&json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ]))
        .await;
        assert!(wrong_type.error.is_some(), "non-object arguments must fail");
        assert!(wrong_type.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_accepts_done_sentinel_without_finish_reason() {
        let outcome = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"choices":[{"delta":{"content":"好了"}}]})),
            "data: [DONE]\n\n",
        ]))
        .await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.text, "好了");
    }

    #[tokio::test]
    async fn complete_turn_validates_finish_reason_and_tool_arguments() {
        let ok = complete(MockResponse::json(&json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {
                    "content": "查一下",
                    "tool_calls": [{
                        "id": "call_a",
                        "function": {"name": "web_search", "arguments": "{\"query\":\"天气\"}"}
                    }]
                }
            }]
        })))
        .await
        .unwrap();
        assert_eq!(ok.text, "查一下");
        assert_eq!(ok.tool_calls[0].arguments["query"], "天气");

        let empty_args = complete(MockResponse::json(&json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {"content": null, "tool_calls": [
                    {"id": "call_a", "function": {"name": "get_time", "arguments": ""}}
                ]}
            }]
        })))
        .await
        .unwrap();
        assert_eq!(empty_args.tool_calls[0].arguments, json!({}));

        let length = complete(MockResponse::json(&json!({
            "choices": [{"finish_reason": "length", "message": {"content": "半截"}}]
        })))
        .await;
        assert!(length.is_err());

        let missing_reason = complete(MockResponse::json(&json!({
            "choices": [{"message": {"content": "半截"}}]
        })))
        .await;
        assert!(missing_reason.is_err());

        let bad_args = complete(MockResponse::json(&json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {"tool_calls": [
                    {"id": "call_a", "function": {"name": "web_search", "arguments": "{oops"}}
                ]}
            }]
        })))
        .await;
        assert!(bad_args.is_err());

        let non_object_args = complete(MockResponse::json(&json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {"tool_calls": [
                    {"id": "call_a", "function": {"name": "web_search", "arguments": "42"}}
                ]}
            }]
        })))
        .await;
        assert!(non_object_args.is_err());

        let missing_args = complete(MockResponse::json(&json!({
            "choices": [{
                "finish_reason": "tool_calls",
                "message": {"tool_calls": [
                    {"id": "call_a", "function": {"name": "web_search"}}
                ]}
            }]
        })))
        .await;
        assert!(missing_args.is_err());
    }

    #[test]
    fn build_messages_serializes_user_images_as_content_parts() {
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: "sys".to_string(),
            messages: vec![
                ChatTurn::with_images(
                    "user",
                    "看看这个",
                    vec![TurnImage {
                        mime_type: "image/png".to_string(),
                        data_base64: "QUJD".to_string(),
                    }],
                ),
                ChatTurn::text("user", "纯文本"),
            ],
            tools: Vec::new(),
        };
        let out = build_messages(&req);
        assert_eq!(out[0]["role"], "system");
        let parts = out[1]["content"].as_array().unwrap();
        assert_eq!(parts[0]["type"], "text");
        assert_eq!(parts[0]["text"], "看看这个");
        assert_eq!(parts[1]["type"], "image_url");
        assert_eq!(parts[1]["image_url"]["url"], "data:image/png;base64,QUJD");
        assert_eq!(out[2]["content"], "纯文本");
    }
}
