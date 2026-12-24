use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};

use super::{anthropic, gemini, openai, openai_responses};
use crate::core::llm::LlmStreamEvent;
use crate::core::llm::test_support::{MockResponse, MockServer, chat_request};
use crate::error::{AppError, AppResult};
use crate::types::ProviderProtocol;

const PROTOCOLS: [ProviderProtocol; 4] = [
    ProviderProtocol::OpenaiCompletions,
    ProviderProtocol::OpenaiResponses,
    ProviderProtocol::Anthropic,
    ProviderProtocol::Gemini,
];

fn sse(value: Value) -> String {
    format!("data: {value}\n\n")
}

fn script(protocol: ProviderProtocol, arguments: &str) -> Vec<String> {
    match protocol {
        ProviderProtocol::OpenaiCompletions => vec![
            sse(json!({"choices":[{"delta":{"content":"partial"}}]})),
            sse(json!({"choices":[{"delta":{"tool_calls":[{
                "index":0,"id":"fixture_call","function":{"name":"fixture_echo","arguments":arguments}
            }]}}]})),
            sse(json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]})),
        ],
        ProviderProtocol::OpenaiResponses => vec![
            sse(json!({"type":"response.output_text.delta","delta":"partial"})),
            sse(json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fixture_item","call_id":"fixture_call","name":"fixture_echo"
            }})),
            sse(
                json!({"type":"response.function_call_arguments.delta","item_id":"fixture_item","delta":arguments}),
            ),
            sse(
                json!({"type":"response.function_call_arguments.done","item_id":"fixture_item","arguments":arguments}),
            ),
            sse(json!({"type":"response.completed","response":{"status":"completed","output":[]}})),
        ],
        ProviderProtocol::Anthropic => vec![
            sse(
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"partial"}}),
            ),
            sse(
                json!({"type":"content_block_start","index":1,"content_block":{
                    "type":"tool_use","id":"fixture_call","name":"fixture_echo","input":{}
                }}),
            ),
            sse(
                json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":arguments}}),
            ),
            sse(json!({"type":"content_block_stop","index":1})),
            sse(json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}})),
            sse(json!({"type":"message_stop"})),
        ],
        ProviderProtocol::Gemini => vec![
            sse(json!({"candidates":[{"index":0,"content":{"parts":[{"text":"partial"}]}}]})),
            sse(json!({"candidates":[{"index":0,"content":{"parts":[{
                "functionCall":{"name":"fixture_echo","args":serde_json::from_str::<Value>(arguments).unwrap()}
            }]}}]})),
            sse(json!({"candidates":[{"index":0,"finishReason":"STOP"}]})),
        ],
    }
}

fn response(frames: &[String]) -> MockResponse {
    MockResponse::sse(&frames.iter().map(String::as_str).collect::<Vec<_>>())
}

async fn events(
    protocol: ProviderProtocol,
    response: MockResponse,
) -> Vec<AppResult<LlmStreamEvent>> {
    let server = MockServer::start(vec![response]).await;
    let client = reqwest::Client::new();
    let provider = server.provider(protocol);
    let mut req = chat_request("fixture request");
    req.tools[0].name = "fixture_echo".to_string();
    tokio::time::timeout(Duration::from_secs(2), async {
        let stream = match protocol {
            ProviderProtocol::OpenaiCompletions => {
                openai::stream_chat(client, provider, "fixture-model".into(), None, req).await
            }
            ProviderProtocol::OpenaiResponses => {
                openai_responses::stream_chat(client, provider, "fixture-model".into(), None, req)
                    .await
            }
            ProviderProtocol::Anthropic => {
                anthropic::stream_chat(client, provider, "fixture-model".into(), None, req).await
            }
            ProviderProtocol::Gemini => {
                gemini::stream_chat(client, provider, "fixture-model".into(), None, req).await
            }
        }
        .expect("local fixture request is accepted");
        stream.collect().await
    })
    .await
    .unwrap_or_else(|_| panic!("{protocol:?} waited for the HTTP body after a terminal event"))
}

fn assert_failure(events: &[AppResult<LlmStreamEvent>]) -> &str {
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, Ok(LlmStreamEvent::ToolCalls(_)))),
        "tools must never be published on failure: {events:?}"
    );
    match events.last() {
        Some(Err(AppError::Upstream(message))) => message,
        _ => panic!("expected an upstream failure, got {events:?}"),
    }
}

