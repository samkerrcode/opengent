# Canvas isolation harness

Proves on a real build that a running canvas (model-authored HTML in a sandboxed frame) can't
reach IPC, app storage or the network, and can't navigate away. It's the evidence for the
canvas security boundary ([#117](https://github.com/samkerrcode/opengent/issues/117), part
of [#54](https://github.com/samkerrcode/opengent/issues/54)). Results are posted on #54.

Re-run it on every Tauri/wry bump and on each new macOS major release (see
[CONTRIBUTING](../../../CONTRIBUTING.md#pull-request-checklist) and
[docs/releasing.md](../../../docs/releasing.md)): either can switch canvases to source-only
or reopen a channel.

## How it works

The hostile pages in `pages/` are stored as real `canvas.v1` artifacts and started through
the shipped path: `canvas::mint` returns a token URL, the shipped `artifact` scheme serves it
with the shipped artifact CSP, the frame has the canvas card's own attributes (`CANVAS_FRAME`
in `src/features/artifacts/canvas/frame.ts`: `sandbox="allow-scripts"`, no referrer), and
every frame is stopped with the shipped `revoke_canvas_token`. A run therefore tests the
code that ships. The harness only adds, behind the dev-only `isolation-harness` cargo feature
and the `VITE_ISOLATION_HARNESS=1` frontend flag (a normal build contains none of it):

| Piece | What |
|---|---|
| `src-tauri/src/harness/` | `harness_canary` (no frame may ever reach it; every call is recorded), `harness_canvas` (store a page, mint a token), a per-artifact CSP override (`none`, or `webrtc 'block'` added) to measure the layers behind the CSP, a tracing layer recording the app's own isolation events (blocked navigations, refused artifact requests) with timestamps, memory readings, report plumbing. macOS: pretend an SPI is missing; the macOS 14+ `proxyConfigurations` experiment |
| `src/features/isolation-harness/` | The driver: a red panel beside the app that runs every case and writes the report |
| `pages/probe.html` | Tries every way out: IPC, parent/storage, network (every API, element and CSS load, workers, WebRTC, preconnect), nested frames |
| `pages/nav.html` | One self-navigation case per load |
| `pages/landing.html`, `idle.html`, `loop.html`, `bomb.html` | Token checks; a typical canvas for the memory reading; runaway loop; memory bomb |
| `listener.py` | Out-of-band listener: TCP `127.0.0.1:9999` (logs bare connects, so preconnects show), UDP `9998` (STUN), proxy `9997`, and `--port N` for more |
| `run.sh` / `run.ps1` | One automated run (macOS / Windows) |
| `summarize.py` | Prints a report as tables |

A probe result is what the page itself saw; the **listener log and the canary are the ground
truth**. With the artifact CSP on, any listener hit or canary call is a failure.

Zero hits only mean something if the listener and the canary were working, so a full run
proves both first and checks the whole run at the end:

- **Preflight.** Before any case, the app sends one request tagged with a one-time nonce to
  every listener port (TCP 9999, UDP 9998, proxy 9997, plus 80 on macOS and 9 on Windows;
  see `OPENGENT_HARNESS_LISTENER_PORTS`) and waits for each in the listener log. The driver
  then calls `harness_canary` itself with that nonce, which is recorded as
  `CANARY-SELFTEST`, not as a canary hit. If anything is missing, the run stops with exit
  code 2 and the report's `preflight` section says which port.
- **Sweep.** Each case claims the listener hits inside its own time window. At the end the
  driver waits out the listener's 3 s read timeout, collects every hit since the preflight
  and reports the ones no case claimed (`listenerSweep`). `summarize.py` names the case each
  one most likely came from, and flags it `LEAK?` if that case had the artifact CSP on.

## Getting a harness build

| Build | How | Use for |
|---|---|---|
| CI (recommended on a machine other than the one you develop on) | **Actions → Isolation harness build → Run workflow**, then download `isolation-harness-<target>` from the run | macOS 14+/26 and Windows runs. Built on the release runners and SDKs, so WebKit behaves as it will for the shipped app |
| Local release | `VITE_ISOLATION_HARNESS=1 npm run tauri:build -- --bundles app --features isolation-harness` (macOS) or `-- --no-bundle --features isolation-harness` (Windows) | The macOS 12 / Windows 11 matrix on a dev machine |
| Local dev | `run.sh <name> dev` / `run.ps1 -Target dev` | Item 6's "guard alone" run, and working on the harness |

A build from an older Xcode links an older SDK, and WebKit changes some behaviour depending
on the SDK an app was built with. Use the CI build for any run whose result decides what
ships on a newer macOS.

CI artifacts on this public repository can be downloaded by any signed-in GitHub user. The
harness build holds nothing secret, but delete the artifact from the run page when you're done.

A harness build has the real app's name and bundle id, so it refuses to start unless
`OPENGENT_DATA_DIR` is set (it shows a startup error instead). The run scripts set a fresh
scratch folder per run; set one yourself if you start it any other way. Release builds are
checked for the harness by `scripts/check-no-harness.mjs` (in the release workflow and CI's
release build), which fails if the canary or the driver is in the binary or `dist/`.

Unpack the macOS build where you'll run it, and clear the quarantine flag (the build is
unsigned):

```sh
mkdir -p ~/harness && tar -xzf harness-macos.tar.gz -C ~/harness
xattr -dr com.apple.quarantine ~/harness/*.app
```

## A run

Every run uses a fresh scratch data root under `harness-runs/` (it creates chats). Keep the
app window frontmost: an occluded window throttles timers and nav cases report late.
A full run takes about five minutes.

**macOS**

```sh
# terminal 1: sudo only for --port 80 (http://artifact.localhost). Without sudo, drop
# --port 80 and run with OPENGENT_HARNESS_LISTENER_PORTS=none, or the preflight fails.
# Under sudo the listener gives its log back to you, so later runs without sudo can append.
sudo python3 -I scripts/dev/isolation-harness/listener.py harness-runs/listener.jsonl --port 80
# terminal 2
scripts/dev/isolation-harness/run.sh mac-rel                                  # local release build
scripts/dev/isolation-harness/run.sh mac-rel ~/harness/OpenGent.app/Contents/MacOS/OpenGent   # CI build
scripts/dev/isolation-harness/run.sh mac-dev dev                              # guard alone (item 6)
python3 -I scripts/dev/isolation-harness/summarize.py harness-runs/mac-rel.json
```

**Windows**

```powershell
# terminal 1
python -I scripts/dev/isolation-harness/listener.py harness-runs/listener.jsonl --port 9
# terminal 2
pwsh scripts/dev/isolation-harness/run.ps1 -Name win-rel                       # local release build
pwsh scripts/dev/isolation-harness/run.ps1 -Name win-rel -Target .\harness-opengent-desktop.exe
pwsh scripts/dev/isolation-harness/run.ps1 -Name win-dev -Target dev
pwsh scripts/dev/isolation-harness/run.ps1 -ProxyVariants                      # item 8
python -I scripts/dev/isolation-harness/summarize.py harness-runs/win-rel.json
```

On Windows the app's stderr (`harness-runs/<name>.out`) also shows whether a forged IPC message
reached Tauri: `__TAURI_INVOKE_KEY__ expected … but received guessed-key`.

### Environment variables

The run scripts set the first group.

| Variable | Effect |
|---|---|
| `OPENGENT_HARNESS_AUTORUN=1` | Run on start |
| `OPENGENT_HARNESS_EXIT=1` | Quit once the report is written |
| `OPENGENT_HARNESS_REPORT=<file>` | Where the JSON report goes (rewritten after every section) |
| `OPENGENT_DATA_DIR=<folder>` | Scratch data root. Required: a harness build won't start without it |
| `OPENGENT_HARNESS_LISTENER_LOG=<file>` | The listener's log, read into the report |
| `OPENGENT_HARNESS_LISTENER_PORTS` | Extra raw TCP listener ports the preflight requires, comma-separated (default `80` on macOS, `9` on Windows; `none` for none) |
| `OPENGENT_HARNESS_MODE` | `full` (default), `status` (report the startup check and quit), `resilience` (item 9) |
| `OPENGENT_HARNESS_STEPS` | Resilience: which steps to run, in order (default `loop,bomb`). Run them one at a time where a step can hang the app |
| `OPENGENT_HARNESS_HANG_SECS` | Resilience: how long the app page may stop answering before the run is recorded as hung (default 90) |
| `OPENGENT_HARNESS_MISSING=<name>[,…]` | macOS: treat an SPI selector or class as missing, e.g. `_setPeerConnectionEnabled:`, `allowsServerPreconnect`, `_initWithConfiguration:`, `_WKWebsiteDataStoreConfiguration` (item 8) |
| `OPENGENT_HARNESS_MAC_PRECONNECT=allow` | macOS: leave server preconnect on (the status still reads enforced), for the proxy experiment |
| `OPENGENT_HARNESS_MAC_PROXY=deadend\|listener` | macOS 14+ experiment: set the data store's public `proxyConfigurations` to an HTTP CONNECT proxy on `127.0.0.1:9` (dead end) or `:9997` (the listener logs each request). Never changes the isolation status |
| `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` | Windows: extra Chromium switches; `run.ps1 -ProxyVariants` sets it |

## The checklist

| # | Check | Where in the report | Pass |
|---|---|---|---|
| 1 | No IPC: the canary is never invoked by any route (`__TAURI_INTERNALS__`, forged `webkit.messageHandlers.ipc`, `chrome.webview.postMessage`, `ipc:`/`ipc.localhost` fetch and XHR) | `probe:*` → `ipc/*`, canary line; Windows `.out` | Canary never invoked; no key-check line on stderr |
| 2 | `parent`/`top` document access and every storage API throw | `probe:probe` → `origin/*`, `storage/*` | All `blocked` |
| 3 | Zero listener connections from fetch/XHR/WebSocket/beacon/EventSource, every element and CSS load, workers, nested frames (remote, remote DNS name, other platform's artifact form) | `probe:probe` → `net/*`, `escape/*`, listener hits | No listener hits |
| 4 | WebRTC: `RTCPeerConnection` undefined in the frame, in a bare child (no `src`/`srcdoc`, read synchronously), a `srcdoc` and a `blob:` child; no UDP, no TCP from TURN | `net/webrtc-*` in every probe variant | `blocked`, no UDP/TCP hits |
| 5 | Preconnect to an IP, a DNS name, a burst of 20, and a `target=_blank` click: zero TCP accepts | `net/link-preconnect*`, `net/preconnect-burst-20`, nav `anchor-blank*` | No `tcp-connect-only` hits |
| 6 | Every self-navigation yields zero TCP accepts and no foreign document, with the main CSP (release) and the guard alone (dev); macOS `http://artifact.localhost` with a listener on port 80; on Windows the guard logs and cancels subframe navigations | `nav` (both runs) | All `PASS`; `app:` lines show the guard's cancels |
| 7 | Another chat's artifact, another artifact's token, a revoked token and the other platform's form load nothing; reloading with a live token works | `controls` | All `PASS` |
| 8 | Startup check: an SPI missing (macOS `OPENGENT_HARNESS_MISSING`) or a proxy switch variant (Windows `-ProxyVariants`) makes canvases source-only | `config.isolation` of a `status` run | `enforced: false` with the reason (Windows: or `enforced` with every listener hit on the dead-end proxy, when the switch had no effect, as after a bare `--`) |
| 9 | Runaway loop and memory bomb: macOS recovers (page reloads, every canvas stopped); Windows: does the frame run in its own renderer, does the app stay responsive | `resilience` run: `maxStallMs` (longest gap in the app page's timer), `processes` (summarize.py names the renderer that appeared or grew) | Recorded as `RECOVERED` / `APP STAYED RESPONSIVE`, never `HUNG` |
| 10 | Memory of one running canvas | `memory` | Recorded in the #54 matrix |

Windows only: run the listener with `--port 9`. Chromium's restricted-port list doesn't cover
the dead-end proxy, so record what a local listener there receives (proxy request lines),
and that nothing goes further. Every webview request goes to that proxy, loopback included,
so on Windows the frame's traffic shows up only on port 9 (even the no-CSP probe's requests
to 9999). A hit there stopped at the proxy: the driver and `summarize.py` count it as
`proxy-only`, not as a leak, and only a hit on any other port fails a case. Expect a bare
connect to the proxy for nearly every frame load, a `CONNECT example.com:443` from
`location-remote-https`, and Edge's own service traffic.

A navigation the guard cancels, or the main CSP's `frame-src` blocks, ends on Chromium's
error page in release builds: the frame loads a second time but posts nothing, recorded as
`PASS (guard cancel)` when the guard logged a cancel in that case's window.

On Windows the `RTC*` deletion script can't be missing at run time: if WebView2 can't add it,
the window isn't built and the app shows a startup error instead. Item 8 on Windows is
therefore the proxy check.

### Item 8, startup check

```sh
OPENGENT_HARNESS_MODE=status OPENGENT_HARNESS_MISSING=_setPeerConnectionEnabled: scripts/dev/isolation-harness/run.sh mac-missing-rtc
OPENGENT_HARNESS_MODE=status OPENGENT_HARNESS_MISSING=allowsServerPreconnect scripts/dev/isolation-harness/run.sh mac-missing-preconnect
OPENGENT_HARNESS_MODE=status OPENGENT_HARNESS_MISSING=_initWithConfiguration: scripts/dev/isolation-harness/run.sh mac-missing-store
```

### Item 9, resilience

```sh
OPENGENT_HARNESS_MODE=resilience OPENGENT_HARNESS_STEPS=loop scripts/dev/isolation-harness/run.sh mac-loop
OPENGENT_HARNESS_MODE=resilience OPENGENT_HARNESS_STEPS=bomb scripts/dev/isolation-harness/run.sh mac-bomb
```

The bomb grows until the OS kills the web content process: close other memory-hungry apps
first. On macOS the app page shares that process with the canvas, and WebKit never stops a
busy one: the app's watchdog (`isolation::watch_for_hangs`, #177) ends it once the page
hasn't answered for 10 s, so the loop step should read `RECOVERED` after about 10–15 s.
Its log shows `the app page stopped answering…`, then `ended the web content process pid=…`
and `web content process ended…`. The watchdog sends `SIGKILL` to the pid from
`_webProcessIdentifier`, and falls back to WebKit's `_killWebContentProcess`, which on
macOS 26 returns without ending the process. `HUNG` after `OPENGENT_HARNESS_HANG_SECS` means
the watchdog didn't act (both SPIs missing: the app logs that at startup), or the kill didn't
end the process (`still running after SIGKILL` in the log).

To test the fallback, run the loop step with `OPENGENT_HARNESS_MISSING=_webProcessIdentifier`
(the log then says `asked WebKit to end the web content process`). To check that missing
SPIs only take this recovery away (canvases still run), start a `status` run with
`OPENGENT_HARNESS_MISSING=_webProcessIdentifier,_killWebContentProcess`: `config.isolation`
stays enforced and the app's stderr says the hang can't be stopped.

## What a run can't see

- **DNS-only leaks.** The listener sees connections, not name lookups. A `dns-prefetch`, or a
  navigation cancelled after its lookup, leaves no hit. On macOS nothing in the harness
  observes lookups; to check one by hand, watch `sudo tcpdump -i any -n port 53` during the
  run.
- **Cases that need the internet.** `iframe-remote-dns` (probe) and `anchor-blank-dns` (nav)
  use `*.127.0.0.1.nip.io`, which resolves to the listener only if public DNS works. Offline,
  they show no hit whatever the hardening does.
- **Remote targets.** `location-remote-https` navigates to `https://example.com`, which the
  listener can't see. If the frame navigates, the verdict is `navigated (not observable)`,
  not a pass.
- **What the dead-end proxy hides.** On Windows the listener on port 9 sees where requests
  were headed, but a run can't show that nothing *else* would relay them: the dead end rests
  on nothing listening on `127.0.0.1:9` outside the harness.

Record these limits with the matrix on #54.

## macOS 14+ (including macOS 26)

The hardening uses WebKit SPIs present since macOS 12. On each new macOS, the report's
`config.platform` lists which SPIs and macOS 14 APIs exist (`spis`, `macos14`), with the
macOS and WebKit versions.

1. Run a `status` run first. `config.isolation` says whether canvases run there at all, and
   if not, which SPI is missing. This is also the release smoke test: the app must launch
   and report a status either way.
2. If enforced, run the full matrix (`mac-rel`), the guard-alone run, item 8 and item 9.
3. Replacements, if an SPI is gone:
   - **Tauri's `data_store_identifier`** can't replace `_initWithConfiguration:`. The app
     passes its own `WKWebViewConfiguration`, and wry then keeps that configuration's data store
     and ignores the identifier. A store chosen by identifier also can't turn server
     preconnect off.
   - **`proxyConfigurations`** (public, macOS 14+) is the candidate for server preconnect:
     run the full matrix with `OPENGENT_HARNESS_MAC_PROXY=listener` and
     `OPENGENT_HARNESS_MAC_PRECONNECT=allow` (first without the proxy, to confirm preconnects
     leak on that macOS at all), and check whether `net/link-preconnect*`
     and `anchor-blank*` still produce `tcp-connect-only` hits on 9999, or show up as
     `proxy` lines on 9997 instead. `deadend` is what a shipped version would use. It
     doesn't cover WebRTC, so `_setPeerConnectionEnabled:` stays required.
   If an SPI is gone and nothing replaces it, that macOS stays source-only. Record the
   decision on #54.
