//! WebKit hardening through SPIs present since macOS 12. Each selector is feature-detected
//! and every value read back; anything missing or not taking effect makes isolation
//! unavailable, while the window is still built so the app keeps working.
//!
//! The private SPIs rule out Mac App Store distribution (not a concern for the `.dmg`).
//!
//! Also the two calls the hang watchdog (`watchdog`) makes on the live webview: a ping
//! (`evaluateJavaScript:completionHandler:`) and ending the web content process. That sends
//! `SIGKILL` to the pid from `_webProcessIdentifier`, and falls back to WebKit's
//! `_killWebContentProcess`, which returns without ending the process on macOS 26 (#177).
//! Both SPIs are feature-detected.

use std::ffi::c_void;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObjectProtocol, Sel};
use objc2::{msg_send, sel, ClassType, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{NSError, NSString};
use objc2_web_kit::{WKPreferences, WKWebView, WKWebViewConfiguration, WKWebsiteDataStore};

/// Identifies the data store installed by [`configuration`], to find it again on the live
/// webview. An address only, never dereferenced (the store itself isn't `Send`).
#[derive(Debug, Clone, Copy)]
pub struct StoreId(usize);

impl StoreId {
    fn of(store: &WKWebsiteDataStore) -> Self {
        Self(std::ptr::from_ref(store) as usize)
    }
}

/// A webview configuration with the hardening applied, and whether all of it was.
pub fn configuration(
    mtm: MainThreadMarker,
) -> (Retained<WKWebViewConfiguration>, Result<StoreId, String>) {
    // SAFETY: plain allocation on the main thread.
    let configuration = unsafe { WKWebViewConfiguration::new(mtm) };
    // SAFETY: every selector sent below is checked with `respondsToSelector:` first.
    let result = unsafe { harden(&configuration, mtm) };
    (configuration, result)
}

unsafe fn harden(
    configuration: &WKWebViewConfiguration,
    mtm: MainThreadMarker,
) -> Result<StoreId, String> {
    let preferences = configuration.preferences();
    // WebRTC sends UDP (STUN) and TURN traffic past every CSP directive. Off for every frame
    // of the webview; `RTCPeerConnection` is then undefined everywhere.
    require(
        &preferences,
        &[
            sel!(_setPeerConnectionEnabled:),
            sel!(_peerConnectionEnabled),
        ],
    )?;
    let _: () = msg_send![&*preferences, _setPeerConnectionEnabled: Bool::NO];
    // Already off by default in WKWebView; set explicitly so a default change can't turn
    // it on.
    require(
        &preferences,
        &[
            sel!(_setDNSPrefetchingEnabled:),
            sel!(_dnsPrefetchingEnabled),
        ],
    )?;
    let _: () = msg_send![&*preferences, _setDNSPrefetchingEnabled: Bool::NO];
    check_preferences(&preferences)?;

    let store = data_store(mtm)?;
    configuration.setWebsiteDataStore(&store);
    Ok(StoreId::of(&store))
}

/// A persistent data store with server preconnect off. Preconnect (`<link rel=preconnect>`,
/// and a `target=_blank` click even when the popup is blocked) resolves attacker-chosen
/// names through DNS and opens TCP connections under any CSP.
///
/// Persistent on purpose: the app uses no web storage today, so moving off the default store
/// needs no migration, and a non-persistent store would silently wipe any web storage a
/// future feature uses on every launch. `init` makes a persistent configuration with
/// WebKit's default directories, the same ones the default store uses.
unsafe fn data_store(mtm: MainThreadMarker) -> Result<Retained<WKWebsiteDataStore>, String> {
    let class = AnyClass::get(c"_WKWebsiteDataStoreConfiguration")
        .filter(|_| !harness_missing("_WKWebsiteDataStoreConfiguration"))
        .ok_or("WebKit has no _WKWebsiteDataStoreConfiguration")?;
    for selector in [
        sel!(setAllowsServerPreconnect:),
        sel!(allowsServerPreconnect),
    ] {
        if !responds(class.responds_to(selector), selector) {
            return Err(missing(selector));
        }
    }
    let init = sel!(_initWithConfiguration:);
    if !responds(WKWebsiteDataStore::class().responds_to(init), init) {
        return Err(missing(init));
    }

    let store_configuration: Option<Retained<AnyObject>> = msg_send![class, new];
    let store_configuration =
        store_configuration.ok_or("could not create a WebKit data store configuration")?;
    // Off, except in the dev-only harness's `proxyConfigurations` experiment.
    let allow = harness_allows_preconnect();
    let _: () = msg_send![&*store_configuration, setAllowsServerPreconnect: Bool::new(allow)];
    let preconnect: Bool = msg_send![&*store_configuration, allowsServerPreconnect];
    if preconnect.as_bool() != allow {
        return Err("WebKit kept server preconnect on".into());
    }

    let store: Option<Retained<WKWebsiteDataStore>> = msg_send![
        WKWebsiteDataStore::alloc(mtm),
        _initWithConfiguration: &*store_configuration
    ];
    let store = store.ok_or("could not create the WebKit data store")?;
    if !store.isPersistent() {
        return Err("the WebKit data store is not persistent".into());
    }
    #[cfg(feature = "isolation-harness")]
    crate::harness::macos::configure_store(&store);
    Ok(store)
}

/// Confirms on the live webview that the hardened preferences and data store are the ones
/// in use (WebKit copies the configuration when the webview is created).
///
/// # Safety
/// `webview` must be wry's live `WKWebView`, and this must run on the main thread.
pub unsafe fn verify(webview: *mut c_void, store: StoreId) -> Result<(), String> {
    let webview = webview
        .cast::<WKWebView>()
        .as_ref()
        .ok_or("no WebKit webview")?;
    let configuration = webview.configuration();
    if StoreId::of(&configuration.websiteDataStore()).0 != store.0 {
        return Err("the webview is not using the hardened data store".into());
    }
    check_preferences(&configuration.preferences())
}

/// The SPI that asks WebKit to end a webview's web content process.
fn kill_selector() -> Sel {
    sel!(_killWebContentProcess)
}

/// The SPI that gives the pid of a webview's web content process.
fn pid_selector() -> Sel {
    sel!(_webProcessIdentifier)
}

/// Whether `webview` can end its web content process (the watchdog's recovery).
///
/// # Safety
/// `webview` must be wry's live `WKWebView`, and this must run on the main thread.
pub unsafe fn can_kill(webview: *mut c_void) -> bool {
    webview.cast::<WKWebView>().as_ref().is_some_and(|w| {
        responds(w.respondsToSelector(pid_selector()), pid_selector())
            || responds(w.respondsToSelector(kill_selector()), kill_selector())
    })
}

/// Evaluates a trivial script in the app page; `answered` runs (on the main thread) once the
/// page's main thread has run it, or WebKit gave up on it (an error still means the web
/// content process answered, or ended). Returns whether the ping was sent.
///
/// # Safety
/// `webview` must be wry's live `WKWebView`, and this must run on the main thread.
pub unsafe fn ping(webview: *mut c_void, answered: impl Fn() + 'static) -> bool {
    let Some(webview) = webview.cast::<WKWebView>().as_ref() else {
        return false;
    };
    let script = NSString::from_str("0");
    let done = RcBlock::new(move |_: *mut AnyObject, _: *mut NSError| answered());
    webview.evaluateJavaScript_completionHandler(&script, Some(&done));
    true
}

/// How [`kill`] went about ending the web content process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Killed {
    /// `SIGKILL` was sent to this pid.
    Signal(i32),
    /// WebKit was asked (`_killWebContentProcess`): there was no pid, or the signal failed.
    Spi,
}

