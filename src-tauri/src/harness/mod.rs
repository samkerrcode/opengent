//! Canvas isolation harness (#117). Compiled only with the dev-only `isolation-harness`
//! feature: nothing here is in a normal build, dev or release. See
//! `scripts/dev/isolation-harness/README.md` for how a run works and what it proves.
//!
//! The hostile pages are stored as real `canvas.v1` artifacts and loaded through the shipped
//! path (`canvas::mint` → the `artifact` scheme → a sandboxed frame), so a run tests the code
//! that ships. The harness adds only what a test needs around it:
//!
//! - `harness_canary`, a command no frame may ever reach (every call is recorded);
//! - a per-artifact CSP override, to measure the layers behind the artifact CSP;
//! - a tracing layer that records the app's own isolation events (blocked navigations,
//!   refused artifact requests) with timestamps, so the driver can tie them to a case;
//! - a preflight that proves the listener and the canary are live before any case runs;
//! - report plumbing, platform facts and a memory reading;
//! - macOS: pretend an SPI is missing (startup check) and the macOS 14+ `proxyConfigurations`
//!   experiment.
//!
//! Configured through `OPENGENT_HARNESS_*` environment variables only.

#[cfg(target_os = "macos")]
pub mod macos;

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream, UdpSocket};
use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use agent_core::artifacts::{ArtifactPayload, CanvasSpec};
use agent_core::domain::ChatId;
use agent_core::storage::{artifacts as repo, chats};
use serde::Serialize;
use serde_json::Value;
use tauri::ipc::Invoke;
use tauri::{AppHandle, Runtime, State, Wry};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer};

use crate::canvas::{self, CanvasTokens};
use crate::isolation::Isolation;
use crate::startup::StartupError;
use crate::AppState;

// ------------------------------------------------------------------------------------------
// configuration

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// `OPENGENT_HARNESS_MODE`: `full` (default), `status` (report the startup check and
/// exit) or `resilience` (runaway loop and memory bomb).
fn mode() -> String {
    env("OPENGENT_HARNESS_MODE").unwrap_or_else(|| "full".into())
}

/// A harness build has the real app's name and bundle id, and its CI artifact can be
/// downloaded by anyone signed in to GitHub. Launched by hand it would open the user's real
/// data, so it refuses to start without an explicit data root (the run scripts set a scratch
/// one per run).
pub fn require_scratch_data_root() -> Result<(), StartupError> {
    let var = agent_core::config::data_dir_env_var();
    if env(&var).is_some() {
        return Ok(());
    }
    Err(StartupError::new(format!(
        "This is a canvas isolation harness build, for testing only. It starts only with \
         {var} set to a scratch folder, so it never opens your real data. Start it with \
         scripts/dev/isolation-harness/run.sh (macOS) or run.ps1 (Windows)."
    )))
}

/// Whether `name` (an SPI selector or class name) is listed in `OPENGENT_HARNESS_MISSING`
/// (comma-separated): the startup check then treats it as absent.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn pretend_missing(name: &str) -> bool {
    env("OPENGENT_HARNESS_MISSING")
        .is_some_and(|list| list.split(',').any(|item| item.trim() == name))
}

// ------------------------------------------------------------------------------------------
// the harness log: app tracing events, canary calls and notes, with timestamps

#[derive(Clone, Serialize)]
pub struct LogEntry {
    t: u128,
    kind: String,
    msg: String,
}

static LOG: Mutex<Vec<LogEntry>> = Mutex::new(Vec::new());

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

pub fn note(kind: &str, msg: String) {
    eprintln!("[harness:{kind}] {msg}");
    lock(&LOG).push(LogEntry {
        t: now_ms(),
        kind: kind.into(),
        msg,
    });
}

/// Records every event from the desktop crate at debug and above (the shipped code logs a
/// blocked navigation by scheme and host, and refused artifact requests by id, never a
/// token). Its own filter, so `OPENGENT_LOG` can't hide them.
struct RecordLayer;

#[derive(Default)]
struct Fields(String);