#[tokio::test]
async fn terminal_event_finishes_before_http_body_closes() {
    for protocol in PROTOCOLS {
        for arguments in ["{}", "{\"query\":\"fixture\"}"] {
            let events = events(protocol, response(&script(protocol, arguments)).keep_open()).await;
            assert_eq!(events.len(), 2, "{protocol:?}: {events:?}");
            assert!(matches!(&events[0], Ok(LlmStreamEvent::TextDelta(text)) if text == "partial"));
            match &events[1] {
                Ok(LlmStreamEvent::ToolCalls(calls)) => {
                    assert_eq!(calls.len(), 1, "{protocol:?}");
                    assert_eq!(calls[0].name, "fixture_echo");
                    assert_eq!(
                        calls[0].arguments,
                        serde_json::from_str::<Value>(arguments).unwrap()
                    );
                }
                other => panic!("{protocol:?}: expected a completed tool call, got {other:?}"),
            }
        }
    }
}

#[tokio::test]
async fn openai_done_sentinel_and_stop_finish_without_body_eof() {
    for terminal in [
        "data: [DONE]\n\n".to_string(),
        sse(json!({"choices":[{"finish_reason":"stop"}]})),
    ] {
        let frames = vec![
            sse(json!({"choices":[{"delta":{"content":"fixture"}}]})),
            terminal,
        ];
        let events = events(
            ProviderProtocol::OpenaiCompletions,
            response(&frames).keep_open(),
        )
        .await;
        assert_eq!(events.len(), 1, "{events:?}");
        assert!(matches!(&events[0], Ok(LlmStreamEvent::TextDelta(text)) if text == "fixture"));
    }
}

#[tokio::test]
async fn eof_and_transport_failure_before_terminal_do_not_publish_tools() {
    for protocol in PROTOCOLS {
        let mut frames = script(protocol, "{}");
        frames.pop();
        let eof = events(protocol, response(&frames)).await;
        let eof_message = assert_failure(&eof);
        assert!(eof_message.contains("中断"), "{protocol:?}: {eof_message}");
        assert!(matches!(&eof[0], Ok(LlmStreamEvent::TextDelta(text)) if text == "partial"));
        let disconnected = events(protocol, response(&frames).disconnect()).await;
        let network_message = assert_failure(&disconnected);
        assert_ne!(
            network_message, eof_message,
            "{protocol:?} must distinguish transport failure from EOF"
        );
        assert!(!network_message.contains("之前中断"), "{network_message}");
    }
}

#[tokio::test]
async fn malformed_frames_before_terminal_do_not_publish_tools() {
    for protocol in PROTOCOLS {
        for bad in [b"data: {broken\n\n".to_vec(), b"data: \xff\n\n".to_vec()] {
            let mut frames = script(protocol, "{}");
            let terminal = frames.pop().unwrap();
            let chunks = vec![frames.concat().into_bytes(), bad, terminal.into_bytes()];
            let events = events(protocol, MockResponse::sse_bytes(chunks).keep_open()).await;
            let message = assert_failure(&events);
            assert!(
                message.contains("JSON") || message.contains("UTF-8"),
                "{protocol:?}: {message}"
            );
        }
    }
}

