//! Building blocks shared by HTTP provider adapters: transport/status error mapping, bounded
//! body reads, tool-call id hygiene, and the SSE pump that drives a streaming response. An
//! adapter supplies only its request body and a per-event handler.

use std::collections::HashSet;
use std::future::Future;
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use super::sse::{SseEvent, SseParser};
use super::{ProviderEvent, MAX_TOOL_NAME};
use crate::domain::ContentBlock;
use crate::{Error, Result};

/// Most bytes of JSON text a tool call's arguments may take: a hostile or buggy server could
/// stream them without end. Above every built-in tool's own limit, so those are what a model
/// runs into: a full canvas fits even with every byte escaped as `\u00XX`, and so does ordinary
/// text at `write_file`'s limit.
pub const MAX_TOOL_ARG_BYTES: usize = 3 * 1024 * 1024 + 64 * 1024;
/// Most bytes all calls of one response may take together (`ArgumentBudget`): far more than a
/// model writes in one response, so past it the stream is a runaway and fails.
const MAX_RESPONSE_ARG_BYTES: usize = 16 * 1024 * 1024;
/// Error bodies are only mined for a message; never buffer more than this.
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;
/// Model listings can be large (aggregators list hundreds of models) but not unbounded.
pub const MAX_LISTING_BYTES: usize = 16 * 1024 * 1024;

/// Spawns a provider stream task. The task stops as soon as `cancel` fires or the consumer
/// drops its receiver (a server that only sends keep-alives would otherwise hold it open for
/// good); an `Err` from `fut` is delivered to the consumer as `ProviderEvent::Error`.
pub fn spawn_stream<F>(tx: mpsc::Sender<ProviderEvent>, cancel: CancellationToken, fut: F)
where
    F: Future<Output = Result<()>> + Send + 'static,
{
    tokio::spawn(async move {
        let result = tokio::select! {
            _ = cancel.cancelled() => return,
            _ = tx.closed() => return,
            r = fut => r,
        };
        if let Err(e) = result {
            let _ = tx.send(ProviderEvent::Error(e.to_string())).await;
        }
    });
}

/// Sends `req` and fails on a non-success status with a readable, bounded error message.
/// `idle_timeout` bounds everything up to the response headers (connecting, sending the
/// request and the wait for an answer), as `pump_sse` bounds each wait after them: a busy
/// provider may accept a request long before it starts to answer. An unreachable server fails
/// sooner, through the HTTP client's own connect timeout.
pub async fn send_checked(
    req: reqwest::RequestBuilder,
    base_url: &str,
    idle_timeout: Duration,
) -> Result<reqwest::Response> {
    let resp = tokio::time::timeout(idle_timeout, req.send())
        .await
        .map_err(|_| {
            Error::Provider(format!(
                "no response from {base_url} within {idle_timeout:?} — the provider may be busy \
                 or still loading the model, or the request may be slow to send; try again later"
            ))
        })?
        .map_err(|e| map_transport(base_url, e))?;
    let status = resp.status();
    if !status.is_success() {
        // The request has no total limit, so an error body that stalls is given up here.
        return Err(tokio::time::timeout(idle_timeout, status_error(resp))
            .await
            .unwrap_or_else(|_| map_status(status, "")));
    }
    Ok(resp)
}

/// Maps a non-success response to an error, reading at most a bounded prefix of its body.
pub async fn status_error(resp: reqwest::Response) -> Error {
    let status = resp.status();
    let body = read_body(resp, MAX_ERROR_BODY_BYTES, true)
        .await
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();
    map_status(status, &body)
}

