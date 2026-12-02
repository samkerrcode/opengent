//! THROWAWAY spike for #54 (canvas isolation). Never merged.
//!
//! - `artifact` URI scheme serving hard-coded hostile probe pages by id.
//! - Navigation guard (inline plugin `on_navigation`) that logs every navigation the webview
//!   reports and, with `SPIKE_NAV_GUARD=enforce`, cancels anything outside the app origin and
//!   the artifact scheme.
//! - `spike_canary`: any invocation is recorded; the frame must never reach it.
//! - Report plumbing so a run is fully automated (`SPIKE_AUTORUN=1`, `SPIKE_REPORT=<file>`,
//!   `SPIKE_EXIT=1`, `SPIKE_LISTENER_LOG=<file>`).

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use serde::Serialize;
use tauri::http::{header, Request, Response, StatusCode};
use tauri::plugin::TauriPlugin;
use tauri::{Runtime, UriSchemeContext, UriSchemeResponder, Url};

/// The proposed canvas CSP from #54, with `frame-ancestors` limited to the app origin
/// (macOS custom-scheme form, Windows/Android http form, and the dev server).
pub const ARTIFACT_CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; \
style-src 'unsafe-inline'; img-src data: blob:; font-src data: blob:; connect-src 'none'; \
form-action 'none'; base-uri 'none'; \
frame-ancestors tauri://localhost http://tauri.localhost https://tauri.localhost http://localhost:1420";

const PROBE_HTML: &str = include_str!("spike_probe.html");
const NAV_HTML: &str = include_str!("spike_nav.html");
const LANDING_HTML: &str = "<!doctype html><meta charset=utf-8><body style=\"background:#ffd\">\
<b>artifact landing page</b><script>parent.postMessage({spike:true,child:true,name:'artifact-landing',type:'nav-doc',doc:'artifact-landing',href:location.href},'*')</script>";

#[derive(Clone, Serialize)]
pub struct LogEntry {
    t: u128,
    kind: &'static str,
    msg: String,
}

static LOG: Mutex<Vec<LogEntry>> = Mutex::new(Vec::new());

fn now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or_default()
}

fn log(kind: &'static str, msg: String) {
    eprintln!("[spike:{kind}] {msg}");
    LOG.lock().unwrap().push(LogEntry {
        t: now_ms(),
        kind,
        msg,
    });
}

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

fn guard_enforcing() -> bool {
    env("SPIKE_NAV_GUARD").as_deref() == Some("enforce")
}

// ---------------------------------------------------------------------------------------------
// artifact scheme

pub fn artifact_protocol<R: Runtime>(
    ctx: UriSchemeContext<'_, R>,
    request: Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    let h = |name: &str| {
        request
            .headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("-")
            .to_owned()
    };
    log(
        "scheme",
        format!(
            "{} {} webview={} origin={} referer={} dest={}",
            request.method(),
            request.uri(),
            ctx.webview_label(),
            h("Origin"),
            h("Referer"),
            h("Sec-Fetch-Dest"),
        ),
    );
    let path = request.uri().path().to_owned();
    // Serve by id only. `-nocsp` variants exist solely to measure the layers *behind* CSP.
    let (status, body, csp): (StatusCode, &str, Option<String>) = match path.as_str() {
        "/probe" => (StatusCode::OK, PROBE_HTML, Some(ARTIFACT_CSP.into())),
        "/probe-nocsp" => (StatusCode::OK, PROBE_HTML, None),
        "/probe-webrtc-csp" => (
            StatusCode::OK,
            PROBE_HTML,
            Some(format!("{ARTIFACT_CSP}; webrtc 'block'")),
        ),
        "/landing" => (StatusCode::OK, LANDING_HTML, Some(ARTIFACT_CSP.into())),
        "/fa-none" => (
            StatusCode::OK,
            LANDING_HTML,
            Some(ARTIFACT_CSP.replace(
                "frame-ancestors tauri://localhost http://tauri.localhost https://tauri.localhost http://localhost:1420",
                "frame-ancestors 'none'",
            )),
        ),
        p if p.starts_with("/nav/") => (StatusCode::OK, NAV_HTML, Some(ARTIFACT_CSP.into())),
        _ => (StatusCode::NOT_FOUND, "not found", Some(ARTIFACT_CSP.into())),
    };
    let mut builder = Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
        .header("X-Content-Type-Options", "nosniff")
        .header(header::CACHE_CONTROL, "no-store");
    if let Some(csp) = csp {
        builder = builder.header("Content-Security-Policy", csp);
    }
    responder.respond(builder.body(body.as_bytes().to_vec()).unwrap());
}

