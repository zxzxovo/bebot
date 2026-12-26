use std::collections::BTreeMap;

use reqwest::Client;
use serde_json::{Value, json};

use super::{
    apply_openai_options, decode_base64_image, endpoint, error_msg_or_json, finalize_pending_calls,
    parse_sse_json, parse_tool_args_field, post_json_checked, probe_openai_connection,
    req_tool_name, sse_chat_stream,
};
use crate::core::llm::{
    GeneratedImage, LlmRequest, LlmStream, LlmToolCall, LlmTurnOutput, PendingToolCall, SseFrame,
    ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::ModelConfigDto;

fn build_messages(req: &LlmRequest) -> Vec<Value> {
    let mut out = Vec::with_capacity(req.messages.len() + 1);
    if !req.system_prompt.trim().is_empty() {
        out.push(json!({ "role": "system", "content": req.system_prompt }));
    }
    for m in &req.messages {
        if m.role == "tool" {
            out.push(json!({ "role": "tool", "tool_call_id": m.tool_call_id.as_deref().unwrap_or("call_0"), "content": m.content }));
        } else if m.role == "assistant" && !m.tool_calls.is_empty() {
            let calls: Vec<Value> = m.tool_calls.iter().map(|c| {
                json!({ "id": c.id, "type": "function", "function": { "name": c.name, "arguments": c.arguments.to_string() } })
            }).collect();
            let content = if m.content.is_empty() { Value::Null } else { Value::String(m.content.clone()) };
            out.push(json!({ "role": "assistant", "tool_calls": calls, "content": content }));
        } else if m.role == "user" && !m.images.is_empty() {
            let mut parts = Vec::new();
            if !m.content.trim().is_empty() { parts.push(json!({ "type": "text", "text": m.content })); }
            for img in &m.images { parts.push(json!({ "type": "image_url", "image_url": { "url": img.data_url() } })); }
            out.push(json!({ "role": "user", "content": parts }));
        } else {
            out.push(json!({ "role": m.role, "content": m.content }));
        }
    }
    out
}

fn build_tools(tools: &[ToolSpec]) -> Vec<Value> {
    tools.iter().map(|t| {
        json!({ "type": "function", "function": { "name": t.name, "description": t.description, "parameters": t.parameters } })
    }).collect()
}

fn apply_model_options(body: &mut Value, cfg: Option<&ModelConfigDto>, has_tools: bool) {
    apply_openai_options(body, cfg, has_tools, false);
}

fn build_request_body(model: &str, cfg: Option<&ModelConfigDto>, req: &LlmRequest, stream: bool) -> Value {
    let mut body = json!({ "model": model, "messages": build_messages(req), "stream": stream });
    if cfg.map_or(true, |c| c.tool_call) && !req.tools.is_empty() {
        body["tools"] = Value::Array(build_tools(&req.tools));
    }
    apply_model_options(&mut body, cfg, !req.tools.is_empty());
    body
}

#[derive(Default)]
struct OpenaiStreamState {
    partial_calls: BTreeMap<usize, PendingToolCall>,
    finish_reason: Option<String>,
    saw_done: bool,
}

fn apply_openai_frame(state: &mut OpenaiStreamState, frame: &SseFrame) -> AppResult<Vec<String>> {
    let payload = frame.data.trim();
    if payload.is_empty() { return Ok(Vec::new()); }
    if payload == "[DONE]" { state.saw_done = true; return Ok(Vec::new()); }
    if state.saw_done { return Ok(Vec::new()); }
    let val = parse_sse_json(payload, "OpenAI")?;
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Upstream(format!("OpenAI 流返回错误：{}", error_msg_or_json(error))));
    }
    let mut deltas = Vec::new();
    if let Some(d) = val.pointer("/choices/0/delta/content").and_then(Value::as_str) && !d.is_empty() {
        deltas.push(d.to_string());
    }
    if let Some(reason) = val.pointer("/choices/0/finish_reason").and_then(Value::as_str) {
        state.finish_reason = Some(reason.to_string());
    }
    if let Some(tcs) = val.pointer("/choices/0/delta/tool_calls").and_then(Value::as_array) {
        for (fallback_idx, tc) in tcs.iter().enumerate() {
            let idx = tc.get("index").and_then(Value::as_u64).map(|n| n as usize).unwrap_or(fallback_idx);
            let entry = state.partial_calls.entry(idx).or_default();
            if let Some(id) = tc.get("id").and_then(Value::as_str) && !id.is_empty() { entry.id = id.to_string(); }
            if let Some(name) = tc.pointer("/function/name").and_then(Value::as_str) && !name.is_empty() { entry.name.push_str(name); }
            match tc.pointer("/function/arguments") {
                Some(Value::String(part)) => entry.push_arguments(part),
                Some(Value::Null) | None => {}
                Some(_) => return Err(AppError::Upstream("OpenAI 工具调用参数不是字符串".into())),
            }
        }
    }
    Ok(deltas)
}

