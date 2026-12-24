use std::collections::HashMap;

use async_stream::try_stream;
use base64::Engine;
use reqwest::Client;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::core::llm::{
    GeneratedImage, LlmRequest, LlmStream, LlmStreamEvent, LlmToolCall, LlmTurnOutput, SseFrame,
    SsePump, ToolSpec,
};
use crate::db::ProviderRecord;
use crate::error::{AppError, AppResult};
use crate::types::{ModelConfigDto, ReasoningEffort};

pub fn normalized_base(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.ends_with("/v1beta") || trimmed.ends_with("/v1") {
        trimmed.to_string()
    } else {
        format!("{trimmed}/v1beta")
    }
}

fn clean_model_id(model: &str) -> &str {
    model.trim().strip_prefix("models/").unwrap_or(model.trim())
}

fn generate_endpoint(base_url: &str, model: &str, stream: bool) -> String {
    let base = normalized_base(base_url);
    let id = clean_model_id(model);
    if stream {
        format!("{base}/models/{id}:streamGenerateContent?alt=sse")
    } else {
        format!("{base}/models/{id}:generateContent")
    }
}

fn predict_endpoint(base_url: &str, model: &str) -> String {
    let base = normalized_base(base_url);
    let id = clean_model_id(model);
    format!("{base}/models/{id}:predict")
}

/// Schema keywords Gemini's `functionDeclarations` rejects. They are dropped only where they
/// appear as schema keywords, never where the same string is a parameter name.
///
/// `additionalProperties` is dropped rather than converted: Gemini's `Schema` object has no
/// equivalent keyword, so a conversion would have to invent one. Dropping keeps the tool
/// callable; a schema that relies on it loses only the map-value constraint.
const GEMINI_DROPPED_KEYWORDS: [&str; 4] = ["$schema", "additionalProperties", "default", "title"];

/// Keywords whose value is a map of *parameter name* -> schema. The map's own keys are data
/// (a parameter may legitimately be called `title`, `default` or `additionalProperties`).
const SCHEMA_MAP_KEYWORDS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];

/// Keywords whose value is a list of schemas.
const SCHEMA_LIST_KEYWORDS: [&str; 4] = ["anyOf", "oneOf", "allOf", "prefixItems"];

/// Keywords whose value is a single nested schema.
const SCHEMA_CHILD_KEYWORDS: [&str; 10] = [
    "items",
    "additionalItems",
    "not",
    "if",
    "then",
    "else",
    "contains",
    "propertyNames",
    "unevaluatedItems",
    "unevaluatedProperties",
];

/// Remove the JSON-Schema keywords Gemini does not accept, recursing only where a nested
/// schema can actually sit. Everything else (a parameter name under `properties`, a name in
/// `required`, an `enum` value, a `description`) is copied through untouched.
fn sanitize_schema_for_gemini(schema: &Value) -> Value {
    let Value::Object(map) = schema else {
        return schema.clone();
    };

    let mut out = serde_json::Map::new();
    for (keyword, value) in map {
        if GEMINI_DROPPED_KEYWORDS.contains(&keyword.as_str()) {
            continue;
        }
        let cleaned = if SCHEMA_MAP_KEYWORDS.contains(&keyword.as_str()) {
            sanitize_schema_map(value)
        } else if SCHEMA_LIST_KEYWORDS.contains(&keyword.as_str()) {
            sanitize_schema_list(value)
        } else if SCHEMA_CHILD_KEYWORDS.contains(&keyword.as_str()) {
            // `items` is a list of schemas in draft-07 tuple validation.
            if value.is_array() {
                sanitize_schema_list(value)
            } else {
                sanitize_schema_for_gemini(value)
            }
        } else {
            value.clone()
        };
        out.insert(keyword.clone(), cleaned);
    }
    Value::Object(out)
}

/// Sanitize the values of a name -> schema map, keeping every name.
fn sanitize_schema_map(value: &Value) -> Value {
    let Some(map) = value.as_object() else {
        return value.clone();
    };
    let mut out = serde_json::Map::with_capacity(map.len());
    for (name, schema) in map {
        out.insert(name.clone(), sanitize_schema_for_gemini(schema));
    }
    Value::Object(out)
}

/// Sanitize each schema in a list of schemas.
fn sanitize_schema_list(value: &Value) -> Value {
    let Some(list) = value.as_array() else {
        return value.clone();
    };
    Value::Array(list.iter().map(sanitize_schema_for_gemini).collect())
}

fn build_tools(tools: &[ToolSpec]) -> Value {
    let declarations: Vec<Value> = tools
        .iter()
        .map(|t| {
            json!({
                "name": t.name,
                "description": t.description,
                "parameters": sanitize_schema_for_gemini(&t.parameters),
            })
        })
        .collect();
    json!([{ "functionDeclarations": declarations }])
}

