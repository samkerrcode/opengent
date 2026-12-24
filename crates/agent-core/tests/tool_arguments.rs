//! Every adapter must deliver the arguments of a canvas at its size limit whole (#261), however
//! much JSON escaping adds to them.

mod common;

use std::time::Duration;

use agent_core::domain::{Message, Role};
use agent_core::providers::anthropic::{AnthropicConfig, AnthropicProvider};
use agent_core::providers::gemini::{GeminiConfig, GeminiProvider};
use agent_core::providers::openai::{OpenAiConfig, OpenAiProvider};
use agent_core::providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use agent_core::providers::{CompletionRequest, ModelProvider};
use serde_json::{json, Value};

/// The largest canvas, a good part of it quotes and newlines.
fn canvas() -> Value {
    let html: String = "<p id=\"a\">\n\t"
        .chars()
        .cycle()
        .take(512 * 1024)
        .collect();
    json!({ "title": "Big", "html": html })
}

/// The arguments' JSON text in pieces, as a server streams it.
fn pieces() -> Vec<String> {
    let text = canvas().to_string();
    let bytes = text.as_bytes().chunks(16 * 1024);
    bytes
        .map(|c| String::from_utf8(c.to_vec()).unwrap())
        .collect()
}

fn sse(events: Vec<Value>) -> &'static [u8] {
    let body: String = events.iter().map(|e| format!("data: {e}\n\n")).collect();
    Box::leak(body.into_boxed_str()).as_bytes()
}

async fn delivers_the_canvas(
    events: Vec<Value>,
    provider: impl FnOnce(String) -> Box<dyn ModelProvider>,
) {
    let server = common::serve_once("200 OK", sse(events), 64 * 1024, Duration::ZERO).await;
    let request = CompletionRequest {
        model: "m".into(),
        system: None,
        messages: vec![Message::text(Role::User, "draw")],
        max_output_tokens: None,
        tools: Vec::new(),
    };
    let got = common::collect(&*provider(format!("{}/v1", server.origin)), &request).await;
    assert_eq!(got.err, None);
    assert_eq!(got.calls.len(), 1);
    let arguments: Value = serde_json::from_str(&got.calls[0].2).expect("whole JSON");
    assert!(arguments == canvas(), "unchanged");
}

#[tokio::test]
async fn anthropic() {
    let mut events = vec![
        json!({ "type": "message_start", "message": {} }),
        json!({ "type": "content_block_start", "index": 0,
            "content_block": { "type": "tool_use", "id": "t", "name": "show_canvas", "input": {} } }),
    ];
    events.extend(pieces().into_iter().map(|p| {
        json!({ "type": "content_block_delta", "index": 0,
            "delta": { "type": "input_json_delta", "partial_json": p } })
    }));
    events.push(json!({ "type": "content_block_stop", "index": 0 }));
    events.push(json!({ "type": "message_delta", "delta": { "stop_reason": "tool_use" } }));
    events.push(json!({ "type": "message_stop" }));
    delivers_the_canvas(events, |url| {
        let mut config = AnthropicConfig::new("a", url);
        config.api_key = Some("k".into());
        Box::new(AnthropicProvider::new(
            config,
            agent_core::http::client().unwrap(),
        ))
    })
    .await;
}

#[tokio::test]
async fn gemini() {
    let mut events = vec![json!({ "event_type": "step.start", "index": 0,
        "step": { "type": "function_call", "id": "c", "name": "show_canvas" } })];
    events.extend(pieces().into_iter().map(|p| {
        json!({ "event_type": "step.delta", "index": 0,
            "delta": { "type": "arguments_delta", "arguments": p } })
    }));
    events.push(json!({ "event_type": "step.stop", "index": 0 }));
    events.push(json!({ "event_type": "interaction.completed",
        "interaction": { "status": "requires_action" } }));
    delivers_the_canvas(events, |url| {
        let mut config = GeminiConfig::new("g", url);
        config.api_key = Some("k".into());
        Box::new(GeminiProvider::new(
            config,
            agent_core::http::client().unwrap(),
        ))
    })
    .await;
}

/// The Responses API, which xAI speaks too. The finished item repeats the whole arguments.
#[tokio::test]
async fn openai_responses() {
    let item = |arguments: &str| {
        json!({ "id": "f", "type": "function_call", "call_id": "c", "name": "show_canvas",
            "arguments": arguments, "status": "completed" })
    };
    let mut events = vec![
        json!({ "type": "response.output_item.added", "output_index": 0,
        "item": item("") }),
    ];
    events.extend(pieces().into_iter().map(|p| {
        json!({ "type": "response.function_call_arguments.delta", "output_index": 0, "delta": p })
    }));
    events.push(
        json!({ "type": "response.output_item.done", "output_index": 0,
        "item": item(&canvas().to_string()) }),
    );
    events.push(json!({ "type": "response.completed", "response": { "status": "completed" } }));
    delivers_the_canvas(events, |url| {
        let mut config = OpenAiConfig::new("o", url);
        config.api_key = Some("k".into());
        Box::new(OpenAiProvider::new(
            config,
            agent_core::http::client().unwrap(),
        ))
    })
    .await;
}

#[tokio::test]
async fn openai_compatible() {
    let chunk = |function: Value| {
        json!({ "choices": [{ "index": 0, "finish_reason": null,
            "delta": { "tool_calls": [{ "index": 0, "id": "c", "function": function }] } }] })
    };
    let mut events = vec![chunk(json!({ "name": "show_canvas", "arguments": "" }))];
    events.extend(
        pieces()
            .into_iter()
            .map(|p| chunk(json!({ "arguments": p }))),
    );
    events.push(json!({ "choices": [{ "index": 0, "delta": {}, "finish_reason": "tool_calls" }] }));
    delivers_the_canvas(events, |url| {
        Box::new(OpenAiCompatProvider::new(
            OpenAiCompatConfig::new("c", url),
            agent_core::http::client().unwrap(),
        ))
    })
    .await;
}