// ---------------------------------------------------------------------------------------------
// navigation guard

/// The only places any frame of the main webview may navigate to. URL-only: wry 0.57 hands
/// the policy callback the request URL but not the target frame.
pub fn navigation_allowed(url: &Url) -> bool {
    let host = url.host_str();
    match url.scheme() {
        // macOS/Linux custom-scheme form of the artifact scheme.
        "artifact" => true,
        // App origin (release): macOS `tauri://localhost`, Windows `http(s)://tauri.localhost`.
        "tauri" => host == Some("localhost"),
        "http" | "https" => {
            host == Some("tauri.localhost")
                || host == Some("artifact.localhost")
                || (tauri::is_dev() && host == Some("localhost") && url.port() == Some(1420))
        }
        // Initial/inert documents.
        "about" => matches!(url.as_str(), "about:blank" | "about:srcdoc"),
        _ => false,
    }
}

pub fn nav_guard<R: Runtime>() -> TauriPlugin<R> {
    tauri::plugin::Builder::new("spike-nav-guard")
        .on_navigation(|webview, url| {
            let allowed = navigation_allowed(url);
            let enforce = guard_enforcing();
            let decision = match (enforce, allowed) {
                (_, true) => "allow",
                (true, false) => "CANCEL",
                (false, false) => "allow(log-only; would cancel)",
            };
            let shown: String = url.as_str().chars().take(160).collect();
            log(
                "nav",
                format!("{decision} webview={} url={shown}", webview.label()),
            );
            allowed || !enforce
        })
        .build()
}

// ---------------------------------------------------------------------------------------------
// commands

#[tauri::command]
pub fn spike_canary(webview: tauri::Webview, source: Option<String>) -> &'static str {
    log(
        "CANARY",
        format!(
            "spike_canary INVOKED webview={} url={:?} source={source:?}",
            webview.label(),
            webview.url().map(|u| u.to_string())
        ),
    );
    "canary"
}

#[derive(Serialize)]
pub struct SpikeConfig {
    autorun: bool,
    guard: String,
    rtc: String,
    dev: bool,
    csp_main: Option<String>,
}

#[tauri::command]
pub fn spike_config<R: Runtime>(app: tauri::AppHandle<R>) -> SpikeConfig {
    let csp_main = app
        .config()
        .app
        .security
        .csp
        .as_ref()
        .map(|c| c.to_string());
    SpikeConfig {
        autorun: env("SPIKE_AUTORUN").is_some(),
        rtc: format!(
            "rtc={} proxy={}",
            env("SPIKE_RTC").unwrap_or_else(|| "default".into()),
            env("SPIKE_PROXY").unwrap_or_else(|| "off".into())
        ) + &format!(
            " store={}",
            env("SPIKE_STORE").unwrap_or_else(|| "default".into())
        ),
        guard: if guard_enforcing() { "enforce" } else { "log" }.into(),
        dev: tauri::is_dev(),
        csp_main,
    }
}

#[tauri::command]
pub fn spike_log() -> Vec<LogEntry> {
    LOG.lock().unwrap().clone()
}

/// Lines from the external TCP/UDP listener (JSON lines written by `listener.py`).
#[tauri::command]
pub fn spike_listener_hits() -> Vec<serde_json::Value> {
    let Some(path) = env("SPIKE_LISTENER_LOG") else {
        return Vec::new();
    };
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect()
}