fn build_contents(req: &LlmRequest) -> Vec<Value> {
    let mut call_name_by_id: HashMap<String, String> = HashMap::new();
    let mut out: Vec<Value> = Vec::new();

    for m in &req.messages {
        if m.role == "assistant" && !m.tool_calls.is_empty() {
            let mut parts = Vec::new();
            if !m.content.trim().is_empty() {
                parts.push(json!({ "text": m.content }));
            }
            for call in &m.tool_calls {
                call_name_by_id.insert(call.id.clone(), call.name.clone());
                parts.push(json!({
                    "functionCall": {
                        "name": call.name,
                        "args": call.arguments,
                    }
                }));
            }
            push_or_merge_turn(&mut out, "model", parts);
            continue;
        }

        if m.role == "tool" {
            let fn_name = m
                .tool_call_id
                .as_deref()
                .and_then(|id| call_name_by_id.get(id))
                .cloned()
                .unwrap_or_else(|| "tool".to_string());
            let response_obj = serde_json::from_str::<Value>(&m.content)
                .ok()
                .filter(|v| v.is_object())
                .unwrap_or_else(|| json!({ "result": m.content }));
            let part = json!({
                "functionResponse": {
                    "name": fn_name,
                    "response": response_obj,
                }
            });
            push_or_merge_turn(&mut out, "user", vec![part]);
            continue;
        }

        let role = if m.role == "assistant" {
            "model"
        } else {
            "user"
        };
        let mut parts = Vec::new();
        for img in &m.images {
            parts.push(json!({
                "inlineData": {
                    "mimeType": img.mime_type,
                    "data": img.data_base64,
                }
            }));
        }
        if !m.images.is_empty() {
            if !m.content.trim().is_empty() {
                parts.push(json!({ "text": m.content }));
            }
        } else {
            parts.push(json!({ "text": m.content }));
        }
        push_or_merge_turn(&mut out, role, parts);
    }

    out
}

fn push_or_merge_turn(out: &mut Vec<Value>, role: &str, mut parts: Vec<Value>) {
    if let Some(last) = out.last_mut()
        && last.get("role").and_then(|v| v.as_str()) == Some(role)
        && let Some(arr) = last.get_mut("parts").and_then(|v| v.as_array_mut())
    {
        arr.append(&mut parts);
        return;
    }
    out.push(json!({
        "role": role,
        "parts": parts,
    }));
}

fn build_request_body(req: &LlmRequest, cfg: Option<&ModelConfigDto>) -> Value {
    let mut body = json!({
        "contents": build_contents(req),
    });

    if !req.system_prompt.trim().is_empty() {
        body["systemInstruction"] = json!({
            "parts": [{ "text": req.system_prompt }]
        });
    }

    let allow_tools = cfg.map(|c| c.tool_call).unwrap_or(true);
    if allow_tools && !req.tools.is_empty() {
        body["tools"] = build_tools(&req.tools);
    }

    let mut gen_cfg = serde_json::Map::new();
    if let Some(c) = cfg {
        if let Some(max_out) = c.max_output_tokens.filter(|&v| v > 0) {
            gen_cfg.insert("maxOutputTokens".to_string(), json!(max_out));
        }
        if c.reasoning && c.default_reasoning_effort != ReasoningEffort::None {
            let budget = c.reasoning_budget_tokens.filter(|&v| v > 0).unwrap_or(
                match c.default_reasoning_effort {
                    ReasoningEffort::Low => 1024,
                    ReasoningEffort::Medium => 4096,
                    ReasoningEffort::High => 8192,
                    ReasoningEffort::Xhigh | ReasoningEffort::Max => 16384,
                    ReasoningEffort::None => 0,
                },
            );
            if budget > 0 {
                gen_cfg.insert(
                    "thinkingConfig".to_string(),
                    json!({ "thinkingBudget": budget }),
                );
            }
        }
    }
    if !gen_cfg.is_empty() {
        body["generationConfig"] = Value::Object(gen_cfg);
    }

    body
}

fn selected_candidate(val: &Value) -> Option<&Value> {
    val.get("candidates")
        .and_then(|v| v.as_array())?
        .iter()
        .enumerate()
        .find(|(position, candidate)| match candidate.get("index") {
            Some(index) => index.as_u64() == Some(0),
            None => *position == 0,
        })
        .map(|(_, candidate)| candidate)
}