#[tokio::test]
async fn failure_terminals_finish_without_body_eof() {
    for (protocol, failure) in [
        (
            ProviderProtocol::OpenaiCompletions,
            json!({"choices":[{"finish_reason":"length"}]}),
        ),
        (
            ProviderProtocol::OpenaiResponses,
            json!({"type":"response.incomplete","response":{"incomplete_details":{"reason":"fixture_limit"}}}),
        ),
        (
            ProviderProtocol::Anthropic,
            json!({"type":"message_delta","delta":{"stop_reason":"max_tokens"}}),
        ),
        (
            ProviderProtocol::Gemini,
            json!({"candidates":[{"finishReason":"MAX_TOKENS"}]}),
        ),
    ] {
        let mut frames = script(protocol, "{}");
        frames.pop();
        if protocol == ProviderProtocol::Anthropic {
            frames.push(sse(failure));
            frames.push(sse(json!({"type":"message_stop"})));
        } else {
            frames.push(sse(failure));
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
        sse(
            json!({"type":"response.completed","response":{"status":"completed","error":{"message":"fixture failure"}}}),
        ),
        format!(
            "event: response.failed\n{}",
            sse(json!({"type":"response.completed","response":{"status":"completed"}}))
        ),
        format!(
            "event: response.completed\n{}",
            sse(json!({"type":"response.output_text.delta","delta":"not complete"}))
        ),
    ] {
        let mut frames = script(ProviderProtocol::OpenaiResponses, "{}");
        *frames.last_mut().unwrap() = terminal;
        assert_failure(
            &events(
                ProviderProtocol::OpenaiResponses,
                response(&frames).keep_open(),
            )
            .await,
        );
    }
}

#[tokio::test]
async fn argument_events_reject_missing_and_non_string_fields() {
    for (protocol, event_type, field) in [
        (
            ProviderProtocol::OpenaiResponses,
            "response.function_call_arguments.delta",
            "delta",
        ),
        (
            ProviderProtocol::OpenaiResponses,
            "response.function_call_arguments.done",
            "arguments",
        ),
        (
            ProviderProtocol::Anthropic,
            "input_json_delta",
            "partial_json",
        ),
    ] {
        for invalid in [
            None,
            Some(Value::Null),
            Some(json!(true)),
            Some(json!(7)),
            Some(json!({})),
            Some(json!([])),
        ] {
            let mut frames = script(protocol, "{}");
            let index = if field == "arguments" { 3 } else { 2 };
            let mut event = if protocol == ProviderProtocol::Anthropic {
                json!({"type":"content_block_delta","index":1,"delta":{"type":event_type}})
            } else {
                json!({"type":event_type,"item_id":"fixture_item"})
            };
            if let Some(invalid) = invalid {
                if protocol == ProviderProtocol::Anthropic {
                    event["delta"][field] = invalid;
                } else {
                    event[field] = invalid;
                }
            }
            frames[index] = sse(event);
            assert_failure(&events(protocol, response(&frames).keep_open()).await);
        }
    }
}

#[tokio::test]
async fn explicit_empty_string_arguments_remain_valid() {
    for protocol in [
        ProviderProtocol::OpenaiCompletions,
        ProviderProtocol::OpenaiResponses,
        ProviderProtocol::Anthropic,
    ] {
        let events = events(protocol, response(&script(protocol, "")).keep_open()).await;
        assert!(
            matches!(events.last(), Some(Ok(LlmStreamEvent::ToolCalls(calls))) if calls.len() == 1 && calls[0].arguments == json!({})),
            "{protocol:?}: {events:?}"
        );
    }
}

#[tokio::test]
async fn missing_arguments_are_not_confirmed_empty_arguments() {
    for protocol in PROTOCOLS {
        let mut frames = script(protocol, "{}");
        match protocol {
            ProviderProtocol::OpenaiCompletions => {
                frames[1] = sse(json!({"choices":[{"delta":{"tool_calls":[{
                    "index":0,"id":"fixture_call","function":{"name":"fixture_echo"}
                }]}}]}));
            }
            ProviderProtocol::OpenaiResponses => {
                frames.drain(2..4);
            }
            ProviderProtocol::Anthropic => {
                frames[1] = sse(
                    json!({"type":"content_block_start","index":1,"content_block":{
                        "type":"tool_use","id":"fixture_call","name":"fixture_echo"
                    }}),
                );
                frames.remove(2);
            }
            ProviderProtocol::Gemini => {
                frames[1] = sse(json!({"candidates":[{"index":0,"content":{"parts":[{
                    "functionCall":{"name":"fixture_echo"}
                }]}}]}));
            }
        }
        assert_failure(&events(protocol, response(&frames).keep_open()).await);
    }
}

#[tokio::test]
async fn responses_null_final_arguments_do_not_fall_back_to_deltas() {
    for event_type in ["response.output_item.done", "response.completed"] {
        let item = json!({"type":"function_call","id":"fixture_item","call_id":"fixture_call","name":"fixture_echo","arguments":null});
        let event = if event_type == "response.completed" {
            json!({"type":event_type,"response":{"status":"completed","output":[item]}})
        } else {
            json!({"type":event_type,"item":item})
        };
        let mut frames = script(ProviderProtocol::OpenaiResponses, "{}");
        frames.insert(frames.len() - 1, sse(event));
        assert_failure(
            &events(
                ProviderProtocol::OpenaiResponses,
                response(&frames).keep_open(),
            )
            .await,
        );
    }
}

#[tokio::test]
async fn terminal_event_ignores_later_frames_and_publishes_tools_once() {
    for protocol in PROTOCOLS {
        let body = format!("{}data: {{broken\n\n", script(protocol, "{}").concat());
        let events = events(protocol, MockResponse::sse(&[&body]).keep_open()).await;
        assert_eq!(events.len(), 2, "{protocol:?}: {events:?}");
        assert!(matches!(&events[1], Ok(LlmStreamEvent::ToolCalls(calls)) if calls.len() == 1));
    }
}

#[tokio::test]
async fn terminal_event_does_not_make_invalid_tool_arguments_complete() {
    for protocol in PROTOCOLS {
        for arguments in ["[]", "null"] {
            let events = events(protocol, response(&script(protocol, arguments)).keep_open()).await;
            assert_failure(&events);
        }
        if protocol != ProviderProtocol::Gemini {
            let events = events(
                protocol,
                response(&script(protocol, "{\"query\":")).keep_open(),
            )
            .await;
            assert_failure(&events);
        }
    }
}

#[tokio::test]
async fn confirmed_argument_less_tools_need_no_argument_deltas() {
    for protocol in [
        ProviderProtocol::OpenaiResponses,
        ProviderProtocol::Anthropic,
    ] {
        let mut frames = script(protocol, "{}");
        if protocol == ProviderProtocol::OpenaiResponses {
            frames[1] = sse(json!({"type":"response.output_item.added","item":{
                "type":"function_call","id":"fixture_item","call_id":"fixture_call","name":"fixture_echo","arguments":""
            }}));
            frames.drain(2..4);
        } else {
            frames.remove(2);
        }
        let events = events(protocol, response(&frames).keep_open()).await;
        assert!(
            matches!(events.last(), Some(Ok(LlmStreamEvent::ToolCalls(calls))) if calls.len() == 1 && calls[0].arguments == json!({})),
            "{protocol:?}: {events:?}"
        );
    }
}

#[tokio::test]
async fn responses_named_completed_event_accepts_valid_status() {
    let mut frames = script(ProviderProtocol::OpenaiResponses, "{}");
    let terminal = frames.last_mut().unwrap();
    *terminal = format!("event: response.completed\n{terminal}");
    let events = events(
        ProviderProtocol::OpenaiResponses,
        response(&frames).keep_open(),
    )
    .await;
    assert!(
        matches!(events.last(), Some(Ok(LlmStreamEvent::ToolCalls(calls))) if calls.len() == 1),
        "{events:?}"
    );
}

#[tokio::test]
async fn gemini_other_candidate_cannot_complete_selected_partial_candidate() {
    let frames = vec![
        sse(json!({"candidates":[{"index":0,"content":{"parts":[{"text":"partial"}]}}]})),
        sse(
            json!({"candidates":[{"index":1,"finishReason":"STOP","content":{"parts":[{"text":"other"}]}}]}),
        ),
    ];
    let events = events(ProviderProtocol::Gemini, response(&frames)).await;
    assert_failure(&events);
    assert!(matches!(&events[0], Ok(LlmStreamEvent::TextDelta(text)) if text == "partial"));
    assert_eq!(
        events.len(),
        2,
        "other candidates must not contribute text: {events:?}"
    );
}

#[tokio::test]
async fn gemini_selects_candidate_zero_without_merging_or_waiting_for_alternatives() {
    let frames = vec![sse(json!({"candidates":[
        {"index":1,"content":{"parts":[{"text":"other"}]}},
        {"index":0,"finishReason":"STOP","content":{"parts":[{"text":"selected"}]}}
    ]}))];
    let events = events(ProviderProtocol::Gemini, response(&frames).keep_open()).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(&events[0], Ok(LlmStreamEvent::TextDelta(text)) if text == "selected"));
}
