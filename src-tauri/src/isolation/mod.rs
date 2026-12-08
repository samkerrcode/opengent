//! Hardening of the app's webview so that isolated frames (sandboxed `<iframe>`s running
//! model-authored HTML) can't reach the network or leave their frame.
//!
//! CSP and the iframe sandbox don't cover everything: both engines can send WebRTC traffic
//! and engine preconnects (attacker-chosen DNS names, TCP connects) past every CSP directive,
//! and a frame can navigate itself away. So every app webview is built through [`build`]:
//!
//! - a navigation guard ([`navigation_allowed`]) on every frame;
//! - macOS: WebRTC, DNS prefetching and server preconnect off (WebKit SPIs);
//! - Windows: a dead-end proxy for the whole WebView2 environment, the `RTC*` globals
//!   deleted in every frame, external URI schemes cancelled, and subframe navigations hooked
//!   directly (wry only sees top-level ones).
//!
//! The hardening applies to the whole webview, not only the frames. A future feature that
//! needs the webview itself on the network or WebRTC needs a separate webview environment.
//!
//! Whether all of it is in place is decided once at startup ([`IsolationStatus`]). Anything
//! unconfirmed makes isolation unavailable, and model-authored HTML must not run then. A
//! later failure revokes it ([`Isolation::revoke`]), and every frame's grant goes with it
//! ([`Isolation::on_frames_reset`]).
//!
//! The web content process can die (on macOS a frame shares it with the app page). The app
//! page is then reloaded; it keeps no state across a reload, so nothing a frame was running
//! starts again. A page that keeps crashing is reloaded at most [`MAX_CRASH_RELOADS`] times
//! within [`CRASH_WINDOW`], so a renderer that crashes on load doesn't reload forever.
//!
//! On macOS a busy frame never ends that process: a canvas stuck in a loop blocks the app
//! page's main thread for good. While a canvas runs, [`watch_for_hangs`] pings the page and
//! ends its process when it stops answering, which hands over to the same crash path.

mod guard;
#[cfg(target_os = "macos")]
mod macos;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod watchdog;
#[cfg(windows)]
mod webview2;
#[cfg_attr(not(windows), allow(dead_code))]
mod webview2_args;
#[cfg(feature = "isolation-harness")]
pub(crate) use webview2_args::DEAD_END_PROXY;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::Serialize;
use tauri::webview::{WebviewWindow, WebviewWindowBuilder};
use tauri::{AppHandle, Url, Wry};
use tokio::sync::watch;
use ts_rs::TS;

#[cfg(test)]
pub use guard::artifact_frame_source;
pub use guard::{app_origin, artifact_origin, navigation_allowed, FrameKind, ARTIFACT_SCHEME};

/// How long `status` waits for the startup check before reporting it unfinished.
const STATUS_WAIT: Duration = Duration::from_secs(10);

/// Crash reloads allowed within [`CRASH_WINDOW`]; past that the page stays down.
const MAX_CRASH_RELOADS: usize = 3;
const CRASH_WINDOW: Duration = Duration::from_secs(60);

/// Whether isolated frames can run on this machine, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, TS)]
#[ts(export)]
pub struct IsolationStatus {
    /// Every hardening step was applied and confirmed.
    pub enforced: bool,
    /// Why isolation is unavailable; `None` when enforced.
    pub reason: Option<String>,
}

impl IsolationStatus {
    fn from_result(result: Result<(), String>) -> Self {
        match result {
            Ok(()) => Self {
                enforced: true,
                reason: None,
            },
            Err(reason) => Self {
                enforced: false,
                reason: Some(reason),
            },
        }
    }
}

/// Called when every isolated frame is gone or must go (see [`Isolation::on_frames_reset`]).
type ResetHook = Box<dyn Fn() + Send + Sync>;

/// Managed state holding the startup check's outcome. Some checks finish only once the
/// webview exists (on the event loop), so the status is published, not computed up front.
#[derive(Clone)]
pub struct Isolation {
    status: Arc<watch::Sender<Option<IsolationStatus>>>,
    on_reset: Arc<Mutex<Vec<ResetHook>>>,
}

