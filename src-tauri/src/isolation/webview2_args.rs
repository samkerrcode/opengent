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
/// Loopback, so nothing leaves the machine. Chromium does connect to it: its restricted-port
/// list applies to request URLs, not to the proxy (a fetch fails with
/// `ERR_PROXY_CONNECTION_FAILED`, a failed connect to the proxy). The dead end therefore
/// rests on nothing listening on 127.0.0.1:9 (discard, which nothing should serve). If
/// something local did accept, it would receive the proxy requests (`CONNECT host:port` and
/// plain-HTTP request lines) instead of the network, so it would see where frames tried to
/// go; nothing reaches the network unless it relays.
pub const DEAD_END_PROXY: &str = "http://127.0.0.1:9";

/// `<-loopback>` removes Chromium's implicit loopback bypass, so local services are behind
/// the dead end too.
const BYPASS_NONE: &str = "<-loopback>";

/// Switches that would change where requests go, as Chromium names them (lowercase, without
/// a prefix). Any of these on the browser process other than exactly the ones in
/// [`browser_args`] means the proxy can't be trusted.
const PROXY_SWITCHES: &[&str] = &[
    "proxy-server",
    "proxy-bypass-list",
    "proxy-pac-url",
    "no-proxy-server",
    "proxy-auto-detect",
    "winhttp-proxy-resolver",
];

/// Switch prefixes Chromium accepts on Windows, in the order it tries them; exactly one is
/// stripped.
const SWITCH_PREFIXES: &[&str] = &["--", "-", "/"];
/// Ends switch parsing: everything after it is a plain argument.
const SWITCH_TERMINATOR: &str = "--";
/// Windows only: the rest of the command line becomes one plain argument.
const SINGLE_ARGUMENT: &str = "single-argument";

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

/// Checks the browser process's command line: every switch from [`browser_args`] is in
/// effect, and no other proxy switch is (for example one merged in from
/// `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS`). WebView2 has no API to read the proxy back.
///
/// Switches are compared the way Chromium parses them on Windows ([`parse_switches`]), so
/// `-Proxy-Server=…` counts as `--proxy-server=…`.
pub fn verify_command_line(command_line: &str, expected: &str) -> Result<(), String> {
    let args = split_command_line(command_line);
    // The first argument is the program.
    let actual = parse_switches(args.iter().skip(1).map(String::as_str));
    let expected = parse_switches(expected.split_whitespace());
    for switch in &expected {
        if !actual.contains(switch) {
            return Err(format!(
                "the WebView2 browser process is missing the argument --{}",
                switch.0
            ));
        }
    }
    // With every other value of a proxy switch rejected, ours is also the last occurrence,
    // the one Chromium uses.
    for switch in &actual {
        if PROXY_SWITCHES.contains(&switch.0.as_str()) && !expected.contains(switch) {
            return Err(format!(
                "the WebView2 browser process has an unexpected proxy argument (--{})",
                switch.0
            ));
        }
    }
    Ok(())
}

/// The switches Chromium sees in `args` on Windows, in order, as (name, value): one prefix
/// (`--`, `-` or `/`) stripped, the name lowercased and ended by the first `=`, the value
/// kept as is. Parsing stops at a bare `--` and at `--single-argument`, after which Chromium
/// treats the rest as plain arguments.
fn parse_switches<'a>(args: impl IntoIterator<Item = &'a str>) -> Vec<(String, Option<&'a str>)> {
    let mut switches = Vec::new();
    for arg in args {
        if arg == SWITCH_TERMINATOR {
            break;
        }
        let Some(prefix) = SWITCH_PREFIXES.iter().find(|p| arg.starts_with(**p)) else {
            continue;
        };
        let body = &arg[prefix.len()..];
        if body.is_empty() {
            continue;
        }
        let (name, value) = match body.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (body, None),
        };
        let name = name.to_ascii_lowercase();
        if name == SINGLE_ARGUMENT {
            break;
        }
        switches.push((name, value));
    }
    switches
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
    fn rejects_proxy_switches_in_any_spelling_chromium_accepts() {
        let expected = browser_args(None);
        for extra in [
            " --Proxy-Server=http://203.0.113.5:3128",
            " -proxy-server=http://203.0.113.5:3128",
            " /proxy-server=http://203.0.113.5:3128",
            " -PROXY-BYPASS-LIST=*",
            " /Proxy-Pac-Url=http://203.0.113.5/proxy.pac",
            " -No-Proxy-Server",
            " --NO-PROXY-SERVER",
            " \"-Proxy-Auto-Detect\"",
        ] {
            let line = browser_command_line(extra);
            assert!(
                verify_command_line(&line, &expected).is_err(),
                "accepted {extra}"
            );
        }
    }

    #[test]
    fn the_last_occurrence_of_a_switch_counts() {
        let expected = browser_args(None);
        // Ours comes last and wins, but the override is still rejected as unexpected.
        let line = browser_command_line("").replace(
            " --proxy-server=http://127.0.0.1:9",
            " --proxy-server=http://203.0.113.5:3128 --proxy-server=http://127.0.0.1:9",
        );
        assert!(verify_command_line(&line, &expected).is_err());
        // A repeat of our own switch, in another spelling, is the same switch and value.
        let line = browser_command_line(" -Proxy-Server=http://127.0.0.1:9");
        assert_eq!(verify_command_line(&line, &expected), Ok(()));
    }

    #[test]
    fn rejects_our_switches_after_parsing_stops() {
        let expected = browser_args(None);
        for stop in ["--", "--single-argument", "-Single-Argument"] {
            let line = browser_command_line("")
                .replace(" --proxy-server=", &format!(" {stop} --proxy-server="));
            assert!(
                verify_command_line(&line, &expected).is_err(),
                "accepted switches after {stop}"
            );
        }
    }

    #[test]
    fn parses_switches_like_chromium_on_windows() {
        assert_eq!(
            parse_switches(["--A=b=c", "-x", "/Y", "---z", "-", "--", "plain", "--after"]),
            vec![
                ("a".to_string(), Some("b=c")),
                ("x".to_string(), None),
                ("y".to_string(), None),
                ("-z".to_string(), None),
            ]
        );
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
