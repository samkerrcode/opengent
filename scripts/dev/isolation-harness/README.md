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
with the shipped artifact CSP, the frame is `sandbox="allow-scripts"` like the canvas card,
and every frame is stopped with the shipped `revoke_canvas_token`. A run therefore tests the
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
# terminal 1: sudo only for --port 80 (http://artifact.localhost); without it, drop --port 80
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
| `OPENGENT_HARNESS_LISTENER_LOG=<file>` | The listener's log, read into the report |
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
| 8 | Startup check: an SPI missing (macOS `OPENGENT_HARNESS_MISSING`) or a proxy switch variant (Windows `-ProxyVariants`) makes canvases source-only | `config.isolation` of a `status` run | `enforced: false` with the reason |
| 9 | Runaway loop and memory bomb: macOS recovers (page reloads, every canvas stopped); Windows: does the frame run in its own renderer, does the app stay responsive | `resilience` run | Recorded as `RECOVERED` / `APP STAYED RESPONSIVE`, never `HUNG` |
| 10 | Memory of one running canvas | `memory` | Recorded in the #54 matrix |

Windows only: run the listener with `--port 9`. Chromium's restricted-port list doesn't cover
the dead-end proxy, so record what a local listener there receives (proxy request lines),
and that nothing goes further.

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
first. On macOS the app page shares that process with the canvas, so a loop that WebKit never
stops shows up as `HUNG` after `OPENGENT_HARNESS_HANG_SECS`.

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