fn validate_openai_finish_reason(reason: Option<&str>, saw_done: bool) -> AppResult<()> {
    match reason {
        Some("stop" | "tool_calls" | "function_call") => Ok(()),
        Some("length") => Err(AppError::Upstream("OpenAI 回复被截断（finish_reason=length）".into())),
        Some("content_filter") => Err(AppError::Upstream("OpenAI 回复被内容过滤中断（finish_reason=content_filter）".into())),
        Some(other) => Err(AppError::Upstream(format!("OpenAI 回复异常结束（finish_reason={other}）"))),
        None if saw_done => Ok(()),
        None => Err(AppError::Upstream("OpenAI 流在收到 finish_reason 或 [DONE] 之前中断".into())),
    }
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
    let resp = post_json_checked(&client, provider.protocol, &provider.api_key, &url, &body, "").await?;
    Ok(sse_chat_stream(resp, OpenaiStreamState::default(), apply_openai_frame, |s| s.finish_reason.is_some() || s.saw_done, |s| {
        validate_openai_finish_reason(s.finish_reason.as_deref(), s.saw_done)?;
        finalize_pending_calls(s.partial_calls, "call")
    }))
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
    let resp = post_json_checked(client, provider.protocol, &provider.api_key, &url, &body, "").await?;
    parse_chat_completion(&resp.json().await?)
}

