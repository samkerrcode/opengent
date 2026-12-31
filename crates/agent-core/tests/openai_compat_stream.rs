//! End-to-end test of the OpenAI-compatible adapter against a minimal in-process HTTP/1.1
//! server that replays canned SSE bodies in awkward chunk sizes.

mod common;

use std::time::Duration;

use agent_core::domain::{Message, Role, StopReason};
use agent_core::providers::openai_compat::{OpenAiCompatConfig, OpenAiCompatProvider};
use agent_core::providers::{CompletionRequest, ModelProvider, ProviderEvent};
use common::Collected;
use tokio::net::TcpListener;
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// One-shot server; returns the `/v1` API root.
async fn serve_once(
    status: &'static str,
    body: &'static [u8],
    chunk: usize,
    delay: Duration,
) -> String {
    format!(
        "{}/v1",
        common::serve_once(status, body, chunk, delay).await.origin
    )
}

fn request() -> CompletionRequest {
    CompletionRequest {
        model: "test-model".into(),
        system: Some("sys".into()),
        messages: vec![Message::text(Role::User, "hello")],
        max_output_tokens: Some(64),
        tools: Vec::new(),
        cache_key: None,
    }
}

async fn collect(provider: &OpenAiCompatProvider) -> Collected {
    common::collect(provider, &request()).await
}

const OK_BODY: &[u8] = r#"data: {"id":"1","choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":null}]}

data: {"id":"1","choices":[{"index":0,"delta":{"content":"Hel"},"finish_reason":null}]}

data: {"id":"1","choices":[{"index":0,"delta":{"content":"lo → 世界"},"finish_reason":null}]}

data: {"id":"1","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}

data: {"id":"1","choices":[],"usage":{"prompt_tokens":12,"completion_tokens":5}}

data: [DONE]

"#
.as_bytes();

#[tokio::test]
async fn streams_text_usage_and_done_across_odd_chunking() {
    for chunk in [1usize, 7, 64, 4096] {
        let base = serve_once("200 OK", OK_BODY, chunk, Duration::from_millis(1)).await;
        let provider = OpenAiCompatProvider::new(
            OpenAiCompatConfig::new("t", base),
            agent_core::http::client().unwrap(),
        );
        let c = collect(&provider).await;
        assert_eq!(c.err, None, "chunk={chunk}");
        assert_eq!(c.text, "Hello → 世界", "chunk={chunk}");
        assert_eq!(c.done, Some(StopReason::EndTurn));
        assert!(
            c.usage.is_some_and(|u| u.input_tokens.is_some()),
            "usage missing at chunk={chunk}"
        );
    }
}

#[tokio::test]
async fn maps_auth_error_with_server_message() {
    let base = serve_once(
        "401 Unauthorized",
        br#"{"error":{"message":"Incorrect API key","type":"invalid_request_error"}}"#,
        4096,
        Duration::ZERO,
    )
    .await;
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let c = collect(&provider).await;
    assert_eq!(c.done, None);
    let err = c.err.unwrap();
    assert!(
        err.contains("authentication failed") && err.contains("Incorrect API key"),
        "{err}"
    );
}

#[tokio::test]
async fn truncated_stream_is_reported() {
    let body: &[u8] = b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n";
    let base = serve_once("200 OK", body, 4096, Duration::ZERO).await;
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let c = collect(&provider).await;
    assert_eq!(c.text, "partial");
    assert_eq!(c.done, None);
    assert!(c.err.unwrap().contains("without a completion marker"));
}

#[tokio::test]
async fn connection_refused_is_friendly() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://127.0.0.1:{}/v1",
        listener.local_addr().unwrap().port()
    );
    drop(listener);
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let c = collect(&provider).await;
    assert!(c.err.unwrap().contains("could not connect"));
}

/// A provider on `serve_late`, giving up after `idle` of silence, and the server's signal that
/// it has read the request.
async fn late(
    delay: Option<Duration>,
    idle: Duration,
) -> (OpenAiCompatProvider, oneshot::Receiver<()>) {
    let (origin, received) = common::serve_late(OK_BODY, delay).await;
    let mut config = OpenAiCompatConfig::new("t", format!("{origin}/v1"));
    config.idle_timeout = idle;
    let provider = OpenAiCompatProvider::new(config, agent_core::http::client().unwrap());
    (provider, received)
}

