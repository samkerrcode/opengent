//! Shared harness for provider adapter tests: a one-shot in-process HTTP/1.1 server that
//! replays a canned body in awkward chunk sizes and captures the raw request, plus a
//! collector that folds a provider stream into a comparable summary.
#![allow(dead_code)]

use std::time::Duration;

use agent_core::domain::StopReason;
use agent_core::providers::{CompletionRequest, ModelProvider, ProviderEvent};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

pub struct MockServer {
    /// `http://127.0.0.1:<port>` — append the API root path.
    pub origin: String,
    /// The raw request (head + body) once the server has read it.
    pub request: oneshot::Receiver<String>,
}

/// Serves exactly one request with `status` and `body`, written `chunk` bytes at a time with
/// `delay` between writes (a zero `delay` yields instead of arming a timer).
pub async fn serve_once(
    status: &'static str,
    body: &'static [u8],
    chunk: usize,
    delay: Duration,
) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (req_tx, req_rx) = oneshot::channel();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut req = Vec::new();
        loop {
            let n = sock.read(&mut buf).await.unwrap();
            req.extend_from_slice(&buf[..n]);
            if n == 0 || request_complete(&req) {
                break;
            }
        }
        let _ = req_tx.send(String::from_utf8_lossy(&req).into_owned());
        let head = format!(
            "HTTP/1.1 {status}\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        sock.write_all(head.as_bytes()).await.unwrap();
        for part in body.chunks(chunk.max(1)) {
            sock.write_all(part).await.unwrap();
            sock.flush().await.unwrap();
            // A zero sleep still waits for the next timer tick (about 1 ms, and much coarser on
            // Windows), thousands of times at small chunk sizes. Yielding lets the client read
            // between writes without a timer.
            if delay.is_zero() {
                tokio::task::yield_now().await;
            } else {
                tokio::time::sleep(delay).await;
            }
        }
        sock.shutdown().await.ok();
    });
    MockServer {
        origin: format!("http://127.0.0.1:{}", addr.port()),
        request: req_rx,
    }
}

/// Idle timeout for `serve_slowly`: well above its pauses, so a busy machine doesn't trip it.
pub const SLOW_IDLE: Duration = Duration::from_millis(600);

/// `serve_once` with `body` spread over at least 3 s: far longer than four times `SLOW_IDLE`,
/// the total limit that used to end healthy replies (#285), but never silent for long.
pub async fn serve_slowly(body: &'static [u8]) -> MockServer {
    serve_once(
        "200 OK",
        body,
        body.len().div_ceil(32),
        Duration::from_millis(100),
    )
    .await
}

/// Reads one request, sends `response` (head and all) and then either holds the connection
/// open in silence or, with `drop`, closes it. Returns the origin.
pub async fn serve_partial(response: &'static str, drop: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut req = Vec::new();
        while !request_complete(&req) {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
        let _ = sock.write_all(response.as_bytes()).await;
        if !drop {
            // Until the client gives up.
            let _ = sock.read(&mut buf).await;
        }
    });
    origin
}

/// Reads one request, sends `body` (200 OK) and then only keep-alive comments, never closing
/// the connection itself. Returns the origin, and a receiver that resolves once the client has
/// hung up.
pub async fn serve_open(body: &'static [u8]) -> (String, oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (closed_tx, closed) = oneshot::channel();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut req = Vec::new();
        while !request_complete(&req) {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
        let head = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\r\n";
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(body).await;
        while sock.write_all(b": keep-alive\n\n").await.is_ok() {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let _ = closed_tx.send(());
    });
    (origin, closed)
}

/// Collects a reply from `serve_open`, which must end although the connection doesn't.
pub async fn collect_open(provider: &dyn ModelProvider, request: &CompletionRequest) -> Collected {
    let c = tokio::time::timeout(Duration::from_secs(20), collect(provider, request))
        .await
        .expect("waited for the server to close the connection");
    assert_eq!(c.err, None);
    assert!(c.done.is_some());
    c
}

