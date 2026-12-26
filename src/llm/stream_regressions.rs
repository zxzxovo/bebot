use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};

use super::{anthropic, gemini, openai, openai_responses};
use crate::core::llm::LlmStreamEvent;
use crate::core::llm::test_support::{MockResponse, MockServer, chat_request};
use crate::error::{AppError, AppResult};
use crate::types::ProviderProtocol;

use ProviderProtocol::{Anthropic, Gemini, OpenaiCompletions, OpenaiResponses};

const PROTOCOLS: [ProviderProtocol; 4] = [OpenaiCompletions, OpenaiResponses, Anthropic, Gemini];

fn sse(value: Value) -> String {
    format!("data: {value}\n\n")
}

fn script(protocol: ProviderProtocol, arguments: &str) -> Vec<String> {
    match protocol {
        OpenaiCompletions => vec![
            sse(json!({"choices":[{"delta":{"content":"partial"}}]})),
            sse(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"fixture_call","function":{"name":"fixture_echo","arguments":arguments}}]}}]})),
            sse(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ],
        OpenaiResponses => vec![
            sse(json!({"type":"response.output_text.delta","delta":"partial"})),
            sse(json!({"type":"response.output_item.added","item":{"type":"function_call","id":"fixture_item","call_id":"fixture_call","name":"fixture_echo"}})),
            sse(json!({"type":"response.function_call_arguments.delta","item_id":"fixture_item","delta":arguments})),
            sse(json!({"type":"response.function_call_arguments.done","item_id":"fixture_item","arguments":arguments})),
            sse(json!({"type":"response.completed","response":{"status":"completed","output":[]}})),
        ],
        Anthropic => vec![
            sse(json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}})),
            sse(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"fixture_call","name":"fixture_echo","input":{}}})),
            sse(json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":arguments}})),
            sse(json!({"type":"content_block_stop","index":1})),
            sse(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}})),
            sse(json!({"type":"message_stop"})),
        ],
        Gemini => vec![
            sse(json!({"candidates":[{"index":0,"content":{"parts":[{"text":"partial"}]}}]})),
            sse(json!({"candidates":[{"index":0,"content":{"parts":[{"functionCall":{"name":"fixture_echo","args":serde_json::from_str::<Value>(arguments).unwrap()}}]}}]})),
            sse(json!({"candidates":[{"index":0,"finishReason":"STOP"}]})),
        ],
    }
}

fn response(frames: &[String]) -> MockResponse {
    MockResponse::sse(&frames.iter().map(String::as_str).collect::<Vec<_>>())
}

async fn events(protocol: ProviderProtocol, response: MockResponse) -> Vec<AppResult<LlmStreamEvent>> {
    let server = MockServer::start(vec![response]).await;
    let (client, provider) = (reqwest::Client::new(), server.provider(protocol));
    let mut req = chat_request("fixture request");
    req.tools[0].name = "fixture_echo".into();
    tokio::time::timeout(Duration::from_secs(2), async {
        let model = "fixture-model".into();
        let stream = match protocol {
            OpenaiCompletions => openai::stream_chat(client, provider, model, None, req).await,
            OpenaiResponses => openai_responses::stream_chat(client, provider, model, None, req).await,
            Anthropic => anthropic::stream_chat(client, provider, model, None, req).await,
            Gemini => gemini::stream_chat(client, provider, model, None, req).await,
        }.expect("local fixture request is accepted");
        stream.collect().await
    })
    .await
    .unwrap_or_else(|_| panic!("{protocol:?} waited for the HTTP body after a terminal event"))
}

fn assert_failure(events: &[AppResult<LlmStreamEvent>]) -> &str {
    assert!(events.iter().all(|e| !matches!(e, Ok(LlmStreamEvent::ToolCalls(_)))), "tools must never be published on failure: {events:?}");
    match events.last() {
        Some(Err(AppError::Upstream(msg))) => msg,
        _ => panic!("expected an upstream failure, got {events:?}"),
    }
}