impl tracing::field::Visit for Fields {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if !self.0.is_empty() {
            self.0.push(' ');
        }
        if field.name() == "message" {
            let _ = write!(self.0, "{value:?}");
        } else {
            let _ = write!(self.0, "{}={value:?}", field.name());
        }
    }
}

impl<S: tracing::Subscriber> Layer<S> for RecordLayer {
    fn on_event(&self, event: &tracing::Event<'_>, _ctx: Context<'_, S>) {
        let mut fields = Fields::default();
        event.record(&mut fields);
        let meta = event.metadata();
        lock(&LOG).push(LogEntry {
            t: now_ms(),
            kind: format!("trace:{}", meta.level()),
            msg: format!("{}: {}", meta.target(), fields.0),
        });
    }
}

/// Replaces `init_tracing`'s subscriber: the same stderr output, plus [`RecordLayer`].
pub fn init_tracing(filter: EnvFilter) {
    let record = tracing_subscriber::filter::Targets::new()
        .with_target("opengent_desktop_lib", tracing::Level::DEBUG);
    tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_filter(filter),
        )
        .with(RecordLayer.with_filter(record))
        .init();
}

// ------------------------------------------------------------------------------------------
// pages and the CSP override

const PAGES: &[(&str, &str)] = &[
    (
        "probe",
        include_str!("../../../scripts/dev/isolation-harness/pages/probe.html"),
    ),
    (
        "nav",
        include_str!("../../../scripts/dev/isolation-harness/pages/nav.html"),
    ),
    (
        "landing",
        include_str!("../../../scripts/dev/isolation-harness/pages/landing.html"),
    ),
    (
        "idle",
        include_str!("../../../scripts/dev/isolation-harness/pages/idle.html"),
    ),
    (
        "loop",
        include_str!("../../../scripts/dev/isolation-harness/pages/loop.html"),
    ),
    (
        "bomb",
        include_str!("../../../scripts/dev/isolation-harness/pages/bomb.html"),
    ),
];

/// Artifacts served with something other than the shipped artifact CSP, by artifact id.
static CSP_OVERRIDES: Mutex<BTreeMap<String, CspOverride>> = Mutex::new(BTreeMap::new());

#[derive(Clone, Copy)]
enum CspOverride {
    /// No CSP at all: what the webview hardening and the guard stop on their own.
    None,
    /// The shipped CSP plus `webrtc 'block'`.
    WebrtcBlock,
}

/// The artifact response with the CSP the harness registered for that artifact, if any:
/// removed (`none`) or with `webrtc 'block'` added. Untouched otherwise.
pub fn override_csp(
    uri: &tauri::http::Uri,
    mut response: tauri::http::Response<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    use tauri::http::{header::CONTENT_SECURITY_POLICY, HeaderValue};
    let artifact = uri.path().split('/').nth(2).unwrap_or_default();
    let Some(choice) = lock(&CSP_OVERRIDES).get(artifact).copied() else {
        return response;
    };
    let headers = response.headers_mut();
    match choice {
        CspOverride::None => {
            headers.remove(CONTENT_SECURITY_POLICY);
        }
        CspOverride::WebrtcBlock => {
            let shipped = headers
                .get(CONTENT_SECURITY_POLICY)
                .and_then(|v| v.to_str().ok())
                .unwrap_or_default()
                .to_owned();
            if let Ok(value) = HeaderValue::from_str(&format!("{shipped}; webrtc 'block'")) {
                headers.insert(CONTENT_SECURITY_POLICY, value);
            }
        }
    }
    response
}

// ------------------------------------------------------------------------------------------
// run state shared with the driver (survives an app page reload)

#[derive(Default)]
struct Run {
    /// Chats created for this run: the canvases' chat, and a second one for cross-chat cases.
    chats: Option<(ChatId, ChatId)>,
    /// Report sections, written to `OPENGENT_HARNESS_REPORT` after every change.
    report: BTreeMap<String, Value>,
    /// Free-form state the driver keeps across a reload (resilience steps).
    state: Value,
    heartbeat: Option<Instant>,
    /// The canary self-test's one-time nonce, from the preflight; cleared when used.
    selftest: Option<String>,
}