/// Ends the web content process of `webview`, taking the app page and every frame with it.
/// WebKit then sees the process end, as on a crash, and reports it to the navigation delegate
/// (the crash path reloads the page). `None` if neither way is available.
///
/// A signal comes first. On macOS 26 `_killWebContentProcess` returns without ending the
/// process (#177), while a process the OS ends (the memory bomb) is recovered from.
///
/// # Safety
/// `webview` must be wry's live `WKWebView`, and this must run on the main thread.
pub unsafe fn kill(webview: *mut c_void) -> Option<Killed> {
    let webview = webview.cast::<WKWebView>().as_ref()?;
    if let Some(pid) = web_process_id(webview) {
        match signal(pid, SIGKILL) {
            Ok(()) => return Some(Killed::Signal(pid)),
            Err(err) => tracing::warn!(
                pid,
                error = %err,
                "could not signal the web content process; asking WebKit to end it"
            ),
        }
    }
    if responds(webview.respondsToSelector(kill_selector()), kill_selector()) {
        let _: () = msg_send![webview, _killWebContentProcess];
        return Some(Killed::Spi);
    }
    None
}

/// The pid of `webview`'s web content process, if WebKit gives one that can't be this app
/// or a system process.
unsafe fn web_process_id(webview: &WKWebView) -> Option<i32> {
    if !responds(webview.respondsToSelector(pid_selector()), pid_selector()) {
        return None;
    }
    let pid: i32 = msg_send![webview, _webProcessIdentifier];
    (pid > 1 && u32::try_from(pid).ok() != Some(std::process::id())).then_some(pid)
}