/// Longer than the 15 s allowed for connecting, which must not cover this wait (#279).
#[tokio::test]
async fn slow_response_headers_are_waited_for() {
    let (provider, _) = late(Some(Duration::from_secs(16)), Duration::from_secs(60)).await;
    let c = collect(&provider).await;
    assert_eq!(c.err, None);
    assert_eq!(c.text, "Hello → 世界");
    assert_eq!(c.done, Some(StopReason::EndTurn));
}

#[tokio::test]
async fn missing_response_headers_fail_without_blaming_the_connection() {
    let (provider, _) = late(None, Duration::from_millis(300)).await;
    let err = collect(&provider).await.err.unwrap();
    assert!(
        err.contains("no response from") && err.contains("300ms"),
        "{err}"
    );
    assert!(!err.contains("connect"), "{err}");
}

#[tokio::test]
async fn cancellation_stops_the_wait_for_response_headers() {
    let (provider, received) = late(None, Duration::from_secs(60)).await;
    let cancel = CancellationToken::new();
    let mut rx = provider.stream(&request(), cancel.clone()).unwrap();
    // Only the response is missing now, so this cancels that wait and not the connecting.
    tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .expect("the request never arrived")
        .unwrap();
    let early = rx.try_recv();
    assert!(
        matches!(early, Err(mpsc::error::TryRecvError::Empty)),
        "ended before the cancel: {early:?}"
    );
    cancel.cancel();
    let end = tokio::time::timeout(Duration::from_secs(5), rx.recv()).await;
    assert!(matches!(end, Ok(None)), "{end:?}");
}

/// The server takes the TCP connection but never answers the TLS handshake, so connecting
/// never finishes: the shared client's connect timeout ends it, not the longer idle timeout.
#[tokio::test]
async fn a_connection_that_never_completes_still_fails_early() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", format!("https://127.0.0.1:{port}/v1")),
        agent_core::http::client().unwrap(),
    );
    let started = std::time::Instant::now();
    let err = collect(&provider).await.err.unwrap();
    assert!(err.contains("could not connect"), "{err}");
    // Not at once either: that would be some other connection failure.
    let elapsed = started.elapsed();
    assert!(
        (Duration::from_secs(10)..Duration::from_secs(30)).contains(&elapsed),
        "failed after {elapsed:?}: {err}"
    );
}

#[tokio::test]
async fn cancellation_stops_the_stream() {
    let base = serve_once("200 OK", OK_BODY, 8, Duration::from_millis(30)).await;
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let cancel = CancellationToken::new();
    let mut rx = provider.stream(&request(), cancel.clone()).unwrap();
    let first = rx.recv().await;
    assert!(matches!(first, Some(ProviderEvent::TextDelta(_))));
    cancel.cancel();
    let mut rest = 0;
    while rx.recv().await.is_some() {
        rest += 1;
    }
    assert!(rest <= 2, "stream kept going after cancel: {rest} events");
}

#[tokio::test]
async fn tool_calls_are_assembled_across_chunks() {
    let body: &[u8] = br#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":"Checking."},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"fs__read","arguments":""}}]},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"time__now","arguments":"{}"}}]},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}

data: [DONE]

"#;
    for chunk in [3usize, 4096] {
        let base = serve_once("200 OK", body, chunk, Duration::ZERO).await;
        let provider = OpenAiCompatProvider::new(
            OpenAiCompatConfig::new("t", base),
            agent_core::http::client().unwrap(),
        );
        let c = collect(&provider).await;
        assert_eq!(c.err, None);
        assert_eq!(c.text, "Checking.");
        assert_eq!(c.started, ["fs__read", "time__now"]);
        assert_eq!(c.order, ["text", "tool_started", "tool_call", "done"]);
        assert_eq!(c.done, Some(StopReason::ToolUse));
        assert_eq!(
            c.calls,
            vec![
                (
                    "call_a".to_string(),
                    "fs__read".to_string(),
                    r#"{"path":"a.txt"}"#.to_string()
                ),
                (
                    "call_b".to_string(),
                    "time__now".to_string(),
                    "{}".to_string()
                ),
            ]
        );
    }
}

