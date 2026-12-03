//! The navigation guard: the one list of URLs any frame of an app webview may load.

use tauri::Url;

/// Whether a frame (top-level or nested) may navigate to `url`. Allows only the app's own
/// origin, the artifact scheme and the empty documents frames start with; everything else
/// (remote hosts, `data:`, `blob:`, `file:`, `mailto:`, other custom schemes) is cancelled.
///
/// `dev_url` is the dev server's URL (`build.devUrl`), passed only in dev builds.
///
/// Anything newly embedded in an app webview has to be added here.
pub fn navigation_allowed(url: &Url, dev_url: Option<&Url>) -> bool {
    if !url.username().is_empty() || url.password().is_some() {
        return false;
    }
    let host = url.host_str();
    match url.scheme() {
        // App origin and artifact scheme on macOS (`<scheme>://localhost/…`).
        "tauri" | "artifact" => host == Some("localhost") && url.port().is_none(),
        // App origin and artifact scheme on Windows, where custom schemes are served as
        // `http(s)://<scheme>.localhost`. Only on the default port: those are the requests the
        // webview hands to Tauri; any other port would go to the network.
        "http" | "https" => {
            (matches!(host, Some("tauri.localhost" | "artifact.localhost")) && url.port().is_none())
                || dev_url.is_some_and(|dev| same_origin(url, dev))
        }
        "about" => matches!(url.path(), "blank" | "srcdoc") && url.query().is_none(),
        _ => false,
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

    fn allowed(url: &str, dev: Option<&str>) -> bool {
        let dev = dev.map(|d| Url::parse(d).unwrap());
        navigation_allowed(&Url::parse(url).unwrap(), dev.as_ref())
    }

    const DEV: Option<&str> = Some("http://localhost:1420");

    #[test]
    fn app_origins_are_allowed() {
        for url in [
            "tauri://localhost",
            "tauri://localhost/index.html",
            "http://tauri.localhost/",
            "https://tauri.localhost/assets/app.js",
        ] {
            assert!(allowed(url, None), "{url}");
            assert!(allowed(url, DEV), "{url}");
        }
    }

    #[test]
    fn artifact_scheme_is_allowed_on_both_platforms() {
        for url in [
            "artifact://localhost/chat/artifact/token",
            "http://artifact.localhost/chat/artifact/token",
            "https://artifact.localhost/x",
        ] {
            assert!(allowed(url, None), "{url}");
        }
    }

    #[test]
    fn empty_frame_documents_are_allowed() {
        assert!(allowed("about:blank", None));
        assert!(allowed("about:srcdoc", None));
        assert!(allowed("about:blank#top", None));
        assert!(!allowed("about:blank?x=1", None));
        assert!(!allowed("about:config", None));
        assert!(!allowed("about:settings", None));
    }

    #[test]
    fn dev_server_is_allowed_only_in_dev() {
        assert!(allowed("http://localhost:1420/", DEV));
        assert!(allowed("http://localhost:1420/src/main.ts?t=1", DEV));
        assert!(!allowed("http://localhost:1420/", None));
        // Same host, another port or scheme, is a different origin.
        assert!(!allowed("http://localhost:1421/", DEV));
        assert!(!allowed("https://localhost:1420/", DEV));
        assert!(!allowed("http://localhost/", DEV));
        assert!(!allowed("http://127.0.0.1:1420/", DEV));
    }

    #[test]
    fn local_documents_are_rejected() {
        for url in [
            "data:text/html,<script>alert(1)</script>",
            "blob:tauri://localhost/5d1c0a3e-3f8e-4a50-9f3a-0a8a7c1b2d4e",
            "blob:http://tauri.localhost/5d1c0a3e-3f8e-4a50-9f3a-0a8a7c1b2d4e",
            "file:///etc/passwd",
            "file://C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            assert!(!allowed(url, DEV), "{url}");
        }
    }

    #[test]
    fn external_handlers_and_custom_schemes_are_rejected() {
        for url in [
            "mailto:someone@example.com",
            "tel:+15550100",
            "ms-settings:privacy",
            "vscode://file/etc/hosts",
            "ipc://localhost/plugin",
            "asset://localhost/etc/passwd",
            "x-apple.systempreferences:com.apple.preference.security",
        ] {
            assert!(!allowed(url, DEV), "{url}");
        }
    }

    #[test]
    fn remote_hosts_are_rejected() {
        for url in [
            "https://example.com/",
            "http://127.0.0.1:9999/p?secret=s3cr3t",
            "http://localhost/",
            "http://ipc.localhost/plugin",
            "http://tauri.localhost.example.com/",
            "http://evil.tauri.localhost/",
            "http://artifact.localhost.attacker.net/",
            "https://a.127.0.0.1.nip.io/",
            "ws://tauri.localhost/",
        ] {
            assert!(!allowed(url, DEV), "{url}");
        }
    }

    #[test]
    fn app_hosts_on_other_ports_or_with_credentials_are_rejected() {
        for url in [
            "http://tauri.localhost:8080/",
            "http://artifact.localhost:1420/",
            "tauri://localhost:1/",
            "artifact://evil/x",
            "tauri://example.com/",
            "http://user@tauri.localhost/",
            "http://user:pass@artifact.localhost/",
            "http://user@localhost:1420/",
        ] {
            assert!(!allowed(url, DEV), "{url}");
        }
    }
}
