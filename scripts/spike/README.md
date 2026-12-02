# Spike #54: canvas isolation harness (throwaway, never merged)

Proves whether a model-authored HTML canvas in `<iframe sandbox="allow-scripts">`, served from
a custom `artifact` scheme, can reach IPC, app storage, the network, or navigate away.
Findings are posted on issue #54; this branch only exists to reproduce them.

## Pieces

| File | What |
|---|---|
| `src-tauri/src/spike.rs` | `artifact` scheme (serves probe pages by id, logs every request), navigation guard (`on_navigation` plugin), `spike_canary` command, report plumbing, macOS WebKit hardening experiments |
| `src-tauri/src/spike_probe.html` | Passive hostile page: IPC, origin/storage, network, escapes. Ids `/probe`, `/probe-nocsp`, `/probe-webrtc-csp` |
| `src-tauri/src/spike_nav.html` | One navigation case per load: `/nav/<case>` |
| `src/features/spike/Spike.svelte` | Red overlay in the main window that runs everything and writes a JSON report |
| `scripts/spike/listener.py` | Out-of-band listener: TCP `127.0.0.1:9999` (logs bare connects too), UDP `9998` (STUN), dead-end proxy `9997` |
| `scripts/spike/summarize.py` | Prints a report as tables |
| `scripts/spike/run.sh` / `run.ps1` | One automated run (macOS / Windows) |
| `scripts/spike/macos-reports/` | The macOS 12 reports behind the #54 comment |
| `scripts/spike/windows-reports/` | The Windows 11 / WebView2 158 reports behind the #54 Windows comment |

`main` CSP on this branch gains `frame-src artifact: http://artifact.localhost`.

## Environment variables

| Var | Effect |
|---|---|
| `SPIKE_AUTORUN=1` | Run the whole matrix on start |
| `SPIKE_EXIT=1` | Quit after writing the report |
| `SPIKE_REPORT=<file>` | Where the JSON report goes |
| `SPIKE_LISTENER_LOG=<file>` | The listener's JSON-lines log (merged into the report) |
| `SPIKE_NAV_GUARD=log\|enforce` | Log every navigation, or also cancel ones outside the app origin / artifact scheme |
| `SPIKE_RTC=off` (macOS) | macOS: `_setPeerConnectionEnabled:NO` |
| `SPIKE_STORE=custom` | macOS: build `main` in code with `allowsServerPreconnect=NO` (needs `--config '{"app":{"windows":[]}}'`) |
| `SPIKE_RTC=off` (Windows) | Document-created script (runs in every frame on WebView2) deletes all `RTC*` globals |
| `SPIKE_FRAME_HOOK=both\|framenav\|framecreated\|off` | Windows: which subframe navigation hooks to install (default both; they log as `[FrameNav]` / `[Frame2Nav]`) |
| `WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS` | Windows: extra Chromium switches (merged with wry's). Keep wry's `--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection` |

Use a scratch data root (`OPENGENT_DATA_DIR`, the run scripts set `spike-runs/data`).
Keep the app window frontmost during a run: occluded windows throttle timers and nav cases
report late.

## Windows run

```powershell
git fetch origin; git checkout spike/canvas-isolation
npm install
# terminal 1
python -I scripts/spike/listener.py spike-runs/listener.jsonl
# terminal 2
pwsh scripts/spike/run.ps1 -Name win-dev-log     -Guard log     -Mode dev
pwsh scripts/spike/run.ps1 -Name win-dev-enforce -Guard enforce -Mode dev
npm run tauri:build -- --no-bundle
pwsh scripts/spike/run.ps1 -Name win-rel-log     -Guard log     -Mode release
pwsh scripts/spike/run.ps1 -Name win-rel-enforce -Guard enforce -Mode release
python -I scripts/spike/summarize.py spike-runs/win-rel-enforce.json
```

Without a release build, a production-mode debug build exercises the same origin and CSP
(`tauri.localhost`, CSP header, `is_dev()` false):

```powershell
npm run build
$env:TAURI_CONFIG = Get-Content -Raw src-tauri/tauri.product.conf.json
cargo build -p opengent-desktop --features tauri/custom-protocol --target-dir target/spike-prod
pwsh scripts/spike/run.ps1 -Name win-rel-log -Guard log -Mode release -Exe .\target\spike-prod\debug\opengent-desktop.exe
# hardened run (dead-end proxy + WebRTC removed):
$env:SPIKE_RTC = "off"
$env:WEBVIEW2_ADDITIONAL_BROWSER_ARGUMENTS = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection --proxy-server=http://127.0.0.1:9 --proxy-bypass-list=<-loopback>"
pwsh scripts/spike/run.ps1 -Name win-rel-enforce-hardened -Guard enforce -Mode release -Exe .\target\spike-prod\debug\opengent-desktop.exe
```

Use `--proxy-server=http://127.0.0.1:9997` instead to see what would have left (the listener's
proxy port logs each `CONNECT`/`GET`). On Windows the app's stderr also has `[spike:framemsg]`
lines: `chrome.webview.postMessage` from the frame, tagged with whether it carried the real invoke key.

Things to read in each report: the `nav` table (does the guard log subframe navigations at all
on WebView2?), listener hits under `probe` (anything with the artifact CSP on is a leak), and
`app stderr` (`*.out`) for `__TAURI_INVOKE_KEY__ expected … but received guessed-key` (the
forged IPC message reached Tauri).