impl Default for Isolation {
    fn default() -> Self {
        Self {
            status: Arc::new(watch::channel(None).0),
            on_reset: Arc::default(),
        }
    }
}

impl Isolation {
    /// Records the startup check. Only the first result counts; a later failure goes
    /// through [`Isolation::revoke`].
    pub(crate) fn publish(&self, result: Result<(), String>) {
        let status = IsolationStatus::from_result(result);
        let published = self.status.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(status.clone());
            true
        });
        if published {
            log(&status);
        }
    }

    /// Makes isolation unavailable from now on, whatever the startup check said, and drops
    /// every frame's grant: frames already running can no longer load anything.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn revoke(&self, reason: String) {
        let status = IsolationStatus::from_result(Err(reason));
        log(&status);
        // Published before the hooks run: a grant made concurrently (under the lock its hook
        // takes) either sees the new status and is refused, or exists when the hook drops it.
        self.status.send_replace(Some(status));
        self.reset_frames();
    }

    /// The current status, waiting for the startup check if it hasn't finished yet.
    pub async fn status(&self) -> IsolationStatus {
        self.status_within(STATUS_WAIT).await
    }

    /// The status right now, without waiting: `None` until the startup check has finished
    /// (callers must then refuse). For paths that can't wait, such as scheme requests.
    pub fn current(&self) -> Option<IsolationStatus> {
        self.status.borrow().clone()
    }

    /// Whether isolated frames may run right now; `false` while the check is unfinished.
    pub fn enforced(&self) -> bool {
        self.current().is_some_and(|s| s.enforced)
    }

    /// Registers `hook` to run whenever every isolated frame is gone or must go: isolation
    /// was revoked, or the app page's web content process ended (taking its frames along).
    pub fn on_frames_reset(&self, hook: impl Fn() + Send + Sync + 'static) {
        self.hooks().push(Box::new(hook));
    }

    /// Runs the [`Isolation::on_frames_reset`] hooks.
    pub fn reset_frames(&self) {
        for hook in self.hooks().iter() {
            hook();
        }
    }

    fn hooks(&self) -> std::sync::MutexGuard<'_, Vec<ResetHook>> {
        self.on_reset
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    async fn status_within(&self, wait: Duration) -> IsolationStatus {
        let mut rx = self.status.subscribe();
        let ready = tokio::time::timeout(wait, rx.wait_for(Option::is_some)).await;
        match ready {
            Ok(Ok(status)) => status.clone().expect("waited for Some"),
            _ => IsolationStatus::from_result(Err(
                "the isolation check did not finish at startup".into()
            )),
        }
    }
}

fn log(status: &IsolationStatus) {
    match &status.reason {
        None => tracing::info!("webview isolation enforced"),
        Some(reason) => tracing::warn!(%reason, "webview isolation unavailable"),
    }
}

/// Builds a webview window with the hardening applied. Every app webview must be built
/// here: on Windows all webviews share one WebView2 environment, which requires identical
/// browser arguments.
pub fn build(
    app: &AppHandle,
    builder: WebviewWindowBuilder<'_, Wry, AppHandle>,
    isolation: &Isolation,
) -> tauri::Result<WebviewWindow> {
    let dev_url = dev_url(app);
    let guard_dev_url = dev_url.clone();
    let builder = builder.on_navigation(move |url| {
        let allowed = navigation_allowed(url, guard_dev_url.as_ref(), WRY_HOOK_FRAMES);
        if !allowed {
            log_blocked(url);
        }
        allowed
    });
    platform::build(builder, dev_url, isolation)
}

/// The frames wry's navigation hook sees. On Windows it hooks only the top-level
/// `NavigationStarting` (subframes are hooked in `webview2`); elsewhere it sees every frame
/// and isn't told which one navigates.
#[cfg(windows)]
const WRY_HOOK_FRAMES: FrameKind = FrameKind::Top;
#[cfg(not(windows))]
const WRY_HOOK_FRAMES: FrameKind = FrameKind::Any;

/// The dev server URL in dev builds; `None` in production.
pub fn dev_url(app: &AppHandle) -> Option<Url> {
    tauri::is_dev()
        .then(|| app.config().build.dev_url.clone())
        .flatten()
}

