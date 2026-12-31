# Security Policy

OpenGent holds API keys, spawns local processes, and lets AI models call tools on your
machine, so security is a core design goal rather than an afterthought. The codebase is
reviewed periodically for security and performance, and security fixes take priority over
feature work.

## Supported versions

OpenGent is pre-1.0. Security fixes land on `main` and ship in the next release; there are no
release branches or backports, so update to the latest release to get them.

| Version                     | Supported |
|-----------------------------|-----------|
| Latest release and `main`   | Yes       |
| Older releases              | No        |

## Reporting a vulnerability

**Please do not open a public issue, discussion, or pull request for security reports.**

Report privately through GitHub: go to the repository's **Security** tab and choose
**Report a vulnerability**
([GitHub docs](https://docs.github.com/en/code-security/security-advisories/guidance-on-reporting-and-writing-information-about-vulnerabilities/privately-reporting-a-security-vulnerability)).

Please include:

- the affected commit or version, and your OS
- steps to reproduce, or a proof of concept
- the impact you observed or expect

OpenGent has a single maintainer, so responses are best-effort. Expect an acknowledgement
within a week. Once a fix lands on `main`, the advisory is published with credit to you
(unless you'd rather stay anonymous).

## Scope

Read the [security model](README.md#security) first. These are the trust boundaries that
matter:

| Boundary | In scope |
|---|---|
| **Secrets** | Any path that leaks an API key, token, or secret env/header value to the webview, logs, SQLite, `mcp.json`, or an unintended endpoint. Secrets should only ever exist in the OS keychain and in Rust memory. |
| **Tool permissions** | Bypassing *Always allow / Ask / Block* enforcement: a tool running without the approval it requires, a blocked tool reaching the model, or an *Always allow* grant surviving a change to the tool's definition. |
| **Process spawning** | Starting or changing a stdio MCP server without the native confirmation dialog, environment leakage beyond the allow-list, or child processes outliving their connection. |
| **Commands** | `run_command` offered or run while native tools are off, while it is disabled in Settings, the chat or the agent, or while no sandbox enforces it and *Run commands without a sandbox* is off; that switch turned on without the native confirmation dialog (from the webview, a settings write or the command line); a command running without the approval its permission requires; an enforcing sandbox silently falling back to an unsandboxed launch; a sandboxed command reading or writing outside what [the macOS sandbox](docs/features.md#the-macos-sandbox) or [the Windows sandbox](docs/features.md#the-windows-sandbox) allows — your home folder, the app's data folder outside its own workspace, a folder that isn't granted, a read-only folder's contents (writes), git's hooks or configuration in a read-write granted folder (on macOS: a `.git` entry; `config`, `config.worktree`, `commondir`, `hooks/`, `info/attributes` inside one, or a submodule's or linked worktree's; or the folders holding them, moved or replaced; on Windows: the same in a repository found there when the command started, other than [what docs/features.md lists as unprotected](docs/features.md#commands), in any spelling of its path or through a link, and a protected entry that appeared during the command left in place after it ends without the result saying so), or the network other than through its own proxy — or escaping it through a process it starts, a link, or a system service; on Windows, a command run with the SDK's ACL-changing fallback (any change to a host folder's permissions) instead of being refused; app environment variables (API keys, tokens, anything beyond the documented allow-list) reaching a command; your own git name and email reaching a command before you saved them under *Git commits* in Settings, read from inside a sandbox, or anything beyond those two values read from your git settings; the app writing commands' git settings anywhere but its own file in its data folder (`command-git/gitconfig`), a sandboxed command changing that file, or your name and email staying in it after you turn *Author commits as me* off; or a command's processes outliving its timeout, cancellation or end — except one that detaches itself from its process group. |
| **Command network** | A sandboxed command reaching a host its [network rules](docs/features.md#network-for-commands) don't allow: a domain on no allowed list or answered *Deny*, a blocked domain (whatever any list says), any domain while network access is *Off*; a DNS lookup made for a domain before it was allowed; the proxy connecting to a reserved address (loopback, link-local or cloud metadata, other special-purpose ranges, or an IPv6 form embedding a non-public IPv4 address) whatever the lists say, or to a private network address that no allowed address or range entry covers, or on a port such an entry leaves out when it lists ports (an allowed name, a wildcard or an answer alone never opens one); a question asked about a private or reserved address or a port on this computer; a command connecting to this computer on a port no allowed `localhost` entry lists, directly or through the proxy (or to its own proxy through itself); another program, or another command, using a command's proxy (other than one started under a copy of that command's sandbox profile); on Windows, a command with network access reaching anything but its proxy's port (another loopback service, the local network, the internet directly); a question shown or answered for a run nobody watches (scheduled, piped or `--json`) instead of a refusal; an answer reaching another run, call or question; a domain saved to a list without the user adding it or choosing *Always allow*; or a model or webview changing a list or the mode other than through the user's own action in Settings or the ⚒ Tools menu. |
| **Webview** | Escaping the CSP or capability set to get shell, filesystem, or network access from the UI. |
| **Network** | Plain HTTP accepted for a non-loopback host, redirects followed on provider or remote MCP connections, or TLS verification bypassed without the user choosing it. |
| **Dependencies** | A known vulnerability in a pinned dependency that is reachable from OpenGent. |
| **Attachments** | A file the user attaches that leads to code execution through OpenGent's own handling, a read or write outside the attachments directory, or memory or disk use beyond the documented limits while it is imported. |
| **Command line** | The `opengent` binary running a tool the app's stored permissions wouldn't (an *Ask* tool without the user's answer, a *Disable*d tool, an *Allow* whose definition changed), creating trust the app didn't grant (a new signature pin, accepted server instructions, a widened chat or agent scope), writing `providers.json` / `mcp.json` / `settings.json`, accepting or printing a secret, or terminal output that lets model or tool text disguise an approval prompt. |
| **Native tools** | A built-in file tool reading or writing outside the chat's workspace and the folders granted to that chat or agent (through `..`, an absolute or drive path, an alias, or a symlink), writing to a read-only folder, a folder switched to read-write without the native confirmation dialog, a granted folder path or a host path reaching the model, a folder path supplied by the webview instead of the native picker, or a built-in tool running when it is turned off or disabled in Settings (which no chat or agent can override), in the chat or for the agent. |
| **Charts** | A chart's `data_file` read outside the workspace and granted folders, or when native tools are off for the run or `preview_data` isn't set to Allow; a value from a chart's data file quoted in a tool error; model-authored chart text rendered as markup or script; a chart shown from an MCP server's result or from another chat; or `show_chart` running when it is turned off or disabled in Settings. |

**Out of scope (by design):**

- What a trusted MCP server does once you've connected it. Tool permissions are a consent
  layer, **not** an OS sandbox, so a stdio server runs with your user account's privileges.
- Unencrypted local chat data. It relies on OS account isolation and disk encryption;
  per-chat encryption is a planned feature.
- Attacks that need an already-compromised user account or a malicious local administrator.
- Host paths in a `run_command` result. The app replaces the workspace, granted folder and
  data folder paths it recognizes ([docs/features.md](docs/features.md#commands)), but that is
  redaction, not a boundary: a command can print a path in a form it doesn't recognize.
  A built-in file tool's own messages showing a host path stay in scope (*Native tools* above).
- What the macOS sandbox allows by design: reading system locations (`/System`, `/Library`,
  `/Applications`, `/usr`, `/opt`, `/etc` and the like, except the data folders
  [listed in docs/features.md](docs/features.md#the-macos-sandbox)), hardware and OS facts,
  the command lines of your other processes (macOS doesn't let Seatbelt hide them), whether
  a path outside the sandbox exists (`stat` fails differently for a missing and a refused
  path), the list of services running in your session (`launchctl print gui/<uid>`), and
  writing files in read-write folders that your own tools may later run outside the sandbox —
  except git's hooks and configuration in granted folders, which it protects; the remaining
  ways (a repository moved in from the workspace, a symlink to one, an embedded bare
  repository, project scripts) are
  [listed in docs/features.md](docs/features.md#commands). Seatbelt is
  undocumented and `sandbox-exec` is deprecated by Apple; a macOS release that changes them
  is re-tested before shipping (see [docs/releasing.md](docs/releasing.md)), and a kernel
  bug that breaks Seatbelt itself is Apple's to fix (report it to us too).
- What the Windows sandbox allows by design: reading Windows, `Program Files`,
  `Program Files (x86)` and `ProgramData`; reading (not writing) a python.org Python installed
  only for you, with everything in its folder except `pip.ini`; reading (not writing) the
  whole registry, `HKEY_CURRENT_USER` included — both can hold tokens, license keys and saved sessions, which
  a command can print into the chat; writing git's hooks and configuration in the
  repositories of read-write granted folders it doesn't protect — one a command creates, one
  past the search's depth or folder limit or in a skipped folder, and an entry that was
  missing at a command's start, until that command ends — which your own `git` later runs
  outside the sandbox ([listed in docs/features.md](docs/features.md#commands)); seeing the
  size and dates of some files it can't read; and listing names, not contents, on the drives
  of the workspace and granted folders — in the home folder and the app's data folder only
  the folders along the way to a grant, up to about 500 hidden folders, those two folders'
  first (see [the Windows
  sandbox](docs/features.md#the-windows-sandbox)). With network for commands allowed (an
  opt-in confirmed in a native dialog), a command can also look up any domain name through
  Windows' DNS client, which the identity-scoped proxy mode the sandbox needs can't turn
  off; a lookup can carry a little data to a name's DNS server. Connections still reach only
  the command's relay and through it the proxy. The same mode gives the command Windows'
  `privateNetworkClientServer` capability, so devices on a Private network can connect to
  a listener the command opens wherever Windows Firewall allows its program (observed from
  a second device on Windows 11 26H2 with `mxc-sdk` 1.0.1); Windows refuses a proxied
  BaseContainer without that capability, so the app can't turn it off. Connections from
  this computer itself are still refused. The BaseContainer API it relies on
  (`CreateProcessSecurityEnvironment`, through Microsoft's MXC SDK) is undocumented; an SDK
  or Windows update is re-tested before shipping (see [docs/releasing.md](docs/releasing.md)),
  and a bug that breaks the BaseContainer itself is Microsoft's to fix (report it to us too).
- What an unsandboxed command does. With *Run commands without a sandbox* on, `run_command`
  runs with your account's full privileges and the workspace, folder and network limits do
  not apply to it; a prompt-injected command is the main risk, and approval (*Ask*, the
  default for this tool) is the safeguard. A process that detaches from its process group
  (Unix `setsid`, for example) can outlive the command.
- What an allowed domain receives. The proxy checks the domain and port a command asks for,
  not what it sends: anything a command can read can go to an allowed domain, including,
  with a wildcard, to subdomains someone else controls. It doesn't inspect TLS (the SNI or
  the HTTP `Host` inside it), so a server or CDN on an allowed domain forwarding requests
  elsewhere is out of its view. Answers in a chat cover the rest of that reply.
- A program made to pass for a command. A command's proxy listens on `127.0.0.1` for as
  long as the command runs and drops connections from anything but that command. On macOS
  it knows the command by its sandbox profile, so a hostile program already running as you
  could copy that profile, start under it and use the proxy, under the same rules. Other
  programs can still find the port and connect, and are dropped unread.
- What the platform does on a command's behalf: on macOS, HTTPS certificate checks run in
  the system's trust services outside the sandbox, which may contact Apple (revocation, for
  example).
- What an allowed private address or range exposes: the ports it lists, or every port if it
  lists none, of every address in it, to any allowed name that resolves there and to
  commands that ask for an address in it.
- What an allowed `localhost` port exposes: the service listening there, to any program a
  command starts, directly (not through the proxy, so not in the command's report).
- Native tools inside what you granted: a read-write folder (and the workspace) can be
  changed or overwritten by the model as permitted, and file contents tools read go to the
  model provider. Another local program swapping a granted folder's contents for a symlink
  at the moment a tool writes is a known race, not an in-scope escape (it needs code
  already running as you). Workspaces have no total size quota.
- What an exported canvas does. A canvas saved with **Export…** is an ordinary HTML file:
  opened in a browser it has that browser's normal permissions (network, scripts and other
  resources from any site, popups, storage), and none of the in-app canvas protections (the
  sandboxed frame, the artifact CSP, tokens, isolation) apply to it. The app says so before
  an export unless the user turned the notice off. The export itself is in scope: a file
  written anywhere but the path picked in the native save dialog, a page other than that
  chat's stored canvas, or the webview supplying the page or the path.

**Untrusted PDFs.** An attached PDF is parsed and rasterized by the operating system's
renderer — CoreGraphics on macOS, Windows.Data.Pdf on Windows — and by nothing else:
OpenGent bundles no PDF parser, runs no script or action a PDF contains, never asks for or
stores a PDF password, and gives the webview only finished page images. The renderer runs
**inside the app's own process**, without an OS sandbox around it. That process holds the
credential-store access and can start MCP servers, so a memory-safety bug in the OS renderer
would run with the app's full privileges — more exposure than opening the same file in a
sandboxed viewer such as Preview. Such bugs are fixed by OS updates; report them to the OS
vendor, and to us if OpenGent's handling makes them reachable or worse.

What is bounded: 32 MiB per file, 20 pages, 1,568 px per page side and about 1.15
megapixels per page. The 30-second time budget is checked only between pages, so it cannot
interrupt the renderer while it opens the document or draws one page: a hostile PDF can keep
one background thread busy indefinitely (the rest of the app stays responsive). Until
rendering moves to a separate, sandboxed helper process with a hard timeout, that is a known
limitation, not an in-scope vulnerability. Pages reach a model provider as images, like any
other image attachment.

## Data handling by provider

OpenGent is the system of record for conversations: chats live only in the local SQLite
database, and every provider is driven **statelessly**. The full, locally held history is
sent with each request, and no server-side conversation features are used — no stored
responses or interactions, no `previous_response_id`-style chaining, no background runs,
batches or file uploads.

A request carries what you write and attach, and what tools return to the model: file
contents native tools read and command output. A command can read the git name and email you
save under *Settings → Native tools → Commands → Git commits* (by default commands commit as
OpenGent, and nothing of yours is given to them), so they can reach the provider that way.
They are kept in one file in the app's data folder, which commands can read but not change,
and removed from it when you turn the setting off.

A message you send may also carry a note on the tools and permissions the model had with it:
the aliases of granted folders (never their paths) and whether they are read-only, how
commands run and the domains they may reach, the names of connected servers and of disabled
tools, and whether anyone is watching. These notes are stored locally with the chat and sent
again as part of its history, also after you switch the chat to another provider. Taking away
access changes what the model can do from then on, but doesn't remove earlier notes; start a
new chat, or delete this one, if a provider shouldn't see them.

What still differs between providers is **who processes a request and what they may keep
afterwards**. OpenGent groups that into four levels. They are this project's shorthand for
data exposure, not certifications — a formal compliance requirement (SOC 2, HIPAA, GDPR, a
ZDR contract) is settled between you and the vendor.

| Level | Name | What it means |
|---|---|---|
| **1** (highest) | Private | The model runs on your machine or on infrastructure you control. No third party receives, processes or stores a chat. |
| **2** | Hosted, zero retention | A vendor processes each request, under a zero-data-retention (ZDR) arrangement between your organization and that vendor: nothing is kept once the response is returned. |
| **3** | Hosted, stateless | A vendor processes each request and stores no conversation through the API, but its standard terms still apply — typically time-limited logs for abuse monitoring. |
| **4** | Hosted, unverified | A third-party gateway or server whose retention, and that of whatever it forwards to, OpenGent can't know. |

| Provider | Processed by | How OpenGent calls it | Default level | Best level available |
|---|---|---|---|---|
| **Local model** — Ollama, LM Studio, vLLM, llama.cpp via *OpenAI-compatible* on loopback or your own network | You | Chat Completions, stateless | **1** | **1** |
| **Simulated** | Nobody (no network) | — | **1** | **1** |
| **OpenAI** | OpenAI | Responses API with `store: false` | 3 | **2**, once OpenAI has approved ZDR for your organization |
| **Anthropic** | Anthropic | Messages API (stateless by design) | 3 | **2**, with a ZDR arrangement for your organization — see the model exceptions below |
| **Google Gemini** | Google | Interactions API with `store: false` | 3 | 3 with an AI Studio key, the only credential supported — Google's documented ZDR path is Vertex AI, which OpenGent doesn't support |
| **xAI** | xAI | Responses API with `store: false` | 3 | **2**, with Zero Data Retention turned on for your xAI team (a team admin can enable it in the xAI Console where offered) |
| **Hosted gateway** — OpenRouter or another *OpenAI-compatible* service | The gateway and the vendors behind it | Chat Completions, stateless | 4 | Whatever the gateway's terms and routing guarantee |
| **Company gateway** — an *OpenAI-compatible* endpoint your organization runs | Your organization, plus anything it forwards to | Chat Completions, stateless | Set by your organization | **1** when it serves internal models only |

Per provider:

- **OpenAI.** Every request sends `store: false`, so no response or conversation item is
  stored for later retrieval. Encrypted reasoning items are returned to the app and replayed
  from local storage instead of being referenced by id, which is the pattern a ZDR
  organization needs. OpenAI caches long prompts by itself: it keeps a processed form of the
  prompt so the chat's next request can reuse it. According to
  [OpenAI](https://developers.openai.com/api/docs/guides/prompt-caching#data-retention), that form
  may be stored encrypted on its GPU servers for up to 24 hours, is not shared between
  organizations, and is compatible with ZDR. OpenGent doesn't ask for a longer or shorter time.
  Requests to models before GPT-5.6 also carry a random id for the chat (`prompt_cache_key`), so
  they reach the same cache.
- **Anthropic.** The Messages API keeps no conversation state, so there is no `store` flag to
  set; the adapter also uses none of the features that store content server-side (batches,
  file uploads, Anthropic-hosted tools). It does use prompt caching: every request asks
  Anthropic to keep a processed form of the prompt — system prompt, tools and the chat so far —
  for 5 minutes, renewed each time it is used, so the next request can reuse it. According to
  [Anthropic](https://platform.claude.com/docs/en/build-with-claude/prompt-caching#data-retention),
  that form and its hashes are held in memory only, never stored at rest, deleted promptly after
  they expire, and never shared between organizations. It can't be turned off in OpenGent. ZDR
  is an organization-level arrangement with Anthropic, and everything OpenGent uses, caching
  included, is eligible for it, with two model-specific caveats: Claude Fable and Mythos models
  and Claude Opus 5.6 require 30-day retention and reject requests from ZDR organizations that
  Anthropic hasn't cleared for them, and thinking blocks from Claude Sonnet 5.5 and Haiku 5.5
  only work for the account that produced them.
- **Google Gemini.** Every request sends `store: false` — the Interactions API stores
  conversation state *by default*, so this opt-out is what keeps chats out of Google's stored
  state. Recovering a dropped stream may ask Google for the remainder of the same in-flight
  response; nothing is read back from earlier turns. Per
  [Google's ZDR documentation](https://ai.google.dev/gemini-api/docs/zdr), paid usage is not
  used for training, but prompts and responses are logged for a limited period for abuse
  monitoring with no opt-out; billed projects additionally log requests in AI Studio for up
  to 55 days by default (adjustable to 7). Google's documented route to guaranteed ZDR is
  Vertex AI, which the adapter doesn't support. The other retention sources Google lists —
  Search/Maps grounding (30 days), the File API, explicit context caching and Live API
  session resumption — are features OpenGent doesn't use.
- **xAI.** Every request sends `store: false`, so no response is stored for later retrieval
  and `previous_response_id` chaining is never used. Encrypted reasoning items are returned
  to the app and replayed from local storage instead of being referenced by id, which is the
  pattern a ZDR team needs. `store: false` does **not** stop xAI's
  [audit retention](https://docs.x.ai/developers/faq/security): by default xAI keeps all API
  requests and responses, encrypted at rest, for 30 days for abuse review. Only team-level
  Zero Data Retention removes that, and it applies to every key on the team. The adapter uses
  none of the features ZDR disables or that hold data server-side: files, batches,
  Collections and xAI-hosted tools (web/X search, code execution) stay off. xAI caches prompts
  by itself so the chat's next request can reuse them; its
  [documentation](https://docs.x.ai/developers/advanced-api-usage/prompt-caching) says entries can
  be dropped at any time, but not how long they are kept at most. Every request carries a random
  id for the chat (`prompt_cache_key`), so they reach the server that holds its cache.
- **OpenAI-compatible.** Stateless by protocol: the app sends only the request body. What the
  other side keeps is that server's policy. For the strongest guarantee, use a local model.

In every case:

- "Stateless" and `store: false` mean **no API-level storage**. A vendor's own logging,
  abuse monitoring or legally mandated retention still applies under its data-usage terms and
  your account settings. Level 2 needs an agreement with the vendor; the app can't grant it.
- Besides the conversation, each request carries a small environment snapshot unless
  *Share environment with models* (Settings → General) is off: the OS name and version, the
  time zone, and the local send time of every user message in the chat (so turning it on in
  an existing chat also sends earlier messages' send times). It is produced by the app, not
  by a tool; no hostname, username or paths are included. A configured fallback provider
  receives the same data. With the setting off, nothing is collected or sent.
- The random chat id sent to OpenAI and xAI for caching is made for that purpose only and stored
  with the chat. It isn't the id the app uses for the chat, says nothing about you, the title or
  the content, and is deleted with the chat. It does tell the provider which requests belong to
  the same chat, as the repeated history already does.
- Provider continuation state that must be replayed on the next turn (OpenAI and xAI
  encrypted reasoning items, Gemini thought signatures, Anthropic thinking signatures) is
  stored locally
  with the message it came with, never crosses IPC or appears in search, and is only sent
  back to the provider family that issued it.
- The webview makes no network requests of its own and can't leave the app: every frame's
  navigations are limited to the app origin, the artifact scheme and empty documents.
  WebRTC is off; engine preconnects and DNS prefetching are off on macOS, and on Windows
  all WebView2 traffic goes to a dead-end loopback proxy. These are checked at startup;
  if any can't be confirmed, model-authored HTML won't run on that machine.
- Model-authored HTML (a canvas) is stored with its chat and served only by the app's
  `artifact` scheme, to a sandboxed frame, under a CSP that blocks every network request.
  Each URL carries a token minted when the user starts that canvas: it opens only that
  chat's canvas, lives in memory only, and is revoked when the frame stops or unmounts,
  when the chat is deleted, after a few hours at most, and whenever isolation is revoked.
  Tokens are never logged.
- A canvas runs only when the user clicks **Run preview**, never on arrival, reopen or
  scroll, and one at a time. Its frame is exactly `sandbox="allow-scripts"` (an opaque
  origin: no same-origin access, popups, top navigation or forms). Stop, leaving the chat,
  or starting another canvas removes the frame and revokes its token; when the host revokes
  every grant (isolation revoked, or a WebView2 process ended), the app also unloads the
  running frame. The Source view never hands the page to an HTML parser: the highlighter's
  escaped output is tokenized strictly and rebuilt from text nodes and spans. While the
  startup check is unconfirmed or failed, Run preview is unavailable and only Source is
  offered; the status and reason are shown in *Settings → General → About*.
- **Export…** saves a canvas without running it: the webview sends only the chat and canvas
  ids, Rust reads the page from storage (refusing anything that isn't that chat's canvas) and
  writes it byte for byte to the path the native save dialog returns, which asks before
  replacing a file. It goes through a temp file beside it, so a failed write leaves an
  existing file unchanged. The webview never supplies the page or a path and never sees the path.
- Provider traffic originates in Rust, never the webview. API keys live in the OS keychain.
  HTTPS is required for non-loopback endpoints unless the user explicitly opts out, and
  redirects are never followed.
- Remote MCP OAuth (sign-in and client credentials) runs in Rust. It contacts the server's
  advertised authorization server for metadata, client registration and tokens, always
  sends the MCP server URL as the token `resource`, and never follows redirects. Browser
  sign-in uses PKCE and a temporary listener bound to `127.0.0.1` only, which accepts just
  the redirect carrying the expected `state`, reflects nothing back, and closes after the
  sign-in or 5 minutes. Tokens and client secrets live in the OS keychain (split into chunks
  where the store limits entry size), never in `mcp.json`, SQLite, logs or IPC; the webview
  never sees the authorization URL or a token.
- MCP servers are separate from model providers: a tool call sends its arguments to that
  server, and tool results are sent to the model like any other message. A remote MCP server
  is a third party in its own right.
- MCP handshake metadata is untrusted. Server icons are accepted only as inline `data:` PNG,
  JPEG or WebP images up to 16 KiB and 512×512 px, with the type checked by magic number and
  the dimensions read from the image header; the image bytes themselves are passed to the
  webview's decoder unchanged. Icon URLs are never fetched and SVG is not rendered. Server
  instructions are stripped of control and invisible characters, bounded, and sent to the
  model in a delimited block marked as untrusted, only for runs that can call that server's
  tools. They are pinned by hash on first connect — a server that sent none is pinned to
  none — so instructions that are added or changed later are left out of the prompt until
  the user accepts them. Pointing a connection at a different command, directory or URL clears the pin
  (the next connect counts as a first connect), and users can turn instructions off per
  connection. This limits, but can't eliminate, prompt injection by a server —
  tool permissions remain the enforcement layer.
- The `opengent` command line sends exactly what the app would for the same chat: the same
  providers, request shape, environment setting and network posture (redirect-free clients,
  the OS trust store). It reads API keys and OAuth tokens from the OS keychain like the app —
  on macOS a new or rebuilt unsigned binary asks for keychain access again — and never takes
  a secret as an argument, so none ends up in shell history or process listings. It never
  prints secrets, and leaves `providers.json`, `mcp.json` and `settings.json` untouched: it
  honors the *Allow* settings, signature pins and accepted server instructions the app
  stored, but can't create any. Without a terminal to ask on, *Ask* tools are denied, so a
  piped or scripted run executes only tools the user already set to *Allow* (with an
  unchanged definition) and only stdio servers whose launch was confirmed in the app.