/// Reads at most `max` bytes of a response body. Past the cap, `truncate` keeps the prefix
/// (for mining error text); otherwise the read fails instead of buffering without bound.
async fn read_body(mut resp: reqwest::Response, max: usize, truncate: bool) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| Error::Provider(format!("failed to read response: {e}")))?
    {
        let room = max - out.len();
        if chunk.len() > room {
            if truncate {
                out.extend_from_slice(&chunk[..room]);
                return Ok(out);
            }
            return Err(Error::Provider(format!(
                "response exceeded {} KiB",
                max / 1024
            )));
        }
        out.extend_from_slice(&chunk);
    }
    Ok(out)
}

/// Bounded JSON body read for listing endpoints.
pub async fn read_json(resp: reqwest::Response, what: &str) -> Result<Value> {
    let bytes = read_body(resp, MAX_LISTING_BYTES, false).await?;
    serde_json::from_slice(&bytes)
        .map_err(|e| Error::Provider(format!("unexpected {what} response: {e}")))
}

/// How an SSE pump ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamEnd {
    /// The adapter saw the reply's last event; the body may still be open.
    Complete,
    /// The server closed the body; the adapter decides whether that was a clean finish.
    Eof,
    /// Cancelled, or the consumer dropped its receiver: stop without emitting anything.
    Abandoned,
}

/// Drives an SSE response: enforces the idle timeout, honours cancellation, feeds the
/// incremental parser, and forwards whatever `handle` pushes into its output buffer (in
/// order, with backpressure). `handle` is synchronous so adapters stay plain state machines.
/// It returns whether the reply is complete: that ends the pump, because a server may keep
/// the connection open after the last event.
pub async fn pump_sse<F>(
    mut resp: reqwest::Response,
    idle_timeout: Duration,
    cancel: &CancellationToken,
    tx: &mpsc::Sender<ProviderEvent>,
    mut handle: F,
) -> Result<StreamEnd>
where
    F: FnMut(SseEvent, &mut Vec<ProviderEvent>) -> Result<bool>,
{
    let mut parser = SseParser::new();
    let mut out = Vec::new();
    loop {
        let chunk = tokio::select! {
            _ = cancel.cancelled() => return Ok(StreamEnd::Abandoned),
            c = tokio::time::timeout(idle_timeout, resp.chunk()) => match c {
                Err(_) => return Err(Error::Provider(format!("no data from provider for {idle_timeout:?}"))),
                Ok(Err(e)) => return Err(stream_error(e)),
                Ok(Ok(None)) => return Ok(StreamEnd::Eof),
                Ok(Ok(Some(bytes))) => bytes,
            },
        };
        for ev in parser
            .feed(&chunk)
            .map_err(|e| Error::Provider(e.to_string()))?
        {
            let complete = handle(ev, &mut out)?;
            for e in out.drain(..) {
                if tx.send(e).await.is_err() {
                    return Ok(StreamEnd::Abandoned);
                }
            }
            if complete {
                return Ok(StreamEnd::Complete);
            }
        }
    }
}

/// A stream that broke, with its causes: reqwest's own message ("error decoding response
/// body") is the same for a dropped connection, a timeout and a malformed response.
fn stream_error(e: reqwest::Error) -> Error {
    let e = e.without_url();
    let mut message = format!("stream error: {e}");
    let mut cause = std::error::Error::source(&e);
    while let Some(c) = cause {
        let text = c.to_string();
        // Wrappers often repeat the message of the error they wrap.
        if !message.contains(&text) {
            message.push_str(": ");
            message.push_str(&text);
        }
        cause = c.source();
    }
    Error::Provider(message)
}

/// Total limit for a request whose response isn't streamed (model listings). Never for a
/// streaming one: a long reply from a slow model is healthy for as long as data arrives, so
/// `send_checked` and `pump_sse` bound only the silence (#285).
pub fn request_timeout(idle: Duration) -> Duration {
    idle * 4
}

/// A tool call assembled from a stream, before it is emitted.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct PartialCall {
    pub id: String,
    pub name: String,
    pub arguments: String,
}