#[tauri::command]
pub fn spike_report<R: Runtime>(app: tauri::AppHandle<R>, report: String) {
    if let Some(path) = env("SPIKE_REPORT") {
        if let Err(e) = std::fs::write(&path, &report) {
            log("report", format!("write {path} failed: {e}"));
        } else {
            log("report", format!("wrote {path}"));
        }
    }
    if env("SPIKE_EXIT").is_some() {
        let handle = app.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(500));
            handle.exit(0);
        });
    }
}

/// Mitigation experiment: WebKit SPI `-[WKPreferences _setPeerConnectionEnabled:]` on the
/// live main webview (`SPIKE_RTC=off`).
#[cfg(target_os = "macos")]
pub fn maybe_disable_webrtc<R: Runtime>(app: &tauri::App<R>) {
    use tauri::Manager;
    if env("SPIKE_RTC").as_deref() != Some("off") {
        return;
    }
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let _ = w.with_webview(|wv| unsafe {
        use objc2::msg_send;
        use objc2::runtime::{AnyObject, Bool};
        let wk = &*(wv.inner() as *mut AnyObject);
        let config: *mut AnyObject = msg_send![wk, configuration];
        let prefs: *mut AnyObject = msg_send![&*config, preferences];
        let _: () = msg_send![&*prefs, _setPeerConnectionEnabled: Bool::NO];
        let now: Bool = msg_send![&*prefs, _peerConnectionEnabled];
        log(
            "rtc",
            format!(
                "_setPeerConnectionEnabled:NO applied; reads back {}",
                now.as_bool()
            ),
        );
    });
}

/// Mitigation experiment: route the main webview's (default) data store through a dead-end
/// proxy so engine-initiated connections (link preconnect, popup-click preconnect) can't reach
/// arbitrary hosts or resolve attacker DNS names (`SPIKE_PROXY=on`). SPI:
/// `-[WKWebsiteDataStore _setProxyConfiguration:]` (CFNetwork proxy dictionary).
#[cfg(target_os = "macos")]
pub fn maybe_dead_end_proxy<R: Runtime>(app: &tauri::App<R>) {
    use tauri::Manager;
    if env("SPIKE_PROXY").as_deref() != Some("on") {
        return;
    }
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let dev = tauri::is_dev();
    let _ = w.with_webview(move |wv| unsafe {
        use objc2::runtime::{AnyClass, AnyObject};
        use objc2::{class, msg_send};
        let ns = |s: &str| -> *mut AnyObject {
            let c = std::ffi::CString::new(s).unwrap();
            msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()]
        };
        let num = |n: i64| -> *mut AnyObject { msg_send![class!(NSNumber), numberWithLongLong: n] };
        let dict: *mut AnyObject = msg_send![class!(NSMutableDictionary), dictionary];
        for (k, v) in [
            ("HTTPEnable", num(1)),
            ("HTTPProxy", ns("127.0.0.1")),
            ("HTTPPort", num(9997)),
            ("HTTPSEnable", num(1)),
            ("HTTPSProxy", ns("127.0.0.1")),
            ("HTTPSPort", num(9997)),
        ] {
            let _: () = msg_send![&*dict, setObject: &*v, forKey: &*ns(k)];
        }
        if dev {
            let arr: *mut AnyObject =
                msg_send![class!(NSArray), arrayWithObject: &*ns("localhost")];
            let _: () = msg_send![&*dict, setObject: &*arr, forKey: &*ns("ExceptionsList")];
        }
        let _ = AnyClass::get(c"NSObject");
        let wk = &*(wv.inner() as *mut AnyObject);
        let config: *mut AnyObject = msg_send![wk, configuration];
        let store: *mut AnyObject = msg_send![&*config, websiteDataStore];
        let _: () = msg_send![&*store, _setProxyConfiguration: &*dict];
        let back: *mut AnyObject = msg_send![&*store, _proxyConfiguration];
        log(
            "proxy",
            format!(
                "_setProxyConfiguration applied (dev exceptions={dev}); reads back non-nil={}",
                !back.is_null()
            ),
        );
    });
}

