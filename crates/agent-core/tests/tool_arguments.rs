//! What every adapter must do with large tool-call arguments: deliver a canvas at its size limit
//! whole, however much JSON escaping adds to it (#261), keep a call over the limit recognizable
//! without losing the calls after it, and fail a response whose calls add up to too much.

mod common;

use std::time::Duration;

use agent_core::domain::{Message, Role};
use agent_core::providers::anthropic::{AnthropicConfig, AnthropicProvider};
use agent_core::providers::common::{arguments_too_large, MAX_TOOL_ARG_BYTES};
use agent_core::providers::gemini::{GeminiConfig, GeminiProvider};
use agent_core::providers::openai::{OpenAiConfig, OpenAiProvider};
use agent_core::providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use agent_core::providers::{CompletionRequest, ModelProvider};
use serde_json::{json, Value};

/// The largest canvas at its largest: each byte takes six in JSON (`\u0001`).
fn canvas() -> String {
    json!({ "title": "Big", "html": "\u{1}".repeat(512 * 1024) }).to_string()
}

/// A call's arguments in pieces, as a server streams them.
fn pieces(arguments: &str) -> impl Iterator<Item = &str> {
    let bytes = arguments.as_bytes().chunks(64 * 1024);
    bytes.map(|c| std::str::from_utf8(c).unwrap())
}

async fn collect(
    events: Vec<Value>,
    provider: fn(String) -> Box<dyn ModelProvider>,
) -> common::Collected {
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    let body = Box::leak(body.into_boxed_str()).as_bytes();
    let server = common::serve_once("200 OK", body, 64 * 1024, Duration::ZERO).await;
    let request = CompletionRequest {
        model: "m".into(),
        system: None,
        messages: vec![Message::text(Role::User, "draw")],
        max_output_tokens: None,
        tools: Vec::new(),
        cache_key: None,
    };
    common::collect(&*provider(format!("{}/v1", server.origin)), &request).await
}