/// Hands out unique, non-empty tool-call ids for one model turn. Approvals, UI cards and
/// stored call↔result pairing all key on the id, so a model that repeats or omits ids must
/// not alias two different calls. Also counts the calls seen (stop-reason decisions).
#[derive(Debug, Default)]
pub struct CallIds {
    seen: HashSet<String>,
    count: usize,
}

impl CallIds {
    /// `id` itself when new and non-empty, else a generated `call_<n>_<uuid>`.
    pub fn unique(&mut self, id: String) -> String {
        let id = if id.is_empty() || self.seen.contains(&id) {
            format!("call_{}_{}", self.count, uuid::Uuid::new_v4().simple())
        } else {
            id
        };
        self.seen.insert(id.clone());
        self.count += 1;
        id
    }

    pub fn count(&self) -> usize {
        self.count
    }
}

/// `CallIds::unique` over an assembled batch.
pub fn normalize_call_ids(calls: &mut [PartialCall]) {
    let mut ids = CallIds::default();
    for c in calls {
        c.id = ids.unique(std::mem::take(&mut c.id));
    }
}

/// Adds a credential header marked sensitive, so `Debug` output redacts it and HTTP/2 never
/// adds it to the HPACK table.
pub fn secret_header(
    req: reqwest::RequestBuilder,
    name: &'static str,
    value: &str,
) -> reqwest::RequestBuilder {
    match reqwest::header::HeaderValue::from_str(value) {
        Ok(mut v) => {
            v.set_sensitive(true);
            req.header(name, v)
        }
        // Let reqwest report the invalid value when the request is sent.
        Err(_) => req.header(name, value),
    }
}

/// `v[key]` as a string, or `""`.
pub fn str_at<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Whether a call to `name` is worth announcing (`ProviderEvent::ToolCallStarted`) while it is
/// written. No offered tool has a longer name, and one that keeps growing must not be sent on
/// again with every fragment. The finished call is reported whatever its name.
pub fn announceable(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_TOOL_NAME
}

/// Appends at most `limit` total bytes (on a char boundary); a hostile server must not grow
/// adapter state without bound.
pub fn push_bounded(buf: &mut String, s: &str, limit: usize) {
    let room = limit.saturating_sub(buf.len());
    if s.len() <= room {
        buf.push_str(s);
    } else {
        let mut end = room;
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        buf.push_str(&s[..end]);
    }
}

/// Appends streamed tool-call arguments. Past `MAX_TOOL_ARG_BYTES` the rest is dropped, but
/// `buf` is left a few bytes over the limit, which is how `arguments_too_large` knows.
fn push_arguments(buf: &mut String, s: &str) {
    if !arguments_too_large(buf) {
        // Four spare bytes: a character that doesn't fit may leave up to three unused.
        push_bounded(buf, s, MAX_TOOL_ARG_BYTES + 4);
    }
}

/// Whether arguments collected by `ArgumentBudget` went over a call's limit (and were cut off).
pub fn arguments_too_large(arguments: &str) -> bool {
    arguments.len() > MAX_TOOL_ARG_BYTES
}

/// Collects the arguments of one response's tool calls. A call over its own limit is cut
/// (`arguments_too_large`) and the model is told; the response fails once its calls, finished
/// ones included, hold more than `MAX_RESPONSE_ARG_BYTES`.
#[derive(Debug, Default)]
pub struct ArgumentBudget {
    used: usize,
}

impl ArgumentBudget {
    /// Appends a streamed piece to a call's arguments.
    pub fn push(&mut self, buf: &mut String, s: &str) -> Result<()> {
        let before = buf.len();
        push_arguments(buf, s);
        self.used += buf.len() - before;
        if self.used > MAX_RESPONSE_ARG_BYTES {
            return Err(Error::Provider(format!(
                "the model's tool calls were too large (over {} MB of arguments in one response)",
                MAX_RESPONSE_ARG_BYTES / (1024 * 1024)
            )));
        }
        Ok(())
    }