fn extract_parts_from_response(val: &Value) -> AppResult<(String, Vec<LlmToolCall>)> {
    let mut text = String::new();
    let mut calls = Vec::new();

    if let Some(parts) = selected_candidate(val)
        .and_then(|candidate| candidate.pointer("/content/parts"))
        .and_then(|v| v.as_array())
    {
        for part in parts {
            // Skip Gemini internal thought summaries when streaming/returning user-facing text
            if part.get("thought").and_then(|v| v.as_bool()) == Some(true) {
                continue;
            }
            if let Some(t) = part.get("text").and_then(|v| v.as_str()) {
                text.push_str(t);
            }
            if let Some(fc) = part.get("functionCall") {
                let name = fc
                    .get("name")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .ok_or_else(|| AppError::Upstream("Gemini 工具调用缺少名称".to_string()))?;
                let arguments = match fc.get("args") {
                    Some(Value::Object(map)) => Value::Object(map.clone()),
                    Some(_) => {
                        return Err(AppError::Upstream(
                            "Gemini 工具调用参数必须是 JSON 对象".to_string(),
                        ));
                    }
                    None => {
                        return Err(AppError::Upstream(format!("工具调用 {name} 缺少参数")));
                    }
                };
                calls.push(LlmToolCall {
                    id: format!("gemini-call-{}", Uuid::new_v4().simple()),
                    name: name.to_string(),
                    arguments,
                });
            }
        }
    }

    Ok((text, calls))
}

fn gemini_error_message(value: &Value) -> String {
    let message = value
        .get("message")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
        .unwrap_or_else(|| value.to_string());
    format!("Gemini 返回错误：{message}")
}

fn validate_gemini_finish_reason(reason: &str) -> AppResult<()> {
    match reason {
        "STOP" => Ok(()),
        "MAX_TOKENS" => Err(AppError::Upstream(
            "Gemini 回复被截断（finishReason=MAX_TOKENS）".to_string(),
        )),
        other => Err(AppError::Upstream(format!(
            "Gemini 回复异常结束（finishReason={other}）"
        ))),
    }
}

fn check_gemini_failure(val: &Value) -> AppResult<()> {
    if let Some(error) = val.get("error").filter(|v| !v.is_null()) {
        return Err(AppError::Upstream(gemini_error_message(error)));
    }
    if let Some(reason) = val
        .pointer("/promptFeedback/blockReason")
        .and_then(|v| v.as_str())
    {
        return Err(AppError::Upstream(format!(
            "Gemini 请求被拦截（blockReason={reason}）"
        )));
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
    if payload.is_empty() || payload == "[DONE]" {
        return Ok(Vec::new());
    }
    let val: Value = serde_json::from_str(payload)
        .map_err(|err| AppError::Upstream(format!("Gemini 流数据不是有效的 JSON：{err}")))?;
    check_gemini_failure(&val)?;
    let Some(candidate) = selected_candidate(&val) else {
        return Ok(Vec::new());
    };
    if let Some(reason) = candidate.get("finishReason").and_then(|v| v.as_str()) {
        state.finish_reason = Some(reason.to_string());
    }
    let (text, calls) = extract_parts_from_response(&val)?;
    state.pending_calls.extend(calls);
    Ok(if text.is_empty() {
        Vec::new()
    } else {
        vec![text]
    })
}

pub async fn stream_chat(
    client: Client,
    provider: ProviderRecord,
    model: String,
    model_cfg: Option<ModelConfigDto>,
    req: LlmRequest,
) -> AppResult<LlmStream> {
    if req.messages.is_empty() {
        return Err(AppError::BadRequest("Gemini 请求缺少消息内容".to_string()));
    }

    let url = generate_endpoint(&provider.base_url, &model, true);
    let body = build_request_body(&req, model_cfg.as_ref());

    let mut builder = client.post(&url).json(&body);
    if !provider.api_key.trim().is_empty() {
        builder = builder.header("x-goog-api-key", provider.api_key.trim());
    }

    let resp = builder.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "Gemini API 返回 HTTP {status}: {}",
            text.chars().take(240).collect::<String>()
        )));
    }

    let mut pump = SsePump::new(resp.bytes_stream());
    let stream = try_stream! {
        let mut state = GeminiStreamState::default();

        while let Some(frame) = pump.next_frame().await {
            let frame = frame?;
            for delta in apply_gemini_frame(&mut state, &frame)? {
                yield LlmStreamEvent::TextDelta(delta);
            }
            if state.finish_reason.is_some() {
                break;
            }
        }

        let reason = state.finish_reason.as_deref().ok_or_else(|| {
            AppError::Upstream("Gemini 流在收到 finishReason 之前中断".to_string())
        })?;
        validate_gemini_finish_reason(reason)?;

        if !state.pending_calls.is_empty() {
            yield LlmStreamEvent::ToolCalls(state.pending_calls);
        }
    };

    Ok(Box::pin(stream))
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

    let mut builder = client.post(&url).json(&body);
    if !provider.api_key.trim().is_empty() {
        builder = builder.header("x-goog-api-key", provider.api_key.trim());
    }

    let resp = builder.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "Gemini API 返回 HTTP {status}: {}",
            text.chars().take(240).collect::<String>()
        )));
    }

    let val: Value = resp.json().await?;
    parse_gemini_response(&val)
}

