# OpenGent – contributor notes

Frontier quality model-agnostic desktop agent and harness. Tauri 2 host + Svelte 5 UI; all agent logic in Rust (`crates/agent-core`).
Design/roadmap: see the phased plan and proposed features in README.md; delivered work in CHANGELOG.md.
Contributor guidelines: see CONTRIBUTING.md. Security scope: SECURITY.md.

## Workflow

- Before creating a branch, read `CONTRIBUTING.md` and follow it: branch off an up-to-date `main`, name it
  `<type>/<slug>` (`feat`, `fix`, `perf`, `refactor`, `test`, `docs`, `ci`, `chore`), one branch = one PR = one issue,
  never reuse a merged branch, and meet the PR checklist before opening the PR.
- Filing issues (e.g. `gh issue create`, which bypasses the forms): mirror the sections of the matching form in
  `.github/ISSUE_TEMPLATE/` as `### ` headings and apply its labels (`bug`; `enhancement` alone = improves something
  that exists; `feature request` plus `enhancement` = new capability). No `[type]` title prefixes; prefix the platform
  if only one is affected.
- Do not run `npm run tauri:build` (or any other release/bundle build) during development unless explicitly asked —
  it is expensive, and release bundles are built by `.github/workflows/release.yml`. Use `npm run verify` to check
  changes and `npm run tauri:dev` to run the app.

## Layout

- `product.json` – single source of product identity (display name, slug, data dir, bundle id, version, and
  `gitEmail`, the committer address of commands' commits — never a real person's).
  `scripts/product.mjs` generates `src/lib/generated/product.ts` and `src-tauri/tauri.product.conf.json`;
  `crates/agent-core/build.rs` exposes the same fields to Rust as `PRODUCT_*` env vars, plus the shown version
  (`ProductInfo::label`/`released`, #245): the tag in `OPENGENT_RELEASE_TAG` (set only by `release.yml` on a tag
  push, never a manual run; must match `version`, `config/release.rs`, pinned with the version gate's
  `scripts/release-tag.mjs` by `scripts/release-tags.json`), else `<version>+dev`; `npm run check:release-label`
  (in `verify` and CI) checks it end to end through cargo. `version` stays the bundle/`User-Agent`/MCP `clientInfo`
  value; show `label`; `released` is display only. The UI adds the commit (`vite.config.ts`, `src/lib/version.ts`).
- `crates/agent-core` – UI-independent runtime (config, domain, agent loop, providers, storage, secrets, http, mcp,
  `agents` = user-configured agents + schedule math). No Tauri deps. SQLite migrations are append-only (`storage/migrations.rs`).
- `crates/agent-core/src/agent/launcher.rs` – `launcher::launch` is the single run entry point for every host
  (interactive chats, `scheduler.rs` background runs, future CLI/SDK). Hosts pass already-created `RunServices`
  (owned by `AppState`) and a `RunSink`; startup policy (opening the DB, connecting MCP, runtime) stays in the host.