/// Logs a cancelled navigation by scheme and host only: the rest of the URL is
/// frame-controlled and may carry data meant to be exfiltrated.
fn log_blocked(url: &Url) {
    tracing::warn!(
        scheme = url.scheme(),
        host = url.host_str().unwrap_or(""),
        "blocked a webview navigation"
    );
}

/// Recent crash reloads, to stop a page that crashes on load from reloading forever.
struct CrashReloads {
    recent: VecDeque<Instant>,
}

impl CrashReloads {
    const fn new() -> Self {
        Self {
            recent: VecDeque::new(),
        }
    }

    /// Whether the page may be reloaded after a crash at `now`; records the reload if so.
    fn allow(&mut self, now: Instant) -> bool {
        while self
            .recent
            .front()
            .is_some_and(|at| now.duration_since(*at) >= CRASH_WINDOW)
        {
            self.recent.pop_front();
        }
        if self.recent.len() >= MAX_CRASH_RELOADS {
            return false;
        }
        self.recent.push_back(now);
        true
    }
}

/// One budget for the process: the app has a single webview, and every crash path reloads
/// that page.
static CRASH_RELOADS: Mutex<CrashReloads> = Mutex::new(CrashReloads::new());

/// Whether the app page should be reloaded after its web content process ended. Logs the
/// decision; past the budget the page stays blank until the app is restarted.
#[cfg_attr(not(any(target_os = "macos", windows)), allow(dead_code))]
fn reload_after_crash() -> bool {
    let allowed = CRASH_RELOADS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .allow(Instant::now());
    if allowed {
        tracing::warn!("web content process ended; reloading the app page");
    } else {
        tracing::error!(
            "web content process keeps ending; not reloading the app page again, restart the app"
        );
    }
    allowed
}

/// Called when the web content process ended. Reloads the app page; every canvas is gone
/// with the old page (so are their grants), and the reloaded page starts none on its own.
#[cfg(target_os = "macos")]
pub fn on_content_process_terminated(webview: &tauri::Webview) {
    use tauri::Manager;
    if let Some(isolation) = webview.try_state::<Isolation>() {
        isolation.reset_frames();
    }
    if !reload_after_crash() {
        return;
    }
    if let Err(err) = webview.reload() {
        tracing::error!(label = webview.label(), error = %err, "could not reload the app page");
    }
}

/// Watches the app page for a hang while `active` says a canvas runs, and ends its web
/// content process when it stops answering (see `watchdog`); the crash path then reloads it
/// with every canvas stopped. Needs WebKit's `_killWebContentProcess`; without it the app
/// and its canvases work as before, and only this recovery is missing (logged).
#[cfg(target_os = "macos")]
pub fn watch_for_hangs(window: &WebviewWindow, active: impl Fn() -> bool + Send + 'static) {
    use watchdog::{Action, Liveness, HANG_AFTER, TICK};

    let window = window.clone();
    let spawned = std::thread::Builder::new()
        .name("app-page-watchdog".into())
        .spawn(move || {
            let (tx, rx) = std::sync::mpsc::channel();
            let asked = window.with_webview(move |webview| {
                // SAFETY: wry hands out its live WKWebView, on the main thread.
                let _ = tx.send(unsafe { macos::can_kill(webview.inner()) });
            });
            if asked.is_err() || rx.recv() != Ok(true) {
                tracing::warn!(
                    "this WebKit can't end its web content process: a canvas that hangs the \
                     app page can't be stopped (quit the app to recover)"
                );
                return;
            }
            let liveness = Arc::new(Mutex::new(Liveness::default()));
            loop {
                std::thread::sleep(TICK);
                let action = liveness_lock(&liveness).tick(Instant::now(), active());
                let delivered = match action {
                    Action::Wait => Ok(()),
                    Action::Ping(seq) => {
                        let liveness = liveness.clone();
                        window.with_webview(move |webview| {
                            let answered = liveness.clone();
                            // SAFETY: wry's live WKWebView, on the main thread.
                            let sent = unsafe {
                                macos::ping(webview.inner(), move || {
                                    liveness_lock(&answered).answered(seq, Instant::now());
                                })
                            };
                            // The answer can only arrive after this returns (main thread).
                            let mut liveness = liveness_lock(&liveness);
                            if sent {
                                liveness.sent(seq, Instant::now());
                            } else {
                                liveness.not_sent(seq);
                            }
                        })
                    }
                    Action::Kill => {
                        tracing::warn!(
                            secs = HANG_AFTER.as_secs(),
                            "the app page stopped answering while a canvas ran; ending its web \
                             content process"
                        );
                        let (tx, rx) = std::sync::mpsc::channel();
                        let delivered = window.with_webview(move |webview| {
                            // SAFETY: wry's live WKWebView, on the main thread.
                            let _ = tx.send(unsafe { macos::kill(webview.inner()) });
                        });
                        if delivered.is_ok() {
                            report_kill(rx.recv().ok().flatten());
                        }
                        delivered
                    }
                };
                if delivered.is_err() {
                    // The window is gone (the app is quitting).
                    return;
                }
            }
        });
    if let Err(err) = spawned {
        tracing::error!(error = %err, "could not start the app page watchdog");
    }
}