#[tokio::test]
async fn terminal_event_finishes_before_http_body_closes() {
    for protocol in PROTOCOLS {
        for arguments in ["{}", "{\"query\":\"fixture\"}"] {
            let evs = events(protocol, response(&script(protocol, arguments)).keep_open()).await;
            assert_eq!(evs.len(), 2, "{protocol:?}: {evs:?}");
            assert!(matches!(&evs[0], Ok(LlmStreamEvent::TextDelta(t)) if t == "partial"));
            match &evs[1] {
                Ok(LlmStreamEvent::ToolCalls(calls)) => {
                    assert_eq!(calls.len(), 1, "{protocol:?}");
                    assert_eq!(calls[0].name, "fixture_echo");
                    assert_eq!(calls[0].arguments, serde_json::from_str::<Value>(arguments).unwrap());
                }
                other => panic!("{protocol:?}: expected a completed tool call, got {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn openai_done_sentinel_and_stop_finish_without_body_eof() {
    for terminal in ["data: [DONE]\n\n".into(), sse(json!({"choices":[{"finish_reason":"stop"}]}))] {
        let frames = vec![sse(json!({"choices":[{"delta":{"content":"fixture"}}]})), terminal];
        let evs = events(OpenaiCompletions, response(&frames).keep_open()).await;
        assert_eq!(evs.len(), 1, "{evs:?}");
        assert!(matches!(&evs[0], Ok(LlmStreamEvent::TextDelta(t)) if t == "fixture"));
    }
}

#[tokio::test]
async fn eof_and_transport_failure_before_terminal_do_not_publish_tools() {
    for protocol in PROTOCOLS {
        let mut frames = script(protocol, "{}");
        frames.pop();
        let eof = events(protocol, response(&frames)).await;
        let eof_msg = assert_failure(&eof);
        assert!(eof_msg.contains("中断"), "{protocol:?}: {eof_msg}");
        assert!(matches!(&eof[0], Ok(LlmStreamEvent::TextDelta(t)) if t == "partial"));
        let disconnected = events(protocol, response(&frames).disconnect()).await;
        let net_msg = assert_failure(&disconnected);
        assert_ne!(net_msg, eof_msg, "{protocol:?} must distinguish transport failure from EOF");
        assert!(!net_msg.contains("之前中断"), "{net_msg}");
    }
}

#[tokio::test]
async fn malformed_frames_before_terminal_do_not_publish_tools() {
    for protocol in PROTOCOLS {
        for bad in [b"data: {broken\n\n".to_vec(), b"data: \xff\n\n".to_vec()] {
            let mut frames = script(protocol, "{}");
            let terminal = frames.pop().unwrap();
            let chunks = vec![frames.concat().into_bytes(), bad, terminal.into_bytes()];
            let evs = events(protocol, MockResponse::sse_bytes(chunks).keep_open()).await;
            let msg = assert_failure(&evs);
            assert!(msg.contains("JSON") || msg.contains("UTF-8"), "{protocol:?}: {msg}");
        }
    }
}

#[tokio::test]
async fn failure_terminals_finish_without_body_eof() {
    for (protocol, failure) in [
        (OpenaiCompletions, json!({"choices":[{"finish_reason":"length"}]})),
        (OpenaiResponses, json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"fixture_limit"}}})),
        (Anthropic, json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}})),
        (Gemini, json!({"candidates":[{"finishReason":"MAX_TOKENS"}]})),
    ] {
        let mut frames = script(protocol, "{}");
        frames.pop();
        frames.push(sse(failure));
        if protocol == Anthropic {
            frames.push(sse(json!({"type":"message_stop"})));
        }
        assert_failure(&events(protocol, response(&frames).keep_open()).await);
    }
}