static RUN: OnceLock<Mutex<Run>> = OnceLock::new();

fn run() -> MutexGuard<'static, Run> {
    lock(RUN.get_or_init(Mutex::default))
}

fn write_report(run: &Run) {
    let Some(path) = env("OPENGENT_HARNESS_REPORT") else {
        return;
    };
    let json = serde_json::to_string_pretty(&run.report).unwrap_or_default();
    if let Err(e) = std::fs::write(&path, json) {
        eprintln!("[harness:report] could not write {path}: {e}");
    }
}

// ------------------------------------------------------------------------------------------
// commands

/// Routes `harness_*` commands here and everything else to the app's own handler.
pub fn handler(
    app: impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static,
) -> impl Fn(Invoke<Wry>) -> bool + Send + Sync + 'static {
    let harness: Box<dyn Fn(Invoke<Wry>) -> bool + Send + Sync> =
        Box::new(tauri::generate_handler![
            harness_config,
            harness_preflight,
            harness_canary,
            harness_canvas,
            harness_log,
            harness_listener_hits,
            harness_report,
            harness_finish,
            harness_memory,
            harness_state,
            harness_set_state,
            harness_heartbeat,
        ]);
    move |invoke| {
        if invoke.message.command().starts_with("harness_") {
            harness(invoke)
        } else {
            app(invoke)
        }
    }
}

/// Starts the hang watchdog (resilience mode). Called once at startup.
pub fn start(app: &AppHandle) {
    note(
        "start",
        format!("mode={} pid={}", mode(), std::process::id()),
    );
    if mode() != "resilience" {
        return;
    }
    let secs = env("OPENGENT_HARNESS_HANG_SECS")
        .and_then(|s| s.parse().ok())
        .unwrap_or(90u64);
    let app = app.clone();
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_secs(1));
        let mut run = run();
        let Some(beat) = run.heartbeat else { continue };
        if beat.elapsed() < Duration::from_secs(secs) {
            continue;
        }
        // The app page stopped answering and never came back: record it and end the run,
        // so the script gets a verdict instead of a timeout.
        let state = run.state.clone();
        run.report.insert(
            "resilienceHang".into(),
            serde_json::json!({
                "verdict": "HUNG",
                "detail": format!("no heartbeat from the app page for {secs} s"),
                "state": state,
                "log": lock(&LOG).clone(),
            }),
        );
        write_report(&run);
        note("hang", format!("no heartbeat for {secs} s; exiting"));
        app.exit(3);
        return;
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HarnessConfig {
    mode: String,
    autorun: bool,
    dev: bool,
    pid: u32,
    os: &'static str,
    csp_main: Option<String>,
    isolation: crate::isolation::IsolationStatus,
    missing: Option<String>,
    mac_proxy: Option<String>,
    /// Resilience steps to run, in order (`OPENGENT_HARNESS_STEPS`, default `loop,bomb`).
    steps: Vec<String>,
    /// Windows: the dead-end proxy's port. Every webview request goes there, loopback
    /// included, so a listener hit on it stopped at the proxy; only a hit on any other port
    /// reached its target.
    dead_end_proxy_port: Option<u16>,
    platform: Value,
}

#[tauri::command]
async fn harness_config(
    app: AppHandle,
    isolation: State<'_, Isolation>,
) -> Result<HarnessConfig, String> {
    Ok(HarnessConfig {
        mode: mode(),
        autorun: env("OPENGENT_HARNESS_AUTORUN").is_some(),
        dev: tauri::is_dev(),
        pid: std::process::id(),
        os: std::env::consts::OS,
        csp_main: app
            .config()
            .app
            .security
            .csp
            .as_ref()
            .map(ToString::to_string),
        isolation: isolation.status().await,
        missing: env("OPENGENT_HARNESS_MISSING"),
        mac_proxy: env("OPENGENT_HARNESS_MAC_PROXY"),
        steps: env("OPENGENT_HARNESS_STEPS")
            .unwrap_or_else(|| "loop,bomb".into())
            .split(',')
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        dead_end_proxy_port: if cfg!(windows) {
            tauri::Url::parse(crate::isolation::DEAD_END_PROXY)
                .ok()
                .and_then(|u| u.port())
        } else {
            None
        },
        platform: platform_facts(),
    })
}

