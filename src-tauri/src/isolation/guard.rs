//! The navigation guard: the one list of URLs any frame of an app webview may load, and the
//! one table of how the app's schemes appear on this platform (for URLs and CSPs).

use tauri::Url;

/// The scheme isolated frames (canvases) are served from.
pub const ARTIFACT_SCHEME: &str = "artifact";
/// The scheme the app itself is served from.
const APP_SCHEME: &str = "tauri";

/// How the app's custom schemes appear in a webview. Each platform has exactly one form, and
/// the other platform's form is rejected: it would be a real network URL there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SchemeForm {
    /// `<scheme>://localhost/…` (WebKit on macOS, WebKitGTK).
    #[cfg_attr(windows, allow(dead_code))]
    Custom,
    /// `http://<scheme>.localhost/…` (WebView2 on Windows). Only `http`: wry registers the
    /// `https` filter only when `use_https_scheme` is on, which the app doesn't set, so
    /// `https://<scheme>.localhost` isn't answered by Tauri and would go to the network.
    #[cfg_attr(not(windows), allow(dead_code))]
    Http,
}

impl SchemeForm {
    /// The app's origin, as the webview reports it.
    const fn app_origin(self) -> &'static str {
        match self {
            Self::Custom => "tauri://localhost",
            Self::Http => "http://tauri.localhost",
        }
    }

    /// The origin artifact URLs start with.
    const fn artifact_origin(self) -> &'static str {
        match self {
            Self::Custom => "artifact://localhost",
            Self::Http => "http://artifact.localhost",
        }
    }

    /// The CSP source that matches artifact URLs and nothing else.
    #[cfg(test)]
    const fn artifact_source(self) -> &'static str {
        match self {
            Self::Custom => "artifact:",
            Self::Http => "http://artifact.localhost",
        }
    }
}

#[cfg(windows)]
const PLATFORM_FORM: SchemeForm = SchemeForm::Http;
#[cfg(not(windows))]
const PLATFORM_FORM: SchemeForm = SchemeForm::Custom;

/// This platform's app origin (`tauri://localhost` or `http://tauri.localhost`).
pub fn app_origin() -> &'static str {
    PLATFORM_FORM.app_origin()
}

/// This platform's artifact origin (`artifact://localhost` or `http://artifact.localhost`).
pub fn artifact_origin() -> &'static str {
    PLATFORM_FORM.artifact_origin()
}

/// This platform's CSP source for artifact frames: `artifact:` or `http://artifact.localhost`.
/// The main CSP's `frame-src` is set to it in `tauri.<platform>.conf.json` (static config),
/// and a test checks the compiled config against it.
#[cfg(test)]
pub fn artifact_frame_source() -> &'static str {
    PLATFORM_FORM.artifact_source()
}

/// Which frames a navigation hook covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    /// The window's top-level document: the app. It never loads an artifact (Tauri treats
    /// every registered scheme as a local IPC origin, so the top frame must never land there).
    #[cfg_attr(not(windows), allow(dead_code))]
    Top,
    /// A nested frame: an artifact or an empty document, never the app itself.
    #[cfg_attr(not(windows), allow(dead_code))]
    Sub,
    /// Any frame: the hook isn't told which one navigates (wry on macOS).
    #[cfg_attr(windows, allow(dead_code))]
    Any,
}

/// Whether a frame may navigate to `url`. Allows only the app's own origin (top frame), the
/// artifact scheme (nested frames), each in this platform's form only, and the empty
/// documents frames start with; everything else (remote hosts, `data:`, `blob:`, `file:`,
/// `mailto:`, other custom schemes) is cancelled.
///
/// `dev_url` is the dev server's URL (`build.devUrl`), passed only in dev builds; it counts
/// as the app's origin.
///
/// Anything newly embedded in an app webview has to be added here.
pub fn navigation_allowed(url: &Url, dev_url: Option<&Url>, frame: FrameKind) -> bool {
    allowed_for(PLATFORM_FORM, url, dev_url, frame)
}

fn allowed_for(form: SchemeForm, url: &Url, dev_url: Option<&Url>, frame: FrameKind) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let app = frame != FrameKind::Sub;
    let artifact = frame != FrameKind::Top;
    if app && dev_url.is_some_and(|dev| same_origin(url, dev)) {
        return true;
    }
    match url.scheme() {
        "about" => matches!(url.path(), "blank" | "srcdoc") && url.query().is_none(),
        _ => {
            (app && is_app_scheme(form, APP_SCHEME, url))
                || (artifact && is_app_scheme(form, ARTIFACT_SCHEME, url))
        }
    }
}

