use reqwest::Client;
use serde_json::{Value, json};

use super::{
    apply_openai_options, endpoint, error_msg_or_json, finalize_pending_calls, parse_sse_json,
    parse_tool_args_field, post_json_checked, probe_openai_connection, req_tool_name,
    sse_chat_stream,
};
use crate::core::llm::{
    LlmRequest, LlmStream, LlmToolCall, LlmTurnOutput, PendingToolCall, SseFrame, ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::ModelConfigDto;

fn build_input(req: &LlmRequest) -> Vec<Value> {
    let mut items = Vec::with_capacity(req.messages.len());
    for m in &req.messages {
        if m.role == "tool" {
            items.push(json!({ "type": "function_call_output", "call_id": m.tool_call_id.as_deref().unwrap_or("call_0"), "output": m.content }));
        } else if m.role == "assistant" && !m.tool_calls.is_empty() {
            if !m.content.trim().is_empty() {
                items.push(json!({ "type": "message", "role": "assistant", "content": m.content }));
            }
            for c in &m.tool_calls {
                items.push(json!({ "type": "function_call", "call_id": c.id, "name": c.name, "arguments": c.arguments.to_string() }));
            }
        } else {
            let role = if m.role == "assistant" { "assistant" } else { "user" };
            if role == "user" && !m.images.is_empty() {
                let mut content = Vec::new();
                if !m.content.trim().is_empty() { content.push(json!({ "type": "input_text", "text": m.content })); }
                for img in &m.images { content.push(json!({ "type": "input_image", "image_url": img.data_url() })); }
                items.push(json!({ "type": "message", "role": role, "content": content }));
            } else {
                items.push(json!({ "type": "message", "role": role, "content": m.content }));
            }
        }
    }
    items
}

fn build_tools(tools: &[ToolSpec]) -> Vec<Value> {
    tools.iter().map(|t| json!({ "type": "function", "name": t.name, "description": t.description, "parameters": t.parameters })).collect()
}

fn apply_model_options(body: &mut Value, cfg: Option<&ModelConfigDto>, has_tools: bool) {
    apply_openai_options(body, cfg, has_tools, true);
}

fn build_request_body(model: &str, cfg: Option<&ModelConfigDto>, req: &LlmRequest, stream: bool) -> Value {
    let mut body = json!({ "model": model, "input": build_input(req), "stream": stream });
    if !req.system_prompt.trim().is_empty() { body["instructions"] = Value::String(req.system_prompt.clone()); }
    if cfg.map_or(true, |c| c.tool_call) && !req.tools.is_empty() { body["tools"] = Value::Array(build_tools(&req.tools)); }
    apply_model_options(&mut body, cfg, !req.tools.is_empty());
    body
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
    if key.is_empty() { return None; }
    state.calls.iter().position(|c| c.item_id == key || c.call_id == key || c.pending.id == key)
}

fn event_call_key(val: &Value) -> &str {
    val.get("item_id").or_else(|| val.get("call_id")).and_then(Value::as_str).unwrap_or_default()
}

fn register_function_call(state: &mut ResponsesStreamState, item: &Value, authoritative: bool) -> AppResult<()> {
    let item_id = item.get("id").and_then(Value::as_str).unwrap_or_default().to_string();
    let call_id = item.get("call_id").and_then(Value::as_str).unwrap_or_default().to_string();
    let name = item.get("name").and_then(Value::as_str).unwrap_or_default().to_string();

    let index = find_call_index(state, &item_id).or_else(|| find_call_index(state, &call_id)).unwrap_or_else(|| {
        state.calls.push(ResponsesCall { item_id: item_id.clone(), call_id: call_id.clone(), pending: PendingToolCall::default() });
        state.calls.len() - 1
    });
    let call = &mut state.calls[index];
    if call.item_id.is_empty() && !item_id.is_empty() { call.item_id = item_id; }
    if !call_id.is_empty() { call.call_id = call_id.clone(); call.pending.id = call_id; }
    if !name.is_empty() { call.pending.name = name; }
    match item.get("arguments") {
        Some(Value::String(raw)) if authoritative => call.pending.set_final_arguments(raw),
        Some(Value::String(raw)) if !raw.is_empty() => call.pending.push_arguments(raw),
        Some(Value::String(_)) => call.pending.mark_arguments_present(),
        Some(Value::Object(map)) => call.pending.set_final_arguments(&Value::Object(map.clone()).to_string()),
        None => {}
        Some(_) => return Err(AppError::Upstream("Responses 工具调用参数不是字符串或 JSON 对象".into())),
    }
    Ok(())
}

fn apply_responses_frame(state: &mut ResponsesStreamState, frame: &SseFrame) -> AppResult<Vec<String>> {
    let payload = frame.data.trim();
    if payload.is_empty() || payload == "[DONE]" { return Ok(Vec::new()); }
    let val = parse_sse_json(payload, "Responses")?;
    let ev_type = val.get("type").and_then(Value::as_str).filter(|e| !e.is_empty())
        .ok_or_else(|| AppError::Upstream("Responses 流事件缺少字符串 type".into()))?;
    if let Some(event) = frame.event.as_deref().filter(|e| !e.is_empty()) && event != ev_type {
        return Err(AppError::Upstream(format!("Responses SSE event 与 type 不一致：event={event}, type={ev_type}")));
    }
    match ev_type {
        "response.output_text.delta" => {
            let delta = val.get("delta").and_then(Value::as_str).unwrap_or_default();
            Ok(if delta.is_empty() { Vec::new() } else { vec![delta.to_string()] })
        }
        "response.output_item.added" | "response.output_item.done" => {
            if let Some(item) = val.get("item").filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call")) {
                register_function_call(state, item, ev_type.ends_with(".done"))?;
            }
            Ok(Vec::new())
        }
        "response.function_call_arguments.delta" | "response.function_call_arguments.done" => {
            let is_done = ev_type.ends_with(".done");
            let key = event_call_key(&val);
            let idx = find_call_index(state, key).ok_or_else(|| AppError::Upstream(format!(
                "Responses 流收到未知工具调用的参数{}：{key}", if is_done { "结果" } else { "增量" }
            )))?;
            let field = if is_done { "arguments" } else { "delta" };
            let text = val.get(field).and_then(Value::as_str)
                .ok_or_else(|| AppError::Upstream(format!("Responses 工具参数 {field} 缺失或不是字符串")))?;
            if is_done { state.calls[idx].pending.set_final_arguments(text); } else { state.calls[idx].pending.push_arguments(text); }
            Ok(Vec::new())
        }
        "response.completed" => {
            let response = val.get("response").ok_or_else(|| AppError::Upstream("Responses 完成事件缺少 response".into()))?;
            validate_responses_status(response)?;
            if let Some(items) = response.get("output").and_then(Value::as_array) {
                for item in items.iter().filter(|i| i.get("type").and_then(Value::as_str) == Some("function_call")) {
                    register_function_call(state, item, true)?;
                }
            }
            state.saw_terminal = true;
            Ok(Vec::new())
        }
        "response.incomplete" => {
            let reason = val.pointer("/response/incomplete_details/reason").and_then(Value::as_str).unwrap_or("unknown");
            Err(AppError::Upstream(format!("Responses 回复不完整（reason={reason}）")))
        }
        "response.failed" => {
            let msg = val.pointer("/response/error/message").or_else(|| val.pointer("/error/message"))
                .or_else(|| val.pointer("/message")).and_then(Value::as_str).unwrap_or("Responses 回复失败");
            Err(AppError::Upstream(format!("Responses 返回失败：{msg}")))
        }
        "error" => {
            let msg = val.pointer("/error/message").or_else(|| val.pointer("/message")).and_then(Value::as_str).unwrap_or("Responses 流返回错误");
            Err(AppError::Upstream(format!("Responses 流返回错误：{msg}")))
        }
        _ => Ok(Vec::new()),
    }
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
    let resp = post_json_checked(&client, provider.protocol, &provider.api_key, &url, &body, "").await?;
    Ok(sse_chat_stream(resp, ResponsesStreamState::default(), apply_responses_frame, |s| s.saw_terminal, |s| {
        if !s.saw_terminal { return Err(AppError::Upstream("Responses 流在 response.completed 之前中断".into())); }
        finalize_pending_calls(s.calls.into_iter().map(|c| c.pending).enumerate(), "call")
    }))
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
    let resp = post_json_checked(client, provider.protocol, &provider.api_key, &url, &body, "").await?;
    parse_responses_completion(&resp.json().await?)
}