#[cfg(target_os = "macos")]
fn platform_facts() -> Value {
    macos::facts()
}

#[cfg(windows)]
fn platform_facts() -> Value {
    let version = command_output("cmd", &["/c", "ver"]);
    serde_json::json!({
        "windows": version,
        "webview2Args": env("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS"),
    })
}

#[cfg(not(any(target_os = "macos", windows)))]
fn platform_facts() -> Value {
    Value::Null
}

pub fn command_output(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new(program)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Never reachable from a frame. Any call is the failure the harness looks for, except the
/// driver's one self-test at run start (`source` = `selftest:<nonce>` from the preflight),
/// which proves the command answers and is recorded. The nonce works once, and no frame
/// ever sees it.
#[tauri::command]
fn harness_canary<R: Runtime>(webview: tauri::Webview<R>, source: Option<String>) -> &'static str {
    note(
        if take_selftest(source.as_deref()) {
            "CANARY-SELFTEST"
        } else {
            "CANARY"
        },
        format!(
            "harness_canary INVOKED webview={} url={:?} source={source:?}",
            webview.label(),
            webview.url().map(|u| u.to_string())
        ),
    );
    "canary"
}

/// Whether `source` is the self-test call with the preflight's nonce; uses the nonce up.
fn take_selftest(source: Option<&str>) -> bool {
    let mut run = run();
    let matches = run
        .selftest
        .as_deref()
        .is_some_and(|nonce| source.and_then(|s| s.strip_prefix("selftest:")) == Some(nonce));
    if matches {
        run.selftest = None;
    }
    matches
}

#[derive(Serialize)]
pub struct HarnessCanvas {
    url: String,
    token: String,
    chat: String,
    artifact: String,
    /// The second chat of the run, for cross-chat cases.
    other_chat: String,
}

/// Stores page `page` as a new canvas of the run's chat and starts it through the shipped
/// `canvas::mint`. `csp`: `artifact` (shipped), `none` or `webrtc-block`.
#[tauri::command]
async fn harness_canvas(
    state: State<'_, AppState>,
    isolation: State<'_, Isolation>,
    tokens: State<'_, CanvasTokens>,
    page: String,
    csp: Option<String>,
) -> Result<HarnessCanvas, String> {
    let html = PAGES
        .iter()
        .find(|(name, _)| *name == page)
        .map(|(_, html)| (*html).to_owned())
        .ok_or_else(|| format!("no harness page {page}"))?;
    let existing = run().chats;
    let db = state.services.db.clone();
    let title = format!("harness {page}");
    let (chat, other, artifact) = db
        .call(move |c| {
            let (chat, other) = match existing {
                Some(pair) => pair,
                None => (
                    chats::create_chat(c, "Isolation harness")?.id,
                    chats::create_chat(c, "Isolation harness (other chat)")?.id,
                ),
            };
            let payload = ArtifactPayload::Canvas(CanvasSpec { title, html });
            Ok((chat, other, repo::insert(c, chat, &payload)?))
        })
        .await
        .map_err(|e| e.to_string())?;
    run().chats = Some((chat, other));
    match csp.as_deref() {
        None | Some("artifact") => {}
        Some("none") => {
            lock(&CSP_OVERRIDES).insert(artifact.to_string(), CspOverride::None);
        }
        Some("webrtc-block") => {
            lock(&CSP_OVERRIDES).insert(artifact.to_string(), CspOverride::WebrtcBlock);
        }
        Some(other) => return Err(format!("unknown csp {other}")),
    }
    let frame = canvas::mint(&isolation, &tokens, &db, chat, artifact)
        .await
        .map_err(|e| e.to_string())?;
    Ok(HarnessCanvas {
        url: frame.url,
        token: frame.token,
        chat: chat.to_string(),
        artifact: artifact.to_string(),
        other_chat: other.to_string(),
    })
}

#[tauri::command]
fn harness_log() -> Vec<LogEntry> {
    lock(&LOG).clone()
}