    /// Replaces a call's arguments with `s`, for servers that send them whole.
    pub fn replace(&mut self, buf: &mut String, s: &str) -> Result<()> {
        self.used = self.used.saturating_sub(buf.len());
        buf.clear();
        self.push(buf, s)
    }
}

/// A finished call's arguments: `{}` when the model sent none. Oversized ones stay as they
/// are, even if all that was kept is whitespace, so the call is refused and not run without
/// arguments.
pub fn finish_arguments(arguments: String) -> String {
    if !arguments_too_large(&arguments) && arguments.trim().is_empty() {
        "{}".into()
    } else {
        arguments
    }
}

/// The payload of an opaque block produced by the adapter of `family`.
pub fn own_opaque<'a>(b: &'a ContentBlock, family: &str) -> Option<&'a Value> {
    match b {
        ContentBlock::ProviderOpaque { provider, data } if provider == family => Some(data),
        _ => None,
    }
}

/// Stored tool-call arguments as a JSON object, for protocols that require one. Arguments
/// are an object when the model produced valid JSON, else the raw text (which may parse).
pub fn arguments_object(arguments: &Value) -> Value {
    match arguments {
        Value::Object(_) => arguments.clone(),
        Value::String(s) => serde_json::from_str::<Value>(s)
            .ok()
            .filter(Value::is_object)
            .unwrap_or_else(|| Value::Object(Default::default())),
        _ => Value::Object(Default::default()),
    }
}