#[tokio::test]
async fn tool_calls_with_stop_finish_reason_still_report_tool_use() {
    let body: &[u8] = br#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"function":{"name":"x","arguments":"{}"}}]},"finish_reason":"stop"}]}

data: [DONE]

"#;
    let base = serve_once("200 OK", body, 4096, Duration::ZERO).await;
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let c = collect(&provider).await;
    assert_eq!(c.done, Some(StopReason::ToolUse));
    assert_eq!(c.calls.len(), 1);
    assert!(
        c.calls[0].0.starts_with("call_0_"),
        "missing ids are synthesized"
    );
}

#[tokio::test]
async fn a_tool_call_cut_off_by_length_is_dropped_and_reported() {
    let body: &[u8] = br#"data: {"choices":[{"index":0,"delta":{"reasoning_content":"I will call x"}}]}

data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"x","arguments":"{\"pa"}}]},"finish_reason":"length"}]}

data: [DONE]

"#;
    let base = serve_once("200 OK", body, 4096, Duration::ZERO).await;
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let c = collect(&provider).await;
    assert_eq!(c.done, Some(StopReason::TruncatedToolCall));
    assert_eq!(c.started, ["x"], "announced, though it never follows");
    assert!(c.calls.is_empty());
}

#[tokio::test]
async fn reasoning_content_is_streamed_separately() {
    let body: &[u8] = br#"data: {"choices":[{"index":0,"delta":{"reasoning_content":"let me think"},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"reasoning_content":" about this"},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"content":"the answer"},"finish_reason":"stop"}]}

data: [DONE]

"#;
    let base = serve_once("200 OK", body, 4096, Duration::ZERO).await;
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let c = collect(&provider).await;
    assert_eq!(c.err, None);
    assert_eq!(c.thinking, "let me think about this");
    assert_eq!(c.text, "the answer");
    assert_eq!(c.done, Some(StopReason::EndTurn));
}

#[tokio::test]
async fn reasoning_alias_field_is_streamed_too() {
    // mlx-lm and OpenRouter stream reasoning under `reasoning`, not `reasoning_content`.
    let body: &[u8] = br#"data: {"choices":[{"index":0,"delta":{"reasoning":"let me think"},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"reasoning":" about this"},"finish_reason":null}]}

data: {"choices":[{"index":0,"delta":{"content":"the answer"},"finish_reason":"stop"}]}

data: [DONE]

"#;
    let base = serve_once("200 OK", body, 4096, Duration::ZERO).await;
    let provider = OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", base),
        agent_core::http::client().unwrap(),
    );
    let c = collect(&provider).await;
    assert_eq!(c.err, None);
    assert_eq!(c.thinking, "let me think about this");
    assert_eq!(c.text, "the answer");
    assert_eq!(c.done, Some(StopReason::EndTurn));
}

fn discovery_provider(origin: &str) -> OpenAiCompatProvider {
    OpenAiCompatProvider::new(
        OpenAiCompatConfig::new("t", format!("{origin}/v1")),
        agent_core::http::client().unwrap(),
    )
}

#[tokio::test]
async fn llamacpp_discovery_reads_the_served_context_from_props() {
    // The listing reports only the training context; `/props` has the slot's window.
    let (origin, requests) = common::serve_many(vec![
        r#"{"object":"list","data":[{"id":"Qwen3-8B-Q4_K_M.gguf","object":"model","owned_by":"llamacpp","architecture":{"input_modalities":["text"],"output_modalities":["text"]},"meta":{"n_ctx_train":40960}}]}"#,
        r#"{"default_generation_settings":{"n_ctx":8192},"total_slots":4,"modalities":{"vision":false}}"#,
    ])
    .await;
    let d = discovery_provider(&origin).discover().await.unwrap();
    assert_eq!(d.models, ["Qwen3-8B-Q4_K_M.gguf"]);
    let m = &d.details["Qwen3-8B-Q4_K_M.gguf"];
    assert_eq!(
        (m.context_window, m.vision, m.tools),
        (Some(8192), Some(false), None)
    );
    let raw = requests.await.unwrap();
    assert!(raw[1].starts_with("GET /props "), "{}", raw[1]);
}