- `crates/agent-core/src/agent/compaction.rs` – trim points (#155): requests are append-only between them (tested on
  every adapter's body by `append_only_tests.rs`). `compaction::plan` is pure and linear, stores nothing, and
  replays the whole chat, deciding only at user messages; an input of a past decision (`MessageCost`) must come from
  the chat up to that message, never from later turns (hence `run_state::SentState`, stored with it). It shortens old tool
  results and text attachments (#124, `context::TextForm`) and leaves out old images before dropping turns; anything
  new that can be re-fetched should be one more such step. What is reduced goes by a message's place in the chat,
  never by attachment id (a file can be attached twice) or by whether the native tools are on. A run's steps and the stored reply go through the one renderer, `context::render_turn`, and the
  recorder stores a step's calls in the model's order before they run (`RunSink::record_step`).
- `crates/agent-core/src/agent/run_state.rs` – what the model is told about a chat that can change during it (#156):
  folders, commands' network, disabled tools, connected servers, `unattended`. **New prompt text**: a rule, or guidance
  that depends only on which tools are offered (`context::OfferedTools`), goes in the system prompt; anything about
  this chat goes in `RunState`, never the system prompt, which must stay the same for the whole chat (tested on every
  adapter by `append_only_tests.rs`). The first user message sent carries the full state, later ones a
  `<context_update>` with what changed; something withdrawn must be said (`Part::gone`). The launcher stores each user
  message's `SentState` (`messages.run_state`, plus the definitions' cost for `compaction`) before the request goes
  out; not in `StoredMessage`, so not in the webview. It holds only what the model is shown: no host paths. MCP server
  instructions are not in it: they stay in the system prompt, read anew each run, so withdrawn ones are never replayed.
  On-demand tools (`tools::Loaded`): offered in load order; `RunTools::finish_step` is the one place that loads,
  marks as used and evicts (32 → 24), for a run's steps and for replayed history alike.
- `crates/agent-core/src/native` – built-in file tools (`read_file`, `list_files`, `preview_data`, `write_file`,
  `edit_file`) under the reserved permission server id `builtin:native`, with the global default and on/off in
  `settings.native_tools`. Every path goes through `paths::Roots::resolve` (relative only; `@alias/…` = a granted
  folder; canonical containment, so symlinks can't escape; writes through a `.git` component in a granted
  folder are refused, `paths::is_git_name`). Per-chat workspace `<data root>/workspaces/<chat id>/`
  (attachments copied into `inputs/`), deleted with the chat and pruned at startup when alone. Granted folders come
  only from the native picker (`commands/native.rs`), are stored on the plain chat (`chats.native_tools`) or the agent
  (`Agent::native_tools`, never set by `save_agent`) and re-validated at run start. `native::preview` is the
  first-party CSV/JSON table reader. `native::search` (`search_files`, read-only; no `path` = the workspace,
  then each granted folder, under one `Limits`) has its own walker (never `list_files`' `walk`, never
  `ignore::Walk`): no links followed, hidden and `.git` entries skipped, `.gitignore`
  read only inside the root (`ignore::gitignore` + `globset` for matching only), each file opened through
  `open_read`, each folder re-checked to be its own canonical path; bounded by `Limits` (results, output,
  entries, bytes, time, and `window`: a long line is searched in overlapping windows with `regex-automata`'s
  span search, which sees the whole line for look-around, so time and cancellation are checked inside it),
  summary line first. Windows: only name-surrogate reparse points (std's `is_symlink`) are links; online-only
  cloud files are skipped. Where it has no permission of its own it takes the stricter of `read_file`'s and
  `list_files`' (`native::policy_fallback`, pinned with the UI's `policyFallback` by
  `src/features/native/policy-fallback.json`): in Settings and agents in place of the default, in a chat only
  to tighten Settings' value; an agent whose *New tools* is Off keeps it off.
  `native::git` gives `run_command`'s git an identity (#185): committer = the app (`GIT_COMMITTER_*`), author =
  `settings.native_tools.git_author` or the app, written to `<data root>/command-git/gitconfig` (`GIT_CONFIG_GLOBAL`,
  which `[include]`s the command's `~/.gitconfig` first). Never set the author through `GIT_AUTHOR_*`: it would
  outrank a repository's own `user.*`. The author is read from `settings.json` at write time
  (`settings::saved_git_author`), never a loaded `SettingsStore` (the CLI's copy is per run), and re-read after
  each write (`refresh_from`), so a cleared author isn't written back; `update_settings` calls
  `NativeTools::refresh_git_identity` after saving it. The file is written by new temp file + rename, only by
  the host; `command::prepare` grants `command-git/` read-only inside the denied data root (never write).
  `git::read_user_identity` (Settings' *Use my git settings*) runs the user's git outside any sandbox and reads
  only `user.name`/`user.email`.
- `crates/agent-core/src/sandbox` – the single launch path for `run_command` (`native/command.rs`): a
  `SandboxBackend` (`probe` → `Enforced`/`Unavailable`/`Failed`; `confine`, on a blocking thread, returns `Confined::Launch`
  (a rewritten `Launch`) or `Confined::Started` (a tree the backend spawned itself)), `Sandbox::run` (enforce, or run
  unsandboxed only on `Probe::Unavailable` (no sandbox on this host) with
  `settings.native_tools.allow_unsandboxed_commands`; `Probe::Failed` (a sandbox the host has failed its check) refuses
  every command, opt-in or not, and is rechecked in the background after `RECHECK_AFTER`; a pass is kept), and `exec` (process group / job object
  via `process-wrap` or the backend's `Started`, timeout, merged head+tail output, env allow-list; `output::Readers`
  owns the `command-output` threads and ends them on every way out of a call, even while a detached process holds the
  pipe (#112), so a backend's `Output` must be a pipe's read end on Unix and a synchronous reader on Windows).
  macOS: `seatbelt` (`sandbox-exec` with a deny-default SBPL profile; policy paths only as `-D` params, never in
  the profile text; `SandboxPolicy::guard_repos` (read-write granted folders, not the workspace) gets a
  write deny for git's executable metadata (`REPO_METADATA`: any `.git` entry; `config`, `config.worktree`,
  `commondir`, `hooks/`, `info/attributes` in a git dir (main, `modules/…`, `worktrees/…`); `info`, `modules`,
  `worktrees` and every folder inside the latter two except git's working ones (`objects`, `refs`, …), because a
  moved folder is checked by its own path only), fixed case-insensitive regexes ANDed with the grant param; policy paths are used as given — already canonical, never re-resolved, or a swapped symlink
  would be granted; probe checks a deny-all profile stops a command and a canary policy holds). Windows
  (`native-sandbox` feature, default): `mxc` (BaseContainer through `mxc-sdk`; every request is checked with
  `v1::probe` and refused unless it runs in a BaseContainer with no host ACL changes; folders beside the way to a
  grant are denied to hide their names; probe runs a test command once per process; live tests are `#[ignore]`d;
  Windows points a container's `TEMP`/`TMP`/`LOCALAPPDATA` at a `Packages\sandbox.{guid}` folder it makes under the
  launch's `LOCALAPPDATA`: `shell_launch`'s script sets them back and `mxc::ContainerFolders` removes the folder after, #217;
  after a killed app (#146), `NativeTools::sweep_command_leftovers` does, called by a host only in
  `Db::open_root_with`'s `recover` (alone on the data root, lock still exclusive), and only for folders holding nothing but what a container's start makes;
  `warm_sandbox` also sweeps the probes' folders in the temp dir once an hour old. `mxc/python.rs` (#147), called by
  `confine` only, offers each command the user's python.org installs (real folders, known names) and appends the newest
  to `PATH`, never first (the user's own order holds) and without `Scripts` (`pip` could be another Python's). They are
  `Nested` grants, not policy ones: `AppData` stays denied whole, so no name in it shows and none of `MAX_HIDDEN` is
  used, and `pip.ini` is denied. The guard check also proves nested grants hold (`Support::nested`), else none is made.
  A missing Python is explained in the command's result (`command::python_note`), not the prompt, which can't change
  during a chat, and so is a package that needs a newer one (`command::python_version_note`, #308). Which Python
  commands get (`Sandbox::python` → `python::used`, also in `SandboxStatus` for Settings) goes through the same
  `offer` and `PATH` as a command; Store Pythons are known only by their `python3.N.exe` alias names. Its live test takes another install through `OPENGENT_TEST_LOCAL_APPDATA`. The relay is created in its
  kill-on-close job, never assigned to it afterwards).
  Otherwise `NullBackend` from `Sandbox::platform`. No `crate::` deps, so it builds without the `mcp` feature. The unsandboxed switch changes only through `SettingsStore::set_unsandboxed_commands`
  (the app's `set_unsandboxed_commands` after a native dialog), never `update`.
  Network: `network` (domain rules `DomainRule`/`normalize_domains`, `is_public`) and `proxy` (one loopback HTTP
  proxy per command: CONNECT + absolute-form HTTP, a `Gate` decides each target before any DNS lookup, connects only
  to `is_public` addresses, 403/502 otherwise, a `Report` for the result; a pending decision `Pause`s the timeout).
  The proxy serves only its command: `peer::classify` runs before anything is read, and what it can't identify is
  refused (#171). macOS: the process at the other end (`libproc`) must run in the command's own profile, which allows
  looking up a made-up service named after its `CommandId` (`Proxy::network`); asked with the private `sandbox_check`
  (`dlsym`, variadic), never by process tree, since detached daemons (Gradle) are the command's too. Windows: only
  the relay's bridge connects, through `peer::connect`, which registers the address first; Windows' connection table
  must also name this process as its holder (another program can connect from a registered address through a
  `0.0.0.0` bind with `SO_REUSEADDR`). `Seatbelt::probe_network` checks the macOS identification,
  and that a private address is refused with the kernel's EPERM (#168): never connect to the local network from the
  host on macOS, where 15 and later would ask the user to allow it.
  `probe_network` runs on first use, never at startup, in the launcher or for a plain status (#169): only
  `Sandbox::network_available` runs it (cached), called for a command that may use the network
  (`NativeTools::commands_network`; `network_wanted` is the part settings decide) or for Settings
  (`check_command_network`). Anything else reads `network_checked`/`SandboxStatus::network_pending`, where unknown
  is never a yes; the run state then describes the proxy rules, and `command::NetworkUse::Unavailable` tells the
  model in the command's result if the check failed.
  A backend gets `Network::Proxy { port }` only when `probe_network` holds (seatbelt: that loopback port only; mxc:
  Windows can't open one loopback port (host loopback opens them all), so `mxc/relay.rs` starts a per-command
  `Relay` — its own AppContainer profile `opengent.commandrelay.<pid>.<rand>` running a PowerShell TCP listener
  that pipes each connection over two named pipes (DACL: that AC SID only) to a host `Bridge`, which checks the
  client PID and connects to the proxy; the command gets egress deny, host loopback off, inbound on and
  `allowedProxyPeer` = the relay profile, so it reaches only that listener, and the proxy variables are pointed
  at the relay's port. The relay is claimed only once the request has passed its first check. Once a
  proxied command has started, the next one's relay is started in the background (`mxc/spare.rs`: at most one
  spare and one thread; a spare is bound to no proxy until claimed, never reused, and dropped after
  `SPARE_IDLE` or by `Sandbox::shutdown`, which every host calls on a clean exit). The probe starts none, nor
  does any host at startup (#169). The probe proves an echo round trip through the relay and that other IPv4/IPv6 loopback
  ports, the default gateway and the internet are refused; the gateway (`mxc/gateway.rs`) only when the host itself
  connects to its port 80, else that part is skipped and logged, #168; stale relay profiles are pruned). Inbound-on (`privateNetworkClientServer`,
  which Windows requires for the proxy and won't pair with an ingress table) also lets Private-network devices connect
  to a command's listener where the firewall allows its program (#167; documented limit), and lets Windows' DNS client
  resolve any name, so `network_resolves_names` is true for mxc and `NativeTools::commands_network` gives commands
  network only with `settings.native_tools.allow_name_lookups`, changed only through
  `SettingsStore::set_name_lookups` (the app's `set_name_lookups` after a native dialog), never `update`. Addresses: `AddressKind`
  (public / private / loopback / reserved); a private address is reached only via an allowed IP or range entry,
  on its ports if it lists any (`DomainRule::grants_address`, `proxy::address_rules`, `Gate::address`), loopback only on a `localhost:<ports>`
  entry's ports (`Ports`; on macOS also opened directly in the sandbox via `SandboxPolicy::local_ports`, from
  `CommandGate::local_ports`; on Windows only through the proxy), a reserved one never. `native::network` builds the gate from settings
  (`CommandNetwork`, allowed/blocked domains), the scope's `NativeToolsConfig::domains` and the run's answers;
  questions go through `agent::asks` (`RunAsks` to the host, `AskInbox` to the coordinator, `NetworkAsk`/`AskClosed`
  run events, `RunCoordinator::resolve_ask`). Unattended runs get `RunAsks::unattended()` and never ask.
- `crates/agent-core/src/artifacts` – `show_chart` (`builtin:artifacts`, `settings.artifacts`, on by default): the
  model's input is validated to `ChartSpec` (`chart.v1`); file data is read via `native::preview::read_columns` and
  snapshotted. Stored in the `artifacts` table (`storage::artifacts`, cascades with the chat); the tool result carries a
  text summary plus an `{"type":"artifact",id,kind,version,title}` part that providers never see, `cap_result_with`
  always keeps, and MCP results can't carry (stubbed in `toolset`). The UI fetches it with `get_artifact` and draws it
  in `src/features/artifacts/` (first-party SVG; pure-TS scales in `chart/`). `show_canvas` (same group) stores
  `CanvasSpec` (`canvas.v1`: title + one HTML document ≤ 512 KB, checked for size only); its result never repeats
  the HTML, and the app never renders it as markup — only `src-tauri/src/canvas` serves it, to a sandboxed frame.
  The card (`src/features/artifacts/canvas/`): `canvasRunner` keeps one canvas running (mint on Run preview, revoke
  on Stop/unmount), the frame is exactly `sandbox="allow-scripts"`, Source is built from text nodes and spans
  (`source.ts`, never `innerHTML`), and `isolationStore` loads `get_isolation_status` in the background (it can
  wait 10 s; never await it in a render). The host emits `canvas-frames-reset` from `on_frames_reset`.
- `crates/agent-core/src/mcp/manager.rs` – connects (#289): a local server's handshake has `STDIO_START_TIMEOUT`
  (package downloads count), everything else `CONNECT_TIMEOUT`. Every connect is an `Attempt` in `Inner::connecting`;
  `disconnect`, a newer connect and `shutdown` stop it, which kills a starting server's process group synchronously
  (`StartingTree`; Windows: its job object). A cancelled remote connect is left to finish and discarded, never
  dropped: it may be storing a rotated refresh token. The UI saves first, then calls `reconnect_mcp_server`, which
  returns with the outcome, so a new connection has an id to show progress for and cancel.
- `crates/agent-core/src/agent/toolset.rs` – merges built-ins (`native::BuiltinHost`) and MCP tools
  (`McpManager::collect_tools`) into one `RunTools`; built-ins are pinned (always offered, even on demand) and a
  `CompositeHost` routes `builtin:` ids. A run with built-ins and zero MCP servers still gets tools.
  Dispatch goes by `ToolHost::policy_for_call` (#77), never `policy`: a call that does what another
  built-in does (`show_chart` with `data_file` = `preview_data`'s read) gets the stricter of the two,
  `CallPolicy::asking` is what "always allow" changes, and `ApprovalDetails` tells the prompt.
  `ToolHost::refusal` (default none; cheap, no I/O or blocking: it runs on the coordinator's task) ends a
  call with an error before approval is asked. The built-in host refuses a `run_command` with invalid
  arguments (`command::parse`) or whose text names a granted folder as `@name` (#247: the shell can't use
  it; `workdir` can), once per run for the same command + `workdir` (`command::AliasRefusals`), so the
  model can still mean something else by it — but not by repeating it in the same response: the
  coordinator refuses an identical call again within a step (`CallEnd::Refused`; refusals are capped like
  results). `run_command`'s whole result (output, sandbox notes, timeouts, sandbox errors) passes
  `command::PathScrub`, built once per run with the roots (`Prepared::scrub`): granted folders → `@name`,
  workspace → `$WORKSPACE` (also a command env var), the rest of the data root → `[app data]`. It is
  redaction, not a boundary (SECURITY.md lists it out of scope); add any new command diagnostic inside
  `command::format`, never after it.
- `src-tauri` – Tauri host: `AppState`, IPC commands, capabilities, CSP, the sinks and app events. `start_run` and
  `scheduler::fire` are thin callers of `launcher::launch`.
- `src-tauri/src/isolation` – webview hardening for isolated (model-authored) frames. Every webview window must be
  built through `isolation::build` (`window::create_main` builds `main` in code; it isn't in `tauri.conf.json`):
  navigation guard (`navigation_allowed`, the one allow list — add anything newly embedded there), macOS WebKit SPIs
  (WebRTC, DNS prefetch, server preconnect off on a persistent data store), WebView2 dead-end proxy +
  `RTC*` removal + raw subframe/external-scheme hooks. The guard takes a `FrameKind`: on Windows the top frame
  (wry's hook) may load only the app and subframes (`Frame2` hooks) only artifacts; macOS can't tell (`Any`).
  `guard.rs` is also the one table of each platform's scheme forms (`app_origin`, `artifact_origin`).
  `IsolationStatus` (`get_isolation_status`) is confirmed once at startup; anything unconfirmed is `Unavailable` and
  model-authored HTML must not run. `Isolation::current()` never waits (use it on request paths, never `status()`);
  `revoke` and a renderer crash run the `on_frames_reset` hooks. macOS: a canvas shares the app page's web content
  process, so `watch_for_hangs` pings the page (`evaluateJavaScript`) while a canvas token is live and ends the process
  (`SIGKILL` to the `_webProcessIdentifier` pid, else `_killWebContentProcess`, which doesn't end it on macOS 26;
  both feature-detected; missing = logged, status unaffected) after `watchdog::HANG_AFTER`
  without a prompt answer; the crash path then reloads the page. The decision is the pure `watchdog::Liveness`.
- `src-tauri/src/canvas` – the `artifact` URI scheme and canvas tokens. `mint_canvas_token` (isolation enforced, the
  artifact is that chat's `canvas.v1`) returns `{url, token}`; the scheme serves only
  `GET artifact://localhost/<chat>/<artifact>/<token>` (wry hands Windows' `http://artifact.localhost` over in that
  form) for a live token of exactly that chat and artifact, checking isolation on every request; anything else is
  an empty 404. Every response has the artifact CSP (`frame-ancestors` = this platform's app origin, + dev server
  in dev builds), `no-store` and `no-referrer`. Tokens live in memory, last as long as the frame (reloads work),
  are revoked by `revoke_canvas_token` (Stop/unmount), `delete_chat`, isolation reset, or `tokens::MAX_AGE`, and
  are never logged (`CanvasToken`'s `Debug` is redacted). The main CSP's `frame-src` is per platform in
  `tauri.macos.conf.json` / `tauri.windows.conf.json` (a test checks the compiled config).
  `canvas::export` (`export_canvas`, the card's Export…) takes only chat + artifact ids, reads that chat's
  `canvas.v1` from storage and writes it byte for byte (temp file + rename) to the path the native save dialog returns; it runs
  nothing, so it needs no isolation check. The card's notice before it is UI only
  (`settings.artifacts.warn_before_canvas_export`).
- `src-tauri/src/harness` – the canvas isolation harness (#117), compiled only with the dev-only `isolation-harness`
  feature (the driver in `src/features/isolation-harness/` only with `VITE_ISOLATION_HARNESS=1`). Its pages
  (`scripts/dev/isolation-harness/pages/`) are stored as real canvases and started through `canvas::mint`, so a run
  tests the shipped scheme, CSP and guard. Hooks into shipped code are `#[cfg(feature = "isolation-harness")]` only
  (command routing, tracing, the scheme's CSP, the macOS SPI checks, the startup refusal without `OPENGENT_DATA_DIR`).
  The driver's frames use the card's `CANVAS_FRAME` (`src/features/artifacts/canvas/frame.ts`). A full run starts
  with a preflight (listener ports and the canary must be live) and ends with a sweep of unclaimed listener hits.
  `scripts/check-no-harness.mjs` fails a release build (release workflow, CI `release-build`) that contains it.
  Re-run it on Tauri/wry bumps and new macOS majors; see its README.
- `crates/cli` – the `opengent` binary (package `opengent-cli`; bin name literal, a test checks it equals the slug).
  First-party arg parsing, no new deps. It shares the data root with a running app: every host opens the database with
  `Db::open_root` (process lock — only a process that is alone migrates and runs `recover_interrupted`; others need
  the exact schema; a host's own recovery goes in `Db::open_root_with`'s `recover`, run before the exclusive lock is
  released, never behind a later `was_alone` check) and the CLI loads `ProviderStore`/`McpStore`/`SettingsStore` with `load_read_only` (no writes, no
  pins, no accepted instructions). "One run per chat" is enforced in the database by `chats::start_turn`.
  Runs get native tools through the shared launcher under the stored settings and permissions (no CLI flags).
  Results go to stdout only through `term::out` (never `print!`: it panics on a closed pipe), everything else through
  `term::note`; untrusted text shown on a terminal passes `term::sanitize`. A run's exit code comes from the stored
  reply (`chats::message_status`), and `run::Interrupt` (Ctrl-C, SIGTERM, SIGHUP) must be listening before anything is
  spawned or stored. Logs go to stderr at `warn` unless `OPENGENT_LOG` (`config::log_env_var`, shared with the app) is set.
- `scripts/notices` – third-party notices (`src-tauri/THIRD-PARTY-NOTICES.txt`, gitignored, shipped in `licenses/`
  via the product overlay): a Vite plugin hands the bundle's module ids to `notices.mjs` after `npm run build`, which
  adds the Rust crates of every workspace binary for each release target (`cargo metadata --locked`) and fails on a
  license not on `ALLOWED`, a missing text or an untraceable module. `gen:product` writes a placeholder for dev.
- `src` – Svelte frontend. `src/lib/generated/bindings` are ts-rs outputs from Rust DTOs (committed; CI checks drift).

## Commands

- Node 24 LTS (`nvm use` reads `.nvmrc`); `npm install` once; `cargo` uses the committed `Cargo.lock`.
- `npm run tauri:dev` – run the desktop app (generates product artifacts first).
- `npm run tauri:build` – release bundle (unsigned unless signing is configured). Only when asked; see Workflow.
- `npm run verify` – line endings (`scripts/check-line-endings.mjs`: every tracked file is LF text unless
  `.gitattributes` marks it `binary`), svelte-check, vitest, cargo fmt/clippy, the release label check, cargo test.
- `cargo build -p opengent-cli` – the CLI (`target/debug/opengent help`); `OPENGENT_DATA_DIR=/tmp/og` points it (and
  the app) at a scratch data root. `crates/cli/tests/cli.rs` drives the real binary against in-process model/MCP mocks.
- CI (`.github/workflows/ci.yml`): PRs run `verify`'s checks, the bindings drift check and `npm run build` on macOS +
  Windows; the release-profile `tauri:build -- --no-bundle` runs only on pushes to `main` (`release-build` job).
  The Rust cache is saved from `main` only. The check job builds without debug info, and its cargo steps select
  `--workspace`: `-p` resolves other dependency features and rebuilds what the other steps already built (#231).
- Rust version is pinned in `rust-toolchain.toml` (CI and release install from it via `rustup toolchain install`);
  bump it in its own `chore/` PR.
- Releases (`docs/releasing.md`): `.github/workflows/release.yml` builds a universal macOS `.dmg` and Windows
  `.exe`/`.msi`; a manual run is a dry run (artifacts only), a `vX.Y.Z[-alpha|-beta|-rc.N]` tag creates a draft
  release. `node scripts/check-release-version.mjs [tag]` is the gate: `product.json`, `package.json`,
  `package-lock.json` and workspace `Cargo.toml` versions must agree. App versions stay plain `X.Y.Z` (MSI).
  `npm run release:prep -- X.Y.Z` bumps all version fields, refreshes `Cargo.lock`, rotates the
  changelog's *Unreleased* section, and runs the gate — use it in a `chore/release-x.y.z` PR.
- `npm run gen:types` – regenerate TS bindings after changing any `#[derive(TS)]` type, then commit them.
- Adding a provider: new `ProviderKind` + `KindMeta` row + one `ProviderStore::instantiate` arm + an
  adapter in `providers/` built on `providers/common.rs` (`send_checked`, `pump_sse`, `read_json`,
  `map_status`/`map_transport`, `normalize_call_ids`, `PartialCall`). Protocol state the next request
  must replay: emit `ProviderEvent::Opaque` in stream order; it lands as `ContentBlock::ProviderOpaque`
  (≤ `MAX_OPAQUE_BYTES`, family-tagged, IPC-invisible). Adapter streaming tests reuse `tests/common`
  (`serve_once`, `collect`). The settings form is driven by `list_provider_kinds` — no per-kind Svelte.
  `Usage::input_tokens` is the whole prompt, cached or not: add the cached part if the API leaves it out (Anthropic).
- `npm run gen:brand` – regenerate horizontal SVGs, the social preview, and desktop icons from
  `docs/assets/logo.svg` and `product.json`; requires Inkscape and Arial (see `docs/assets/README.md`).
  Normal builds use committed assets. `npm run check && npm test && npm run build` verifies frontend/branding changes.
- `cargo test -p agent-core -- --ignored` – live tests: OS keychain round trip; stdio MCP probe
  (`OPENGENT_TEST_MCP_COMMAND="npx -y @modelcontextprotocol/server-everything"`); provider round trip
  (`OPENGENT_TEST_OPENAI_BASE_URL=http://localhost:8787/v1` with `node scripts/dev/mock-openai-server.mjs`).
- `node scripts/dev/mock-openai-server.mjs` – fake OpenAI server for manual UI testing (`/v1`, models `mock-fast`, `mock-slow`,
  `mock-vision`, `mock-reasoning`; API key `bad` triggers a 401). Serves Chat Completions (OpenAI-compatible type) and the
  Responses API (OpenAI type); the latter rejects requests with `store` ≠ false, item ids, strict-incompatible tools or
  altered reasoning items. Send "use tool <name>" to exercise tool calling; "use tool show_chart" sends a valid inline
  chart and "use tool show_chart from <file> [x] [y]" charts a workspace file; "use tool run_command" sends a multi-line
  script with hidden characters (tab, no-break space, bidi override, a Cyrillic look-alike, a combining stroke) for the
  approval view. Responses round trip:
  `OPENGENT_TEST_OPENAI_API_KEY=x OPENGENT_TEST_OPENAI_RESPONSES_BASE_URL=http://localhost:8787/v1
  OPENGENT_TEST_OPENAI_MODEL=mock-reasoning cargo test -p agent-core --test provider_store_live -- --ignored openai_lists`
  (drop the base URL/model for real OpenAI). xAI speaks the same protocol, so its live test
  reuses this mock: `OPENGENT_TEST_XAI_API_KEY=x OPENGENT_TEST_XAI_BASE_URL=http://localhost:8787/v1
  OPENGENT_TEST_XAI_MODEL=mock-reasoning cargo test -p agent-core --test provider_store_live -- --ignored xai`
  (drop the base URL/model for real xAI).
- Adapter helpers live in `providers/common.rs` (`CallIds`, `push_bounded`, `str_at`, `own_opaque`, `arguments_object`/
  `arguments_string`, `is_chat_model`, `request_timeout`); adapter-level `Capabilities` are declared in the kind's
  `KindMeta` and adapters return `ProviderKind::X.capabilities()`. Multi-request adapter tests use `tests/common::serve_many`.
- `node scripts/dev/mock-gemini-server.mjs [port]` – fake Gemini Interactions API (`http://localhost:8789/v1`, models
  `mock-gemini-fast`, `mock-gemini-thinking`, `mock-gemini-slow`; any key except `bad`, which gets Google's 400
  `API_KEY_INVALID`). "use tool <name>" returns a signed `function_call`; it rejects requests whose replayed thought/call
  signatures were altered or reordered. Live/offline round trip: `OPENGENT_TEST_GEMINI_API_KEY=x
  OPENGENT_TEST_GEMINI_BASE_URL=http://localhost:8789/v1 OPENGENT_TEST_GEMINI_MODEL=mock-gemini-thinking
  cargo test -p agent-core --test provider_store_live -- --ignored gemini` (drop the base URL/model for real Gemini).
- `node scripts/dev/mock-anthropic-server.mjs [port]` – fake Anthropic Messages API
  (`http://localhost:8790/v1`, models `mock-claude-fast`, `mock-claude-thinking`,
  `mock-claude-slow`; any key except `bad`, which gets a 401 `authentication_error`).
  "use tool <name>" returns a `tool_use`; "decline" returns a `refusal` stop. Replayed
  thinking blocks must carry an issued signature with an unchanged `thinking` field. It caches
  as documented (`cache_control`, 512-token minimum) and prints each request's cache counts.
  Live/offline round trip: `OPENGENT_TEST_ANTHROPIC_API_KEY=x
  OPENGENT_TEST_ANTHROPIC_BASE_URL=http://localhost:8790/v1
  OPENGENT_TEST_ANTHROPIC_MODEL=mock-claude-thinking
  cargo test -p agent-core --test provider_store_live -- --ignored anthropic`
  (drop the base URL/model for real Anthropic).
- `node scripts/dev/mock-mcp-server.mjs` – fake MCP server (tools: echo, add, get_time, fail, slow; handshake sends a
  title, light/dark inline icons plus an ignored URL icon, and instructions).
  Stdio by default (use `node <abs path>` as a stdio command); `--http 8788` serves Streamable HTTP at `/mcp`; `--many 50` adds filler tools for on-demand loading tests; `--start-delay 40` (stdio) starts slowly, like a first download.
  `--http 8788 --oauth` requires a bearer token and serves the OAuth flow on the same origin (metadata, DCR,
  auto-approving `/authorize`, `/token`); add `--no-dcr` (any Client ID works), `--expires-in N`, `--reject-refresh`.
  Client credentials: `mock-client` / `mock-secret`. The automated equivalent is `crates/agent-core/tests/mcp_oauth.rs`
  (in-process mock; renewal test takes ~8 s).

## Conventions

- Never return secrets to the webview, log them, or store them in SQLite; use `SecretRef` + `SecretStore`.
- New IPC DTOs: derive `Serialize` + `TS` with `#[ts(export)]`; map `u64` fields with `#[ts(type = "number")]`.
- Dependencies: pin exact versions published ≥ 7 days ago; use `cargo update -p <crate> --precise <ver>` to hold back
  transitive bumps; keep features minimal.
- CSS: no `light-dark()`, `:has()`, or other post-Safari-15 features — the macOS 12 WKWebView baseline is Safari 15.6. Theme via `prefers-color-scheme`.
- Attachments: PDFs are rendered only by the OS engine behind `pdf::PdfRasterizer` (feature `native-pdf`; tests use
  a fake or the generated `pdf::fixtures`). Rendering and blob reads stay off the SQLite worker: `AttachmentStore`
  `load`/`prepare`/`load_content` are file-only, `find`/`commit`/`source` are DB-only. One gate decides what a model
  can be sent: `AttachmentMeta::unusable_reason`, mirrored by `blockedReason` in `src/lib/attachments.ts` (both
  pinned to `src/lib/attachment-reasons.json`). Bump `pdf::RENDER_VERSION` when renderer output changes, so stored
  pages are re-rendered. `context::compile` caps images per request (`ImageBudget`).
- Windows-only code can be type-checked on macOS: `rustup target add x86_64-pc-windows-msvc --toolchain <pinned>`,
  then compile `crates/agent-core/src/pdf` in a scratch crate (`#[path]` module + `windows` dep) with
  `--target x86_64-pc-windows-msvc`; the full workspace needs MSVC C headers (ring, SQLite) and won't cross-check.
- Streaming to the UI goes through `tauri::ipc::Channel` (ordered); text deltas are coalesced in `RunEmitter`.
- Product branding only via `product.json`; `slug`, `dataDirName`, `identifier` are stable – renaming needs a migration.
- Prefer first-party code; add external dependencies only for key capabilities.
- User-visible changes: update `docs/features.md` (the user-facing feature reference: what / how to use / how it
  works / limits, plus its "At a glance" row — no code paths or change history) and add an entry under *Unreleased*
  in `CHANGELOG.md` (Added / Changed / Fixed / Security, prefixed with the area); move shipped roadmap items out of
  README "Proposed features". A new or changed provider also updates the SECURITY.md data-handling table.
  A change to the CLI's commands, options, output, exit codes or environment variables also updates `docs/cli.md`
  (the user guide: install, usage, scripting, troubleshooting) and the usage text in `crates/cli/src/main.rs`.