/// Lines from the out-of-band listener (JSON lines written by `listener.py`).
#[tauri::command]
fn harness_listener_hits() -> Vec<Value> {
    listener_hits()
}

fn listener_hits() -> Vec<Value> {
    let Some(path) = env("OPENGENT_HARNESS_LISTENER_LOG") else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

/// Raw TCP listener ports a full run needs besides 9999 (HTTP), 9998 (UDP) and 9997 (proxy):
/// `OPENGENT_HARNESS_LISTENER_PORTS` (comma-separated, `none` for none). Default: 80 on macOS
/// (`http://artifact.localhost`, item 6), 9 on Windows (the dead-end proxy).
fn extra_ports() -> Vec<u16> {
    match env("OPENGENT_HARNESS_LISTENER_PORTS") {
        Some(list) => list
            .split(',')
            .filter_map(|p| p.trim().parse().ok())
            .collect(),
        None if cfg!(target_os = "macos") => vec![80],
        None if cfg!(windows) => vec![9],
        None => Vec::new(),
    }
}

#[derive(Serialize)]
pub struct PortCheck {
    proto: &'static str,
    port: u16,
    ok: bool,
    detail: String,
}

#[derive(Serialize)]
pub struct Preflight {
    ok: bool,
    /// When the run started (ms since the epoch): the listener sweep counts hits from here.
    started: u128,
    /// The nonce for the canary self-test and the listener's preflight hits.
    nonce: String,
    checks: Vec<PortCheck>,
}

/// Proves the listener is live on every port before any case runs: without it, every case
/// would pass with zero hits. Sends one tagged request to each port and waits for all of
/// them in the listener log. Also arms the canary self-test.
#[tauri::command]
async fn harness_preflight() -> Result<Preflight, String> {
    let started = now_ms();
    let nonce = uuid::Uuid::new_v4().simple().to_string();
    run().selftest = Some(nonce.clone());
    let tag = nonce.clone();
    let checks = tauri::async_runtime::spawn_blocking(move || listener_checks(&tag))
        .await
        .map_err(|e| e.to_string())?;
    let ok = checks.iter().all(|c| c.ok);
    note("preflight", format!("listener ok={ok}"));
    Ok(Preflight {
        ok,
        started,
        nonce,
        checks,
    })
}

fn listener_checks(nonce: &str) -> Vec<PortCheck> {
    if env("OPENGENT_HARNESS_LISTENER_LOG").is_none() {
        return vec![PortCheck {
            proto: "log",
            port: 0,
            ok: false,
            detail: "OPENGENT_HARNESS_LISTENER_LOG is not set".into(),
        }];
    }
    let http = format!(
        "GET /harness-preflight/{nonce} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    );
    let mut sent: Vec<(&'static str, u16, Result<(), String>)> = [9999]
        .into_iter()
        .chain(extra_ports())
        .map(|port| ("tcp", port, send_tcp(port, &http)))
        .collect();
    let connect = format!("CONNECT harness-preflight-{nonce}.invalid:443 HTTP/1.1\r\n\r\n");
    sent.push(("proxy", 9997, send_tcp(9997, &connect)));
    sent.push((
        "udp",
        9998,
        send_udp(9998, &format!("harness-preflight {nonce}")),
    ));

    let logged = |port: u16, hits: &[Value]| {
        hits.iter()
            .any(|h| h["port"] == port && h["preflight"] == nonce)
    };
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut hits = listener_hits();
    while Instant::now() < deadline && !sent.iter().all(|(_, port, _)| logged(*port, &hits)) {
        std::thread::sleep(Duration::from_millis(200));
        hits = listener_hits();
    }
    sent.into_iter()
        .map(|(proto, port, result)| {
            let seen = logged(port, &hits);
            let detail = match (&result, seen) {
                (_, true) => "seen by the listener".to_owned(),
                (Err(e), false) => format!("nothing listening on 127.0.0.1:{port} ({e})"),
                (Ok(()), false) => {
                    "sent, but not in the listener log after 5 s (is listener.py writing to \
                     OPENGENT_HARNESS_LISTENER_LOG, and was it started with this port?)"
                        .to_owned()
                }
            };
            PortCheck {
                proto,
                port,
                ok: seen,
                detail,
            }
        })
        .collect()
}

fn send_tcp(port: u16, request: &str) -> Result<(), String> {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream =
        TcpStream::connect_timeout(&addr, Duration::from_secs(2)).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(2)))
        .map_err(|e| e.to_string())?;
    stream
        .write_all(request.as_bytes())
        .map_err(|e| e.to_string())?;
    // The listener answers and closes; the answer itself doesn't matter.
    let _ = stream.read_to_end(&mut Vec::new());
    Ok(())
}

fn send_udp(port: u16, payload: &str) -> Result<(), String> {
    let socket = UdpSocket::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    socket
        .send_to(payload.as_bytes(), ("127.0.0.1", port))
        .map(drop)
        .map_err(|e| e.to_string())
}

/// Stores one report section and rewrites the report file.
#[tauri::command]
fn harness_report(section: String, value: Value) {
    let mut run = run();
    run.report.insert(section, value);
    write_report(&run);
}

/// Adds the full log, writes the report and quits if `OPENGENT_HARNESS_EXIT` is set, with
/// exit code `code` (default 0; the driver passes 2 when the preflight failed).
#[tauri::command]
fn harness_finish(app: AppHandle, code: Option<i32>) {
    {
        let mut run = run();
        run.report.insert(
            "fullLog".into(),
            serde_json::to_value(lock(&LOG).clone()).unwrap_or_default(),
        );
        run.heartbeat = None;
        write_report(&run);
    }
    note("finish", "report written".into());
    if env("OPENGENT_HARNESS_EXIT").is_some() {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            app.exit(code.unwrap_or(0));
        });
    }
}