/// Reads one request, then answers with `body` (200 OK) once `delay` has passed; with no
/// `delay` it holds the connection open and never answers. Returns the origin, and a receiver
/// that resolves once the whole request has been read.
pub async fn serve_late(
    body: &'static [u8],
    delay: Option<Duration>,
) -> (String, oneshot::Receiver<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (received_tx, received) = oneshot::channel();
    tokio::spawn(async move {
        let (mut sock, _) = listener.accept().await.unwrap();
        let mut buf = vec![0u8; 64 * 1024];
        let mut req = Vec::new();
        while !request_complete(&req) {
            match sock.read(&mut buf).await {
                Ok(0) | Err(_) => return,
                Ok(n) => req.extend_from_slice(&buf[..n]),
            }
        }
        let _ = received_tx.send(());
        let Some(delay) = delay else {
            // Until the client gives up.
            let _ = sock.read(&mut buf).await;
            return;
        };
        tokio::time::sleep(delay).await;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = sock.write_all(head.as_bytes()).await;
        let _ = sock.write_all(body).await;
    });
    (origin, received)
}

/// Accepts one connection per entry, serving `responses[i]` (an SSE body, 200 OK) to request
/// `i`. Returns the origin and every captured request (head + body).
pub async fn serve_many(responses: Vec<&'static str>) -> (String, oneshot::Receiver<Vec<String>>) {
    serve_many_with(responses.into_iter().map(|body| (200, body)).collect()).await
}

/// `serve_many` with a status per response.
pub async fn serve_many_with(
    responses: Vec<(u16, &'static str)>,
) -> (String, oneshot::Receiver<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
    let (tx, rx) = oneshot::channel();
    tokio::spawn(async move {
        let mut requests = Vec::new();
        for (status, body) in responses {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let mut buf = vec![0u8; 64 * 1024];
            let mut req = Vec::new();
            loop {
                match sock.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if request_complete(&req) {
                            break;
                        }
                    }
                }
            }
            requests.push(String::from_utf8_lossy(&req).into_owned());
            let head = format!(
                "HTTP/1.1 {status} Status\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            if sock.write_all(head.as_bytes()).await.is_err()
                || sock.write_all(body.as_bytes()).await.is_err()
            {
                break;
            }
        }
        let _ = tx.send(requests);
    });
    (origin, rx)
}

/// Whether `req` holds a full HTTP/1.1 request (head plus `Content-Length` body).
fn request_complete(req: &[u8]) -> bool {
    let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(&req[..pos]);
    let len = head
        .lines()
        .find_map(|l| {
            let (k, v) = l.split_once(':')?;
            k.eq_ignore_ascii_case("content-length").then_some(v)
        })
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    req.len() >= pos + 4 + len
}

/// The JSON body of a captured raw request.
pub fn request_json(raw: &str) -> serde_json::Value {
    serde_json::from_str(&raw[raw.find("\r\n\r\n").unwrap() + 4..]).unwrap()
}

#[derive(Debug, Default)]
pub struct Collected {
    pub text: String,
    pub thinking: String,
    /// Names of the calls announced while their arguments streamed.
    pub started: Vec<String>,
    pub calls: Vec<(String, String, String)>,
    /// (family, data) in stream order.
    pub opaque: Vec<(&'static str, serde_json::Value)>,
    /// Every event kind in arrival order, for ordering assertions.
    pub order: Vec<&'static str>,
    pub done: Option<StopReason>,
    pub err: Option<String>,
    pub usage: Option<agent_core::domain::Usage>,
}

pub async fn collect(provider: &dyn ModelProvider, request: &CompletionRequest) -> Collected {
    let mut rx = provider.stream(request, CancellationToken::new()).unwrap();
    let mut c = Collected::default();
    while let Some(ev) = rx.recv().await {
        let kind = match ev {
            ProviderEvent::TextDelta(t) => {
                c.text.push_str(&t);
                "text"
            }
            ProviderEvent::ReasoningDelta(t) => {
                c.thinking.push_str(&t);
                "thinking"
            }
            ProviderEvent::ToolCallStarted { name } => {
                c.started.push(name);
                "tool_started"
            }
            ProviderEvent::ToolCall {
                id,
                name,
                arguments,
            } => {
                c.calls.push((id, name, arguments));
                "tool_call"
            }
            ProviderEvent::Opaque { provider, data } => {
                c.opaque.push((provider, data));
                "opaque"
            }
            ProviderEvent::Usage(u) => {
                c.usage = Some(u);
                "usage"
            }
            ProviderEvent::Done(r) => {
                c.done = Some(r);
                "done"
            }
            ProviderEvent::Error(e) => {
                c.err = Some(e);
                "error"
            }
        };
        if c.order.last() != Some(&kind) {
            c.order.push(kind);
        }
    }
    c
}