const SIGKILL: i32 = 9;
const EPERM: i32 = 1;

/// Whether process `pid` still exists (signal 0 checks without sending anything).
pub fn alive(pid: i32) -> bool {
    match signal(pid, 0) {
        Ok(()) => true,
        Err(err) => err.raw_os_error() == Some(EPERM),
    }
}

fn signal(pid: i32, sig: i32) -> std::io::Result<()> {
    extern "C" {
        #[link_name = "kill"]
        fn sys_kill(pid: i32, sig: std::ffi::c_int) -> std::ffi::c_int;
    }
    // SAFETY: kill(2) takes two integers and touches no memory of ours.
    if unsafe { sys_kill(pid, sig) } == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

unsafe fn check_preferences(preferences: &WKPreferences) -> Result<(), String> {
    let peer_connection: Bool = msg_send![preferences, _peerConnectionEnabled];
    if peer_connection.as_bool() {
        return Err("WebKit kept WebRTC on".into());
    }
    let dns_prefetching: Bool = msg_send![preferences, _dnsPrefetchingEnabled];
    if dns_prefetching.as_bool() {
        return Err("WebKit kept DNS prefetching on".into());
    }
    Ok(())
}

fn require(object: &WKPreferences, selectors: &[Sel]) -> Result<(), String> {
    match selectors
        .iter()
        .find(|selector| !responds(object.respondsToSelector(**selector), **selector))
    {
        Some(selector) => Err(missing(*selector)),
        None => Ok(()),
    }
}

/// `present`, unless the dev-only isolation harness pretends `selector` is missing (to prove
/// the startup check then leaves canvases source-only).
fn responds(present: bool, selector: Sel) -> bool {
    present && !harness_missing(&selector.name().to_string_lossy())
}

#[cfg(feature = "isolation-harness")]
fn harness_missing(name: &str) -> bool {
    crate::harness::pretend_missing(name)
}

#[cfg(not(feature = "isolation-harness"))]
fn harness_missing(_name: &str) -> bool {
    false
}

#[cfg(feature = "isolation-harness")]
fn harness_allows_preconnect() -> bool {
    crate::harness::macos::allows_preconnect()
}

#[cfg(not(feature = "isolation-harness"))]
const fn harness_allows_preconnect() -> bool {
    false
}

fn missing(selector: Sel) -> String {
    format!(
        "this WebKit version has no {}",
        selector.name().to_string_lossy()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sigkill_ends_a_process_and_alive_sees_it() {
        let mut child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = i32::try_from(child.id()).unwrap();
        assert!(alive(pid));
        signal(pid, SIGKILL).unwrap();
        let status = child.wait().unwrap();
        assert!(!status.success());
        assert!(!alive(pid), "a reaped process is gone");
    }

    #[test]
    fn this_process_is_alive_and_a_bad_pid_is_an_error() {
        assert!(alive(i32::try_from(std::process::id()).unwrap()));
        assert!(signal(-99_999, 0).is_err());
    }
}
