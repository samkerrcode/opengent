//! macOS parts of the harness: which WebKit SPIs and macOS 14+ APIs this system has, the web
//! content process id (for memory), and the `proxyConfigurations` experiment.
//!
//! `OPENGENT_HARNESS_MAC_PRECONNECT=allow` leaves server preconnect on (the isolation status
//! still reads enforced), so the experiment below can show whether the proxy alone catches
//! preconnects.
//!
//! `OPENGENT_HARNESS_MAC_PROXY` (macOS 14+, experiment only, never in a shipped build):
//! `deadend` points the app's data store at an HTTP CONNECT proxy on `127.0.0.1:9`, and
//! `listener` at `127.0.0.1:9997` (the listener's proxy port, which logs every request), to
//! see whether a public API can stand in for the server-preconnect SPI. Symbols are looked
//! up at run time: they don't exist on macOS 12/13 or in older SDKs.

use std::ffi::{c_char, c_void, CStr};

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObjectProtocol, Sel};
use objc2::{msg_send, sel, MainThreadMarker};
use objc2_web_kit::{WKWebView, WKWebsiteDataStore};
use serde_json::{json, Value};
use tauri::{AppHandle, Manager};

use super::{command_output, env, note};

/// macOS version, WebKit build, and whether each SPI or API the hardening (or a replacement)
/// would use exists.
pub fn facts() -> Value {
    let webkit = command_output(
        "/usr/bin/defaults",
        &[
            "read",
            "/System/Library/Frameworks/WebKit.framework/Resources/Info",
            "CFBundleVersion",
        ],
    );
    let instance =
        |class: &CStr, selector: Sel| AnyClass::get(class).is_some_and(|c| c.responds_to(selector));
    let class_method = |class: &CStr, selector: Sel| {
        AnyClass::get(class).is_some_and(|c| c.metaclass().responds_to(selector))
    };
    json!({
        "macos": command_output("/usr/bin/sw_vers", &["-productVersion"]),
        "build": command_output("/usr/bin/sw_vers", &["-buildVersion"]),
        "arch": std::env::consts::ARCH,
        "webkit": webkit,
        "spis": {
            "WKPreferences._setPeerConnectionEnabled:": instance(c"WKPreferences", sel!(_setPeerConnectionEnabled:)),
            "WKPreferences._peerConnectionEnabled": instance(c"WKPreferences", sel!(_peerConnectionEnabled)),
            "WKPreferences._setDNSPrefetchingEnabled:": instance(c"WKPreferences", sel!(_setDNSPrefetchingEnabled:)),
            "WKPreferences._dnsPrefetchingEnabled": instance(c"WKPreferences", sel!(_dnsPrefetchingEnabled)),
            "_WKWebsiteDataStoreConfiguration": AnyClass::get(c"_WKWebsiteDataStoreConfiguration").is_some(),
            "_WKWebsiteDataStoreConfiguration.setAllowsServerPreconnect:": instance(c"_WKWebsiteDataStoreConfiguration", sel!(setAllowsServerPreconnect:)),
            "WKWebsiteDataStore._initWithConfiguration:": instance(c"WKWebsiteDataStore", sel!(_initWithConfiguration:)),
            "WKWebView._webProcessIdentifier": instance(c"WKWebView", sel!(_webProcessIdentifier)),
        },
        "macos14": {
            "WKWebsiteDataStore.dataStoreForIdentifier:": class_method(c"WKWebsiteDataStore", sel!(dataStoreForIdentifier:)),
            "WKWebsiteDataStore.setProxyConfigurations:": instance(c"WKWebsiteDataStore", sel!(setProxyConfigurations:)),
            "nw_proxy_config_create_http_connect": network_symbol(c"nw_proxy_config_create_http_connect").is_some(),
        },
        "pretendMissing": env("OPENGENT_HARNESS_MISSING"),
        "proxyExperiment": env("OPENGENT_HARNESS_MAC_PROXY"),
        "preconnectAllowed": allows_preconnect(),
    })
}

/// `OPENGENT_HARNESS_MAC_PRECONNECT=allow`: leave server preconnect on.
pub fn allows_preconnect() -> bool {
    env("OPENGENT_HARNESS_MAC_PRECONNECT").as_deref() == Some("allow")
}

