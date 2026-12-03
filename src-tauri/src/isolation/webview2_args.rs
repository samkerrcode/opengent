//! WebView2 browser arguments, and the check that the running browser process got them.
//! Pure string handling, so it is tested on every platform; only Windows uses it.

use tauri::Url;

/// wry's default arguments, which `additionalBrowserArgs` replaces: no "mini menu" on text
/// selection, no PDF UI, no SmartScreen lookups.
const WRY_DEFAULTS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";

/// The dead-end proxy every WebView2 request goes to. The app needs no webview network: its
/// origins (`tauri.localhost`, `ipc.localhost`, `artifact.localhost`) are answered in-process
/// through `WebResourceRequested` and never reach a proxy. Everything else (preconnects,
/// navigations that start before the guard's cancel lands, WebRTC over TURN/TCP, WebView2's
/// own service traffic) fails here instead of reaching the network.
///
/// Loopback, so nothing leaves the machine, and port 9 (discard), which Chromium also refuses
/// as a restricted port. Nothing that relays traffic listens there; if something local did
/// accept, it would get only the proxy handshake and nothing would be forwarded.
pub const DEAD_END_PROXY: &str = "http://127.0.0.1:9";

/// `<-loopback>` removes Chromium's implicit loopback bypass, so local services are behind
/// the dead end too.
const BYPASS_NONE: &str = "<-loopback>";

/// Switches that would change where requests go. Any of these on the browser process other
/// than exactly the ones in [`browser_args`] means the proxy can't be trusted.
const PROXY_SWITCHES: &[&str] = &[
    "--proxy-server",
    "--proxy-bypass-list",
    "--proxy-pac-url",
    "--no-proxy-server",
    "--proxy-auto-detect",
    "--winhttp-proxy-resolver",
];

/// The `additionalBrowserArgs` for every webview in the app's WebView2 environment. All
/// webviews sharing a data folder must use identical arguments, or creation fails.
///
/// In dev, the Vite server (`dev_url`) is fetched over real HTTP, so it bypasses the proxy.
pub fn browser_args(dev_url: Option<&Url>) -> String {
    let mut bypass = String::from(BYPASS_NONE);
    if let Some(dev) = dev_url.and_then(host_port) {
        bypass.push(';');
        bypass.push_str(&dev);
    }
    format!("{WRY_DEFAULTS} --proxy-server={DEAD_END_PROXY} --proxy-bypass-list={bypass}")
}

fn host_port(url: &Url) -> Option<String> {
    Some(format!(
        "{}:{}",
        url.host_str()?,
        url.port_or_known_default()?
    ))
}

/// Checks the browser process's command line: every argument from [`browser_args`] is
/// present, and no other proxy switch is (for example one merged in from
/// `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`). WebView2 has no API to read the proxy back.
pub fn verify_command_line(command_line: &str, expected: &str) -> Result<(), String> {
    let actual = split_command_line(command_line);
    for arg in expected.split_whitespace() {
        if !actual.iter().any(|a| a == arg) {
            return Err(format!(
                "the WebView2 browser process is missing the argument {arg}"
            ));
        }
    }
    let expected: Vec<&str> = expected.split_whitespace().collect();
    for arg in &actual {
        let name = arg.split('=').next().unwrap_or(arg);
        if PROXY_SWITCHES.contains(&name) && !expected.contains(&arg.as_str()) {
            return Err(format!(
                "the WebView2 browser process has an unexpected proxy argument ({name})"
            ));
        }
    }
    Ok(())
}

