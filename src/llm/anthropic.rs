use std::collections::BTreeMap;

use reqwest::Client;
use serde_json::{Value, json};

use super::{
    finalize_pending_calls, parse_sse_json, parse_tool_args_field, post_json_checked,
    req_tool_name, sse_chat_stream,
};
use crate::core::llm::{
    LlmRequest, LlmStream, LlmToolCall, LlmTurnOutput, PendingToolCall, SseFrame, ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::{ModelConfigDto, ReasoningEffort};

fn messages_endpoint(base_url: &str) -> String {
    let trimmed = base_url.trim_end_matches('/');
    if trimmed.ends_with("/v1") { format!("{trimmed}/messages") } else { format!("{trimmed}/v1/messages") }
}

fn build_messages(req: &LlmRequest) -> Vec<Value> {
    let mut out: Vec<Value> = Vec::new();
    for m in &req.messages {
        if m.role == "tool" {
            let block = json!({ "type": "tool_result", "tool_use_id": m.tool_call_id.as_deref().unwrap_or("call_0"), "content": m.content });
            if let Some(last) = out.last_mut()
                && last.get("role").and_then(Value::as_str) == Some("user")
                && let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut)
            {
                arr.push(block);
                continue;
            }
            out.push(json!({ "role": "user", "content": [block] }));
            continue;
        }
        if m.role == "assistant" && !m.tool_calls.is_empty() {
            let mut blocks = Vec::new();
            if !m.content.trim().is_empty() { blocks.push(json!({ "type": "text", "text": m.content })); }
            for c in &m.tool_calls {
                blocks.push(json!({ "type": "tool_use", "id": c.id, "name": c.name, "input": c.arguments }));
            }
            out.push(json!({ "role": "assistant", "content": blocks }));
            continue;
        }
        let role = if m.role == "assistant" { "assistant" } else { "user" };
        if m.images.is_empty() {
            if let Some(last) = out.last_mut()
                && last.get("role").and_then(Value::as_str) == Some(role)
                && let Some(prev) = last.get("content").and_then(Value::as_str)
            {
                last["content"] = Value::String(format!("{prev}\n{}", m.content));
                continue;
            }
            out.push(json!({ "role": role, "content": m.content }));
            continue;
        }
        let mut blocks: Vec<Value> = m.images.iter().map(|img| {
            json!({ "type": "image", "source": { "type": "base64", "media_type": img.mime_type, "data": img.data_base64 } })
        }).collect();
        if !m.content.trim().is_empty() { blocks.push(json!({ "type": "text", "text": m.content })); }
        if let Some(last) = out.last_mut() && last.get("role").and_then(Value::as_str) == Some(role) {
            if let Some(arr) = last.get_mut("content").and_then(Value::as_array_mut) { arr.extend(blocks); continue; }
            if let Some(prev) = last.get("content").and_then(Value::as_str).map(ToString::to_string) {
                let mut merged = vec![json!({ "type": "text", "text": prev })];
                merged.extend(blocks);
                last["content"] = Value::Array(merged);
                continue;
            }
        }
        out.push(json!({ "role": role, "content": blocks }));
    }
    out
}

fn build_tools(tools: &[ToolSpec]) -> Vec<Value> {
    tools.iter().map(|t| json!({ "name": t.name, "description": t.description, "input_schema": t.parameters })).collect()
}

fn apply_model_options(body: &mut Value, cfg: Option<&ModelConfigDto>) {
    let Some(cfg) = cfg else { return; };
    if !cfg.tool_call && let Some(obj) = body.as_object_mut() { obj.remove("tools"); }
    let mut max_tokens = cfg.max_output_tokens.filter(|&v| v > 0).unwrap_or(4096);
    if cfg.reasoning && cfg.default_reasoning_effort != ReasoningEffort::None {
        let budget = cfg.reasoning_budget_tokens.filter(|&v| v >= 1024).unwrap_or(match cfg.default_reasoning_effort {
            ReasoningEffort::Low => 2048,
            ReasoningEffort::Medium => 4096,
            ReasoningEffort::High | ReasoningEffort::Xhigh | ReasoningEffort::Max => 8192,
            ReasoningEffort::None => 0,
        });
        if budget >= 1024 {
            if max_tokens <= budget { max_tokens = budget + 2048; }
            body["thinking"] = json!({ "type": "enabled", "budget_tokens": budget });
        }
    }
    body["max_tokens"] = json!(max_tokens);
}