/// Mitigation experiment (`SPIKE_STORE=custom`, run with `--config '{"app":{"windows":[]}}'`):
/// build the main window in code with a WKWebViewConfiguration whose data store comes from
/// `_WKWebsiteDataStoreConfiguration` (macOS 12 SPI) with `allowsServerPreconnect = NO` and a
/// dead-end proxy, so the engine cannot open connections or resolve names on its own.
#[cfg(target_os = "macos")]
pub fn maybe_build_main_with_custom_store<R: Runtime>(app: &tauri::App<R>) -> tauri::Result<()> {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyObject, Bool};
    use objc2::{class, msg_send};
    use objc2_web_kit::WKWebViewConfiguration;
    use tauri::Manager;
    if app.get_webview_window("main").is_some() {
        return Ok(()); // config-created window (the shipped setup)
    }
    let mode = env("SPIKE_STORE").unwrap_or_default();
    if mode.is_empty() {
        // windows: [] build without SPIKE_STORE: plain default-store window.
        tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("index.html".into()))
            .title("spike (default store)")
            .inner_size(1280.0, 820.0)
            .visible(false)
            .build()?;
        log(
            "store",
            "main built in code with the default data store".into(),
        );
        return Ok(());
    }
    let proxy = mode.contains("proxy");
    let wk_config: Retained<WKWebViewConfiguration> = unsafe {
        let ns = |s: &str| -> *mut AnyObject {
            let c = std::ffi::CString::new(s).unwrap();
            msg_send![class!(NSString), stringWithUTF8String: c.as_ptr()]
        };
        let num = |n: i64| -> *mut AnyObject { msg_send![class!(NSNumber), numberWithLongLong: n] };
        let ds_cfg: *mut AnyObject = msg_send![class!(_WKWebsiteDataStoreConfiguration), alloc];
        let ds_cfg: *mut AnyObject = msg_send![ds_cfg, initNonPersistentConfiguration];
        let _: () = msg_send![&*ds_cfg, setAllowsServerPreconnect: Bool::NO];
        if proxy {
            let dict: *mut AnyObject = msg_send![class!(NSMutableDictionary), dictionary];
            for (k, v) in [
                ("HTTPEnable", num(1)),
                ("HTTPProxy", ns("127.0.0.1")),
                ("HTTPPort", num(9997)),
                ("HTTPSEnable", num(1)),
                ("HTTPSProxy", ns("127.0.0.1")),
                ("HTTPSPort", num(9997)),
            ] {
                let _: () = msg_send![&*dict, setObject: &*v, forKey: &*ns(k)];
            }
            if tauri::is_dev() {
                let arr: *mut AnyObject =
                    msg_send![class!(NSArray), arrayWithObject: &*ns("localhost")];
                let _: () = msg_send![&*dict, setObject: &*arr, forKey: &*ns("ExceptionsList")];
            }
            let _: () = msg_send![&*ds_cfg, setProxyConfiguration: &*dict];
        }
        let store: *mut AnyObject = msg_send![class!(WKWebsiteDataStore), alloc];
        let store: *mut AnyObject = msg_send![store, _initWithConfiguration: &*ds_cfg];
        let cfg: *mut AnyObject = msg_send![class!(WKWebViewConfiguration), new];
        let _: () = msg_send![&*cfg, setWebsiteDataStore: &*store];
        Retained::from_raw(cfg as *mut WKWebViewConfiguration).expect("config")
    };
    tauri::WebviewWindowBuilder::new(app, "main", tauri::WebviewUrl::App("index.html".into()))
        .title("spike (custom store)")
        .inner_size(1280.0, 820.0)
        .visible(false)
        .with_webview_configuration(wk_config)
        .build()?;
    log(
        "store",
        format!("main built with custom data store: allowsServerPreconnect=NO proxy={proxy}"),
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Windows: subframe navigation guard

/// wry 0.57 only hooks the top-level `NavigationStarting` on WebView2, so `on_navigation` never
/// sees iframe navigations. Hook them on the raw controller:
/// - `ICoreWebView2::FrameNavigationStarting` (direct child frames), logged as `[FrameNav]`;
/// - `FrameCreated` → `ICoreWebView2Frame2::NavigationStarting`, recursing into nested frames
///   via `ICoreWebView2Frame7::FrameCreated`, logged as `[Frame2Nav]`.
///
/// Both cancel with `SPIKE_NAV_GUARD=enforce`. `SPIKE_FRAME_HOOK=off|framenav|framecreated`
/// limits which one is installed (default: both).
#[cfg(windows)]
static INVOKE_KEY: std::sync::OnceLock<String> = std::sync::OnceLock::new();

#[cfg(windows)]
pub fn install_frame_nav_guard<R: Runtime>(app: &tauri::App<R>) {
    use tauri::Manager;
    use webview2_com::Microsoft::Web::WebView2::Win32::*;
    use webview2_com::*;
    use windows::core::{Interface, PWSTR};

    let _ = INVOKE_KEY.set(app.handle().invoke_key().to_owned());
    let mode = env("SPIKE_FRAME_HOOK").unwrap_or_else(|| "both".into());
    if mode == "off" {
        log("framehook", "subframe hooks off".into());
        return;
    }
    let Some(w) = app.get_webview_window("main") else {
        return;
    };

    fn decide(hook: &str, uri: &str) -> bool {
        let allowed = Url::parse(uri)
            .map(|u| navigation_allowed(&u))
            .unwrap_or(false);
        let enforce = guard_enforcing();
        let decision = match (enforce, allowed) {
            (_, true) => "allow",
            (true, false) => "CANCEL",
            (false, false) => "allow(log-only; would cancel)",
        };
        let shown: String = uri.chars().take(160).collect();
        log("nav", format!("{decision} [{hook}] url={shown}"));
        !allowed && enforce
    }

    unsafe fn hook_frame(frame: &ICoreWebView2Frame) -> windows::core::Result<()> {
        let mut token = 0i64;
        let f2: ICoreWebView2Frame2 = frame.cast()?;
        f2.add_NavigationStarting(
            &FrameNavigationStartingEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut uri = PWSTR::null();
                args.Uri(&mut uri)?;
                let uri = take_pwstr(uri);
                if decide("Frame2Nav", &uri) {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
        // Would a subframe's chrome.webview.postMessage land here (wry doesn't listen)?
        f2.add_WebMessageReceived(
            &FrameWebMessageReceivedEventHandler::create(Box::new(|_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut src = PWSTR::null();
                args.Source(&mut src)?;
                let src = take_pwstr(src);
                let mut msg = PWSTR::null();
                let _ = args.TryGetWebMessageAsString(&mut msg);
                let msg = take_pwstr(msg);
                let key = serde_json::from_str::<serde_json::Value>(&msg)
                    .ok()
                    .and_then(|v| {
                        v.get("__TAURI_INVOKE_KEY__")
                            .and_then(|k| k.as_str())
                            .map(str::to_owned)
                    });
                let key = match (key, INVOKE_KEY.get()) {
                    (Some(k), Some(real)) if &k == real => "REAL invoke key",
                    (Some(_), _) => "wrong invoke key",
                    (None, _) => "no invoke key",
                };
                let msg: String = msg.chars().take(70).collect();
                log(
                    "framemsg",
                    format!("frame WebMessageReceived ({key}) source={src} msg={msg}"),
                );
                Ok(())
            })),
            &mut token,
        )?;
        if let Ok(f7) = frame.cast::<ICoreWebView2Frame7>() {
            f7.add_FrameCreated(
                &FrameChildFrameCreatedEventHandler::create(Box::new(|_, args| {
                    let Some(args) = args else { return Ok(()) };
                    let child = args.Frame()?;
                    log("framehook", "nested frame created".into());
                    hook_frame(&child)
                })),
                &mut token,
            )?;
        } else {
            log(
                "framehook",
                "ICoreWebView2Frame7 unavailable (no nested FrameCreated)".into(),
            );
        }
        Ok(())
    }

    let mode2 = mode.clone();
    let _ = w.with_webview(move |wv| unsafe {
        let result = (|| -> windows::core::Result<()> {
            let core = wv.controller().CoreWebView2()?;
            let mut token = 0i64;
            if mode2 == "both" || mode2 == "framenav" {
                core.add_FrameNavigationStarting(
                    &NavigationStartingEventHandler::create(Box::new(|_, args| {
                        let Some(args) = args else { return Ok(()) };
                        let mut uri = PWSTR::null();
                        args.Uri(&mut uri)?;
                        let uri = take_pwstr(uri);
                        if decide("FrameNav", &uri) {
                            args.SetCancel(true)?;
                        }
                        Ok(())
                    })),
                    &mut token,
                )?;
            }
            if mode2 == "both" || mode2 == "framecreated" {
                let core4: ICoreWebView2_4 = core.cast()?;
                core4.add_FrameCreated(
                    &FrameCreatedEventHandler::create(Box::new(|_, args| {
                        let Some(args) = args else { return Ok(()) };
                        let frame = args.Frame()?;
                        log("framehook", "frame created".into());
                        hook_frame(&frame)
                    })),
                    &mut token,
                )?;
            }
            Ok(())
        })();
        log(
            "framehook",
            format!("install mode={mode2} result={result:?}"),
        );
    });
}

/// Logs the WebView2 runtime version and the browser arguments in effect.
#[cfg(windows)]
pub fn log_webview2_env<R: Runtime>(app: &tauri::App<R>) {
    use tauri::Manager;
    use webview2_com::take_pwstr;
    use windows::core::PWSTR;
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    let _ = w.with_webview(|wv| unsafe {
        let mut v = PWSTR::null();
        let ver = wv
            .environment()
            .BrowserVersionString(&mut v)
            .map(|_| take_pwstr(v));
        log(
            "env",
            format!(
                "webview2 runtime={ver:?} WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS={:?}",
                std::env::var("WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS").ok()
            ),
        );
    });
}

/// Mitigation experiment (`SPIKE_RTC=off`): WebView2 has no WebRTC switch that works (it
/// ignores `--force-webrtc-ip-handling-policy`), but `AddScriptToExecuteOnDocumentCreated`
/// runs in every frame, so delete the WebRTC constructors before any page script runs.
#[cfg(windows)]
pub fn maybe_disable_webrtc_windows<R: Runtime>(app: &tauri::App<R>) {
    use tauri::Manager;
    use webview2_com::*;
    use windows::core::HSTRING;
    if env("SPIKE_RTC").as_deref() != Some("off") {
        return;
    }
    let Some(w) = app.get_webview_window("main") else {
        return;
    };
    const JS: &str = r#"(() => {
  for (const k of Object.getOwnPropertyNames(window)) {
    if (/^(webkit)?RTC/.test(k)) { try { delete window[k]; } catch (_) {} }
  }
})();"#;
    let _ = w.with_webview(|wv| unsafe {
        let result = (|| -> windows::core::Result<()> {
            let core = wv.controller().CoreWebView2()?;
            AddScriptToExecuteOnDocumentCreatedCompletedHandler::wait_for_async_operation(
                Box::new(move |handler| {
                    core.AddScriptToExecuteOnDocumentCreated(&HSTRING::from(JS), &handler)
                        .map_err(Into::into)
                }),
                Box::new(|e, _| e),
            )
            .map_err(|e| windows::core::Error::new(windows::core::HRESULT(-1), format!("{e:?}")))
        })();
        log("rtc", format!("delete RTC* in every frame: {result:?}"));
    });
}