/// Splits a Windows command line into arguments: whitespace separates, double quotes group,
/// and backslashes escape a quote only directly before it (the `CommandLineToArgvW` rules,
/// enough for Chromium's switches).
fn split_command_line(line: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let (mut in_quotes, mut started, mut backslashes) = (false, false, 0usize);
    for c in line.chars() {
        match c {
            '\\' => {
                backslashes += 1;
                started = true;
                continue;
            }
            '"' => {
                current.extend(std::iter::repeat_n('\\', backslashes / 2));
                if backslashes % 2 == 1 {
                    current.push('"');
                } else {
                    in_quotes = !in_quotes;
                }
                started = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                current.extend(std::iter::repeat_n('\\', backslashes));
                if started {
                    args.push(std::mem::take(&mut current));
                }
                started = false;
            }
            c => {
                current.extend(std::iter::repeat_n('\\', backslashes));
                current.push(c);
                started = true;
            }
        }
        backslashes = 0;
    }
    current.extend(std::iter::repeat_n('\\', backslashes));
    if started {
        args.push(current);
    }
    args
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dev() -> Url {
        Url::parse("http://localhost:1420").unwrap()
    }

    #[test]
    fn production_args_keep_wry_defaults_and_send_everything_to_the_dead_end() {
        assert_eq!(
            browser_args(None),
            "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection \
             --proxy-server=http://127.0.0.1:9 --proxy-bypass-list=<-loopback>"
        );
    }

    #[test]
    fn dev_args_bypass_only_the_dev_server() {
        assert!(
            browser_args(Some(&dev())).ends_with(" --proxy-bypass-list=<-loopback>;localhost:1420")
        );
    }

    /// Roughly what WebView2 puts on `msedgewebview2.exe`.
    fn browser_command_line(extra: &str) -> String {
        format!(
            r#""C:\Program Files (x86)\Microsoft\EdgeWebView\Application\158.0.4370.45\msedgewebview2.exe" --embedded-browser-webview=1 --webview-exe-name=opengent.exe --user-data-dir="C:\Users\me\AppData\Local\dev.opengent.desktop\EBWebView" --noerrdialogs {} --lang=en-US --mojo-named-platform-channel-pipe=1234.5678.9{extra}"#,
            browser_args(None)
        )
    }

    #[test]
    fn accepts_the_expected_command_line() {
        let expected = browser_args(None);
        assert_eq!(
            verify_command_line(&browser_command_line(""), &expected),
            Ok(())
        );
    }

    #[test]
    fn accepts_quoted_arguments() {
        let expected = browser_args(None);
        let line = browser_command_line("").replace(
            "--proxy-bypass-list=<-loopback>",
            "\"--proxy-bypass-list=<-loopback>\"",
        );
        assert_eq!(verify_command_line(&line, &expected), Ok(()));
    }

    #[test]
    fn rejects_a_missing_proxy() {
        let expected = browser_args(None);
        let line = browser_command_line("").replace(" --proxy-server=http://127.0.0.1:9", "");
        let err = verify_command_line(&line, &expected).unwrap_err();
        assert!(err.contains("--proxy-server"), "{err}");
    }

    #[test]
    fn rejects_a_missing_bypass_override() {
        let expected = browser_args(None);
        let line = browser_command_line("").replace(" --proxy-bypass-list=<-loopback>", "");
        assert!(verify_command_line(&line, &expected).is_err());
    }

    #[test]
    fn rejects_extra_proxy_switches() {
        let expected = browser_args(None);
        for extra in [
            " --proxy-server=http://203.0.113.5:3128",
            " --proxy-bypass-list=*",
            " --proxy-pac-url=http://203.0.113.5/proxy.pac",
            " --no-proxy-server",
            " --proxy-auto-detect",
            " --winhttp-proxy-resolver",
        ] {
            let line = browser_command_line(extra);
            assert!(
                verify_command_line(&line, &expected).is_err(),
                "accepted {extra}"
            );
        }
    }

    #[test]
    fn rejects_a_dev_bypass_in_production() {
        let expected = browser_args(None);
        let line = browser_command_line("").replace(
            "--proxy-bypass-list=<-loopback>",
            "--proxy-bypass-list=<-loopback>;localhost:1420",
        );
        assert!(verify_command_line(&line, &expected).is_err());
    }

    #[test]
    fn splits_like_windows() {
        assert_eq!(
            split_command_line(r#"a "b c" d\"e "f\\" g\\h  "" i"#),
            vec!["a", "b c", "d\"e", "f\\", "g\\\\h", "", "i"]
        );
    }
}