#[tokio::test]
async fn responses_completed_requires_consistent_success_envelope() {
    for terminal in [
        sse(json!({"response":{"status":"completed"}})),
        sse(json!({"type":null,"response":{"status":"completed"}})),
        sse(json!({"type":7,"response":{"status":"completed"}})),
        sse(json!({"type":"","response":{"status":"completed"}})),
        sse(json!({"type":"response.completed"})),
        sse(json!({"type":"response.completed","response":null})),
        sse(json!({"type":"response.completed","response":{}})),
        sse(json!({"type":"response.completed","response":{"status":null}})),
        sse(json!({"type":"response.completed","response":{"status":true}})),
        sse(json!({"type":"response.completed","response":{"status":"in_progress"}})),
        sse(json!({"type":"response.completed","response":{"status":"failed"}})),
        sse(json!({"type":"response.completed","response":{"status":"completed","error":{"message":"fixture failure"}}})),
        format!("event: response.failed\n{}", sse(json!({"type":"response.completed","response":{"status":"completed"}}))),
        format!("event: response.completed\n{}", sse(json!({"type":"response.output_text.delta","delta":"not complete"}))),
    ] {
        let mut frames = script(OpenaiResponses, "{}");
        *frames.last_mut().unwrap() = terminal;
        assert_failure(&events(OpenaiResponses, response(&frames).keep_open()).await);
    }
}

#[tokio::test]
async fn argument_events_reject_missing_and_non_string_fields() {
    for (protocol, event_type, field) in [
        (OpenaiResponses, "response.function_call_arguments.delta", "delta"),
        (OpenaiResponses, "response.function_call_arguments.done", "arguments"),
        (Anthropic, "input_json_delta", "partial_json"),
    ] {
        for invalid in [None, Some(Value::Null), Some(json!(true)), Some(json!(7)), Some(json!({})), Some(json!([]))] {
            let mut frames = script(protocol, "{}");
            let index = if field == "arguments" { 3 } else { 2 };
            let mut event = if protocol == Anthropic {
                json!({"type":"content_block_delta","index":1,"delta":{"type":event_type}})
            } else {
                json!({"type":event_type,"item_id":"fixture_item"})
            };
            if let Some(invalid) = invalid {
                if protocol == Anthropic { event["delta"][field] = invalid; } else { event[field] = invalid; }
            }
            frames[index] = sse(event);
            assert_failure(&events(protocol, response(&frames).keep_open()).await);
        }
    }
}

#[tokio::test]
async fn explicit_empty_string_arguments_remain_valid() {
    for protocol in [OpenaiCompletions, OpenaiResponses, Anthropic] {
        let evs = events(protocol, response(&script(protocol, "")).keep_open()).await;
        assert!(matches!(evs.last(), Some(Ok(LlmStreamEvent::ToolCalls(c))) if c.len() == 1 && c[0].arguments == json!({})), "{protocol:?}: {evs:?}");
    }
}

#[tokio::test]
async fn missing_arguments_are_not_confirmed_empty_arguments() {
    for protocol in PROTOCOLS {
        let mut frames = script(protocol, "{}");
        match protocol {
            OpenaiCompletions => frames[1] = sse(json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"fixture_call","function":{"name":"fixture_echo"}}]}}]})),
            OpenaiResponses => { frames.drain(2..4); }
            Anthropic => {
                frames[1] = sse(json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"fixture_call","name":"fixture_echo"}}));
                frames.remove(2);
            }
            Gemini => frames[1] = sse(json!({"candidates":[{"index":0,"content":{"parts":[{"functionCall":{"name":"fixture_echo"}}]}}]})),
        }
        assert_failure(&events(protocol, response(&frames).keep_open()).await);
    }
}