#[tokio::test]
async fn llamacpp_discovery_asks_only_props_for_what_the_listing_lacks() {
    // An older listing without modalities: vision comes from `/props` too, and no other
    // server's probe (Ollama's `/api/version`, LM Studio's `/api/v0/models`) is tried.
    let (origin, requests) = common::serve_many(vec![
        r#"{"object":"list","data":[{"id":"gemma-3-4b-it.gguf","object":"model","owned_by":"llamacpp","meta":{"n_ctx_train":131072}}]}"#,
        r#"{"default_generation_settings":{"n_ctx":16384},"modalities":{"vision":true}}"#,
    ])
    .await;
    let d = discovery_provider(&origin).discover().await.unwrap();
    let m = &d.details["gemma-3-4b-it.gguf"];
    assert_eq!((m.context_window, m.vision), (Some(16_384), Some(true)));
    let raw = requests.await.unwrap();
    assert!(raw[1].starts_with("GET /props "), "{}", raw[1]);
}

#[tokio::test]
async fn lm_studio_discovery_prefers_the_loaded_context() {
    // `/v1/models` carries nothing; Ollama's probe misses; `/api/v0/models` has the windows.
    let (origin, requests) = common::serve_many_with(vec![
        (200, r#"{"object":"list","data":[{"id":"qwen2.5-7b-instruct","object":"model","owned_by":"organization_owner"},{"id":"qwen2-vl-7b-instruct","object":"model","owned_by":"organization_owner"}]}"#),
        (404, r#"{"error":"Unexpected endpoint or method."}"#),
        (200, r#"{"object":"list","data":[{"id":"qwen2.5-7b-instruct","type":"llm","state":"loaded","max_context_length":32768,"loaded_context_length":8192},{"id":"qwen2-vl-7b-instruct","type":"vlm","state":"not-loaded","max_context_length":32768}]}"#),
    ])
    .await;
    let d = discovery_provider(&origin).discover().await.unwrap();
    let facts = |m: &str| (d.details[m].context_window, d.details[m].vision);
    assert_eq!(facts("qwen2.5-7b-instruct"), (Some(8192), Some(false)));
    assert_eq!(facts("qwen2-vl-7b-instruct"), (Some(32_768), Some(true)));
    let raw = requests.await.unwrap();
    assert!(raw[1].starts_with("GET /api/version "), "{}", raw[1]);
    assert!(raw[2].starts_with("GET /api/v0/models "), "{}", raw[2]);
}

#[tokio::test]
async fn ollama_discovery_reads_tool_support_from_show() {
    let (origin, requests) = common::serve_many_with(vec![
        (200, r#"{"object":"list","data":[{"id":"qwen3:8b","object":"model","owned_by":"library"},{"id":"gemma2:2b","object":"model","owned_by":"library"},{"id":"broken:1b","object":"model","owned_by":"library"},{"id":"gone:1b","object":"model","owned_by":"library"},{"id":"odd:1b","object":"model","owned_by":"library"}]}"#),
        (200, r#"{"version":"0.12.0"}"#),
        // Probed in sorted order.
        (500, r#"{"capabilities":["completion"],"error":"failed to load"}"#),
        (200, r#"{"capabilities":["completion"]}"#),
        (404, r#"{"capabilities":["completion"],"error":"model not found"}"#),
        (200, r#"{"capabilities":[null]}"#),
        (200, r#"{"capabilities":["completion","tools","thinking","vision"]}"#),
    ])
    .await;
    let d = discovery_provider(&origin).discover().await.unwrap();
    let flags = |m: &str| (d.details[m].tools, d.details[m].vision);
    assert_eq!(flags("gemma2:2b"), (Some(false), Some(false)));
    assert_eq!(flags("qwen3:8b"), (Some(true), Some(true)));
    // A failed `/api/show` or an unusable list says nothing about tools; vision is settled
    // for every model once the server is known to report it.
    for unknown in ["broken:1b", "gone:1b", "odd:1b"] {
        assert_eq!(flags(unknown), (None, Some(false)), "{unknown}");
    }
    let raw = requests.await.unwrap();
    assert!(raw[2].starts_with("POST /api/show "), "{}", raw[2]);
    assert!(raw[2].contains(r#""model":"broken:1b""#), "{}", raw[2]);
}

/// No total limit: only silence ends a reply (#285).
#[tokio::test]
async fn a_long_reply_is_not_cut_off_while_data_arrives() {
    let server = common::serve_slowly(OK_BODY).await;
    let provider = impatient(&server.origin, common::SLOW_IDLE);
    let started = std::time::Instant::now();
    let c = collect(&provider).await;
    assert_eq!(c.err, None);
    assert_eq!(c.text, "Hello → 世界");
    assert!(
        started.elapsed() > common::SLOW_IDLE * 4,
        "too fast to prove anything"
    );
}

fn impatient(origin: &str, idle: Duration) -> OpenAiCompatProvider {
    let mut config = OpenAiCompatConfig::new("t", format!("{origin}/v1"));
    config.idle_timeout = idle;
    OpenAiCompatProvider::new(config, agent_core::http::client().unwrap())
}

/// Part of a reply whose head promises more than ever arrives.
const CUT_SHORT: &str = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 5000\r\n\r\ndata: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}]}\n\n";

#[tokio::test]
async fn a_reply_that_goes_silent_fails_after_the_idle_timeout() {
    let origin = common::serve_partial(CUT_SHORT, false).await;
    let provider = impatient(&origin, Duration::from_millis(300));
    let c = tokio::time::timeout(Duration::from_secs(20), collect(&provider)).await;
    let c = c.expect("waited without end");
    assert_eq!(c.text, "Hel");
    let err = c.err.unwrap();
    assert!(err.contains("no data from provider for 300ms"), "{err}");
}

#[tokio::test]
async fn a_dropped_connection_says_why_the_stream_broke() {
    let origin = common::serve_partial(CUT_SHORT, true).await;
    let c = collect(&impatient(&origin, Duration::from_secs(30))).await;
    assert_eq!(c.text, "Hel");
    let err = c.err.unwrap();
    let cause = err.split_once("error decoding response body: ");
    assert!(cause.is_some_and(|(_, c)| !c.is_empty()), "{err}");
    assert!(!err.contains("127.0.0.1"), "no URL: {err}");
}

#[tokio::test]
async fn an_error_reply_that_stalls_still_reports_its_status() {
    let origin = common::serve_partial(
        "HTTP/1.1 500 Internal Server Error\r\nContent-Length: 5000\r\n\r\n{",
        false,
    )
    .await;
    let provider = impatient(&origin, Duration::from_millis(300));
    let c = tokio::time::timeout(Duration::from_secs(20), collect(&provider)).await;
    let err = c.expect("waited without end").err.unwrap();
    assert!(err.contains("500"), "{err}");
}

/// Model listings aren't streamed, so they keep a total limit.
#[tokio::test]
async fn a_model_listing_that_stalls_gives_up() {
    let origin =
        common::serve_partial("HTTP/1.1 200 OK\r\nContent-Length: 5000\r\n\r\n{", false).await;
    let provider = impatient(&origin, Duration::from_millis(100));
    let listing = tokio::time::timeout(Duration::from_secs(20), provider.list_models()).await;
    assert!(listing.expect("waited without end").is_err());
}

/// The reply ends with `[DONE]`, not with the connection, and keeps the usage sent before it.
#[tokio::test]
async fn a_finished_reply_ends_while_the_connection_stays_open() {
    let (origin, _closed) = common::serve_open(OK_BODY).await;
    let provider = impatient(&origin, Duration::from_secs(30));
    let c = common::collect_open(&provider, &request()).await;
    assert_eq!(c.text, "Hello → 世界");
    assert_eq!(c.usage.unwrap().output_tokens, Some(5));
}

/// Keep-alives alone would hold the connection open for as long as the server sends them.
#[tokio::test]
async fn dropping_the_receiver_closes_the_connection() {
    let (origin, closed) = common::serve_open(
        b"data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Hel\"}}]}\n\n",
    )
    .await;
    let provider = impatient(&origin, Duration::from_secs(30));
    let mut rx = provider
        .stream(&request(), CancellationToken::new())
        .unwrap();
    assert!(matches!(rx.recv().await, Some(ProviderEvent::TextDelta(_))));
    drop(rx);
    tokio::time::timeout(Duration::from_secs(20), closed)
        .await
        .expect("the connection stayed open")
        .unwrap();
}