/// Logs whether the watchdog's kill ended the process. Until it does, the page stays hung,
/// and the watchdog tries again after another `HANG_AFTER`.
#[cfg(target_os = "macos")]
fn report_kill(killed: Option<macos::Killed>) {
    match killed {
        Some(macos::Killed::Signal(pid)) => {
            std::thread::sleep(Duration::from_secs(1));
            if macos::alive(pid) {
                tracing::error!(
                    pid,
                    "the web content process is still running after SIGKILL"
                );
            } else {
                tracing::info!(pid, "ended the web content process");
            }
        }
        Some(macos::Killed::Spi) => {
            tracing::info!("asked WebKit to end the web content process (no pid to signal)");
        }
        None => tracing::error!("could not end the web content process"),
    }
}

#[cfg(target_os = "macos")]
fn liveness_lock(
    liveness: &Mutex<watchdog::Liveness>,
) -> std::sync::MutexGuard<'_, watchdog::Liveness> {
    liveness
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Elsewhere a hang is not detected: on Windows a frame may run in its own renderer process
/// (the isolation harness records whether it does).
#[cfg(not(target_os = "macos"))]
pub fn watch_for_hangs(_window: &WebviewWindow, _active: impl Fn() -> bool + Send + 'static) {}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;

    pub fn build(
        builder: WebviewWindowBuilder<'_, Wry, AppHandle>,
        _dev_url: Option<Url>,
        isolation: &Isolation,
    ) -> tauri::Result<WebviewWindow> {
        let mtm =
            objc2::MainThreadMarker::new().expect("webview windows are built on the main thread");
        let (configuration, prepared) = macos::configuration(mtm);
        let window = builder.with_webview_configuration(configuration).build()?;
        let isolation = isolation.clone();
        window.with_webview(move |webview| {
            // SAFETY: wry hands out its live WKWebView, on the main thread.
            let result =
                prepared.and_then(|store| unsafe { macos::verify(webview.inner(), store) });
            isolation.publish(result);
        })?;
        Ok(window)
    }
}

#[cfg(windows)]
mod platform {
    use super::*;

    pub fn build(
        builder: WebviewWindowBuilder<'_, Wry, AppHandle>,
        dev_url: Option<Url>,
        isolation: &Isolation,
    ) -> tauri::Result<WebviewWindow> {
        let args = webview2_args::browser_args(dev_url.as_ref());
        // Added before the first navigation, so the app's own first document gets it too;
        // wry waits for WebView2 to confirm it and fails the build if it can't be added.
        let window = builder
            .additional_browser_args(&args)
            .initialization_script_for_all_frames(webview2::REMOVE_WEBRTC)
            .build()?;
        let isolation = isolation.clone();
        window.with_webview(move |webview| {
            webview2::install(&webview.controller(), dev_url, &args, isolation);
        })?;
        Ok(window)
    }
}

#[cfg(not(any(target_os = "macos", windows)))]
mod platform {
    use super::*;