/// The pid of the web content process behind the main webview (`_webProcessIdentifier`).
pub async fn web_content_pid(app: &AppHandle) -> Option<u32> {
    let window = app.get_webview_window(crate::window::MAIN_LABEL)?;
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .with_webview(move |webview| {
            // SAFETY: wry's live WKWebView, on the main thread; the selector is checked first.
            let pid = unsafe {
                webview
                    .inner()
                    .cast::<WKWebView>()
                    .as_ref()
                    .filter(|w| w.respondsToSelector(sel!(_webProcessIdentifier)))
                    .map(|w| {
                        let pid: i32 = msg_send![w, _webProcessIdentifier];
                        pid
                    })
            };
            let _ = tx.send(pid);
        })
        .ok()?;
    rx.await
        .ok()
        .flatten()
        .and_then(|pid| u32::try_from(pid).ok())
}

/// The `proxyConfigurations` experiment, applied to the hardened store before the webview is
/// built. Records what happened in the harness log; never changes the isolation status.
pub fn configure_store(store: &WKWebsiteDataStore) {
    let Some(which) = env("OPENGENT_HARNESS_MAC_PROXY") else {
        return;
    };
    let port: &CStr = match which.as_str() {
        "deadend" => c"9",
        "listener" => c"9997",
        other => {
            note(
                "mac-proxy",
                format!("unknown OPENGENT_HARNESS_MAC_PROXY={other}"),
            );
            return;
        }
    };
    // SAFETY: symbols are looked up and checked before use; ObjC calls on the main thread
    // (the window is built there), selectors checked first.
    let result = unsafe { set_proxy(store, port) };
    note(
        "mac-proxy",
        match result {
            Ok(count) => format!("{which}: proxyConfigurations set ({count} entry)"),
            Err(e) => format!("{which}: not applied: {e}"),
        },
    );
}

type CreateHost = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut AnyObject;
type CreateHttpConnect = unsafe extern "C" fn(*mut AnyObject, *mut c_void) -> *mut AnyObject;

unsafe fn set_proxy(store: &WKWebsiteDataStore, port: &CStr) -> Result<usize, String> {
    let _ = MainThreadMarker::new().ok_or("not on the main thread")?;
    if !store.respondsToSelector(sel!(setProxyConfigurations:)) {
        return Err("WKWebsiteDataStore has no setProxyConfigurations: (macOS 14+)".into());
    }
    let create_host = network_symbol(c"nw_endpoint_create_host")
        .ok_or("Network.framework has no nw_endpoint_create_host")?;
    let create_proxy = network_symbol(c"nw_proxy_config_create_http_connect")
        .ok_or("Network.framework has no nw_proxy_config_create_http_connect (macOS 14+)")?;
    let create_host: CreateHost = std::mem::transmute(create_host);
    let create_proxy: CreateHttpConnect = std::mem::transmute(create_proxy);
    let endpoint = create_host(c"127.0.0.1".as_ptr(), port.as_ptr());
    if endpoint.is_null() {
        return Err("could not create the proxy endpoint".into());
    }
    let proxy = create_proxy(endpoint, std::ptr::null_mut());
    if proxy.is_null() {
        return Err("could not create the proxy configuration".into());
    }
    let array_class = AnyClass::get(c"NSArray").ok_or("no NSArray")?;
    let proxies: Option<Retained<AnyObject>> = msg_send![array_class, arrayWithObject: proxy];
    let proxies = proxies.ok_or("could not build the proxy list")?;
    let _: () = msg_send![store, setProxyConfigurations: &*proxies];
    let read: Option<Retained<AnyObject>> = msg_send![store, proxyConfigurations];
    let count: usize = match read {
        Some(list) => msg_send![&*list, count],
        None => 0,
    };
    if count == 0 {
        return Err("WebKit kept no proxy configuration".into());
    }
    Ok(count)
}

/// A Network.framework symbol, or `None` where this macOS doesn't have it.
fn network_symbol(name: &CStr) -> Option<*mut c_void> {
    extern "C" {
        fn dlopen(path: *const c_char, mode: i32) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    const RTLD_LAZY: i32 = 0x1;
    // SAFETY: plain libdl calls with NUL-terminated strings.
    unsafe {
        let handle = dlopen(
            c"/System/Library/Frameworks/Network.framework/Network".as_ptr(),
            RTLD_LAZY,
        );
        if handle.is_null() {
            return None;
        }
        let symbol = dlsym(handle, name.as_ptr());
        (!symbol.is_null()).then_some(symbol)
    }
}