/// Validate a non-streaming Gemini payload: an `error` object, `promptFeedback.blockReason`,
/// a missing candidate or finish reason, a non-`STOP` finish reason and malformed function
/// calls are all explicit errors.
pub fn parse_gemini_response(val: &Value) -> AppResult<LlmTurnOutput> {
    check_gemini_failure(val)?;
    let candidate = selected_candidate(val)
        .ok_or_else(|| AppError::Upstream("Gemini 响应缺少候选结果".to_string()))?;
    let reason = candidate
        .get("finishReason")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Upstream("Gemini 响应缺少 finishReason".to_string()))?;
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
    let lower = clean_id.to_ascii_lowercase();

    if lower.starts_with("imagen") {
        // Imagen API: POST /models/{model}:predict
        let url = predict_endpoint(&provider.base_url, clean_id);
        let aspect_ratio = match size.unwrap_or("1024x1024") {
            "1792x1024" | "1536x1024" | "16:9" => "16:9",
            "1024x1792" | "1024x1536" | "9:16" => "9:16",
            "4:3" => "4:3",
            "3:4" => "3:4",
            _ => "1:1",
        };
        let body = json!({
            "instances": [{ "prompt": prompt }],
            "parameters": {
                "sampleCount": 1,
                "aspectRatio": aspect_ratio,
            }
        });

        let mut builder = client.post(&url).json(&body);
        if !provider.api_key.trim().is_empty() {
            builder = builder.header("x-goog-api-key", provider.api_key.trim());
        }
        let resp = builder.send().await?;
        if !resp.status().is_success() {
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            return Err(AppError::Upstream(format!(
                "Gemini Imagen 接口返回 HTTP {status}: {}",
                text.chars().take(240).collect::<String>()
            )));
        }
        let val: Value = resp.json().await?;
        return parse_imagen_response(&val);
    }

    // Native Gemini multimodal image generation: POST /models/{model}:generateContent
    let url = generate_endpoint(&provider.base_url, clean_id, false);
    let body = json!({
        "contents": [{
            "role": "user",
            "parts": [{ "text": prompt }]
        }],
        "generationConfig": {
            "responseModalities": ["TEXT", "IMAGE"]
        }
    });

    let mut builder = client.post(&url).json(&body);
    if !provider.api_key.trim().is_empty() {
        builder = builder.header("x-goog-api-key", provider.api_key.trim());
    }
    let resp = builder.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "Gemini 生图接口返回 HTTP {status}: {}",
            text.chars().take(240).collect::<String>()
        )));
    }
    let val: Value = resp.json().await?;
    parse_gemini_inline_image_response(&val)
}

fn parse_imagen_response(val: &Value) -> AppResult<GeneratedImage> {
    let pred = val
        .pointer("/predictions/0")
        .ok_or_else(|| AppError::Upstream("Imagen 响应中未包含图片结果".to_string()))?;
    let b64 = pred
        .get("bytesBase64Encoded")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AppError::Upstream("Imagen 响应缺少 bytesBase64Encoded".to_string()))?;
    let mime_type = pred
        .get("mimeType")
        .and_then(|v| v.as_str())
        .unwrap_or("image/png")
        .to_string();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| AppError::Upstream(format!("Imagen 图片 Base64 解码失败: {e}")))?;
    Ok(GeneratedImage {
        bytes,
        mime_type,
        revised_prompt: None,
    })
}

fn parse_gemini_inline_image_response(val: &Value) -> AppResult<GeneratedImage> {
    let parts = val
        .pointer("/candidates/0/content/parts")
        .and_then(|v| v.as_array())
        .ok_or_else(|| AppError::Upstream("Gemini 生图响应中未包含内容块".to_string()))?;

    let mut revised_prompt = None;
    for part in parts {
        if let Some(t) = part.get("text").and_then(|v| v.as_str())
            && !t.trim().is_empty()
        {
            revised_prompt = Some(t.trim().to_string());
        }
        if let Some(inline) = part.get("inlineData").or_else(|| part.get("inline_data"))
            && let Some(b64) = inline.get("data").and_then(|v| v.as_str())
        {
            let mime_type = inline
                .get("mimeType")
                .or_else(|| inline.get("mime_type"))
                .and_then(|v| v.as_str())
                .unwrap_or("image/png")
                .to_string();
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(b64)
                .map_err(|e| AppError::Upstream(format!("Gemini 图片 Base64 解码失败: {e}")))?;
            return Ok(GeneratedImage {
                bytes,
                mime_type,
                revised_prompt,
            });
        }
    }

    Err(AppError::Upstream(
        "Gemini 模型未返回图片数据，请确认所选模型支持图片输出。".to_string(),
    ))
}

