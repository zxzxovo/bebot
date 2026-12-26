use std::collections::HashMap;

use reqwest::Client;
use serde_json::{Value, json};
use uuid::Uuid;

use super::{
    apply_auth, decode_base64_image, error_msg_or_json, parse_sse_json, parse_tool_args_field,
    post_json_checked, req_tool_name, sse_chat_stream,
};
use crate::core::llm::{
    GeneratedImage, LlmRequest, LlmStream, LlmToolCall, LlmTurnOutput, SseFrame, ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::{ModelConfigDto, ReasoningEffort};

pub fn normalized_base(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1beta") || trimmed.ends_with("/v1") { trimmed.to_string() } else { format!("{trimmed}/v1beta") }
}

fn clean_model_id(model: &str) -> &str {
    model.trim().strip_prefix("models/").unwrap_or(model.trim())
}

fn generate_endpoint(base_url: &str, model: &str, stream: bool) -> String {
    let suffix = if stream { "streamGenerateContent?alt=sse" } else { "generateContent" };
    format!("{}/models/{}:{suffix}", normalized_base(base_url), clean_model_id(model))
}

fn predict_endpoint(base_url: &str, model: &str) -> String {
    format!("{}/models/{}:predict", normalized_base(base_url), clean_model_id(model))
}

const GEMINI_DROPPED_KEYWORDS: [&str; 4] = ["$schema", "additionalProperties", "default", "title"];
const SCHEMA_MAP_KEYWORDS: [&str; 5] = ["properties", "patternProperties", "$defs", "definitions", "dependentSchemas"];
const SCHEMA_LIST_KEYWORDS: [&str; 4] = ["anyOf", "oneOf", "allOf", "prefixItems"];
const SCHEMA_CHILD_KEYWORDS: [&str; 10] = [
    "items", "additionalItems", "not", "if", "then", "else",
    "contains", "propertyNames", "unevaluatedItems", "unevaluatedProperties",
];

fn sanitize_schema_for_gemini(schema: &Value) -> Value {
    let Value::Object(map) = schema else { return schema.clone(); };
    let mut out = serde_json::Map::new();
    for (k, v) in map {
        if GEMINI_DROPPED_KEYWORDS.contains(&k.as_str()) { continue; }
        let cleaned = if SCHEMA_MAP_KEYWORDS.contains(&k.as_str()) {
            v.as_object().map_or_else(|| v.clone(), |m| Value::Object(m.iter().map(|(n, s)| (n.clone(), sanitize_schema_for_gemini(s))).collect()))
        } else if SCHEMA_LIST_KEYWORDS.contains(&k.as_str()) || (SCHEMA_CHILD_KEYWORDS.contains(&k.as_str()) && v.is_array()) {
            v.as_array().map_or_else(|| v.clone(), |a| Value::Array(a.iter().map(sanitize_schema_for_gemini).collect()))
        } else if SCHEMA_CHILD_KEYWORDS.contains(&k.as_str()) {
            sanitize_schema_for_gemini(v)
        } else {
            v.clone()
        };
        out.insert(k.clone(), cleaned);
    }
    Value::Object(out)
}

fn build_tools(tools: &[ToolSpec]) -> Value {
    let decls: Vec<Value> = tools.iter().map(|t| {
        json!({ "name": t.name, "description": t.description, "parameters": sanitize_schema_for_gemini(&t.parameters) })
    }).collect();
    json!([{ "functionDeclarations": decls }])
}

fn push_or_merge_turn(out: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if let Some(last) = out.last_mut()
        && last.get("role").and_then(Value::as_str) == Some(role)
        && let Some(arr) = last.get_mut("parts").and_then(Value::as_array_mut)
    {
        arr.append(&mut parts);
        return;
    }
    out.push(json!({ "role": role, "parts": parts }));
}

fn build_contents(req: &LlmRequest) -> Vec<Value> {
    let mut call_name_by_id: HashMap<String, String> = HashMap::new();
    let mut out: Vec<Value> = Vec::new();
    for m in &req.messages {
        if m.role == "assistant" && !m.tool_calls.is_empty() {
            let mut parts = Vec::new();
            if !m.content.trim().is_empty() { parts.push(json!({ "text": m.content })); }
            for c in &m.tool_calls {
                call_name_by_id.insert(c.id.clone(), c.name.clone());
                parts.push(json!({ "functionCall": { "name": c.name, "args": c.arguments } }));
            }
            push_or_merge_turn(&mut out, "model", parts);
            continue;
        }
        if m.role == "tool" {
            let fn_name = m.tool_call_id.as_deref().and_then(|id| call_name_by_id.get(id)).cloned().unwrap_or_else(|| "tool".into());
            let response_obj = serde_json::from_str::<Value>(&m.content).ok().filter(Value::is_object)
                .unwrap_or_else(|| json!({ "result": m.content }));
            push_or_merge_turn(&mut out, "user", vec![json!({ "functionResponse": { "name": fn_name, "response": response_obj } })]);
            continue;
        }
        let role = if m.role == "assistant" { "model" } else { "user" };
        let mut parts: Vec<Value> = m.images.iter().map(|img| {
            json!({ "inlineData": { "mimeType": img.mime_type, "data": img.data_base64 } })
        }).collect();
        if m.images.is_empty() || !m.content.trim().is_empty() { parts.push(json!({ "text": m.content })); }
        push_or_merge_turn(&mut out, role, parts);
    }
    out
}

fn build_request_body(req: &LlmRequest, cfg: Option<&ModelConfigDto>) -> Value {
    let mut body = json!({ "contents": build_contents(req) });
    if !req.system_prompt.trim().is_empty() {
        body["systemInstruction"] = json!({ "parts": [{ "text": req.system_prompt }] });
    }
    if cfg.map_or(true, |c| c.tool_call) && !req.tools.is_empty() { body["tools"] = build_tools(&req.tools); }
    let mut gen_cfg = serde_json::Map::new();
    if let Some(c) = cfg {
        if let Some(max_out) = c.max_output_tokens.filter(|&v| v > 0) {
            gen_cfg.insert("maxOutputTokens".into(), json!(max_out));
        }
        if c.reasoning && c.default_reasoning_effort != ReasoningEffort::None {
            let budget = c.reasoning_budget_tokens.filter(|&v| v > 0).unwrap_or(match c.default_reasoning_effort {
                ReasoningEffort::Low => 1024,
                ReasoningEffort::Medium => 4096,
                ReasoningEffort::High => 8192,
                ReasoningEffort::Xhigh | ReasoningEffort::Max => 16384,
                ReasoningEffort::None => 0,
            });
            if budget > 0 { gen_cfg.insert("thinkingConfig".into(), json!({ "thinkingBudget": budget })); }
        }
    }
    if !gen_cfg.is_empty() { body["generationConfig"] = Value::Object(gen_cfg); }
    body
}

fn selected_candidate(val: &Value) -> Option<&Value> {
    val.get("candidates")?.as_array()?.iter().enumerate()
        .find(|(pos, c)| c.get("index").map_or(*pos == 0, |idx| idx.as_u64() == Some(0)))
        .map(|(_, c)| c)
}

fn extract_parts_from_response(val: &Value) -> AppResult<(String, Vec<LlmToolCall>)> {
    let (mut text, mut calls) = (String::new(), Vec::new());
    if let Some(parts) = selected_candidate(val).and_then(|c| c.pointer("/content/parts")).and_then(Value::as_array) {
        for part in parts {
            if part.get("thought").and_then(Value::as_bool) == Some(true) { continue; }
            if let Some(t) = part.get("text").and_then(Value::as_str) { text.push_str(t); }
            if let Some(fc) = part.get("functionCall") {
                let name = req_tool_name(fc, "Gemini 工具调用缺少名称")?;
                let arguments = parse_tool_args_field(fc.get("args"), name, false, "Gemini 工具调用参数必须是 JSON 对象")?;
                calls.push(LlmToolCall { id: format!("gemini-call-{}", Uuid::new_v4().simple()), name: name.to_string(), arguments });
            }
        }
    }
    Ok((text, calls))
}

fn validate_gemini_finish_reason(reason: &str) -> AppResult<()> {
    match reason {
        "STOP" => Ok(()),
        "MAX_TOKENS" => Err(AppError::Upstream("Gemini 回复被截断（finishReason=MAX_TOKENS）".into())),
        other => Err(AppError::Upstream(format!("Gemini 回复异常结束（finishReason={other}）"))),
    }
}

fn check_gemini_failure(val: &Value) -> AppResult<()> {
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Upstream(format!("Gemini 返回错误：{}", error_msg_or_json(error))));
    }
    if let Some(reason) = val.pointer("/promptFeedback/blockReason").and_then(Value::as_str) {
        return Err(AppError::Upstream(format!("Gemini 请求被拦截（blockReason={reason}）")));
    }
    Ok(())
}

