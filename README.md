<p align="center">
  <img src="docs/assets/logo.svg" alt="OpenGent logo" width="120" />
</p>

<h1 align="center">OpenGent</h1>

<p align="center">
  <strong>Any model. Only the tools you allow. Every step in plain sight.</strong>
</p>

<p align="center">
  <a href="https://github.com/samkerrcode/opengent/releases/latest"><strong>Download for macOS</strong></a>
  &nbsp;·&nbsp;
  <a href="https://github.com/samkerrcode/opengent/releases/latest"><strong>Download for Windows</strong></a>
</p>

<p align="center">
  <a href="https://github.com/samkerrcode/opengent/releases/latest"><img src="https://img.shields.io/github/v/release/samkerrcode/opengent?label=release" alt="Latest release" /></a>
  <a href="https://github.com/samkerrcode/opengent/releases/latest"><img src="https://img.shields.io/github/downloads/samkerrcode/opengent/total?label=downloads" alt="Total downloads" /></a>
  <a href="https://github.com/samkerrcode/opengent/actions/workflows/ci.yml"><img src="https://github.com/samkerrcode/opengent/actions/workflows/ci.yml/badge.svg" alt="CI" /></a>
  <a href="#license"><img src="https://img.shields.io/badge/license-MIT%20OR%20Apache--2.0-blue" alt="License: MIT OR Apache-2.0" /></a>
  <img src="https://img.shields.io/badge/platform-macOS%2012%2B%20%C2%B7%20Windows%2010%2B-lightgrey" alt="Platform: macOS 12+ · Windows 10+" />
</p>

OpenGent is an open-source desktop AI agent for macOS and Windows. Give it a task and it gets
to work — calling external tools, reading and editing files, running commands, charting data
and building interactive pages. Use any model from frontier hosted to fully local. It works for
you, not for a model vendor.

**Let it act without handing over your machine.** Every command the agent runs is locked in
the operating system's own sandbox (Seatbelt on macOS, a kernel-enforced BaseContainer on
Windows 11 24H2+). It sees only its private workspace and the folders you grant, and reaches
only the domains you allow — anything else, it asks first. Every tool sits behind *Allow / Ask
/ Disable* permissions enforced in Rust, below the UI. The model proposes; you decide; Rust
enforces.

- **For individuals** — your own AI agent with no account, no subscription and no lock-in.
  Bring your own API key for GPT, Claude, Gemini or Grok, or run a local model fully offline
  through an OpenAI-compatible server such as Ollama, LM Studio or llama.cpp. Switch models,
  tools or permissions mid-chat. Chats stay on your disk and keys in your OS keychain.
- **For teams and businesses** — connect only the models, gateways and MCP servers you've
  approved, and set tool permissions a model can't talk its way around. Turn proven workflows
  into **agents** that run on a schedule, or from scripts with the `opengent` CLI. Open source
  and permissively licensed, so your security team can audit every line.

https://github.com/user-attachments/assets/529cdc89-4bc3-4071-892d-4d077ca7bd27

<p align="center">
  <a href="#install">Install</a> ·
  <a href="docs/features.md">Feature guide</a> ·
  <a href="docs/cli.md">Command line</a> ·
  <a href="#roadmap">Roadmap</a> ·
  <a href="SECURITY.md">Security</a> ·
  <a href="CHANGELOG.md">Changelog</a> ·
  <a href="CONTRIBUTING.md">Contributing</a>
</p>

## Highlights