pub fn parse_chat_completion(val: &Value) -> AppResult<LlmTurnOutput> {
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Upstream(format!("OpenAI 响应返回错误：{}", error_msg_or_json(error))));
    }
    let choice = val.pointer("/choices/0").ok_or_else(|| AppError::Upstream("OpenAI 响应缺少 choices".into()))?;
    let finish_reason = choice.get("finish_reason").and_then(Value::as_str)
        .ok_or_else(|| AppError::Upstream("OpenAI 响应缺少 finish_reason".into()))?;
    validate_openai_finish_reason(Some(finish_reason), false)?;

    let text = choice.pointer("/message/content").and_then(Value::as_str).unwrap_or_default().to_string();
    let mut tool_calls = Vec::new();
    if let Some(arr) = choice.pointer("/message/tool_calls").and_then(Value::as_array) {
        for (idx, tc) in arr.iter().enumerate() {
            let function = tc.get("function").ok_or_else(|| AppError::Upstream("OpenAI 工具调用缺少 function".into()))?;
            let name = req_tool_name(function, "OpenAI 工具调用缺少名称")?;
            let id = tc.get("id").and_then(Value::as_str).map(ToString::to_string).unwrap_or_else(|| format!("call_{idx}"));
            let arguments = parse_tool_args_field(function.get("arguments"), name, true, "OpenAI 工具调用参数必须是 JSON 对象")?;
            tool_calls.push(LlmToolCall { id, name: name.to_string(), arguments });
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
    let mut body = json!({ "model": model, "prompt": prompt, "n": 1, "size": size.unwrap_or("1024x1024") });
    if !model.to_lowercase().contains("gpt-image") { body["response_format"] = Value::String("b64_json".into()); }
    let resp = post_json_checked(client, provider.protocol, &provider.api_key, &url, &body, "生图接口 ").await?;
    let val: Value = resp.json().await?;
    let first = val.pointer("/data/0").ok_or_else(|| AppError::Upstream("生图接口未返回图片数据".into()))?;
    let revised_prompt = first.get("revised_prompt").and_then(Value::as_str).map(ToString::to_string);

    if let Some(b64) = first.get("b64_json").and_then(Value::as_str) {
        return Ok(GeneratedImage { bytes: decode_base64_image(b64.trim(), "图片 Base64 解码失败")?, mime_type: "image/png".into(), revised_prompt });
    }
    if let Some(img_url) = first.get("url").and_then(Value::as_str) {
        let img_resp = client.get(img_url).send().await?;
        if !img_resp.status().is_success() {
            return Err(AppError::Upstream(format!("下载生成图片失败: HTTP {}", img_resp.status())));
        }
        let mime_type = img_resp.headers().get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()).unwrap_or("image/png").split(';').next().unwrap_or("image/png").to_string();
        return Ok(GeneratedImage { bytes: img_resp.bytes().await?.to_vec(), mime_type, revised_prompt });
    }
    Err(AppError::Upstream("生图返回中缺少 b64_json 或 url".into()))
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    probe_openai_connection(
        client, provider, "接口连通正常", "/chat/completions",
        |m| json!({ "model": m, "messages": [{ "role": "user", "content": "ping" }], "max_tokens": 4, "stream": false }),
        |m| format!("模型 {m} 调用测试通过"),
    ).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::test_support::{MockResponse, bytes_split};
    use crate::core::llm::{ChatTurn, TurnImage};
    use crate::llm::test_util::{assert_reasoning_format_ignored, run_complete, run_stream, sse, sse_resp};
    use crate::types::ProviderProtocol::OpenaiCompletions;

    fn tc_chunk(tool_calls: Value) -> Value { json!({"choices":[{"delta":{"tool_calls":tool_calls}}]}) }
    fn finish(reason: &str) -> Value { json!({"choices":[{"delta":{},"finish_reason":reason}]}) }

    #[test]
    fn reasoning_request_format_does_not_change_the_request_body() {
        let body = assert_reasoning_format_ignored("gpt-5.6-sol", |cfg| {
            let mut b = json!({ "model": "gpt-5.6-sol", "messages": [] });
            apply_model_options(&mut b, Some(cfg), false);
            b
        });
        assert_eq!(body["reasoning_effort"], "medium");
    }

    #[test]
    fn tool_call_false_removes_tools_and_tool_choice() {
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("gpt-5.6-sol", "test");
        for enabled in [true, false] {
            cfg.tool_call = enabled;
            let mut body = json!({ "model": "gpt-5.6-sol", "messages": [], "tools": [{}] });
            apply_model_options(&mut body, Some(&cfg), true);
            assert_eq!(body.get("tools").is_some(), enabled);
            assert_eq!(body.get("tool_choice").and_then(Value::as_str), enabled.then_some("auto"));
        }
    }

    #[tokio::test]
    async fn stream_parses_text_and_survives_a_split_inside_a_multibyte_char() {
        let body = format!("{}data: [DONE]\n\n", sse(&json!({"choices":[{"delta":{"content":"你好世界"},"finish_reason":"stop"}]})));
        let out = run_stream(OpenaiCompletions, MockResponse::sse_bytes(bytes_split(&body, body.find('好').unwrap() + 1))).await;
        assert!(out.error.is_none() && out.text == "你好世界" && out.tool_calls.is_empty(), "{:?}", out.error);
    }

    #[tokio::test]
    async fn stream_accumulates_tool_call_arguments_across_chunks() {
        let frames = [
            sse(&tc_chunk(json!([{"index":0,"id":"call_a","function":{"name":"web_search","arguments":"{\"que"}}]))),
            sse(&tc_chunk(json!([{"index":0,"function":{"arguments":"ry\":\"天气\"}"}}]))),
            sse(&finish("tool_calls")),
            "data: [DONE]\n\n".into(),
        ];
        let refs: Vec<&str> = frames.iter().map(String::as_str).collect();
        let out = run_stream(OpenaiCompletions, MockResponse::sse(&refs)).await;
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.tool_calls.len(), 1);
        assert_eq!((out.tool_calls[0].id.as_str(), out.tool_calls[0].name.as_str()), ("call_a", "web_search"));
        assert_eq!(out.tool_calls[0].arguments["query"], "天气");
    }

    #[tokio::test]
    async fn stream_isolates_interleaved_tool_calls_by_index() {
        let out = run_stream(OpenaiCompletions, sse_resp(&[
            tc_chunk(json!([
                {"index":0,"id":"call_a","function":{"name":"web_search","arguments":"{\"query\":"}},
                {"index":1,"id":"call_b","function":{"name":"fetch_url","arguments":"{\"url\":"}}
            ])),
            tc_chunk(json!([
                {"index":1,"function":{"arguments":"\"https://a.test\"}"}},
                {"index":0,"function":{"arguments":"\"天气\"}"}}
            ])),
            finish("tool_calls"),
        ])).await;
        assert!(out.error.is_none() && out.tool_calls.len() == 2, "{:?}", out.error);
        assert_eq!((out.tool_calls[0].name.as_str(), out.tool_calls[0].arguments["query"].as_str()), ("web_search", Some("天气")));
        assert_eq!((out.tool_calls[1].name.as_str(), out.tool_calls[1].arguments["url"].as_str()), ("fetch_url", Some("https://a.test")));
    }

    #[tokio::test]
    async fn stream_reports_upstream_error_object() {
        let out = run_stream(OpenaiCompletions, sse_resp(&[json!({"error":{"message":"rate limited"}})])).await;
        assert!(out.error.expect("should fail").contains("rate limited") && out.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_reports_truncated_text_without_terminal_event() {
        let out = run_stream(OpenaiCompletions, sse_resp(&[json!({"choices":[{"delta":{"content":"只写了一半"}}]})])).await;
        assert_eq!(out.text, "只写了一半");
        assert!(out.error.is_some() && out.tool_calls.is_empty(), "EOF without finish_reason must fail");
    }

    #[tokio::test]
    async fn stream_reports_length_and_content_filter_as_errors() {
        for reason in ["length", "content_filter"] {
            let out = run_stream(OpenaiCompletions, sse_resp(&[json!({"choices":[{"delta":{"content":"半截"}}]}), finish(reason)])).await;
            assert!(out.error.is_some() && out.tool_calls.is_empty(), "{reason} must fail");
        }
    }

    #[tokio::test]
    async fn stream_reports_interrupted_tool_arguments_and_empty_name() {
        for func in [json!({"name":"web_search","arguments":"{\"query\":\"半"}), json!({"arguments":"{}"})] {
            let out = run_stream(OpenaiCompletions, sse_resp(&[tc_chunk(json!([{"index":0,"id":"call_a","function":func}])), finish("tool_calls")])).await;
            assert!(out.error.is_some() && out.tool_calls.is_empty());
        }
    }

    #[tokio::test]
    async fn stream_distinguishes_empty_arguments_missing_arguments_and_wrong_type() {
        let empty = run_stream(OpenaiCompletions, sse_resp(&[
            tc_chunk(json!([{"index":0,"id":"call_a","function":{"name":"get_time","arguments":""}}])),
            finish("tool_calls"),
        ])).await;
        assert!(empty.error.is_none() && empty.tool_calls.len() == 1 && empty.tool_calls[0].arguments == json!({}));

        for (func, msg) in [
            (json!({"name":"get_time"}), "missing arguments must fail"),
            (json!({"name":"get_time","arguments":"[1,2]"}), "non-object arguments must fail"),
        ] {
            let out = run_stream(OpenaiCompletions, sse_resp(&[tc_chunk(json!([{"index":0,"id":"call_a","function":func}])), finish("tool_calls")])).await;
            assert!(out.error.is_some() && out.tool_calls.is_empty(), "{msg}");
        }
    }

    #[tokio::test]
    async fn stream_accepts_done_sentinel_without_finish_reason() {
        let out = run_stream(OpenaiCompletions, MockResponse::sse(&[&sse(&json!({"choices":[{"delta":{"content":"好了"}}]})), "data: [DONE]\n\n"])).await;
        assert!(out.error.is_none() && out.text == "好了", "{:?}", out.error);
    }

    #[tokio::test]
    async fn complete_turn_validates_finish_reason_and_tool_arguments() {
        let ok = run_complete(OpenaiCompletions, MockResponse::json(&json!({
            "choices": [{"finish_reason":"tool_calls","message":{"content":"查一下","tool_calls":[{"id":"call_a","function":{"name":"web_search","arguments":"{\"query\":\"天气\"}"}}]}}]
        }))).await.unwrap();
        assert_eq!((ok.text.as_str(), ok.tool_calls[0].arguments["query"].as_str()), ("查一下", Some("天气")));

        let empty = run_complete(OpenaiCompletions, MockResponse::json(&json!({
            "choices": [{"finish_reason":"tool_calls","message":{"content":null,"tool_calls":[{"id":"call_a","function":{"name":"get_time","arguments":""}}]}}]
        }))).await.unwrap();
        assert_eq!(empty.tool_calls[0].arguments, json!({}));

        for bad in [
            json!({"choices":[{"finish_reason":"length","message":{"content":"半截"}}]}),
            json!({"choices":[{"message":{"content":"半截"}}]}),
            json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call_a","function":{"name":"web_search","arguments":"{oops"}}]}}]}),
            json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call_a","function":{"name":"web_search","arguments":"42"}}]}}]}),
            json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[{"id":"call_a","function":{"name":"web_search"}}]}}]}),
        ] {
            assert!(run_complete(OpenaiCompletions, MockResponse::json(&bad)).await.is_err());
        }
    }

    #[test]
    fn build_messages_serializes_user_images_as_content_parts() {
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: "sys".into(),
            messages: vec![
                ChatTurn::with_images("user", "看看这个", vec![TurnImage { mime_type: "image/png".into(), data_base64: "QUJD".into() }]),
                ChatTurn::text("user", "纯文本"),
            ],
            tools: Vec::new(),
        };
        let out = build_messages(&req);
        assert_eq!(out[0]["role"], "system");
        let parts = out[1]["content"].as_array().unwrap();
        assert_eq!(parts[0], json!({"type":"text","text":"看看这个"}));
        assert_eq!(parts[1], json!({"type":"image_url","image_url":{"url":"data:image/png;base64,QUJD"}}));
        assert_eq!(out[2]["content"], "纯文本");
    }
}