#[derive(Default)]
struct GeminiStreamState {
    finish_reason: Option<String>,
    pending_calls: Vec<LlmToolCall>,
}

fn apply_gemini_frame(state: &mut GeminiStreamState, frame: &SseFrame) -> AppResult<Vec<String>> {
    let payload = frame.data.trim();
    if payload.is_empty() || payload == "[DONE]" { return Ok(Vec::new()); }
    let val = parse_sse_json(payload, "Gemini")?;
    check_gemini_failure(&val)?;
    let Some(candidate) = selected_candidate(&val) else { return Ok(Vec::new()); };
    if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
        state.finish_reason = Some(reason.to_string());
    }
    let (text, calls) = extract_parts_from_response(&val)?;
    state.pending_calls.extend(calls);
    Ok(if text.is_empty() { Vec::new() } else { vec![text] })
}

pub async fn stream_chat(
    client: Client,
    provider: ProviderRecord,
    model: String,
    model_cfg: Option<ModelConfigDto>,
    req: LlmRequest,
) -> AppResult<LlmStream> {
    if req.messages.is_empty() { return Err(AppError::BadRequest("Gemini 请求缺少消息内容".into())); }
    let url = generate_endpoint(&provider.base_url, &model, true);
    let body = build_request_body(&req, model_cfg.as_ref());
    let resp = post_json_checked(&client, provider.protocol, &provider.api_key, &url, &body, "Gemini API 返回 ").await?;
    Ok(sse_chat_stream(resp, GeminiStreamState::default(), apply_gemini_frame, |s| s.finish_reason.is_some(), |s| {
        let reason = s.finish_reason.as_deref().ok_or_else(|| AppError::Upstream("Gemini 流在收到 finishReason 之前中断".into()))?;
        validate_gemini_finish_reason(reason)?;
        Ok(s.pending_calls)
    }))
}