fn build_request_body(model: &str, cfg: Option<&ModelConfigDto>, req: &LlmRequest, stream: bool) -> Value {
    let mut body = json!({ "model": model, "max_tokens": 4096, "messages": build_messages(req), "stream": stream });
    if !req.system_prompt.trim().is_empty() { body["system"] = Value::String(req.system_prompt.clone()); }
    if cfg.map_or(true, |c| c.tool_call) && !req.tools.is_empty() { body["tools"] = Value::Array(build_tools(&req.tools)); }
    apply_model_options(&mut body, cfg);
    body
}

#[derive(Default)]
struct AnthropicStreamState {
    tool_blocks: BTreeMap<usize, PendingToolCall>,
    stop_reason: Option<String>,
    saw_message_stop: bool,
}

fn apply_anthropic_frame(state: &mut AnthropicStreamState, frame: &SseFrame) -> AppResult<Vec<String>> {
    let payload = frame.data.trim();
    if payload.is_empty() { return Ok(Vec::new()); }
    let val = parse_sse_json(payload, "Anthropic")?;
    let idx = val.get("index").and_then(Value::as_u64).unwrap_or(0) as usize;
    match val.get("type").and_then(Value::as_str).unwrap_or_default() {
        "content_block_start" => {
            if let Some(block) = val.get("content_block") && block.get("type").and_then(Value::as_str) == Some("tool_use") {
                let mut pending = PendingToolCall::new(
                    block.get("id").and_then(Value::as_str).unwrap_or_default(),
                    block.get("name").and_then(Value::as_str).unwrap_or_default(),
                );
                match block.get("input") {
                    Some(Value::Object(map)) if map.is_empty() => pending.mark_arguments_present(),
                    Some(Value::Object(map)) => pending.set_final_arguments(&Value::Object(map.clone()).to_string()),
                    Some(Value::Null) | None => {}
                    Some(_) => return Err(AppError::Upstream("Anthropic 工具输入不是 JSON 对象".into())),
                }
                state.tool_blocks.insert(idx, pending);
            }
            Ok(Vec::new())
        }
        "content_block_delta" => match val.pointer("/delta/type").and_then(Value::as_str) {
            Some("text_delta") => {
                let text = val.pointer("/delta/text").and_then(Value::as_str).unwrap_or_default();
                Ok(if text.is_empty() { Vec::new() } else { vec![text.to_string()] })
            }
            Some("input_json_delta") => {
                let part = val.pointer("/delta/partial_json").and_then(Value::as_str)
                    .ok_or_else(|| AppError::Upstream("Anthropic 工具参数 partial_json 缺失或不是字符串".into()))?;
                state.tool_blocks.get_mut(&idx)
                    .ok_or_else(|| AppError::Upstream(format!("Anthropic 增量对应未知的工具块 {idx}")))?
                    .push_arguments(part);
                Ok(Vec::new())
            }
            _ => Ok(Vec::new()),
        },
        "message_delta" => {
            if let Some(reason) = val.pointer("/delta/stop_reason").and_then(Value::as_str) {
                state.stop_reason = Some(reason.to_string());
            }
            Ok(Vec::new())
        }
        "message_stop" => { state.saw_message_stop = true; Ok(Vec::new()) }
        "error" => Err(AppError::Upstream(
            val.pointer("/error/message").or_else(|| val.get("message")).and_then(Value::as_str)
                .unwrap_or("Anthropic 流返回错误").to_string(),
        )),
        _ => Ok(Vec::new()),
    }
}

fn validate_anthropic_stop_reason(reason: Option<&str>) -> AppResult<()> {
    match reason {
        Some("end_turn" | "tool_use" | "stop_sequence") => Ok(()),
        Some("max_tokens") => Err(AppError::Upstream("Anthropic 回复被截断（stop_reason=max_tokens）".into())),
        Some(other) => Err(AppError::Upstream(format!("Anthropic 回复异常结束（stop_reason={other}）"))),
        None => Err(AppError::Upstream("Anthropic 回复缺少 stop_reason".into())),
    }
}

pub async fn stream_chat(
    client: Client,
    provider: ProviderRecord,
    model: String,
    model_cfg: Option<ModelConfigDto>,
    req: LlmRequest,
) -> AppResult<LlmStream> {
    if req.messages.is_empty() { return Err(AppError::BadRequest("Anthropic 请求缺少消息内容".into())); }
    let url = messages_endpoint(&provider.base_url);
    let body = build_request_body(&model, model_cfg.as_ref(), &req, true);
    let resp = post_json_checked(&client, provider.protocol, &provider.api_key, &url, &body, "").await?;
    Ok(sse_chat_stream(resp, AnthropicStreamState::default(), apply_anthropic_frame, |s| s.saw_message_stop, |s| {
        if !s.saw_message_stop { return Err(AppError::Upstream("Anthropic 流在 message_stop 之前中断".into())); }
        validate_anthropic_stop_reason(s.stop_reason.as_deref())?;
        finalize_pending_calls(s.tool_blocks, "toolu")
    }))
}