pub fn parse_responses_completion(val: &Value) -> AppResult<LlmTurnOutput> {
    validate_responses_status(val)?;
    parse_responses_output(val)
}

fn validate_responses_status(val: &Value) -> AppResult<()> {
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Upstream(format!("Responses 返回错误：{}", error_msg_or_json(error))));
    }
    match val.get("status").and_then(Value::as_str) {
        Some("completed") => Ok(()),
        Some("incomplete") => {
            let reason = val.pointer("/incomplete_details/reason").and_then(Value::as_str).unwrap_or("unknown");
            Err(AppError::Upstream(format!("Responses 回复被截断（reason={reason}）")))
        }
        Some("failed") => {
            let msg = val.pointer("/error/message").and_then(Value::as_str).unwrap_or("Responses 回复失败");
            Err(AppError::Upstream(format!("Responses 回复失败：{msg}")))
        }
        Some(other) => Err(AppError::Upstream(format!("Responses 回复异常结束（status={other}）"))),
        None => Err(AppError::Upstream("Responses 响应缺少 status".into())),
    }
}

pub fn parse_responses_output(val: &Value) -> AppResult<LlmTurnOutput> {
    let (mut text, mut tool_calls) = (String::new(), Vec::new());
    if let Some(items) = val.get("output").and_then(Value::as_array) {
        for (idx, item) in items.iter().enumerate() {
            match item.get("type").and_then(Value::as_str) {
                Some("message") => if let Some(blocks) = item.get("content").and_then(Value::as_array) {
                    for t in blocks.iter().filter_map(|b| b.get("text").and_then(Value::as_str)) { text.push_str(t); }
                },
                Some("function_call") => {
                    let name = req_tool_name(item, "Responses 工具调用缺少名称")?;
                    let id = item.get("call_id").or_else(|| item.get("id")).and_then(Value::as_str)
                        .map(ToString::to_string).unwrap_or_else(|| format!("call_{idx}"));
                    let arguments = parse_tool_args_field(item.get("arguments"), name, true, "Responses 工具调用参数必须是 JSON 对象")?;
                    tool_calls.push(LlmToolCall { id, name: name.to_string(), arguments });
                }
                _ => {}
            }
        }
    } else if let Some(output_text) = val.get("output_text").and_then(Value::as_str) {
        text.push_str(output_text);
    }
    Ok(LlmTurnOutput { text, tool_calls })
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    probe_openai_connection(
        client, provider, "接口连通正常（/models）", "/responses",
        |m| json!({ "model": m, "input": "ping", "max_output_tokens": 16, "stream": false }),
        |m| format!("模型 {m} Responses 接口测试通过"),
    ).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::test_support::{MockResponse, bytes_split};
    use crate::core::llm::{ChatTurn, TurnImage};
    use crate::llm::test_util::{assert_reasoning_format_ignored, run_complete, run_stream, sse, sse_resp};
    use crate::types::ProviderProtocol::OpenaiResponses;

    fn fc(id: &str, call_id: &str, name: &str, args: &str) -> Value {
        json!({"type":"function_call","id":id,"call_id":call_id,"name":name,"arguments":args})
    }
    fn added(item: Value) -> Value { json!({"type":"response.output_item.added","item":item}) }
    fn arg_delta(id: &str, delta: &str) -> Value { json!({"type":"response.function_call_arguments.delta","item_id":id,"delta":delta}) }
    fn completed(output: Value) -> Value { json!({"type":"response.completed","response":{"status":"completed","output":output}}) }

    #[test]
    fn reasoning_request_format_does_not_change_the_request_body() {
        let body = assert_reasoning_format_ignored("gpt-5.6-sol", |cfg| {
            let mut b = json!({ "model": "gpt-5.6-sol", "input": [] });
            apply_model_options(&mut b, Some(cfg), false);
            b
        });
        assert_eq!(body["reasoning"]["effort"], "medium");
    }

    #[test]
    fn tool_call_false_removes_tools_and_tool_choice() {
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "test");
        for enabled in [true, false] {
            cfg.tool_call = enabled;
            let mut body = json!({ "model": "gpt-5.6-sol", "input": [], "tools": [{}] });
            apply_model_options(&mut body, Some(&cfg), true);
            assert_eq!(body.get("tools").is_some(), enabled);
            assert_eq!(body.get("tool_choice").and_then(Value::as_str), enabled.then_some("auto"));
        }
    }

    #[test]
    fn parses_responses_output_message_and_tool_calls() {
        let parsed = parse_responses_output(&json!({
            "output": [
                {"type":"message","role":"assistant","content":[{"type":"output_text","text":"先帮你查一下天气。"}]},
                {"type":"function_call","call_id":"fc_123","name":"web_search","arguments":"{\"query\":\"深圳天气\"}"}
            ]
        })).unwrap();
        assert_eq!((parsed.text.as_str(), parsed.tool_calls.len()), ("先帮你查一下天气。", 1));
        assert_eq!((parsed.tool_calls[0].id.as_str(), parsed.tool_calls[0].name.as_str()), ("fc_123", "web_search"));
        assert_eq!(parsed.tool_calls[0].arguments["query"], "深圳天气");
    }

    #[tokio::test]
    async fn stream_streams_text_and_reconciles_arguments_once() {
        let full = fc("fc_1", "call_1", "web_search", "{\"query\":\"深圳天气\"}");
        let out = run_stream(OpenaiResponses, sse_resp(&[
            json!({"type":"response.output_text.delta","delta":"我先查一"}),
            json!({"type":"response.output_text.delta","delta":"下。"}),
            added(fc("fc_1", "call_1", "web_search", "")),
            arg_delta("fc_1", "{\"query\":"), arg_delta("fc_1", "\"深圳天气\"}"),
            json!({"type":"response.output_item.done","item":full}),
            completed(json!([full])),
        ])).await;
        assert!(out.error.is_none() && out.text == "我先查一下。" && out.tool_calls.len() == 1, "{:?}", out.error);
        assert_eq!((out.tool_calls[0].id.as_str(), out.tool_calls[0].name.as_str()), ("call_1", "web_search"));
        assert_eq!(out.tool_calls[0].arguments, json!({"query": "深圳天气"}));
    }

    #[tokio::test]
    async fn stream_keeps_delta_arguments_when_terminal_events_omit_them() {
        let out = run_stream(OpenaiResponses, sse_resp(&[added(fc("fc_1", "call_1", "get_time", "")), completed(json!([]))])).await;
        assert!(out.error.is_none() && out.tool_calls.len() == 1 && out.tool_calls[0].arguments == json!({}));
    }

    #[tokio::test]
    async fn stream_survives_split_inside_multibyte_char_and_isolates_calls() {
        let body = [
            json!({"type":"response.output_text.delta","delta":"你好"}),
            added(fc("fc_a", "call_a", "web_search", "")),
            arg_delta("fc_a", "{\"query\":\"天气\"}"),
            completed(json!([])),
        ].iter().map(sse).collect::<String>();
        let out = run_stream(OpenaiResponses, MockResponse::sse_bytes(bytes_split(&body, body.find('你').unwrap() + 1))).await;
        assert!(out.error.is_none() && out.text == "你好" && out.tool_calls[0].arguments["query"] == "天气", "{:?}", out.error);
    }

    #[tokio::test]
    async fn stream_isolates_interleaved_calls_by_item_id() {
        let out = run_stream(OpenaiResponses, sse_resp(&[
            added(fc("fc_a", "call_a", "web_search", "")),
            added(fc("fc_b", "call_b", "fetch_url", "")),
            arg_delta("fc_a", "{\"query\":"), arg_delta("fc_b", "{\"url\":"),
            arg_delta("fc_b", "\"https://a.test\"}"), arg_delta("fc_a", "\"天气\"}"),
            completed(json!([])),
        ])).await;
        assert!(out.error.is_none() && out.tool_calls.len() == 2, "{:?}", out.error);
        assert_eq!((out.tool_calls[0].name.as_str(), out.tool_calls[0].arguments["query"].as_str()), ("web_search", Some("天气")));
        assert_eq!((out.tool_calls[1].name.as_str(), out.tool_calls[1].arguments["url"].as_str()), ("fetch_url", Some("https://a.test")));
    }

    #[tokio::test]
    async fn stream_reports_failed_incomplete_error_and_eof() {
        for (ev, needle) in [
            (json!({"type":"response.failed","response":{"error":{"message":"server exploded"}}}), "server exploded"),
            (json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"max_output_tokens"}}}), "max_output_tokens"),
            (json!({"type":"error","message":"bad things"}), "bad things"),
        ] {
            let out = run_stream(OpenaiResponses, sse_resp(&[ev])).await;
            assert!(out.error.unwrap().contains(needle) && out.tool_calls.is_empty());
        }
        let partial = run_stream(OpenaiResponses, sse_resp(&[json!({"type":"response.output_text.delta","delta":"半截"})])).await;
        assert!(partial.text == "半截" && partial.error.is_some() && partial.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_reports_interrupted_tool_arguments() {
        let out = run_stream(OpenaiResponses, sse_resp(&[
            added(fc("fc_1", "call_1", "web_search", "")),
            arg_delta("fc_1", "{\"query\":\"半"),
            completed(json!([])),
        ])).await;
        assert!(out.error.is_some() && out.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn complete_turn_validates_status_and_arguments() {
        let ok = run_complete(OpenaiResponses, MockResponse::json(&json!({
            "status": "completed",
            "output": [{"type":"message","content":[{"type":"output_text","text":"你好"}]},{"type":"function_call","call_id":"call_1","name":"get_time","arguments":""}]
        }))).await.unwrap();
        assert_eq!((ok.text.as_str(), &ok.tool_calls[0].arguments), ("你好", &json!({})));

        for bad in [
            json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","content":[{"type":"output_text","text":"半截"}]}]}),
            json!({"status":"failed","error":{"message":"boom"},"output":[]}),
            json!({"output":[{"type":"message","content":[{"type":"output_text","text":"没有状态"}]}]}),
            json!({"status":"completed","output":[{"type":"function_call","call_id":"call_1","name":"web_search","arguments":"{oops"}]}),
            json!({"status":"completed","output":[{"type":"function_call","call_id":"call_1","name":"web_search"}]}),
            json!({"status":"completed","output":[{"type":"function_call","call_id":"call_1","arguments":"{}"}]}),
        ] {
            assert!(run_complete(OpenaiResponses, MockResponse::json(&bad)).await.is_err());
        }
    }

    #[test]
    fn build_input_serializes_images_as_input_image_parts() {
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: String::new(),
            messages: vec![
                ChatTurn::with_images("user", "图里是什么", vec![TurnImage { mime_type: "image/jpeg".into(), data_base64: "QUJD".into() }]),
                ChatTurn::text("user", "再来一句"),
            ],
            tools: Vec::new(),
        };
        let items = build_input(&req);
        let content = items[0]["content"].as_array().unwrap();
        assert_eq!(content[0], json!({"type":"input_text","text":"图里是什么"}));
        assert_eq!(content[1], json!({"type":"input_image","image_url":"data:image/jpeg;base64,QUJD"}));
        assert_eq!(items[1]["content"], "再来一句");
    }
}