pub async fn complete_turn(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    model_cfg: Option<&ModelConfigDto>,
    req: &LlmRequest,
) -> AppResult<LlmTurnOutput> {
    let url = generate_endpoint(&provider.base_url, model, false);
    let body = build_request_body(req, model_cfg);
    let resp = post_json_checked(client, provider.protocol, &provider.api_key, &url, &body, "Gemini API 返回 ").await?;
    parse_gemini_response(&resp.json().await?)
}

pub fn parse_gemini_response(val: &Value) -> AppResult<LlmTurnOutput> {
    check_gemini_failure(val)?;
    let candidate = selected_candidate(val).ok_or_else(|| AppError::Upstream("Gemini 响应缺少候选结果".into()))?;
    let reason = candidate.get("finishReason").and_then(Value::as_str)
        .ok_or_else(|| AppError::Upstream("Gemini 响应缺少 finishReason".into()))?;
    validate_gemini_finish_reason(reason)?;
    let (text, tool_calls) = extract_parts_from_response(val)?;
    Ok(LlmTurnOutput { text, tool_calls })
}

pub async fn generate_image(
    client: &Client,
    provider: &ProviderRecord,
    model: &str,
    prompt: &str,
    size: Option<&str>,
) -> AppResult<GeneratedImage> {
    let clean_id = clean_model_id(model);
    if clean_id.to_ascii_lowercase().starts_with("imagen") {
        let url = predict_endpoint(&provider.base_url, clean_id);
        let aspect_ratio = match size.unwrap_or("1024x1024") {
            "1792x1024" | "1536x1024" | "16:9" => "16:9",
            "1024x1792" | "1024x1536" | "9:16" => "9:16",
            "4:3" => "4:3",
            "3:4" => "3:4",
            _ => "1:1",
        };
        let body = json!({ "instances": [{ "prompt": prompt }], "parameters": { "sampleCount": 1, "aspectRatio": aspect_ratio } });
        let resp = apply_auth(client.post(&url), provider.protocol, &provider.api_key).json(&body).send().await?;
        if !resp.status().is_success() {
            let (status, text) = (resp.status(), resp.text().await.unwrap_or_default());
            return Err(AppError::Upstream(format!("Gemini Imagen 接口返回 HTTP {status}: {}", text.chars().take(240).collect::<String>())));
        }
        return parse_imagen_response(&resp.json().await?);
    }

    let url = generate_endpoint(&provider.base_url, clean_id, false);
    let body = json!({
        "contents": [{ "role": "user", "parts": [{ "text": prompt }] }],
        "generationConfig": { "responseModalities": ["TEXT", "IMAGE"] }
    });
    let resp = post_json_checked(client, provider.protocol, &provider.api_key, &url, &body, "Gemini 生图接口返回 ").await?;
    parse_gemini_inline_image_response(&resp.json().await?)
}