    pub fn build(
        builder: WebviewWindowBuilder<'_, Wry, AppHandle>,
        _dev_url: Option<Url>,
        isolation: &Isolation,
    ) -> tauri::Result<WebviewWindow> {
        isolation.publish(Err(
            "webview isolation is not implemented on this platform".into()
        ));
        builder.build()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block_on<F: std::future::Future>(future: F) -> F::Output {
        tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap()
            .block_on(future)
    }

    #[test]
    fn first_result_wins_and_revoke_overrides() {
        let isolation = Isolation::default();
        isolation.publish(Ok(()));
        isolation.publish(Err("late".into()));
        assert!(block_on(isolation.status()).enforced);

        isolation.revoke("a frame could not be guarded".into());
        let status = block_on(isolation.status());
        assert!(!status.enforced);
        assert_eq!(
            status.reason.as_deref(),
            Some("a frame could not be guarded")
        );
    }

    #[test]
    fn current_never_waits_and_is_unknown_until_published() {
        let isolation = Isolation::default();
        assert_eq!(isolation.current(), None);
        assert!(!isolation.enforced(), "unknown counts as unavailable");
        isolation.publish(Ok(()));
        assert!(isolation.current().unwrap().enforced);
        assert!(isolation.enforced());
        isolation.revoke("gone".into());
        assert_eq!(isolation.current().unwrap().reason.as_deref(), Some("gone"));
        assert!(!isolation.enforced());
    }

    #[test]
    fn revoke_runs_the_reset_hooks_after_publishing() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let isolation = Isolation::default();
        isolation.publish(Ok(()));
        let resets = Arc::new(AtomicUsize::new(0));
        let (seen, observer) = (resets.clone(), isolation.clone());
        isolation.on_frames_reset(move || {
            assert!(!observer.enforced(), "the hook sees the revoked status");
            seen.fetch_add(1, Ordering::SeqCst);
        });
        isolation.revoke("a frame could not be guarded".into());
        assert_eq!(resets.load(Ordering::SeqCst), 1);
        // A crash reload resets frames without touching the status.
        let isolation = Isolation::default();
        isolation.publish(Ok(()));
        let seen = resets.clone();
        isolation.on_frames_reset(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        isolation.reset_frames();
        assert_eq!(resets.load(Ordering::SeqCst), 2);
        assert!(isolation.enforced());
    }

    #[test]
    fn waits_for_a_result_published_later() {
        let isolation = Isolation::default();
        let publisher = isolation.clone();
        let status = block_on(async move {
            let mut waiter = std::pin::pin!(isolation.status());
            // Not ready yet: the first poll parks on the channel.
            assert!(futures_poll_once(waiter.as_mut()).await.is_none());
            publisher.publish(Err("missing SPI".into()));
            waiter.await
        });
        assert_eq!(status.reason.as_deref(), Some("missing SPI"));
    }

    #[test]
    fn crash_reloads_stop_after_the_budget_and_resume_after_the_window() {
        let mut reloads = CrashReloads::new();
        let start = Instant::now();
        let at = |secs: u64| start + Duration::from_secs(secs);
        assert!(reloads.allow(at(0)));
        assert!(reloads.allow(at(1)));
        assert!(reloads.allow(at(2)));
        assert!(!reloads.allow(at(3)), "a fourth crash within the window");
        assert!(!reloads.allow(at(59)));
        // Each reload leaves the window 60 s after it happened, freeing one slot.
        assert!(reloads.allow(at(60)));
        assert!(!reloads.allow(at(60)));
        assert!(reloads.allow(at(61)));
        assert!(!reloads.allow(at(61)));
        // Long after, the full budget is back.
        assert!(reloads.allow(at(1000)));
        assert!(reloads.allow(at(1001)));
        assert!(reloads.allow(at(1002)));
        assert!(!reloads.allow(at(1003)));
    }

    #[test]
    fn reports_an_unfinished_check() {
        let status = block_on(Isolation::default().status_within(Duration::from_millis(1)));
        assert!(!status.enforced);
        assert!(status.reason.unwrap().contains("did not finish"));
    }

    async fn futures_poll_once<F: std::future::Future + Unpin>(mut f: F) -> Option<F::Output> {
        std::future::poll_fn(|cx| {
            std::task::Poll::Ready(match std::pin::Pin::new(&mut f).poll(cx) {
                std::task::Poll::Ready(v) => Some(v),
                std::task::Poll::Pending => None,
            })
        })
        .await
    }
}