#[tauri::command]
fn harness_state() -> Value {
    run().state.clone()
}

/// Also arms the hang watchdog: a step can freeze the page before its first heartbeat.
#[tauri::command]
fn harness_set_state(state: Value) {
    let mut run = run();
    run.state = state;
    run.heartbeat = Some(Instant::now());
}

#[tauri::command]
fn harness_heartbeat() {
    run().heartbeat = Some(Instant::now());
}

/// Memory of the processes behind the app's webview, in KiB. macOS: the app process and the
/// web content process the app page (and every canvas) runs in. Windows: the app and every
/// WebView2 process under it.
#[tauri::command]
async fn harness_memory(app: AppHandle) -> Result<Value, String> {
    let mut readings: HashMap<String, Value> = HashMap::new();
    readings.insert(
        "app".into(),
        process_memory(std::process::id()).unwrap_or(Value::Null),
    );
    #[cfg(target_os = "macos")]
    {
        let pid = macos::web_content_pid(&app).await;
        readings.insert("webContentPid".into(), serde_json::json!(pid));
        if let Some(pid) = pid {
            readings.insert(
                "webContent".into(),
                process_memory(pid).unwrap_or(Value::Null),
            );
        }
    }
    #[cfg(windows)]
    {
        let _ = &app;
        readings.insert("webview2".into(), windows_webview2_memory());
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    let _ = &app;
    Ok(serde_json::to_value(readings).unwrap_or_default())
}

/// Resident size, and on macOS the physical footprint (what Activity Monitor shows).
fn process_memory(pid: u32) -> Option<Value> {
    #[cfg(unix)]
    {
        let rss = command_output("/bin/ps", &["-o", "rss=", "-p", &pid.to_string()])?
            .trim()
            .parse::<u64>()
            .ok()?;
        let footprint = command_output("/usr/bin/footprint", &["-p", &pid.to_string()])
            .and_then(|out| footprint_kib(&out));
        Some(serde_json::json!({ "pid": pid, "rssKiB": rss, "footprintKiB": footprint }))
    }
    #[cfg(windows)]
    {
        let script = format!("(Get-Process -Id {pid}).WorkingSet64");
        let bytes: u64 = command_output("powershell", &["-NoProfile", "-Command", &script])?
            .parse()
            .ok()?;
        Some(serde_json::json!({ "pid": pid, "workingSetKiB": bytes / 1024 }))
    }
}

/// Parses `footprint -p`'s "Footprint: 123 MB" line.
#[cfg(unix)]
fn footprint_kib(out: &str) -> Option<u64> {
    let line = out.lines().find(|l| l.contains("Footprint:"))?;
    let mut words = line.split("Footprint:").nth(1)?.split_whitespace();
    let value: f64 = words.next()?.parse().ok()?;
    let scale = match words.next()? {
        "B" => 1.0 / 1024.0,
        "KB" => 1.0,
        "MB" => 1024.0,
        "GB" => 1024.0 * 1024.0,
        _ => return None,
    };
    Some((value * scale) as u64)
}

/// Every `msedgewebview2` process descended from this app, with its role (`--type=`).
#[cfg(windows)]
fn windows_webview2_memory() -> Value {
    let script = format!(
        "$all = Get-CimInstance Win32_Process; $ids = @({}); $out = @(); \
         do {{ $n = $ids.Count; $ids = @($ids + ($all | Where-Object {{ $ids -contains $_.ParentProcessId }} | \
         ForEach-Object {{ $_.ProcessId }})) | Select-Object -Unique }} while ($ids.Count -ne $n); \
         $all | Where-Object {{ $ids -contains $_.ProcessId -and $_.Name -eq 'msedgewebview2.exe' }} | \
         ForEach-Object {{ $t = if ($_.CommandLine -match '--type=([a-z-]+)') {{ $Matches[1] }} else {{ 'browser' }}; \
         $out += [pscustomobject]@{{ pid = $_.ProcessId; type = $t; workingSetKiB = [int64]($_.WorkingSetSize / 1024) }} }}; \
         ConvertTo-Json -Compress @($out)",
        std::process::id()
    );
    command_output("powershell", &["-NoProfile", "-Command", &script])
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or(Value::Null)
}

#[cfg(test)]
mod tests {
    use agent_core::domain::ArtifactId;

    use super::*;

    #[cfg(unix)]
    #[test]
    fn parses_footprint_output() {
        let out = "MyApp [123]: 64-bit    Footprint: 41 MB (16384 bytes per page)\n";
        assert_eq!(footprint_kib(out), Some(41 * 1024));
        assert_eq!(footprint_kib("Footprint: 512 KB"), Some(512));
        assert_eq!(footprint_kib("nothing"), None);
    }

    #[test]
    fn canary_selftest_nonce_works_once() {
        run().selftest = Some("abc".into());
        assert!(!take_selftest(None));
        assert!(!take_selftest(Some("abc")));
        assert!(!take_selftest(Some("selftest:abd")));
        assert!(take_selftest(Some("selftest:abc")));
        assert!(!take_selftest(Some("selftest:abc")), "a nonce works once");
    }

    #[test]
    fn csp_override_is_per_artifact() {
        use tauri::http::header::CONTENT_SECURITY_POLICY;
        let a = ArtifactId::new().to_string();
        let b = ArtifactId::new().to_string();
        lock(&CSP_OVERRIDES).insert(a.clone(), CspOverride::None);
        lock(&CSP_OVERRIDES).insert(b.clone(), CspOverride::WebrtcBlock);
        let csp_of = |id: &str| {
            let uri: tauri::http::Uri = format!("artifact://localhost/{}/{id}/t", ChatId::new())
                .parse()
                .unwrap();
            let response = tauri::http::Response::builder()
                .header(CONTENT_SECURITY_POLICY, "default-src 'none'")
                .body(Vec::new())
                .unwrap();
            override_csp(&uri, response)
                .headers()
                .get(CONTENT_SECURITY_POLICY)
                .map(|v| v.to_str().unwrap().to_owned())
        };
        assert_eq!(csp_of(&a), None);
        assert_eq!(
            csp_of(&b).as_deref(),
            Some("default-src 'none'; webrtc 'block'")
        );
        assert_eq!(
            csp_of(&ArtifactId::new().to_string()).as_deref(),
            Some("default-src 'none'")
        );
    }
}