fn parse_imagen_response(val: &Value) -> AppResult<GeneratedImage> {
    let pred = val.pointer("/predictions/0").ok_or_else(|| AppError::Upstream("Imagen 响应中未包含图片结果".into()))?;
    let b64 = pred.get("bytesBase64Encoded").and_then(Value::as_str)
        .ok_or_else(|| AppError::Upstream("Imagen 响应缺少 bytesBase64Encoded".into()))?;
    let mime_type = pred.get("mimeType").and_then(Value::as_str).unwrap_or("image/png").to_string();
    Ok(GeneratedImage { bytes: decode_base64_image(b64, "Imagen 图片 Base64 解码失败")?, mime_type, revised_prompt: None })
}

fn parse_gemini_inline_image_response(val: &Value) -> AppResult<GeneratedImage> {
    let parts = val.pointer("/candidates/0/content/parts").and_then(Value::as_array)
        .ok_or_else(|| AppError::Upstream("Gemini 生图响应中未包含内容块".into()))?;
    let mut revised_prompt = None;
    for part in parts {
        if let Some(t) = part.get("text").and_then(Value::as_str) && !t.trim().is_empty() { revised_prompt = Some(t.trim().to_string()); }
        if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data"))
            && let Some(b64) = inline.get("data").and_then(Value::as_str)
        {
            let mime_type = inline.get("mimeType").or_else(|| inline.get("mime_type")).and_then(Value::as_str).unwrap_or("image/png").to_string();
            return Ok(GeneratedImage { bytes: decode_base64_image(b64, "Gemini 图片 Base64 解码失败")?, mime_type, revised_prompt });
        }
    }
    Err(AppError::Upstream("Gemini 模型未返回图片数据，请确认所选模型支持图片输出。".into()))
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    let url = format!("{}/models", normalized_base(&provider.base_url));
    let resp = apply_auth(client.get(&url), provider.protocol, &provider.api_key).send().await?;
    if !resp.status().is_success() {
        let (status, text) = (resp.status(), resp.text().await.unwrap_or_default());
        return Err(AppError::Upstream(format!("Gemini 连通测试失败 HTTP {status}: {}", text.chars().take(160).collect::<String>())));
    }
    let val: Value = resp.json().await?;
    let count = val.get("models").and_then(Value::as_array).map_or(0, Vec::len);
    Ok(format!("Gemini 接口连通正常，检测到 {count} 个可用模型"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::Engine;
    use crate::core::llm::test_support::{MockResponse, byte_chunks, chat_request};
    use crate::core::llm::{ChatTurn, TurnImage};
    use crate::llm::test_util::{assert_empty_messages_rejected, assert_reasoning_format_ignored, run_complete, run_stream, sse, sse_resp};
    use crate::types::ProviderProtocol::Gemini;

    fn cand(parts: Value, finish: Option<&str>) -> Value {
        let mut c = json!({"content":{"parts":parts}});
        if let Some(r) = finish { c["finishReason"] = json!(r); }
        json!({"candidates":[c]})
    }

    #[test]
    fn reasoning_request_format_does_not_change_the_request_body() {
        let body = assert_reasoning_format_ignored("gemini-2.5-pro", |cfg| build_request_body(&chat_request("你好"), Some(cfg)));
        assert_eq!(body["generationConfig"]["thinkingConfig"]["thinkingBudget"], 4096);
    }

    #[test]
    fn tool_call_flag_gates_the_gemini_tool_declaration() {
        let req = chat_request("你好");
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("gemini-2.5-pro", "test");
        cfg.tool_call = false;
        assert!(build_request_body(&req, Some(&cfg)).get("tools").is_none());
        cfg.tool_call = true;
        let declared = &build_request_body(&req, Some(&cfg))["tools"][0]["functionDeclarations"][0];
        assert_eq!((declared["name"].as_str(), declared["parameters"]["properties"]["query"]["type"].as_str()), (Some("web_search"), Some("string")));
    }

    #[test]
    fn parses_gemini_text_and_function_call_parts() {
        let sample = cand(json!([
            {"thought":true,"text":"内部思考"},
            {"text":"我帮你查一下。"},
            {"functionCall":{"name":"web_search","args":{"query":"深圳天气"}}}
        ]), None);
        let (text, calls) = extract_parts_from_response(&sample).unwrap();
        assert_eq!((text.as_str(), calls.len(), calls[0].name.as_str()), ("我帮你查一下。", 1, "web_search"));
        assert_eq!(calls[0].arguments["query"], "深圳天气");
    }

    #[tokio::test]
    async fn stream_reads_text_and_function_calls_from_chunks() {
        let body = [
            cand(json!([{"text":"我先"}]), None),
            cand(json!([{"text":"查一下。"},{"functionCall":{"name":"web_search","args":{"query":"深圳天气"}}}]), Some("STOP")),
        ].iter().map(sse).collect::<String>();
        let out = run_stream(Gemini, MockResponse::sse(&[&body])).await;
        assert!(out.error.is_none() && out.text == "我先查一下。" && out.tool_calls.len() == 1, "{:?}", out.error);
        assert_eq!((out.tool_calls[0].name.as_str(), out.tool_calls[0].arguments["query"].as_str()), ("web_search", Some("深圳天气")));
    }

    #[tokio::test]
    async fn stream_decodes_identically_when_split_at_every_byte_position() {
        let payload = [
            sse(&cand(json!([{"text":"你好，世界！"}]), None)),
            sse(&cand(json!([{"text":" emoji 😀 mixed"}]), None)),
            sse(&cand(json!([{"functionCall":{"name":"web_search","args":{"query":"深圳的天气怎么样"}}}]), Some("STOP"))),
            "data: [DONE]\n\n".into(),
        ].concat();
        let baseline = run_stream(Gemini, MockResponse::sse(&[&payload])).await;
        assert!(baseline.error.is_none() && baseline.text == "你好，世界！ emoji 😀 mixed", "{:?}", baseline.error);
        assert_eq!((baseline.tool_calls.len(), baseline.tool_calls[0].arguments["query"].as_str()), (1, Some("深圳的天气怎么样")));

        let chunked = run_stream(Gemini, MockResponse::sse_bytes(byte_chunks(&payload))).await;
        assert!(chunked.error.is_none() && chunked.text == baseline.text && !chunked.text.contains('\u{fffd}'), "{:?}", chunked.error);
        assert_eq!(chunked.tool_calls[0].arguments, baseline.tool_calls[0].arguments);
    }

    #[tokio::test]
    async fn stream_reports_blocked_truncated_and_interrupted_responses() {
        for (ev, exp_text, exp_err) in [
            (json!({"promptFeedback":{"blockReason":"SAFETY"}}), "", Some("SAFETY")),
            (cand(json!([{"text":"半截"}]), Some("MAX_TOKENS")), "半截", Some("MAX_TOKENS")),
            (cand(json!([{"text":"半截"}]), Some("SAFETY")), "半截", None),
            (cand(json!([{"text":"半截"}]), None), "半截", None),
            (cand(json!([{"functionCall":{"name":"web_search","args":{"query":"半截"}}}]), Some("MAX_TOKENS")), "", None),
        ] {
            let out = run_stream(Gemini, sse_resp(&[ev])).await;
            assert_eq!(out.text, exp_text);
            let err = out.error.expect("must fail");
            if let Some(needle) = exp_err { assert!(err.contains(needle), "{err}"); }
            assert!(out.tool_calls.is_empty());
        }
    }

    #[tokio::test]
    async fn stream_reports_invalid_payload_and_missing_arguments() {
        let bad_json = run_stream(Gemini, MockResponse::sse(&["data: {oops\n\n"])).await;
        assert!(bad_json.error.is_some() && bad_json.tool_calls.is_empty());

        let invalid_utf8 = run_stream(Gemini, MockResponse::sse_bytes(vec![
            b"data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"".to_vec(),
            vec![0xff], b"\"}]}}]}\n\n".to_vec(),
        ])).await;
        assert!(invalid_utf8.error.is_some() && invalid_utf8.text.is_empty() && invalid_utf8.tool_calls.is_empty());

        let err_obj = run_stream(Gemini, sse_resp(&[json!({"error":{"message":"quota exceeded"}})])).await;
        assert!(err_obj.error.unwrap().contains("quota exceeded"));

        for fc in [json!({"name":"get_time"}), json!({"name":"get_time","args":[1,2]})] {
            let out = run_stream(Gemini, sse_resp(&[cand(json!([{"functionCall":fc}]), Some("STOP"))])).await;
            assert!(out.error.is_some() && out.tool_calls.is_empty());
        }
    }

    #[tokio::test]
    async fn complete_turn_validates_finish_reason_and_block_reason() {
        let ok = run_complete(Gemini, MockResponse::json(&cand(json!([{"text":"好了"},{"functionCall":{"name":"get_time","args":{}}}]), Some("STOP")))).await.unwrap();
        assert_eq!((ok.text.as_str(), &ok.tool_calls[0].arguments), ("好了", &json!({})));

        for bad in [
            cand(json!([{"text":"半截"}]), Some("MAX_TOKENS")),
            json!({"promptFeedback":{"blockReason":"SAFETY"}}),
            cand(json!([{"text":"没有原因"}]), None),
            cand(json!([{"functionCall":{"name":"web_search","args":"oops"}}]), Some("STOP")),
        ] {
            assert!(run_complete(Gemini, MockResponse::json(&bad)).await.is_err());
        }
    }

    #[tokio::test]
    async fn empty_message_list_is_rejected_instead_of_sending_hi() {
        assert_empty_messages_rejected(Gemini, "Gemini 请求缺少消息内容").await;
    }

    #[test]
    fn parses_both_imagen_and_gemini_inline_images() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"fake-png-bytes");
        let img1 = parse_imagen_response(&json!({"predictions":[{"bytesBase64Encoded":b64,"mimeType":"image/png"}]})).unwrap();
        assert_eq!((img1.bytes.as_slice(), img1.mime_type.as_str()), (b"fake-png-bytes".as_slice(), "image/png"));

        let img2 = parse_gemini_inline_image_response(&cand(json!([{"text":"画好啦"},{"inlineData":{"mimeType":"image/jpeg","data":b64}}]), None)).unwrap();
        assert_eq!((img2.bytes.as_slice(), img2.mime_type.as_str(), img2.revised_prompt.as_deref()), (b"fake-png-bytes".as_slice(), "image/jpeg", Some("画好啦")));
    }

    #[test]
    fn build_contents_serializes_images_as_inline_data_parts() {
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat, system_prompt: String::new(), tools: Vec::new(),
            messages: vec![ChatTurn::with_images("user", "看看", vec![TurnImage { mime_type: "image/webp".into(), data_base64: "QUJD".into() }])],
        };
        let contents = build_contents(&req);
        let parts = contents[0]["parts"].as_array().unwrap();
        assert_eq!((contents[0]["role"].as_str(), &parts[0], parts[1]["text"].as_str()), (Some("user"), &json!({"inlineData":{"mimeType":"image/webp","data":"QUJD"}}), Some("看看")));
    }

    #[test]
    fn tool_schema_keeps_parameters_named_like_schema_keywords() {
        let out = sanitize_schema_for_gemini(&json!({
            "type":"object","$schema":"https://json-schema.org/draft/2020-12/schema","title":"save_memory input",
            "default":{"kind":"person"},"additionalProperties":false,
            "properties":{"title":{"type":"string","title":"标题","default":""},"default":{"type":"string"},"additionalProperties":{"type":"boolean","default":false},"$schema":{"type":"string"}},
            "required":["title","default"]
        }));
        for kw in ["$schema", "title", "default", "additionalProperties"] { assert!(out.get(kw).is_none(), "{kw} must be dropped"); }
        let props = out["properties"].as_object().unwrap();
        assert_eq!(props.len(), 4);
        assert_eq!((&props["title"], &props["default"], &props["additionalProperties"], &props["$schema"]), (&json!({"type":"string"}), &json!({"type":"string"}), &json!({"type":"boolean"}), &json!({"type":"string"})));
        assert_eq!(out["required"], json!(["title", "default"]));
    }

    #[test]
    fn save_memory_tool_declaration_keeps_the_title_parameter() {
        let tools = vec![ToolSpec {
            name: "save_memory".into(), description: "写入记忆".into(),
            parameters: json!({"type":"object","properties":{"kind":{"type":"string","enum":["person","lore","episode"]},"title":{"type":"string","description":"话题标题"},"detail":{"type":"string"},"traits":{"type":"array","items":{"type":"string"}}},"required":["kind","title","detail"]}),
        }];
        let p = &build_tools(&tools)[0]["functionDeclarations"][0]["parameters"];
        assert_eq!(p["properties"]["title"], json!({"type":"string","description":"话题标题"}));
        assert_eq!((p["properties"]["kind"]["enum"][0].as_str(), p["properties"]["traits"]["items"]["type"].as_str()), (Some("person"), Some("string")));
        assert_eq!(p["required"], json!(["kind", "title", "detail"]));
    }

    #[test]
    fn nested_schemas_are_sanitized_but_their_property_names_are_not() {
        let out = sanitize_schema_for_gemini(&json!({
            "type":"object","title":"outer",
            "properties":{
                "items":{"type":"array","title":"列表","items":{"type":"object","title":"条目","default":{},"properties":{"title":{"type":"string","default":"x"},"default":{"type":"number"}}}},
                "choice":{"title":"二选一","anyOf":[{"type":"string","title":"A","default":"a"},{"type":"object","properties":{"title":{"type":"string"}}}]},
                "tuple":{"type":"array","items":[{"type":"string","title":"T0","default":"t"},{"type":"number"}]}
            }
        }));
        assert!(out.get("title").is_none());
        let (items, choice, tuple) = (&out["properties"]["items"], &out["properties"]["choice"], &out["properties"]["tuple"]);
        assert!(items.get("title").is_none() && items["items"].get("title").is_none() && items["items"].get("default").is_none());
        assert_eq!((&items["items"]["properties"]["title"], items["items"]["properties"]["default"]["type"].as_str()), (&json!({"type":"string"}), Some("number")));
        assert!(choice.get("title").is_none() && choice["anyOf"][0].get("title").is_none() && choice["anyOf"][0].get("default").is_none());
        assert_eq!(choice["anyOf"][1]["properties"]["title"]["type"], "string");
        assert!(tuple["items"][0].get("title").is_none() && tuple["items"][0].get("default").is_none());
        assert_eq!((tuple["items"][0]["type"].as_str(), tuple["items"][1]["type"].as_str()), (Some("string"), Some("number")));
    }
}