#[tokio::test]
async fn responses_null_final_arguments_do_not_fall_back_to_deltas() {
    let item = json!({"type":"function_call","id":"fixture_item","call_id":"fixture_call","name":"fixture_echo","arguments":null});
    for event in [
        json!({"type":"response.output_item.done","item":&item}),
        json!({"type":"response.completed","response":{"status":"completed","output":[&item]}}),
    ] {
        let mut frames = script(OpenaiResponses, "{}");
        frames.insert(frames.len() - 1, sse(event));
        assert_failure(&events(OpenaiResponses, response(&frames).keep_open()).await);
    }
}

#[tokio::test]
async fn terminal_event_ignores_later_frames_and_publishes_tools_once() {
    for protocol in PROTOCOLS {
        let body = format!("{}data: {{broken\n\n", script(protocol, "{}").concat());
        let evs = events(protocol, MockResponse::sse(&[&body]).keep_open()).await;
        assert_eq!(evs.len(), 2, "{protocol:?}: {evs:?}");
        assert!(matches!(&evs[1], Ok(LlmStreamEvent::ToolCalls(c)) if c.len() == 1));
    }
}

#[tokio::test]
async fn terminal_event_does_not_make_invalid_tool_arguments_complete() {
    for protocol in PROTOCOLS {
        for arguments in ["[]", "null"] {
            assert_failure(&events(protocol, response(&script(protocol, arguments)).keep_open()).await);
        }
        if protocol != Gemini {
            assert_failure(&events(protocol, response(&script(protocol, "{\"query\":")).keep_open()).await);
        }
    }
}

#[tokio::test]
async fn confirmed_argument_less_tools_need_no_argument_deltas() {
    for protocol in [OpenaiResponses, Anthropic] {
        let mut frames = script(protocol, "{}");
        if protocol == OpenaiResponses {
            frames[1] = sse(json!({"type":"response.output_item.added","item":{"type":"function_call","id":"fixture_item","call_id":"fixture_call","name":"fixture_echo","arguments":""}}));
            frames.drain(2..4);
        } else {
            frames.remove(2);
        }
        let evs = events(protocol, response(&frames).keep_open()).await;
        assert!(matches!(evs.last(), Some(Ok(LlmStreamEvent::ToolCalls(c))) if c.len() == 1 && c[0].arguments == json!({})), "{protocol:?}: {evs:?}");
    }
}

#[tokio::test]
async fn responses_named_completed_event_accepts_valid_status() {
    let mut frames = script(OpenaiResponses, "{}");
    let terminal = frames.last_mut().unwrap();
    *terminal = format!("event: response.completed\n{terminal}");
    let evs = events(OpenaiResponses, response(&frames).keep_open()).await;
    assert!(matches!(evs.last(), Some(Ok(LlmStreamEvent::ToolCalls(c))) if c.len() == 1), "{evs:?}");
}

#[tokio::test]
async fn gemini_other_candidate_cannot_complete_selected_partial_candidate() {
    let frames = vec![
        sse(json!({"candidates":[{"index":0,"content":{"parts":[{"text":"partial"}]}}]})),
        sse(json!({"candidates":[{"index":1,"finishReason":"STOP","content":{"parts":[{"text":"other"}]}}]})),
    ];
    let evs = events(Gemini, response(&frames)).await;
    assert_failure(&evs);
    assert!(matches!(&evs[0], Ok(LlmStreamEvent::TextDelta(t)) if t == "partial"));
    assert_eq!(evs.len(), 2, "other candidates must not contribute text: {evs:?}");
}

#[tokio::test]
async fn gemini_selects_candidate_zero_without_merging_or_waiting_for_alternatives() {
    let frames = vec![sse(json!({"candidates":[
        {"index":1,"content":{"parts":[{"text":"other"}]}},
        {"index":0,"finishReason":"STOP","content":{"parts":[{"text":"selected"}]}}
    ]}))];
    let evs = events(Gemini, response(&frames).keep_open()).await;
    assert_eq!(evs.len(), 1, "{evs:?}");
    assert!(matches!(&evs[0], Ok(LlmStreamEvent::TextDelta(t)) if t == "selected"));
}