pub async fn test_connection(client: &Client, provider: &ProviderRecord) -> AppResult<String> {
    let url = format!("{}/models", normalized_base(&provider.base_url));
    let mut builder = client.get(&url);
    if !provider.api_key.trim().is_empty() {
        builder = builder.header("x-goog-api-key", provider.api_key.trim());
    }
    let resp = builder.send().await?;
    if !resp.status().is_success() {
        let status = resp.status();
        let text = resp.text().await.unwrap_or_default();
        return Err(AppError::Upstream(format!(
            "Gemini 连通测试失败 HTTP {status}: {}",
            text.chars().take(160).collect::<String>()
        )));
    }
    let val: Value = resp.json().await?;
    let count = val
        .get("models")
        .and_then(|v| v.as_array())
        .map(|a| a.len())
        .unwrap_or(0);
    Ok(format!("Gemini 接口连通正常，检测到 {count} 个可用模型"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::llm::test_support::{
        MockResponse, MockServer, StreamOutcome, byte_chunks, chat_request, collect_stream,
    };
    use crate::types::{ProviderProtocol, ReasoningRequestFormat};

    /// Gemini always uses `thinkingConfig.thinkingBudget`; `reasoning_effort` is not a Gemini
    /// field, so the stored format is ignored. All three settings must build one body.
    #[test]
    fn reasoning_request_format_does_not_change_the_request_body() {
        let mut bodies = Vec::new();
        for format in [
            ReasoningRequestFormat::Auto,
            ReasoningRequestFormat::ReasoningEffort,
            ReasoningRequestFormat::Thinking,
        ] {
            let mut cfg = ModelConfigDto::conservative_gpt56_sol("gemini-2.5-pro", "test");
            cfg.reasoning_request_format = format;
            bodies.push(build_request_body(&chat_request("你好"), Some(&cfg)));
        }
        assert_eq!(bodies[0], bodies[1]);
        assert_eq!(bodies[0], bodies[2]);
        assert_eq!(
            bodies[0]["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            4096
        );
    }

    /// `tool_call = false` must omit `tools`; `true` must send the sanitized declaration.
    #[test]
    fn tool_call_flag_gates_the_gemini_tool_declaration() {
        let req = chat_request("你好");
        let mut cfg = ModelConfigDto::conservative_gpt56_sol("gemini-2.5-pro", "test");

        cfg.tool_call = false;
        let body = build_request_body(&req, Some(&cfg));
        assert!(body.get("tools").is_none());

        cfg.tool_call = true;
        let body = build_request_body(&req, Some(&cfg));
        let declared = &body["tools"][0]["functionDeclarations"][0];
        assert_eq!(declared["name"], "web_search");
        assert_eq!(
            declared["parameters"]["properties"]["query"]["type"],
            "string"
        );
    }

    fn sse(payload: &Value) -> String {
        format!("data: {}\n\n", payload)
    }

    async fn start_and_collect(response: MockResponse) -> StreamOutcome {
        let server = MockServer::start(vec![response]).await;
        let stream = stream_chat(
            reqwest::Client::new(),
            server.provider(ProviderProtocol::Gemini),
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
            &server.provider(ProviderProtocol::Gemini),
            "mock-model",
            None,
            &chat_request("你好"),
        )
        .await
    }

    #[test]
    fn parses_gemini_text_and_function_call_parts() {
        let sample = json!({
            "candidates": [{
                "content": {
                    "role": "model",
                    "parts": [
                        { "thought": true, "text": "内部思考" },
                        { "text": "我帮你查一下。" },
                        { "functionCall": { "name": "web_search", "args": { "query": "深圳天气" } } }
                    ]
                }
            }]
        });
        let (text, calls) = extract_parts_from_response(&sample).unwrap();
        assert_eq!(text, "我帮你查一下。");
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].name, "web_search");
        assert_eq!(calls[0].arguments["query"], "深圳天气");
    }

    #[tokio::test]
    async fn stream_reads_text_and_function_calls_from_chunks() {
        let body = [
            sse(&json!({"candidates":[{"content":{"parts":[{"text":"我先"}]}}]})),
            sse(&json!({"candidates":[{"content":{"parts":[
                {"text":"查一下。"},
                {"functionCall":{"name":"web_search","args":{"query":"深圳天气"}}}
            ]},"finishReason":"STOP"}]})),
        ]
        .concat();
        let outcome = start_and_collect(MockResponse::sse(&[&body])).await;
        assert!(outcome.error.is_none(), "{:?}", outcome.error);
        assert_eq!(outcome.text, "我先查一下。");
        assert_eq!(outcome.tool_calls.len(), 1);
        assert_eq!(outcome.tool_calls[0].name, "web_search");
        assert_eq!(outcome.tool_calls[0].arguments["query"], "深圳天气");
    }

    /// Splitting the response body at every single byte position must decode exactly like
    /// the unsplit body: same text, same Chinese tool arguments, no replacement characters.
    #[tokio::test]
    async fn stream_decodes_identically_when_split_at_every_byte_position() {
        let payload = [
            sse(&json!({"candidates":[{"content":{"parts":[{"text":"你好，世界！"}]}}]})),
            sse(&json!({"candidates":[{"content":{"parts":[{"text":" emoji 😀 mixed"}]}}]})),
            sse(&json!({"candidates":[{"content":{"parts":[
                {"functionCall":{"name":"web_search","args":{"query":"深圳的天气怎么样"}}}
            ]},"finishReason":"STOP"}]})),
            "data: [DONE]\n\n".to_string(),
        ]
        .concat();

        let baseline = start_and_collect(MockResponse::sse(&[&payload])).await;
        assert!(baseline.error.is_none(), "{:?}", baseline.error);
        assert_eq!(baseline.text, "你好，世界！ emoji 😀 mixed");
        assert_eq!(baseline.tool_calls.len(), 1);
        assert_eq!(
            baseline.tool_calls[0].arguments["query"],
            "深圳的天气怎么样"
        );

        let chunked = start_and_collect(MockResponse::sse_bytes(byte_chunks(&payload))).await;
        assert!(chunked.error.is_none(), "{:?}", chunked.error);
        assert_eq!(chunked.text, baseline.text);
        assert_eq!(
            chunked.tool_calls[0].arguments,
            baseline.tool_calls[0].arguments
        );
        assert!(!chunked.text.contains('\u{fffd}'));
    }

    #[tokio::test]
    async fn stream_reports_blocked_truncated_and_interrupted_responses() {
        let blocked = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "promptFeedback": {"blockReason": "SAFETY"}
        }))]))
        .await;
        assert!(blocked.error.unwrap().contains("SAFETY"));
        assert!(blocked.tool_calls.is_empty());

        let truncated = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"candidates":[{"content":{"parts":[{"text":"半截"}]},"finishReason":"MAX_TOKENS"}]})),
        ]))
        .await;
        assert_eq!(truncated.text, "半截");
        assert!(truncated.error.unwrap().contains("MAX_TOKENS"));
        assert!(truncated.tool_calls.is_empty());

        let safety = start_and_collect(MockResponse::sse(&[
            &sse(&json!({"candidates":[{"content":{"parts":[{"text":"半截"}]},"finishReason":"SAFETY"}]})),
        ]))
        .await;
        assert!(safety.error.is_some());

        let no_finish_reason = start_and_collect(MockResponse::sse(&[&sse(
            &json!({"candidates":[{"content":{"parts":[{"text":"半截"}]}}]}),
        )]))
        .await;
        assert_eq!(no_finish_reason.text, "半截");
        assert!(no_finish_reason.error.is_some());

        let truncated_tool = start_and_collect(MockResponse::sse(&[&sse(
            &json!({"candidates":[{"content":{"parts":[
                {"functionCall":{"name":"web_search","args":{"query":"半截"}}}
            ]},"finishReason":"MAX_TOKENS"}]}),
        )]))
        .await;
        assert!(truncated_tool.error.is_some());
        assert!(truncated_tool.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn stream_reports_invalid_payload_and_missing_arguments() {
        let bad_json = start_and_collect(MockResponse::sse(&["data: {oops\n\n"])).await;
        assert!(bad_json.error.is_some());
        assert!(bad_json.tool_calls.is_empty());

        let invalid_utf8 = start_and_collect(MockResponse::sse_bytes(vec![
            b"data: {\"candidates\": [{\"content\": {\"parts\": [{\"text\": \"".to_vec(),
            vec![0xff],
            b"\"}]}}]}\n\n".to_vec(),
        ]))
        .await;
        assert!(invalid_utf8.error.is_some(), "invalid UTF-8 must fail");
        assert!(invalid_utf8.text.is_empty());
        assert!(invalid_utf8.tool_calls.is_empty());

        let error_object = start_and_collect(MockResponse::sse(&[&sse(&json!({
            "error": {"message": "quota exceeded"}
        }))]))
        .await;
        assert!(error_object.error.unwrap().contains("quota exceeded"));

        let missing_args = start_and_collect(MockResponse::sse(&[&sse(
            &json!({"candidates":[{"content":{"parts":[
                {"functionCall":{"name":"get_time"}}
            ]},"finishReason":"STOP"}]}),
        )]))
        .await;
        assert!(missing_args.error.is_some());
        assert!(missing_args.tool_calls.is_empty());

        let wrong_type_args = start_and_collect(MockResponse::sse(&[&sse(
            &json!({"candidates":[{"content":{"parts":[
                {"functionCall":{"name":"get_time","args":[1,2]}}
            ]},"finishReason":"STOP"}]}),
        )]))
        .await;
        assert!(wrong_type_args.error.is_some());
        assert!(wrong_type_args.tool_calls.is_empty());
    }

    #[tokio::test]
    async fn complete_turn_validates_finish_reason_and_block_reason() {
        let ok = complete(MockResponse::json(&json!({
            "candidates": [{
                "content": {"parts": [{"text": "好了"}, {"functionCall": {"name": "get_time", "args": {}}}]},
                "finishReason": "STOP"
            }]
        })))
        .await
        .unwrap();
        assert_eq!(ok.text, "好了");
        assert_eq!(ok.tool_calls[0].arguments, json!({}));

        let truncated = complete(MockResponse::json(&json!({
            "candidates": [{
                "content": {"parts": [{"text": "半截"}]},
                "finishReason": "MAX_TOKENS"
            }]
        })))
        .await;
        assert!(truncated.is_err());

        let blocked = complete(MockResponse::json(&json!({
            "promptFeedback": {"blockReason": "SAFETY"}
        })))
        .await;
        assert!(blocked.is_err());

        let missing_reason = complete(MockResponse::json(&json!({
            "candidates": [{"content": {"parts": [{"text": "没有原因"}]}}]
        })))
        .await;
        assert!(missing_reason.is_err());

        let bad_args = complete(MockResponse::json(&json!({
            "candidates": [{
                "content": {"parts": [{"functionCall": {"name": "web_search", "args": "oops"}}]},
                "finishReason": "STOP"
            }]
        })))
        .await;
        assert!(bad_args.is_err());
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
            server.provider(ProviderProtocol::Gemini),
            "mock-model".to_string(),
            None,
            req.clone(),
        )
        .await
        {
            Ok(_) => panic!("empty messages must be rejected"),
            Err(err) => err,
        };
        assert_eq!(err.to_string(), "Gemini 请求缺少消息内容");
        assert!(server.request_bodies().await.is_empty());
        assert!(
            complete_turn(
                &reqwest::Client::new(),
                &server.provider(ProviderProtocol::Gemini),
                "mock-model",
                None,
                &req,
            )
            .await
            .is_err()
        );
    }

    #[test]
    fn parses_both_imagen_and_gemini_inline_images() {
        let b64 = base64::engine::general_purpose::STANDARD.encode(b"fake-png-bytes");
        let imagen = json!({
            "predictions": [{
                "bytesBase64Encoded": b64,
                "mimeType": "image/png"
            }]
        });
        let img1 = parse_imagen_response(&imagen).unwrap();
        assert_eq!(img1.bytes, b"fake-png-bytes");
        assert_eq!(img1.mime_type, "image/png");

        let gemini_img = json!({
            "candidates": [{
                "content": {
                    "parts": [
                        { "text": "画好啦" },
                        { "inlineData": { "mimeType": "image/jpeg", "data": b64 } }
                    ]
                }
            }]
        });
        let img2 = parse_gemini_inline_image_response(&gemini_img).unwrap();
        assert_eq!(img2.bytes, b"fake-png-bytes");
        assert_eq!(img2.mime_type, "image/jpeg");
        assert_eq!(img2.revised_prompt.as_deref(), Some("画好啦"));
    }

    #[test]
    fn build_contents_serializes_images_as_inline_data_parts() {
        use crate::core::llm::{ChatTurn, TurnImage};
        let req = LlmRequest {
            role: crate::types::ModelRole::Chat,
            system_prompt: String::new(),
            messages: vec![ChatTurn::with_images(
                "user",
                "看看",
                vec![TurnImage {
                    mime_type: "image/webp".to_string(),
                    data_base64: "QUJD".to_string(),
                }],
            )],
            tools: Vec::new(),
        };
        let contents = build_contents(&req);
        assert_eq!(contents[0]["role"], "user");
        let parts = contents[0]["parts"].as_array().unwrap();
        assert_eq!(parts[0]["inlineData"]["mimeType"], "image/webp");
        assert_eq!(parts[0]["inlineData"]["data"], "QUJD");
        assert_eq!(parts[1]["text"], "看看");
    }

    /// The `save_memory` parameter schema as it exists in `src/tools/memory.rs`: a parameter
    /// literally named `title` next to a `required` list that names it again.
    fn save_memory_like_schema() -> Value {
        json!({
            "type": "object",
            "properties": {
                "kind": { "type": "string", "enum": ["person", "lore", "episode"] },
                "title": { "type": "string", "description": "话题标题" },
                "detail": { "type": "string" },
                "traits": { "type": "array", "items": { "type": "string" } },
            },
            "required": ["kind", "title", "detail"],
        })
    }

    #[test]
    fn tool_schema_keeps_parameters_named_like_schema_keywords() {
        let schema = json!({
            "type": "object",
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "title": "save_memory input",
            "default": { "kind": "person" },
            "additionalProperties": false,
            "properties": {
                "title": { "type": "string", "title": "标题", "default": "" },
                "default": { "type": "string" },
                "additionalProperties": { "type": "boolean", "default": false },
                "$schema": { "type": "string" },
            },
            "required": ["title", "default"],
        });

        let out = sanitize_schema_for_gemini(&schema);

        // Schema-level keywords Gemini rejects are gone.
        for keyword in ["$schema", "title", "default", "additionalProperties"] {
            assert!(out.get(keyword).is_none(), "{keyword} must be dropped");
        }
        // Parameter names are data: every one survives with its schema intact.
        let props = out["properties"].as_object().unwrap();
        assert_eq!(props.len(), 4);
        assert_eq!(props["title"]["type"], "string");
        assert_eq!(props["default"]["type"], "string");
        assert_eq!(props["additionalProperties"]["type"], "boolean");
        assert_eq!(props["$schema"]["type"], "string");
        // Keywords inside a property's own schema are still dropped.
        assert!(props["title"].get("title").is_none());
        assert!(props["title"].get("default").is_none());
        assert!(props["additionalProperties"].get("default").is_none());
        // `required` is a list of names, not a schema.
        assert_eq!(out["required"], json!(["title", "default"]));
    }

    #[test]
    fn save_memory_tool_declaration_keeps_the_title_parameter() {
        let tools = vec![ToolSpec {
            name: "save_memory".to_string(),
            description: "写入记忆".to_string(),
            parameters: save_memory_like_schema(),
        }];
        let body = build_tools(&tools);
        let params = &body[0]["functionDeclarations"][0]["parameters"];
        assert_eq!(params["properties"]["title"]["type"], "string");
        assert_eq!(params["properties"]["title"]["description"], "话题标题");
        assert_eq!(params["properties"]["kind"]["enum"][0], "person");
        assert_eq!(params["properties"]["traits"]["items"]["type"], "string");
        assert_eq!(params["required"], json!(["kind", "title", "detail"]));
    }

    #[test]
    fn nested_schemas_are_sanitized_but_their_property_names_are_not() {
        let schema = json!({
            "type": "object",
            "title": "outer",
            "properties": {
                "items": {
                    "type": "array",
                    "title": "列表",
                    "items": {
                        "type": "object",
                        "title": "条目",
                        "default": {},
                        "properties": {
                            "title": { "type": "string", "default": "x" },
                            "default": { "type": "number" },
                        },
                    },
                },
                "choice": {
                    "title": "二选一",
                    "anyOf": [
                        { "type": "string", "title": "A", "default": "a" },
                        { "type": "object", "properties": { "title": { "type": "string" } } },
                    ],
                },
                "tuple": {
                    "type": "array",
                    "items": [
                        { "type": "string", "title": "T0", "default": "t" },
                        { "type": "number" },
                    ],
                },
            },
        });

        let out = sanitize_schema_for_gemini(&schema);
        assert!(out.get("title").is_none());

        let items = &out["properties"]["items"];
        assert!(items.get("title").is_none());
        assert!(items["items"].get("title").is_none());
        assert!(items["items"].get("default").is_none());
        assert_eq!(items["items"]["properties"]["title"]["type"], "string");
        assert!(
            items["items"]["properties"]["title"]
                .get("default")
                .is_none()
        );
        assert_eq!(items["items"]["properties"]["default"]["type"], "number");

        let choice = &out["properties"]["choice"];
        assert!(choice.get("title").is_none());
        assert!(choice["anyOf"][0].get("title").is_none());
        assert!(choice["anyOf"][0].get("default").is_none());
        assert_eq!(choice["anyOf"][1]["properties"]["title"]["type"], "string");

        let tuple = &out["properties"]["tuple"];
        assert!(tuple["items"][0].get("title").is_none());
        assert!(tuple["items"][0].get("default").is_none());
        assert_eq!(tuple["items"][0]["type"], "string");
        assert_eq!(tuple["items"][1]["type"], "number");
    }
}