/// Whether `url` is the app's scheme `name` in `form`: only on the default port and without
/// a different host, since those are the requests the webview hands to Tauri; anything else
/// would go to the network.
fn is_app_scheme(form: SchemeForm, name: &str, url: &Url) -> bool {
    if url.port().is_some() {
        return false;
    }
    let host = url.host_str();
    match form {
        SchemeForm::Custom => url.scheme() == name && host == Some("localhost"),
        SchemeForm::Http => {
            url.scheme() == "http" && host.and_then(|h| h.strip_suffix(".localhost")) == Some(name)
        }
    }
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const BOTH: [SchemeForm; 2] = [SchemeForm::Custom, SchemeForm::Http];
    const KINDS: [FrameKind; 3] = [FrameKind::Top, FrameKind::Sub, FrameKind::Any];
    const DEV: Option<&str> = Some("http://localhost:1420");

    /// Allowed for any frame (the macOS hook).
    fn allowed(form: SchemeForm, url: &str, dev: Option<&str>) -> bool {
        allowed_in(form, url, dev, FrameKind::Any)
    }

    fn allowed_in(form: SchemeForm, url: &str, dev: Option<&str>, frame: FrameKind) -> bool {
        let dev = dev.map(|d| Url::parse(d).unwrap());
        allowed_for(form, &Url::parse(url).unwrap(), dev.as_ref(), frame)
    }

    #[test]
    fn each_platform_uses_its_own_form() {
        #[cfg(windows)]
        assert_eq!(PLATFORM_FORM, SchemeForm::Http);
        #[cfg(not(windows))]
        assert_eq!(PLATFORM_FORM, SchemeForm::Custom);
        let url = |u: &str| Url::parse(u).unwrap();
        assert_eq!(
            navigation_allowed(&url("tauri://localhost/"), None, FrameKind::Any),
            !cfg!(windows)
        );
        assert_eq!(
            navigation_allowed(&url("http://tauri.localhost/"), None, FrameKind::Any),
            cfg!(windows)
        );
        assert_eq!(app_origin(), PLATFORM_FORM.app_origin());
        assert_eq!(artifact_origin(), PLATFORM_FORM.artifact_origin());
        assert_eq!(artifact_frame_source(), PLATFORM_FORM.artifact_source());
    }

    #[test]
    fn origins_and_sources_match_what_the_guard_allows() {
        for form in BOTH {
            let app = format!("{}/index.html", form.app_origin());
            let artifact = format!("{}/chat/artifact/token", form.artifact_origin());
            assert!(allowed_in(form, &app, None, FrameKind::Top), "{app}");
            assert!(
                allowed_in(form, &artifact, None, FrameKind::Sub),
                "{artifact}"
            );
            // The CSP source covers the artifact origin and is narrower than any app URL.
            let source = form.artifact_source();
            assert!(artifact.starts_with(source), "{source} {artifact}");
            assert!(!app.starts_with(source), "{source} {app}");
        }
        // Each form is a network URL in the other's terms.
        let other = |form| match form {
            SchemeForm::Custom => SchemeForm::Http,
            SchemeForm::Http => SchemeForm::Custom,
        };
        for form in BOTH {
            let artifact = format!("{}/x", form.artifact_origin());
            assert!(!allowed(other(form), &artifact, None), "{artifact}");
            let app = format!("{}/", form.app_origin());
            assert!(!allowed(other(form), &app, None), "{app}");
        }
    }

    #[test]
    fn the_top_frame_never_loads_an_artifact_and_subframes_never_load_the_app() {
        for form in BOTH {
            let app = format!("{}/", form.app_origin());
            let artifact = format!("{}/chat/artifact/token", form.artifact_origin());
            assert!(allowed_in(form, &app, None, FrameKind::Top));
            assert!(!allowed_in(form, &artifact, None, FrameKind::Top));
            assert!(allowed_in(form, &artifact, None, FrameKind::Sub));
            assert!(!allowed_in(form, &app, None, FrameKind::Sub));
            // The dev server is the app's origin in dev builds: top frame only.
            assert!(allowed_in(
                form,
                "http://localhost:1420/",
                DEV,
                FrameKind::Top
            ));
            assert!(!allowed_in(
                form,
                "http://localhost:1420/",
                DEV,
                FrameKind::Sub
            ));
            // A hook that can't tell frames apart allows both.
            assert!(allowed_in(form, &app, None, FrameKind::Any));
            assert!(allowed_in(form, &artifact, None, FrameKind::Any));
            assert!(allowed_in(
                form,
                "http://localhost:1420/",
                DEV,
                FrameKind::Any
            ));
            // Every frame may hold an empty document.
            for kind in KINDS {
                assert!(allowed_in(form, "about:blank", DEV, kind), "{kind:?}");
                assert!(allowed_in(form, "about:srcdoc", DEV, kind), "{kind:?}");
            }
        }
    }

    #[test]
    fn custom_form_allows_only_custom_scheme_urls() {
        for url in [
            "tauri://localhost",
            "tauri://localhost/index.html",
            "artifact://localhost/chat/artifact/token",
        ] {
            assert!(allowed(SchemeForm::Custom, url, None), "{url}");
            assert!(allowed(SchemeForm::Custom, url, DEV), "{url}");
        }
        // On macOS these are real network URLs, with no proxy behind the guard.
        for url in [
            "http://tauri.localhost/",
            "https://tauri.localhost/assets/app.js",
            "http://artifact.localhost/chat/artifact/token",
            "https://artifact.localhost/x",
        ] {
            assert!(!allowed(SchemeForm::Custom, url, None), "{url}");
            assert!(!allowed(SchemeForm::Custom, url, DEV), "{url}");
        }
    }

    #[test]
    fn http_form_allows_only_plain_http_localhost_urls() {
        for url in [
            "http://tauri.localhost/",
            "http://tauri.localhost/assets/app.js",
            "http://artifact.localhost/chat/artifact/token",
        ] {
            assert!(allowed(SchemeForm::Http, url, None), "{url}");
            assert!(allowed(SchemeForm::Http, url, DEV), "{url}");
        }
        // Custom-scheme URLs aren't how WebView2 reaches Tauri, and `https` isn't served.
        for url in [
            "tauri://localhost",
            "artifact://localhost/chat/artifact/token",
            "https://tauri.localhost/",
            "https://artifact.localhost/x",
        ] {
            assert!(!allowed(SchemeForm::Http, url, None), "{url}");
            assert!(!allowed(SchemeForm::Http, url, DEV), "{url}");
        }
    }

    #[test]
    fn empty_frame_documents_are_allowed() {
        for form in BOTH {
            assert!(allowed(form, "about:blank", None));
            assert!(allowed(form, "about:srcdoc", None));
            assert!(allowed(form, "about:blank#top", None));
            assert!(!allowed(form, "about:blank?x=1", None));
            assert!(!allowed(form, "about:config", None));
            assert!(!allowed(form, "about:settings", None));
        }
    }

    #[test]
    fn dev_server_is_allowed_only_in_dev() {
        for form in BOTH {
            assert!(allowed(form, "http://localhost:1420/", DEV));
            assert!(allowed(form, "http://localhost:1420/src/main.ts?t=1", DEV));
            assert!(!allowed(form, "http://localhost:1420/", None));
            // Same host, another port or scheme, is a different origin.
            assert!(!allowed(form, "http://localhost:1421/", DEV));
            assert!(!allowed(form, "https://localhost:1420/", DEV));
            assert!(!allowed(form, "http://localhost/", DEV));
            assert!(!allowed(form, "http://127.0.0.1:1420/", DEV));
        }
    }

    #[test]
    fn local_documents_are_rejected() {
        for (form, kind) in BOTH.into_iter().flat_map(|f| KINDS.map(|k| (f, k))) {
            for url in [
                "data:text/html,<script>alert(1)</script>",
                "blob:tauri://localhost/5d1c0a3e-3f8e-4a50-9f3a-0a8a7c1b2d4e",
                "blob:http://tauri.localhost/5d1c0a3e-3f8e-4a50-9f3a-0a8a7c1b2d4e",
                "file:///etc/passwd",
                "file://C:/Windows/win.ini",
                "javascript:alert(1)",
            ] {
                assert!(!allowed_in(form, url, DEV, kind), "{form:?} {kind:?} {url}");
            }
        }
    }

    #[test]
    fn external_handlers_and_custom_schemes_are_rejected() {
        for (form, kind) in BOTH.into_iter().flat_map(|f| KINDS.map(|k| (f, k))) {
            for url in [
                "mailto:someone@example.com",
                "tel:+15550100",
                "ms-settings:privacy",
                "vscode://file/etc/hosts",
                "ipc://localhost/plugin",
                "asset://localhost/etc/passwd",
                "x-apple.systempreferences:com.apple.preference.security",
            ] {
                assert!(!allowed_in(form, url, DEV, kind), "{form:?} {kind:?} {url}");
            }
        }
    }

    #[test]
    fn remote_hosts_are_rejected() {
        for (form, kind) in BOTH.into_iter().flat_map(|f| KINDS.map(|k| (f, k))) {
            for url in [
                "https://example.com/",
                "http://127.0.0.1:9999/p?secret=s3cr3t",
                "http://localhost/",
                "http://ipc.localhost/plugin",
                "http://asset.localhost/etc/passwd",
                "http://tauri.localhost.example.com/",
                "http://evil.tauri.localhost/",
                "http://artifact.localhost.attacker.net/",
                "https://a.127.0.0.1.nip.io/",
                "ws://tauri.localhost/",
            ] {
                assert!(!allowed_in(form, url, DEV, kind), "{form:?} {kind:?} {url}");
            }
        }
    }

    #[test]
    fn app_hosts_on_other_ports_or_with_credentials_are_rejected() {
        for (form, kind) in BOTH.into_iter().flat_map(|f| KINDS.map(|k| (f, k))) {
            for url in [
                "http://tauri.localhost:8080/",
                "http://artifact.localhost:1420/",
                "tauri://localhost:1/",
                "artifact://evil/x",
                "tauri://example.com/",
                "http://user@tauri.localhost/",
                "http://user:pass@artifact.localhost/",
                "tauri://user@localhost/",
                "http://user@localhost:1420/",
            ] {
                assert!(!allowed_in(form, url, DEV, kind), "{form:?} {kind:?} {url}");
            }
        }
    }
}
