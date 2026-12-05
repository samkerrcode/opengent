//! The navigation guard: the one list of URLs any frame of an app webview may load.

use tauri::Url;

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

#[cfg(windows)]
const PLATFORM_FORM: SchemeForm = SchemeForm::Http;
#[cfg(not(windows))]
const PLATFORM_FORM: SchemeForm = SchemeForm::Custom;

/// The app's own schemes: the app origin and the artifact scheme.
const APP_SCHEMES: &[&str] = &["tauri", "artifact"];

/// Whether a frame (top-level or nested) may navigate to `url`. Allows only the app's own
/// origin, the artifact scheme (each in this platform's form only) and the empty documents
/// frames start with; everything else (remote hosts, `data:`, `blob:`, `file:`, `mailto:`,
/// other custom schemes) is cancelled.
///
/// `dev_url` is the dev server's URL (`build.devUrl`), passed only in dev builds.
///
/// Anything newly embedded in an app webview has to be added here.
pub fn navigation_allowed(url: &Url, dev_url: Option<&Url>) -> bool {
    allowed_for(PLATFORM_FORM, url, dev_url)
}

fn allowed_for(form: SchemeForm, url: &Url, dev_url: Option<&Url>) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    if dev_url.is_some_and(|dev| same_origin(url, dev)) {
        return true;
    }
    match url.scheme() {
        "about" => matches!(url.path(), "blank" | "srcdoc") && url.query().is_none(),
        scheme => is_app_scheme(form, scheme, url),
    }
}

/// Only on the default port and without a different host: those are the requests the
/// webview hands to Tauri; anything else would go to the network.
fn is_app_scheme(form: SchemeForm, scheme: &str, url: &Url) -> bool {
    if url.port().is_some() {
        return false;
    }
    let host = url.host_str();
    match form {
        SchemeForm::Custom => APP_SCHEMES.contains(&scheme) && host == Some("localhost"),
        SchemeForm::Http => {
            scheme == "http"
                && host
                    .and_then(|h| h.strip_suffix(".localhost"))
                    .is_some_and(|name| APP_SCHEMES.contains(&name))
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
    const DEV: Option<&str> = Some("http://localhost:1420");

    fn allowed(form: SchemeForm, url: &str, dev: Option<&str>) -> bool {
        let dev = dev.map(|d| Url::parse(d).unwrap());
        allowed_for(form, &Url::parse(url).unwrap(), dev.as_ref())
    }

    #[test]
    fn each_platform_uses_its_own_form() {
        #[cfg(windows)]
        assert_eq!(PLATFORM_FORM, SchemeForm::Http);
        #[cfg(not(windows))]
        assert_eq!(PLATFORM_FORM, SchemeForm::Custom);
        let url = |u: &str| Url::parse(u).unwrap();
        assert_eq!(
            navigation_allowed(&url("tauri://localhost/"), None),
            !cfg!(windows)
        );
        assert_eq!(
            navigation_allowed(&url("http://tauri.localhost/"), None),
            cfg!(windows)
        );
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
        for form in BOTH {
            for url in [
                "data:text/html,<script>alert(1)</script>",
                "blob:tauri://localhost/5d1c0a3e-3f8e-4a50-9f3a-0a8a7c1b2d4e",
                "blob:http://tauri.localhost/5d1c0a3e-3f8e-4a50-9f3a-0a8a7c1b2d4e",
                "file:///etc/passwd",
                "file://C:/Windows/win.ini",
                "javascript:alert(1)",
            ] {
                assert!(!allowed(form, url, DEV), "{form:?} {url}");
            }
        }
    }

    #[test]
    fn external_handlers_and_custom_schemes_are_rejected() {
        for form in BOTH {
            for url in [
                "mailto:someone@example.com",
                "tel:+15550100",
                "ms-settings:privacy",
                "vscode://file/etc/hosts",
                "ipc://localhost/plugin",
                "asset://localhost/etc/passwd",
                "x-apple.systempreferences:com.apple.preference.security",
            ] {
                assert!(!allowed(form, url, DEV), "{form:?} {url}");
            }
        }
    }

    #[test]
    fn remote_hosts_are_rejected() {
        for form in BOTH {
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
                assert!(!allowed(form, url, DEV), "{form:?} {url}");
            }
        }
    }

    #[test]
    fn app_hosts_on_other_ports_or_with_credentials_are_rejected() {
        for form in BOTH {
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
                assert!(!allowed(form, url, DEV), "{form:?} {url}");
            }
        }
    }
}