pub async fn complete_turn(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
) -> AppResult<LlmTurnOutput> {
    if req.messages.is_empty() { return Err(AppError::BadRequest("Anthropic 请求缺少消息内容".into())); }
    let url = messages_endpoint(&provider.base_url);
    let body = build_request_body(model, model_cfg, req, false);
    let resp = post_json_checked(client, provider.protocol, &provider.api_key, &url, &body, "").await?;
    parse_anthropic_message(&resp.json().await?)
}

pub fn parse_anthropic_message(val: &Value) -> AppResult<LlmTurnOutput> {
    if val.get("type").and_then(Value::as_str) == Some("error") {
        let msg = val.pointer("/error/message").or_else(|| val.get("message")).and_then(Value::as_str).unwrap_or("Anthropic 返回错误");
        return Err(AppError::Upstream(msg.to_string()));
    }
    validate_anthropic_stop_reason(val.get("stop_reason").and_then(Value::as_str))?;
    let blocks = val.get("content").and_then(Value::as_array)
        .ok_or_else(|| AppError::Upstream("Anthropic 响应缺少 content".into()))?;
    let (mut text, mut tool_calls) = (String::new(), Vec::new());
    for (idx, block) in blocks.iter().enumerate() {
        match block.get("type").and_then(Value::as_str) {
            Some("text") => if let Some(t) = block.get("text").and_then(Value::as_str) { text.push_str(t); },
            Some("tool_use") => {
                let name = req_tool_name(block, "Anthropic 工具调用缺少名称")?;
                let id = block.get("id").and_then(Value::as_str).map(ToString::to_string).unwrap_or_else(|| format!("toolu_{idx}"));
                let arguments = parse_tool_args_field(block.get("input"), name, false, "Anthropic 工具输入必须是 JSON 对象")?;
                tool_calls.push(LlmToolCall { id, name: name.to_string(), arguments });
            }
            _ => {}
        }
    }
    Ok(LlmTurnOutput { text, tool_calls })
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    let model = provider.models.first().cloned().unwrap_or_else(|| "claude-sonnet-4-5".into());
    let url = messages_endpoint(&provider.base_url);
    let body = json!({ "model": model, "max_tokens": 8, "messages": [{ "role": "user", "content": "ping" }] });
    post_json_checked(client, provider.protocol, &provider.api_key, &url, &body, "").await?;
    Ok(format!("模型 {model} 连通测试通过"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::test_support::{MockResponse, bytes_split};
    use crate::core::llm::{ChatTurn, TurnImage};
    use crate::llm::test_util::{assert_empty_messages_rejected, assert_reasoning_format_ignored, run_complete, run_stream, sse, sse_resp};
    use crate::types::ProviderProtocol::Anthropic;

    fn tool_start(idx: usize, id: &str, name: &str) -> Value {
        json!({"type":"content_block_start","index":idx,"content_block":{"type":"tool_use","id":id,"name":name,"input":{}}})
    }
    fn tool_delta(idx: usize, part: &str) -> Value {
        json!({"type":"content_block_delta","index":idx,"delta":{"type":"input_json_delta","partial_json":part}})
    }
    fn text_delta(text: &str) -> Value {
        json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":text}})
    }
    fn msg_delta(reason: &str) -> Value {
        json!({"type":"message_delta","delta":{"stop_reason":reason}})
    }

    #[test]
    fn reasoning_request_format_does_not_change_the_request_body() {
        let body = assert_reasoning_format_ignored("claude-opus-4-1", |cfg| {
            let mut b = json!({ "model": "claude-opus-4-1", "messages": [] });
            apply_model_options(&mut b, Some(cfg));
            b
        });
        assert_eq!(body["thinking"], json!({"type":"enabled","budget_tokens":4096}));
    }

    #[test]
    fn tool_call_false_removes_tools() {
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("claude-opus-4-1", "test");
        for enabled in [true, false] {
            cfg.tool_call = enabled;
            let mut body = json!({ "model": "claude-opus-4-1", "messages": [], "tools": [{}] });
            apply_model_options(&mut body, Some(&cfg));
            assert_eq!(body.get("tools").is_some(), enabled);
        }
    }

    #[tokio::test]
    async fn stream_reads_text_and_tool_blocks_across_chunks() {
        let body = [
            json!({"type":"message_start","message":{"id":"msg_1"}}),
            text_delta("我先看一"), text_delta("下。"),
            tool_start(1, "toolu_1", "web_search"),
            tool_delta(1, "{\"query\":"), tool_delta(1, "\"深圳天气\"}"),
            json!({"type":"content_block_stop","index":1}),
            msg_delta("tool_use"), json!({"type":"message_stop"}),
        ].iter().map(sse).collect::<String>();
        let out = run_stream(Anthropic, MockResponse::sse_bytes(bytes_split(&body, body.find('看').unwrap() + 1))).await;
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.text, "我先看一下。");
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!((out.tool_calls[0].id.as_str(), out.tool_calls[0].name.as_str()), ("toolu_1", "web_search"));
        assert_eq!(out.tool_calls[0].arguments["query"], "深圳天气");
    }

    #[tokio::test]
    async fn stream_accepts_argument_less_tool_use() {
        let out = run_stream(Anthropic, sse_resp(&[tool_start(0, "toolu_1", "get_time"), msg_delta("tool_use"), json!({"type":"message_stop"})])).await;
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!(out.tool_calls[0].arguments, json!({}));
    }

    #[tokio::test]
    async fn stream_reports_error_events_and_truncation() {
        let err_ev = run_stream(Anthropic, sse_resp(&[
            json!({"type":"message_start","message":{"id":"msg_1"}}),
            json!({"type":"error","error":{"type":"overloaded_error","message":"overloaded"}}),
        ])).await;
        assert!(err_ev.error.unwrap().contains("overloaded") && err_ev.tool_calls.is_empty());

        let max_tok = run_stream(Anthropic, sse_resp(&[text_delta("半截"), msg_delta("max_tokens"), json!({"type":"message_stop"})])).await;
        assert_eq!(max_tok.text, "半截");
        assert!(max_tok.error.unwrap().contains("max_tokens") && max_tok.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_requires_message_stop_and_valid_tool_arguments() {
        let no_stop = run_stream(Anthropic, sse_resp(&[text_delta("半截"), msg_delta("end_turn")])).await;
        assert_eq!(no_stop.text, "半截");
        assert!(no_stop.error.is_some(), "EOF without message_stop must fail");

        for bad_json in ["{\"query\":", "[1]"] {
            let out = run_stream(Anthropic, sse_resp(&[tool_start(0, "toolu_1", "web_search"), tool_delta(0, bad_json), msg_delta("tool_use"), json!({"type":"message_stop"})])).await;
            assert!(out.error.is_some() && out.tool_calls.is_empty());
        }
    }

    #[tokio::test]
    async fn complete_turn_validates_stop_reason_and_tool_input() {
        let ok = run_complete(Anthropic, MockResponse::json(&json!({
            "stop_reason": "tool_use",
            "content": [{"type":"text","text":"查一下"},{"type":"tool_use","id":"toolu_1","name":"get_time","input":{}}]
        }))).await.unwrap();
        assert_eq!((ok.text.as_str(), &ok.tool_calls[0].arguments), ("查一下", &json!({})));

        for bad in [
            json!({"stop_reason":"max_tokens","content":[{"type":"text","text":"半截"}]}),
            json!({"content":[{"type":"text","text":"没有终止原因"}]}),
            json!({"stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1","name":"web_search","input":"oops"}]}),
            json!({"stop_reason":"tool_use","content":[{"type":"tool_use","id":"toolu_1","input":{}}]}),
        ] {
            assert!(run_complete(Anthropic, MockResponse::json(&bad)).await.is_err());
        }
    }

    #[tokio::test]
    async fn empty_message_list_is_rejected_instead_of_sending_hi() {
        assert_empty_messages_rejected(Anthropic, "Anthropic 请求缺少消息内容").await;
    }

    #[test]
    fn build_messages_uses_image_blocks_and_keeps_alternation() {
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: String::new(),
            messages: vec![
                ChatTurn::text("user", "第一句"),
                ChatTurn::with_images("user", "第二句带图", vec![TurnImage { mime_type: "image/png".into(), data_base64: "QUJD".into() }]),
            ],
            tools: Vec::new(),
        };
        let out = build_messages(&req);
        assert_eq!((out.len(), out[0]["role"].as_str()), (1, Some("user")));
        let blocks = out[0]["content"].as_array().unwrap();
        assert_eq!(blocks[0], json!({"type":"text","text":"第一句"}));
        assert_eq!(blocks[1], json!({"type":"image","source":{"type":"base64","media_type":"image/png","data":"QUJD"}}));
        assert_eq!(blocks[2], json!({"type":"text","text":"第二句带图"}));
    }
}
