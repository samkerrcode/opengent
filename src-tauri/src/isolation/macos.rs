//! WebKit hardening through SPIs present since macOS 12. Each selector is feature-detected
//! and every value read back; anything missing or not taking effect makes isolation
//! unavailable, while the window is still built so the app keeps working.
//!
//! The private SPIs rule out Mac App Store distribution (not a concern for the `.dmg`).

use std::ffi::c_void;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, NSObjectProtocol, Sel};
use objc2::{msg_send, sel, ClassType, MainThreadMarker, MainThreadOnly};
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