- **Model-agnostic.** Native adapters for OpenAI, Google Gemini, Anthropic and xAI, plus any
  OpenAI-compatible endpoint: Ollama, LM Studio, vLLM, llama.cpp, OpenRouter, or a
  self-hosted gateway. Switch models mid-chat. A built-in simulated provider lets you try
  the app without an account. More providers are [planned](#planned-features).
- **Built-in file tools & per-chat workspace.** Read, list, search, write and edit files, and
  preview CSV / JSON data, with no MCP server to install. Every chat gets its own private workspace
  with copies of its attachments. You can also grant folders from your disk, which stay
  read-only until you confirm read-write. Paths are confined in Rust, so `..`, absolute
  paths and symlinks can't escape. When the model saves a file, you can reveal it in
  Finder / Explorer or copy its path. See [native tools](docs/features.md#native-tools--workspace).
- **Sandboxed shell commands.** Models can run commands in the chat's workspace. On macOS
  and Windows 11 24H2 or later they run in a kernel-enforced sandbox (Seatbelt; a
  BaseContainer on Windows): no access to your home folder, writes only to the workspace and
  the folders you grant, and network only to the domains you allow, through a proxy that
  asks you about any other domain while the command waits (on Windows, once you turn on
  network for commands). On older Windows versions they need your explicit opt-in. Each
  command asks for approval by default, gets a scrubbed environment, and is stopped together
  with every process it started. See [commands](docs/features.md#commands) and [network for
  commands](docs/features.md#network-for-commands).
- **Charts in replies.** Models can show line, bar, area, scatter and pie charts. The app
  draws them from validated values, or straight from a CSV / JSON file in the workspace, so
  the data never has to pass through the conversation. See [charts](docs/features.md#charts).
- **Interactive canvases.** Models can write a small interactive page, such as a calculator
  or a simulation. It runs only when you click **Run preview**, in a sandboxed frame with no
  network and no access to the app; **Stop** unloads it, **Source** shows the code and
  **Export…** saves it as an `.html` file. See [canvases](docs/features.md#canvases).
- **Real tools, real permissions.** Connect [MCP](https://modelcontextprotocol.io) servers over
  stdio or Streamable HTTP, with OAuth sign-in or client credentials for remote servers.
  Each tool is *Allow*, *Ask*, or *Disable*. Permissions are enforced in Rust at dispatch,
  and an *Always allow* grant reverts to *Ask* if the tool's definition changes.
- **Command line.** An `opengent` binary lists your models and connections, runs prompts and
  agents headlessly (pipe in a `git diff`, get plain text or JSON events, under the app's
  stored permissions), and manages schedules — alongside the app or with it closed. See the
  [command-line guide](docs/cli.md).
- **Agents & schedules.** Package a role, default + fallback model, instructions and a tool
  selection into an agent; run it on demand, once, on an interval, or on chosen weekdays,
  with catch-up handling for runs missed while the app was closed.
- **Transparent execution.** Every turn shows its real phases — generating, awaiting approval,
  calling a tool — with inspectable arguments and results. A reply that stops at its tool-step
  or token limit says so, and **Continue** picks the task back up. Nothing is simulated or hidden.
- **Polished chat.** Token-by-token streaming, sanitized Markdown with code highlighting and
  KaTeX math, collapsible reasoning blocks, file, image and PDF attachments, search, a
  light / dark theme override, and recovery of interrupted runs. Models can know the date,
  your time zone and OS (on by default; turn it off in Settings).
- **Small, fast, local.** A native app on the OS webview — the Windows installer is under
  8 MB. Data lives in `~/.opengent`, secrets in the macOS Keychain / Windows Credential
  Manager, and there is no telemetry.

See the **[feature guide](docs/features.md)** for everything the app does and how to use it.

## Why OpenGent

| | OpenGent | A typical vendor desktop app |
|---|---|---|
| **Models** | Native OpenAI, Gemini, Anthropic and xAI, plus any OpenAI-compatible server, local or hosted | The vendor's own models |
| **Account** | None | Vendor sign-in |
| **Tool permissions** | Per tool (*Allow* / *Ask* / *Disable*), enforced in Rust; a grant reverts to *Ask* when the tool's definition changes | Varies by vendor |
| **File access** | Built-in tools confined to a per-chat workspace and the folders you grant, read-only by default | Varies by vendor |
| **Command execution** | Locked in the operating system's own kernel-enforced sandbox (Seatbelt on macOS, a BaseContainer on Windows 11 24H2+), so even a misled model can reach only the workspace, the folders you grant and the network domains you allow | Varies by vendor |
| **HTML artifacts** | Model-written pages run only on *Run preview*, in an isolated, sandboxed frame with no network and no access to the app | Varies by vendor |
| **Scheduled agents** | Built in, run on your machine | Varies by vendor |
| **Automation** | A headless `opengent` command line on the same data and permissions | Varies by vendor |
| **Your data** | Chats on your disk, keys in the OS keychain, no telemetry | Usually stored in the vendor's cloud |
| **Source** | Open, MIT OR Apache-2.0 | Usually closed |
| **Footprint** | Uses the OS webview; installers are 7–19 MB | Often a bundled browser runtime |

## Install

**[Download the latest release](https://github.com/samkerrcode/opengent/releases/latest)** — no
account, no build tools.

| OS | File | Then |
|---|---|---|
| macOS 12+ (Apple Silicon & Intel) | `OpenGent_<version>_universal.dmg` | Drag to Applications, then run the command below once |
| Windows 10+ (x64) | `OpenGent_<version>_x64-setup.exe` | Run it; on SmartScreen choose **More info → Run anyway** |
| Windows, managed deployment | `OpenGent_<version>_x64_en-US.msi` | Intune / Group Policy / SCCM |

Installers are unsigned for now, so macOS needs the quarantine flag cleared once:

```sh
xattr -dr com.apple.quarantine /Applications/OpenGent.app
```

Checksums are in `SHA256SUMS.txt`; see
[installing a release](docs/releasing.md#installing-a-release).

### First run

1. **Try it instantly.** The built-in *Simulated* model works with no setup.
2. **Add a model.** Click **Providers** in the sidebar (or open **Settings** with ⌘, on macOS /
   Ctrl+, on Windows, then **Providers**) and pick a tile:
   - **Local and free:** *OpenAI-compatible* → the **Ollama** or **LM Studio** preset (presets
     for vLLM / llama.cpp and OpenRouter are included too).
   - **Hosted:** *OpenAI*, *Anthropic*, *Google Gemini* or *xAI* → paste an API key. Keys go straight to the OS keychain.
3. **Add tools (optional).** Open **Connections** and add MCP servers. You can paste a standard
   `{"mcpServers": {…}}` JSON config. Each tool is *Allow*, *Ask* or *Disable*.
4. **Turn on file tools (optional).** Enable them in **Settings → Native tools**, then use a
   chat's ⚒ **Tools** menu to grant folders or open the chat's workspace.
5. **Build an agent (optional).** Open **Agents** to save a role with its own model,
   instructions and tools, then chat with it or put it on a schedule.

To update, download and install the newer release; your data in `~/.opengent` is kept.

### Command line (optional)

The `opengent` command line runs prompts and agents without a window, using the providers,
connections and permissions you set up in the app. It isn't in the release downloads yet
([#65](https://github.com/samkerrcode/opengent/issues/65)), so it is built from source and
needs only Rust:

```sh
git clone https://github.com/samkerrcode/opengent.git && cd opengent
cargo install --path crates/cli --locked

opengent models                                   # what can I run?
opengent run --model simulated "hello"            # no account needed
git diff --staged | opengent run --model "<provider>/<model>"
```

The [command-line guide](docs/cli.md) covers every option, scripting with `--json`, and
troubleshooting.

## Security

OpenGent is built to high security standards, and its security and performance are reviewed
regularly. In short:

- **A locked-down webview.** Strict CSP with frozen prototypes. The webview is granted only
  `core:default`, window-title, dialog-open and opener permissions — no shell, filesystem or
  HTTP access.
- **Network traffic from Rust.** Provider and MCP traffic originates in Rust. HTTPS is required
  except for loopback endpoints, and remote MCP connections never follow redirects.
- **MCP servers are trusted code.** Tool permissions reduce risk but are **not** an OS sandbox.
  A local stdio server can do anything your user account can, so only add servers you trust.
- **Confined file tools.** Built-in file tools are confined in Rust to the chat's workspace and
  the folders you grant. Folders come only from the native folder picker, start read-only, and
  need a native confirmation dialog to become read-write; their paths aren't shown to the
  model. File contents a tool reads are sent to your model provider, like the rest of the chat.
- **Sandboxed commands.** `run_command` asks for approval by default, gets a scrubbed
  environment, and is stopped with every process it started when it finishes or times out. On
  macOS (Seatbelt) and Windows 11 24H2 or later (a BaseContainer) it runs in a deny-by-default
  sandbox: it reads only system locations, the workspace and granted folders, writes only to
  the workspace and read-write folders, and reaches the network only through a per-command
  proxy limited to the domains you allow (servers on your own network only when you also allow
  their address or range). Where no sandbox is available (Windows 10, earlier Windows 11),
  commands are off until you turn on *Run commands without a sandbox* and confirm in a native
  dialog; then they run with your account's privileges.
- **Data at rest.** Local chat data isn't encrypted (it relies on OS account isolation and disk
  encryption). Per-chat encryption is planned
  ([#201](https://github.com/samkerrcode/opengent/issues/201)).

To report a vulnerability, see [SECURITY.md](SECURITY.md). Please don't open a public issue.

## Known limitations

- **Providers.** Each native adapter covers the vendor's core chat API with an API key;
  vendor-hosted tools (web search, code execution and the like) aren't offered yet.
  Per-provider limits are in the [feature guide](docs/features.md#provider-types):
  - *OpenAI* — Responses API; no Azure OpenAI.
  - *Google Gemini* — AI Studio keys only; no Vertex AI, and no images inside tool results.
  - *Anthropic* — no Bedrock or Vertex; prompts are cached for 5 minutes, not the 1-hour option.
  - *xAI* — no file search or `previous_response_id` chaining.
- **Context.** When a chat outgrows the model's context window, old tool results and images are
  reduced first, then the oldest turns are left out; there is no summarization yet.
- **Native tools** work on UTF-8 text files only, and a workspace has no total size limit.
  Per-tool limits are in the [feature guide](docs/features.md#native-tools--workspace).
- **Commands on Windows.** `run_command` has no sandbox on Windows 10 or Windows 11 before
  24H2: there, commands run only after you opt in, with your account's full permissions. In the
  Windows sandbox:
  - programs installed only for you (under `AppData` or your home folder) can't run unless you
    grant their folder, except Python from python.org or its install manager; the older Python
    packages in the Microsoft Store never can;
  - commands get network only after you turn on *Allow network for commands*, because Windows
    then also lets them look up any domain name (DNS), and devices on a private network can
    reach a server a command starts if Windows Firewall allows it;
  - commands can read the registry and `ProgramData`
    ([#145](https://github.com/samkerrcode/opengent/issues/145));
  - git hooks and configuration in read-write granted folders are protected only in the
    repositories found when each command starts, not in one a command creates
    ([#183](https://github.com/samkerrcode/opengent/issues/183)) — grant repositories read-only
    unless a command needs to change them.

  See [the Windows sandbox](docs/features.md#the-windows-sandbox) for details.
- **Schedules** only fire while the app is open; the command line manages schedules but
  doesn't run them.
- **Command line.** Not in the release downloads yet, so build it from source
  ([#65](https://github.com/samkerrcode/opengent/issues/65)). It can't attach files or change
  providers, connections or permissions.
- **Attachments** are never deleted from disk, even when their chat is.
- **PDFs** are rendered inside the app's process by the OS renderer, not in a sandboxed
  helper, and the time budget is only checked between pages (see [SECURITY.md](SECURITY.md)).
  On Windows, some PDFs render blank or incomplete page images; blank pages are flagged
  on the chip and to the model
  ([#228](https://github.com/samkerrcode/opengent/issues/228)).
- **Installers** are unsigned, so macOS and Windows warn on first launch (see
  [Install](#install), [#95](https://github.com/samkerrcode/opengent/issues/95),
  [#96](https://github.com/samkerrcode/opengent/issues/96)).
- **Testing.** There's no packaged end-to-end UI test; the webview path is verified manually
  with `tauri:dev`.

## Roadmap

OpenGent is **pre-1.0** and under active development; both platforms are verified by hand
before each release. Versioning and the release process are described in
[docs/releasing.md](docs/releasing.md). This README describes `main`: anything merged since
the latest release is listed under *Unreleased* in the [changelog](CHANGELOG.md), and shipped
features are documented in the [feature guide](docs/features.md).

### Phases

Each phase has an acceptance gate that must pass before the next begins.

| Phase | Scope | Status |
|---|---|---|
| **0 – Foundation** | Cross-platform Tauri/Svelte build, product identity, typed IPC, run coordinator with real streaming/cancellation, native keychain, CI | ✅ Available · [v0.1.0](https://github.com/samkerrcode/opengent/releases/tag/v0.1.0) |
| **1 – Workspace & persistence** | SQLite (WAL) chat history, search, attachments as immutable content-hashed snapshots, restart recovery | ✅ Available · [v0.1.0](https://github.com/samkerrcode/opengent/releases/tag/v0.1.0) |
| **2 – Custom/local providers** | OpenAI-compatible Chat Completions streaming, provider/model settings, capability flags, incremental sanitized Markdown, context limits | ✅ Available · [v0.1.0](https://github.com/samkerrcode/opengent/releases/tag/v0.1.0) |
| **3 – MCP agent** | stdio + Streamable HTTP servers, tool discovery, Allow / Ask / Disable permissions, approval UI, the full model → approval → tool → result loop | ✅ Available · [v0.1.0](https://github.com/samkerrcode/opengent/releases/tag/v0.1.0) |
| **4 – OAuth** | Browser sign-in (authorization code + PKCE) and client credentials for MCP servers; tokens in the keychain | ✅ Available · [v0.2.0](https://github.com/samkerrcode/opengent/releases/tag/v0.2.0) |
| **5 – Native providers** | One adapter per vendor protocol, each replaying its own reasoning state: OpenAI and xAI (Responses API), Google Gemini (Interactions API), Anthropic (Messages API) | ✅ Available · [v0.1.0](https://github.com/samkerrcode/opengent/releases/tag/v0.1.0) (xAI [v0.3.0](https://github.com/samkerrcode/opengent/releases/tag/v0.3.0)) |
| **6 – Provider context & caching** | Provider-aware prompt caching, append-only requests, cross-provider context projection, summarization checkpoints ([#57](https://github.com/samkerrcode/opengent/issues/57), [#155](https://github.com/samkerrcode/opengent/issues/155)–[#161](https://github.com/samkerrcode/opengent/issues/161)) | 🚧 In progress — append-only requests and prompt caching for Anthropic, OpenAI and xAI are done |
| **7 – Release hardening** | Performance profiling, accessibility, export/import, signing & notarization ([#95](https://github.com/samkerrcode/opengent/issues/95), [#96](https://github.com/samkerrcode/opengent/issues/96)) | 📋 Planned |
| **8 – Extensions** | Sub-agents, A2A, skills, hooks, model router — through the existing provider, tool and permission seams | 📋 Planned |

### Planned features

Not yet built. These can land in any order, alongside or between the phases above.

| Area | Feature | Issues |
|---|---|---|
| **Providers** | Hugging Face Inference Providers preset | [#86](https://github.com/samkerrcode/opengent/issues/86) |
| | Amazon Bedrock: OpenAI-compatible (Mantle) preset, then a native ConverseStream adapter with SigV4 and IAM / SSO profiles | [#91](https://github.com/samkerrcode/opengent/issues/91), [#92](https://github.com/samkerrcode/opengent/issues/92), [#93](https://github.com/samkerrcode/opengent/issues/93) |
| | Azure AI Foundry presets with API key and Entra ID auth | [#94](https://github.com/samkerrcode/opengent/issues/94) |
| | Databricks AI Gateway presets with PAT, U2M and M2M auth | [#90](https://github.com/samkerrcode/opengent/issues/90) |
| | Shared provider auth: one auth layer for every adapter, OAuth sign-in, custom headers with keychain secrets | [#83](https://github.com/samkerrcode/opengent/issues/83), [#88](https://github.com/samkerrcode/opengent/issues/88), [#89](https://github.com/samkerrcode/opengent/issues/89), [#84](https://github.com/samkerrcode/opengent/issues/84) |
| **Privacy** | Encrypted chats: a password lock per chat, encrypted at rest | [#201](https://github.com/samkerrcode/opengent/issues/201) |
| | Security policies: mask phone numbers, SSN/TIN and email addresses before a prompt leaves the app, and restore them in the reply | [#202](https://github.com/samkerrcode/opengent/issues/202) |
| **Tools** | Web search over free, configurable sources and APIs | [#203](https://github.com/samkerrcode/opengent/issues/203) |
| | Image generation, with automatic detection of capable models | [#204](https://github.com/samkerrcode/opengent/issues/204) |
| **Install** | The CLI in the release downloads and inside the installers | [#65](https://github.com/samkerrcode/opengent/issues/65), [#97](https://github.com/samkerrcode/opengent/issues/97) |
| | Homebrew and winget | [#101](https://github.com/samkerrcode/opengent/issues/101), [#102](https://github.com/samkerrcode/opengent/issues/102), [#103](https://github.com/samkerrcode/opengent/issues/103) |
| | A Linux CLI | [#98](https://github.com/samkerrcode/opengent/issues/98) |
| **Command line** | Add MCP servers from the terminal | [#62](https://github.com/samkerrcode/opengent/issues/62) |
| **Rust SDK** | Publish the runtime as a public agent SDK (`opengent-core`, `opengent`) on crates.io | [#60](https://github.com/samkerrcode/opengent/issues/60), [#99](https://github.com/samkerrcode/opengent/issues/99), [#100](https://github.com/samkerrcode/opengent/issues/100) |

More ideas at earlier stages are in [open feature requests](https://github.com/samkerrcode/opengent/issues?q=is%3Aissue+is%3Aopen+label%3A%22feature+request%22).
Have one of your own? Open a [feature or enhancement request](https://github.com/samkerrcode/opengent/issues/new/choose);
[CONTRIBUTING.md](CONTRIBUTING.md) explains how proposals are approved.

## Contributing

OpenGent is **human-designed and AI-led**. The architecture and features are directed by the
maintainer, and most code is written and reviewed with frontier AI models, which are also
recommended for contributors. Contributions are welcome on **approved issues only** — read
[CONTRIBUTING.md](CONTRIBUTING.md) before opening a PR, and follow the
[Code of Conduct](CODE_OF_CONDUCT.md). Looking for a place to start? Try an issue labeled
[good first issue](https://github.com/samkerrcode/opengent/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22).

### Build from source

**Prerequisites:** Rust (via [`rustup`](https://rustup.rs), which installs the version pinned
in `rust-toolchain.toml`), Node 24 LTS (`nvm use` reads `.nvmrc`), and the
[Tauri system dependencies](https://v2.tauri.app/start/prerequisites/) for your OS — Xcode
Command Line Tools on macOS; MSVC Build Tools + WebView2 on Windows.

```sh
git clone https://github.com/samkerrcode/opengent.git && cd opengent
npm install
npm run tauri:dev      # run the app with hot reload
npm run verify         # line endings, svelte-check, vitest, cargo fmt/clippy/test (PR gate)
```

More development commands:

```sh
npm run gen:types                                  # regenerate TS bindings after changing #[derive(TS)] types
cargo test -p agent-core -- --ignored              # live tests (keychain; MCP needs the env var below)
OPENGENT_TEST_MCP_COMMAND="npx -y @modelcontextprotocol/server-everything" \
  cargo test -p agent-core live_stdio_probe -- --ignored
node scripts/dev/mock-openai-server.mjs            # fake OpenAI / xAI server at http://localhost:8787/v1
node scripts/dev/mock-gemini-server.mjs            # fake Gemini server at http://localhost:8789/v1
node scripts/dev/mock-anthropic-server.mjs         # fake Anthropic server at http://localhost:8790/v1
node scripts/dev/mock-mcp-server.mjs               # stdio MCP server for manual testing
node scripts/dev/mock-mcp-server.mjs --http 8788   # same server over Streamable HTTP at /mcp
node scripts/dev/mock-mcp-server.mjs --many 50     # pad the catalog to test on-demand loading
OPENGENT_DATA_DIR=/tmp/og ./target/release/opengent-desktop   # run against an alternate data root
OPENGENT_LOG=debug npm run tauri:dev                          # tracing filter
cargo build -p opengent-cli --release                         # headless CLI: ./target/release/opengent help
```

Environment variable names derive from the product slug, so they follow a rename of
`product.json`. The mock servers' models, keys and options are listed in
[AGENTS.md](AGENTS.md#commands).

Release installers are built by `.github/workflows/release.yml`, so a local
`npm run tauri:build` (bundle in `target/release/bundle/`) is rarely needed. If you do run it,
the DMG step can fail when a previous build's image is still mounted (`hdiutil detach`); the
`.app` itself is unaffected.

### Architecture

```
Svelte UI  ──typed commands / ordered Channel──▶  Tauri host (src-tauri)    opengent CLI (crates/cli)
                                                      │                         │
                                                      ▼                         │
                                             agent-core (Rust, no UI deps) ◀────┘
                                             ├── config      product identity, data root
                                             ├── domain      ids, messages, run events
                                             ├── agent       run launcher, coordinator, context, tool loop
                                             ├── agents      user agents, schedule math
                                             ├── providers   ModelProvider trait + adapters
                                             ├── storage     SQLite (WAL), migrations, attachments
                                             ├── settings    app-wide preferences
                                             ├── pdf         PDF page rendering (OS engine)
                                             ├── secrets     SecretStore (Keychain / Cred. Manager)
                                             ├── http        shared rustls client
                                             ├── mcp         rmcp client (stdio, Streamable HTTP)
                                             ├── native      built-in file tools, per-chat workspace
                                             ├── sandbox     run_command launch path, sandbox backends, network proxy
                                             └── artifacts   show_chart, show_canvas: specs, snapshots
```

Design rules (contributor conventions live in [AGENTS.md](AGENTS.md)):

- **One identity source.** `product.json` defines the display name, slug, data directory,
  bundle identifier and version. A build step propagates it to Rust (`build.rs`), the frontend
  and the Tauri bundle; the name is not hardcoded anywhere else.
- **Rust owns the truth.** The webview holds view state only. It has no shell, filesystem or
  HTTP capability; everything goes through validated commands.
- **One run path for every host.** The desktop app, its scheduler and the command line all
  start runs through the same launcher in `agent-core`, so permissions and behavior are
  identical with or without a window.
- **Ordered streaming with backpressure.** Run events carry a schema version and a monotonic
  sequence number, are coalesced (~30 ms / 2 KiB) before crossing IPC, and are delivered over
  Tauri Channels. A dropped receiver cancels the run.
- **Secrets never leave Rust.** The core hands out opaque `SecretRef`s; values live in the OS
  credential store and are never written to SQLite, logs or IPC responses.
- **Provider-native state is preserved.** Messages are typed content blocks; opaque provider
  continuation data (reasoning items, thought signatures) is kept verbatim and never forwarded
  to a different provider.
- **First-party by default.** External dependencies are reserved for key capabilities, pinned
  to exact versions published ≥ 7 days ago, with minimal feature sets.

### Repository layout

| Path | Purpose |
|---|---|
| `product.json` | Product identity (single source of truth) |
| `scripts/product.mjs` | Generates `src/lib/generated/product.ts` and the Tauri config overlay |
| `crates/agent-core/` | Runtime library; fully testable without a window |
| `crates/cli/` | The `opengent` command line (headless runs on the same runtime and data) |
| `src-tauri/` | Tauri host: `AppState`, IPC commands, scheduler, canvas scheme, webview isolation, capabilities, CSP |
| `src/` | Svelte app: `features/{chat,history,providers,mcp,native,artifacts,agents,settings}`, `lib/ipc`, `lib/state` |
| `src/lib/generated/bindings/` | TypeScript types generated from Rust DTOs by ts-rs (committed; CI checks drift) |
| `scripts/dev/` | Mock OpenAI (Chat Completions + Responses), Gemini, Anthropic and MCP servers for local testing |
| `scripts/notices/` | Third-party notices generated from the lockfiles at build time |
| `docs/` | Feature guide, command-line guide, release & versioning policy, and branding assets |
| `.github/workflows/ci.yml` | macOS + Windows checks and tests on every PR; unsigned release-profile build on pushes to `main` |
| `.github/workflows/release.yml` | Tag-driven installers (universal macOS `.dmg`, Windows `.exe` + `.msi`) as a draft GitHub release |

## License

Licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
Redistributions under Apache-2.0 must keep the [NOTICE](NOTICE) file (section 4(d)).

OpenGent was created by Sam Kerr ([@samkerrcode](https://github.com/samkerrcode)), co-authored
with AI. If you use this code in a paid product, attribution to the original creator is
appreciated, though not required by the licenses.