/// Stored tool-call arguments as a JSON *string*, for protocols that carry them as text: raw
/// text passes through as-is (a malformed blob stays raw), real objects are serialized.
pub fn arguments_string(arguments: &Value) -> String {
    match arguments {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

/// Whether a listed model id contains none of `markers` (lowercase fragments of families
/// that are not chat models: embeddings, speech, image generation, …).
pub fn is_chat_model(id: &str, markers: &[&str]) -> bool {
    let lower = id.to_ascii_lowercase();
    !markers.iter().any(|m| lower.contains(m))
}

/// Walks the error source chain looking for a TLS certificate failure. These surface as
/// connect-phase errors in reqwest, so they must be distinguished from "server unreachable".
fn tls_cert_error(e: &reqwest::Error) -> bool {
    let mut src = std::error::Error::source(&e);
    while let Some(s) = src {
        if s.downcast_ref::<rustls::Error>().is_some() {
            return true;
        }
        // The platform verifier may wrap OS-specific errors (e.g. Security.framework codes)
        // rather than rustls::Error; fall back to the message.
        let msg = s.to_string().to_lowercase();
        if msg.contains("certificate") || msg.contains("self signed") || msg.contains("self-signed")
        {
            return true;
        }
        src = s.source();
    }
    false
}

pub fn map_transport(base_url: &str, e: reqwest::Error) -> Error {
    if tls_cert_error(&e) {
        Error::Provider(format!(
            "TLS certificate verification failed for {base_url} — the server presents a \
             self-signed or untrusted certificate. Trust its certificate in the OS, paste it as \
             a custom CA in provider settings, or set TLS verification to 'skip verification'."
        ))
    } else if e.is_connect() {
        Error::Provider(format!(
            "could not connect to {base_url} — is the server running?"
        ))
    } else if e.is_timeout() {
        Error::Provider(format!("request to {base_url} timed out"))
    } else {
        // reqwest's Display includes the URL; strip it so query strings never reach logs.
        Error::Provider(format!("request failed: {}", e.without_url()))
    }
}

pub fn map_status(status: StatusCode, body: &str) -> Error {
    let parsed = serde_json::from_str::<Value>(body).ok();
    let detail = parsed
        .as_ref()
        .and_then(extract_error_message)
        .unwrap_or_else(|| body.chars().take(300).collect::<String>().trim().to_owned());
    let detail: String = detail.chars().take(500).collect();
    // Google APIs report a bad key as HTTP 400 with an `API_KEY_INVALID` reason, and missing
    // credentials as `UNAUTHENTICATED`/`PERMISSION_DENIED` statuses.
    let google_auth = body.contains("API_KEY_INVALID")
        || matches!(
            parsed
                .as_ref()
                .and_then(|v| v.pointer("/error/status"))
                .and_then(Value::as_str),
            Some("UNAUTHENTICATED" | "PERMISSION_DENIED")
        );
    let hint = match status {
        _ if google_auth => "authentication failed — check the API key",
        StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN => {
            "authentication failed — check the API key"
        }
        StatusCode::NOT_FOUND => "endpoint or model not found — check the base URL and model name",
        StatusCode::TOO_MANY_REQUESTS => "rate limited by the provider",
        s if s.is_redirection() => {
            "the server redirected (not followed, to protect credentials) — set the base URL \
             to the final address"
        }
        s if s.is_server_error() => "provider server error",
        _ => "provider rejected the request",
    };
    if detail.is_empty() {
        Error::Provider(format!("{hint} (HTTP {})", status.as_u16()))
    } else {
        Error::Provider(format!("{hint} (HTTP {}): {detail}", status.as_u16()))
    }
}

pub fn extract_error_message(v: &Value) -> Option<String> {
    v.get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .or_else(|| v.get("message"))
        .and_then(|m| m.as_str().map(str::to_owned))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_and_empty_call_ids_are_replaced() {
        let call = |id: &str, name: &str| PartialCall {
            id: id.into(),
            name: name.into(),
            arguments: String::new(),
        };
        let mut calls = vec![call("same", "a"), call("same", "b"), call("", "c")];
        normalize_call_ids(&mut calls);
        let ids: Vec<_> = calls.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids[0], "same");
        assert!(ids.iter().all(|i| !i.is_empty()));
        assert_eq!(
            ids.iter().collect::<std::collections::HashSet<_>>().len(),
            3
        );
    }

    #[test]
    fn only_names_a_tool_could_have_are_announced() {
        assert!(!announceable(""));
        assert!(announceable(&"x".repeat(64)));
        assert!(!announceable(&"x".repeat(65)));
    }

    #[test]
    fn call_ids_count_and_replace_repeats() {
        let mut ids = CallIds::default();
        assert_eq!(ids.unique("a".into()), "a");
        let repeat = ids.unique("a".into());
        assert!(repeat.starts_with("call_1_"), "{repeat}");
        assert!(ids.unique(String::new()).starts_with("call_2_"));
        assert_eq!(ids.count(), 3);
    }

    #[test]
    fn bounded_push_respects_char_boundaries() {
        let mut s = String::from("ab");
        push_bounded(&mut s, "é€x", 5);
        assert_eq!(s, "abé", "a 3-byte char that does not fit is not split");
        push_bounded(&mut s, "zz", 5);
        assert_eq!(s, "abéz");
    }

    #[test]
    fn oversized_arguments_are_cut_and_recognized() {
        let mut s = "a".repeat(MAX_TOOL_ARG_BYTES - 1);
        push_arguments(&mut s, "b");
        assert!(!arguments_too_large(&s), "exactly at the limit");
        // Wide characters must not leave the cut text looking complete.
        for wide in ["é", "€", "😀"] {
            for used in 0..4 {
                let mut s = "a".repeat(MAX_TOOL_ARG_BYTES - used);
                push_arguments(&mut s, &wide.repeat(8));
                push_arguments(&mut s, &wide.repeat(8));
                assert!(arguments_too_large(&s), "{wide} {used}");
                assert!(s.len() <= MAX_TOOL_ARG_BYTES + 4);
            }
        }
    }

    #[test]
    fn a_call_has_room_for_the_built_in_tools_limits() {
        // Every byte of a canvas may be escaped as `\u00XX`.
        const { assert!(MAX_TOOL_ARG_BYTES > crate::artifacts::canvas::MAX_HTML_BYTES * 6) };
        // Ordinary text grows by far less than half.
        const { assert!(MAX_TOOL_ARG_BYTES > crate::native::files::MAX_WRITE_BYTES * 3 / 2) };
    }

    #[test]
    fn a_response_has_one_budget_for_all_its_calls() {
        let full = "a".repeat(MAX_TOOL_ARG_BYTES);
        let mut budget = ArgumentBudget::default();
        // Arguments streamed and then sent whole count once.
        let mut call = String::new();
        for _ in 0..10 {
            budget.replace(&mut call, &full).unwrap();
        }
        assert_eq!(budget.used, MAX_TOOL_ARG_BYTES);
        // What a call over its own limit drops doesn't count.
        for _ in 0..10 {
            budget.push(&mut call, &full).unwrap();
        }
        assert!(arguments_too_large(&call));
        assert_eq!(budget.used, call.len());
        // Calls already finished still count.
        let fits = (MAX_RESPONSE_ARG_BYTES - budget.used) / MAX_TOOL_ARG_BYTES;
        for _ in 0..fits {
            budget.push(&mut String::new(), &full).unwrap();
        }
        let err = budget.push(&mut String::new(), &full).unwrap_err();
        assert!(err.to_string().contains("over 16 MB"), "{err}");
    }

    #[test]
    fn only_missing_arguments_become_an_empty_object() {
        assert_eq!(finish_arguments(String::new()), "{}");
        assert_eq!(finish_arguments(" \n".into()), "{}");
        assert_eq!(finish_arguments("{\"a\":1}".into()), "{\"a\":1}");
        let mut cut = String::new();
        push_arguments(&mut cut, &" ".repeat(MAX_TOOL_ARG_BYTES + 1));
        assert!(arguments_too_large(&finish_arguments(cut)));
    }

    #[test]
    fn argument_shapes() {
        use serde_json::json;
        assert_eq!(arguments_object(&json!("{\"a\":1}")), json!({ "a": 1 }));
        assert_eq!(arguments_object(&json!("not json")), json!({}));
        assert_eq!(arguments_string(&json!({ "a": 1 })), r#"{"a":1}"#);
        assert_eq!(arguments_string(&json!("raw {")), "raw {");
        assert!(!is_chat_model("text-Embedding-3", &["embedding"]));
        assert!(is_chat_model("gpt-5", &["embedding"]));
    }

    #[test]
    fn status_mapping_extracts_message() {
        let e = map_status(
            StatusCode::UNAUTHORIZED,
            r#"{"error":{"message":"bad key","type":"auth"}}"#,
        );
        assert!(e.to_string().contains("bad key"));
        assert!(e.to_string().contains("401"));
    }

    #[test]
    fn google_invalid_key_maps_to_auth_hint() {
        let e = map_status(
            StatusCode::BAD_REQUEST,
            r#"{"error":{"code":400,"message":"API key not valid.","status":"INVALID_ARGUMENT","details":[{"reason":"API_KEY_INVALID"}]}}"#,
        )
        .to_string();
        assert!(
            e.contains("authentication failed") && e.contains("API key not valid"),
            "{e}"
        );
        let e = map_status(
            StatusCode::FORBIDDEN,
            r#"{"error":{"message":"denied","status":"PERMISSION_DENIED"}}"#,
        );
        assert!(e.to_string().contains("authentication failed"));
        let e = map_status(
            StatusCode::BAD_REQUEST,
            r#"{"error":{"message":"bad field"}}"#,
        );
        assert!(e.to_string().contains("rejected the request"));
    }

    #[test]
    fn status_mapping_bounds_detail() {
        let body = format!(r#"{{"error":{{"message":"{}"}}}}"#, "x".repeat(10_000));
        let e = map_status(StatusCode::BAD_REQUEST, &body).to_string();
        assert!(e.len() < 700, "error text is bounded: {}", e.len());
    }
}