/// `events` is the stream of a response with these calls. `emits_early`: calls are passed on as
/// they finish, not at the end of the response.
async fn check(
    events: fn(&[String]) -> Vec<Value>,
    provider: fn(String) -> Box<dyn ModelProvider>,
    emits_early: bool,
) {
    let got = collect(events(&[canvas()]), provider).await;
    assert_eq!(got.err, None);
    assert_eq!(got.calls.len(), 1);
    assert!(got.calls[0].2 == canvas(), "unchanged");

    // Whitespace, which must not pass for a call without arguments.
    let oversized = " ".repeat(MAX_TOOL_ARG_BYTES + 1);
    let got = collect(events(&[oversized, r#"{"a":1}"#.into()]), provider).await;
    assert_eq!(got.err, None);
    assert_eq!(got.calls.len(), 2);
    assert!(arguments_too_large(&got.calls[0].2));
    assert_eq!(got.calls[1].2, r#"{"a":1}"#);

    // Five full canvases fit in a response, a sixth doesn't.
    let got = collect(events(&vec![canvas(); 6]), provider).await;
    let err = got.err.expect("an error");
    assert!(err.contains("over 16 MB of arguments"), "{err}");
    assert_eq!(got.done, None);
    assert_eq!(got.calls.len(), if emits_early { 5 } else { 0 });
}

#[tokio::test]
async fn anthropic() {
    fn events(calls: &[String]) -> Vec<Value> {
        let mut events = vec![json!({ "type": "message_start", "message": {} })];
        for (i, arguments) in calls.iter().enumerate() {
            events.push(json!({ "type": "content_block_start", "index": i, "content_block":
                { "type": "tool_use", "id": format!("t{i}"), "name": "show_canvas", "input": {} } }));
            events.extend(pieces(arguments).map(|p| {
                json!({ "type": "content_block_delta", "index": i,
                    "delta": { "type": "input_json_delta", "partial_json": p } })
            }));
            events.push(json!({ "type": "content_block_stop", "index": i }));
        }
        events.push(json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" } }));
        events.push(json!({ "type": "message_stop" }));
        events
    }
    fn provider(url: String) -> Box<dyn ModelProvider> {
        let mut config = AnthropicConfig::new("a", url);
        config.api_key = Some("k".into());
        let http = agent_core::http::client().unwrap();
        Box::new(AnthropicProvider::new(config, http))
    }
    check(events, provider, true).await;
}

/// The failure must also not be taken for a dropped connection, which Gemini's adapter resumes.
#[tokio::test]
async fn gemini() {
    fn events(calls: &[String]) -> Vec<Value> {
        let mut events = Vec::new();
        for (i, arguments) in calls.iter().enumerate() {
            events.push(json!({ "event_type": "step.start", "index": i,
                "step": { "type": "function_call", "id": format!("c{i}"), "name": "show_canvas" } }));
            events.extend(pieces(arguments).map(|p| {
                json!({ "event_type": "step.delta", "index": i,
                    "delta": { "type": "arguments_delta", "arguments": p } })
            }));
            events.push(json!({ "event_type": "step.stop", "index": i }));
        }
        events.push(json!({ "event_type": "interaction.completed",
            "interaction": { "status": "requires_action" } }));
        events
    }
    fn provider(url: String) -> Box<dyn ModelProvider> {
        let mut config = GeminiConfig::new("g", url);
        config.api_key = Some("k".into());
        let http = agent_core::http::client().unwrap();
        Box::new(GeminiProvider::new(config, http))
    }
    check(events, provider, true).await;
}

/// The Responses API, which xAI speaks too. The finished item repeats the whole arguments, which
/// must count once.
#[tokio::test]
async fn openai_responses() {
    fn events(calls: &[String]) -> Vec<Value> {
        let mut events = Vec::new();
        for (i, arguments) in calls.iter().enumerate() {
            let item = |arguments: &str| {
                json!({ "id": format!("f{i}"), "type": "function_call", "call_id": format!("c{i}"),
                    "name": "show_canvas", "arguments": arguments, "status": "completed" })
            };
            events.push(
                json!({ "type": "response.output_item.added", "output_index": i,
                "item": item("") }),
            );
            events.extend(pieces(arguments).map(|p| {
                json!({ "type": "response.function_call_arguments.delta", "output_index": i,
                    "delta": p })
            }));
            events.push(
                json!({ "type": "response.output_item.done", "output_index": i,
                "item": item(arguments) }),
            );
        }
        events.push(json!({ "type": "response.completed", "response": { "status": "completed" } }));
        events
    }
    fn provider(url: String) -> Box<dyn ModelProvider> {
        let mut config = OpenAiConfig::new("o", url);
        config.api_key = Some("k".into());
        let http = agent_core::http::client().unwrap();
        Box::new(OpenAiProvider::new(config, http))
    }
    check(events, provider, true).await;
}

#[tokio::test]
async fn openai_compatible() {
    fn events(calls: &[String]) -> Vec<Value> {
        let chunk = |i: usize, function: Value| {
            json!({ "choices": [{ "index": 0, "finish_reason": null, "delta": { "tool_calls":
                [{ "index": i, "id": format!("c{i}"), "function": function }] } }] })
        };
        let mut events = Vec::new();
        for (i, arguments) in calls.iter().enumerate() {
            events.push(chunk(i, json!({ "name": "show_canvas", "arguments": "" })));
            events.extend(pieces(arguments).map(|p| chunk(i, json!({ "arguments": p }))));
        }
        events.push(
            json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }),
        );
        events
    }
    fn provider(url: String) -> Box<dyn ModelProvider> {
        let http = agent_core::http::client().unwrap();
        Box::new(OpenAiCompatProvider::new(
            OpenAiCompatConfig::new("c", url),
            http,
        ))
    }
    check(events, provider, false).await;
}
