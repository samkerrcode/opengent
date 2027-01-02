# Changelog

What changed in each release, newest first. For what the app does today see the
[feature guide](docs/features.md); for what's planned see the
[roadmap](README.md#roadmap); for how versions are numbered see
[docs/releasing.md](docs/releasing.md#versioning).

**Format.** One section per release (`## X.Y.Z — YYYY-MM-DD`), with changes grouped as
*Added*, *Changed*, *Fixed*, *Security* and *Removed* — only the groups a release needs.
Entries are one or two lines, written for users, and start with the area they touch (**Chat**,
**Providers**, **Tools**, **Agents**, **Platform**). Breaking changes are marked
**Breaking**. How a feature works belongs in the feature guide, not here. New entries go
under *Unreleased*.

## Unreleased

### Added

- **Providers**: Anthropic prompt caching. Each request asks Anthropic to keep the chat so far
  for 5 minutes, so the next message or tool step costs less and starts sooner. The token count
  under a reply shows how much was *cached*; its *in* number is the whole prompt, as with the
  other providers (#157).
- **Providers**: Google Gemini prompt caching: repeated parts of a long chat can be cached by Google,
  and the token count under a reply shows how much was cached (#159).
- **Agents**: scheduled runs have a time limit, 2 hours by default, so a stuck one no longer goes
  on unnoticed or holds up other replies. What it wrote is kept and you can continue it. Change
  the limit or turn it off with *Time limit for scheduled runs* in *Settings → General* (#292).
- **Commands**: on Windows, sandboxed commands can use a Python from python.org that is installed
  only for you, without granting its folder. They can read it and its packages, but not its
  `pip.ini` or anything else in `AppData`. If a command finds no Python, the model is told how
  you can install one (#147).
- **Commands**: on Windows, *Settings → Native tools* shows which Python commands use, and warns
  when it's older than yours from the Microsoft Store, which can't run in the sandbox. When a
  package needs a newer Python, the model is told how you can install one (#308).

### Changed

- **Commands**: the app and `opengent run` no longer check at startup whether the sandbox can
  hold commands to the allowed domains. The first command that may use the network does, or
  *Settings → Native tools* when you open it; until the check has passed, no command has
  network. On Windows, the app also no longer starts a network relay when it opens, so the
  first such command takes a few seconds longer to start (#169).
- **Chat**: while a model writes a tool call, the reply now says so (*Creating canvas…*,
  *Writing file…*) instead of looking stuck on **Thinking…**, and three dots show that it is
  still working after a tool's result. `opengent run --json` has a new `tool_call_started`
  event for it (#212).
- **Chat**: each request now repeats the one before it exactly and adds what is new, so
  providers that cache prompts can reuse more of a long chat, and newer Claude models keep
  their reasoning from turn to turn. Long tool results are no longer cut to 2,000 characters
  on the next message. When a chat outgrows the model, old tool results and images are
  reduced before any message is left out, in larger and rarer steps (#155).
- **Chat**: when a chat outgrows the model, long text files attached to older messages are cut to
  their first 2,000 characters before any message is left out, so a large file no longer pushes
  out the conversation. The model can read the rest from the workspace when native tools are on;
  otherwise attach the file again (#124).
- **Chat**: granting a folder, allowing a domain, turning off a tool or continuing a scheduled
  chat yourself no longer changes the start of every later request, so providers can keep
  reusing what they cached. The model is told about the change with your next message
  instead (#156).
- **Platform**: the chat database is upgraded the first time this version opens it. Earlier
  versions can't open it afterwards (#156).
- **Tools**: when more than 32 tools are loaded on demand, the least recently used are unloaded
  down to 24 at once, instead of one with every new tool (#156).

### Fixed

- **Tools**: a local MCP server that is still downloading or starting for the first time is no
  longer stopped after 30 seconds; it now has 5 minutes. Connections shows the elapsed time and
  the command's output, and **Cancel** stops it. Turning off, removing or reconnecting a server
  that is still starting, or quitting the app, now stops its processes at once, and a server
  that fails to start shows its last output (#289).
- **Chat**: tool calls a model makes together are stored together, so later messages no
  longer show them to the model as separate steps (#155).
- **Tools**: when tools load on demand and the limit of 32 loaded tools is reached, using a
  built-in tool no longer makes the next message forget one of the loaded ones (#155).
- **Providers**: a provider that takes more than 15 seconds to start replying, such as Gemini
  under high demand, no longer fails with "timed out connecting". The app now waits for it as
  long as it does between parts of a reply (90 seconds to 3¾ minutes, by provider type), and
  the error says when a server was reached but didn't answer (#279).
- **Tools**: a tool the model keeps calling during a long reply now counts as used, so it is no
  longer unloaded before tools it stopped using (#156).
- **Agents**: a model that takes over as an agent's fallback and can't use tools is now told
  that it has none, also about folders and tools mentioned earlier in the chat (#156).
- **Chat**: if a chat can't be read while a message is being sent, the reply is marked failed
  instead of leaving the chat busy until the app restarts (#156).
- **Commands**: models are no longer told that a domain is allowed when *Blocked domains* closes
  it, nor that they have tools when all of them are turned off (#156).
- **Providers**: a long reply is no longer cut off after a fixed total time (6 minutes on
  OpenAI-compatible servers, 12 to 15 on the others) while the model is still writing, which
  mostly hit slow local models. Only silence ends a reply now, and when a connection breaks
  the error says why instead of just "error decoding response body" (#285).
- **Providers**: a reply from an OpenAI-compatible server or Gemini ends when the provider
  says it is complete, even if the server leaves the connection open (#285).
- **Providers**: the 4 MiB limit on one event of a streamed reply now also holds when the event
  is sent as many lines, so a misbehaving server can't make the app use more and more memory
  (#291).

### Security

- **Chat**: when a server reuses tool-call ids, as some OpenAI-compatible ones do, approval
  buttons and network questions now appear on the card of the call they are for. Before, they
  could appear on an earlier call's card, so you could approve a different call from the one
  shown. Each card also shows its own status and result, live and after reopening a chat, and an
  approval can be answered only once (#278).

## 0.5.1 — 2026-12-28

### Changed

- **Platform**: builds that aren't a release (built from source, CI and test installers) no
  longer look like one. They show their version as `0.5.0+dev`, marked *Unreleased* in the
  sidebar, *Settings → About* (with the commit) and `opengent --version`, and a release
  candidate shows its tag, such as `0.5.1-rc.1` (#245).
- **Commands**: commits made by commands now use the address of the project's GitHub account,
  [opengent-bot](https://github.com/opengent-bot), so GitHub shows them with its name and
  picture instead of an unknown email. Earlier commits keep the old address (#240).
- **Commands**: on Windows, less background work for commands' network relays (#218). One is
  started ahead only when commands may use the network, `opengent run` no longer starts one
  before a command has needed it, and an unused one is removed when the app quits.

### Fixed

- **Commands**: a server's answer is no longer lost when it stops taking a command's request
  early, such as a `413` or `401` to an upload: the command network's proxy now passes the
  answer on whole instead of closing the connection (#233).
- **Commands**: a process that detaches itself from its command no longer keeps a thread and
  a pipe of the app in use for as long as it runs. The app stops reading its output about two
  seconds after the command ends (#112).
- **Commands**: a request to a site whose addresses don't respond now fails after at most 20
  seconds of trying to connect, instead of up to 40 (#170).
- **Commands**: on Windows, the app no longer leaves things behind when it's killed or
  crashes during a command: a suspended PowerShell process, and folders in the chat's
  workspace and the temporary folder. Short `opengent run` calls left some of those folders
  too. Later starts clean up leftover folders, except workspace ones that hold other files
  (#146).
- **Chats**: starting the app while `opengent run` is starting a new chat can no longer delete
  that chat's workspace.
- **Tools**: canvases close to the 512 KB limit, and large files written with `write_file`, no
  longer fail with "malformed arguments". A tool call that really is too large (over 3 MB)
  now tells the model so, and a response with more than 16 MB of them is stopped (#261).

### Security

- **Commands**: Ports on an allowed private address or range now limit it (#172).
  `10.0.0.5:5432` opens only that port; before, commands could reach every port of the
  address through an allowed name. Entries without ports work as before. If a server on your
  network is now refused, add its port to the address entry or remove the entry's ports.
- **Commands**: a command's network proxy now takes connections only from that command
  (#171). Before, another program on the computer could find its port while the command ran,
  use the domains it was allowed and cause questions in the chat.
- **Commands**: before giving commands network, the sandbox check now also makes sure a
  command can't reach your local network directly (#168). If it can, commands get no network.
  On Windows, the app makes one connection to your router for this, and sends it nothing.

## 0.5.0 — 2026-12-20

### Added

- **Tools**: `search_files`, a read-only native tool that finds text in files, or files of any
  type by name, in the chat's workspace and granted folders, all of them unless one is named
  (#123). It works without commands, the same on macOS and Windows, skips hidden and
  git-ignored files unless named, lists files it can't read as text (videos, images) whose
  names match the text searched for, and says when a search was cut short (by results,
  output, files read, folder entries or time). A folder search shows up to 10 matching lines a
  file, so a long document can't hide the rest. A passage past the 60,000 characters of a long
  attachment the model is sent can now be found in its workspace copy. Until you give it a
  permission of its own, it takes the stricter of *Read file*'s and *List files*' in Settings
  and agents, and in a chat their choices can only make it stricter; an agent whose *New
  tools* is *Off* doesn't get it until you turn it on.
- **Chat**: **Export…** on a canvas card saves the page as an `.html` file through the
  system's save dialog, exactly as the model wrote it (#149). Before the first export the
  card explains that the saved page runs outside the app's sandbox when opened in a browser;
  *Settings → Artifacts → Warn before exporting a canvas* brings the notice back. Models are
  now asked to declare UTF-8 in canvases, so exported pages show their text correctly.
- **Commands**: Git commits made by commands no longer fail with *Author identity unknown*
  (#185). By default they list OpenGent as committer, so you can tell them apart in `git log`,
  and are authored by the repository's own identity, OpenGent, or a name and email you choose
  under *Settings → Native tools → Commands → Git commits* (**Use my git settings** fills
  them in from your own git configuration). The app keeps that identity in its own data
  folder, which commands can read but not change; nothing is added to the workspace.
- **Providers**: OpenAI-compatible providers now read each model's context window from what
  the server reports — OpenRouter, the Hugging Face router, vLLM, llama.cpp (and the Llama
  app) and LM Studio — instead of assuming 8K, and learn which models can't call tools from
  OpenRouter, the Hugging Face router and Ollama, so those models are no longer sent tools
  the server rejects. The model picker shows each model's context window and marks models
  without tools, and an agent's fallback model that can't call tools takes over without them.
  Your own context window settings still win (#87).

### Changed

- **Providers**: A model marked offline in the model picker turns green as soon as it starts
  answering again, not only when the reply finishes (#210). After an agent's fallback takes
  over, the fallback is marked as answering and the failed default model stays red.
- **Tools**: When the model addresses a workspace folder or file as if it were a granted
  folder (`@inputs/data.csv`), the error now points it to the workspace path
  (`inputs/data.csv`), so it can retry right away instead of taking a detour (#140).
- **Tools**: With native tools on, a chat's attachments are copied into the workspace's
  `inputs/` folder when a reply starts, and the model is told each one's path there, so it
  reads or edits the attached file instead of writing out a copy of it (#208). Each path
  stays the same for the rest of the chat.
- **Commands**: A `run_command` card, while it waits for approval and afterwards, now shows
  the command as it will run instead of escaped JSON: real line breaks, bash (PowerShell on
  Windows) highlighting, line numbers for scripts, and the working directory and timeout as
  labelled fields. Control, bidi and zero-width characters and unusual spaces are drawn as
  visible markers, as are combining marks that could disguise a letter; letters that could
  pass for ASCII ones (a Cyrillic `а` in a Latin word) are underlined. The command is always
  shown in the order it runs. A **Formatted / Raw** switch on the card shows the full
  arguments as JSON.
- **Commands**: `run_command` now carries its own **Executes** badge, in violet, instead of the
  red *Destructive* one. It still means a command can change or delete files in folders it can
  write to, and its default permission is still *Ask*; *Destructive* is now only shown for MCP
  tools whose server declares them destructive.
- **Commands**: A `run_command` timeout written as a whole number with a decimal point or
  exponent (`45000.0`, `4.5e4`) is now accepted instead of failing the call.
- **Commands**: On Windows, a command that may use the network starts about two seconds
  faster: once a command has used a network relay, the next command's relay is started in the
  background. Each relay still serves only one command.

### Fixed

- **Commands**: A model that writes a granted folder's name into a command (`find @Videos …`)
  no longer gets a confusing *No such file or directory*. The command isn't run or put to you
  for approval, and the model is told to set the command's working folder to `@Videos`
  instead. If the name meant something else there, sending the same command again runs it as
  written. The model's instructions now say how commands reach granted folders (#247).
- **Commands**: In a command's result, recognized paths to granted folders, the workspace and
  the app's data folder are replaced with `@name`, `$WORKSPACE` and `[app data]`. This reduces
  accidental disclosure of local paths (such as your account name) to the model, but is not a
  security boundary. Commands get a `WORKSPACE` variable for writing output to the workspace
  from a read-only folder.
- **Attachments**: PDF pages that render almost entirely white now show a warning on the
  attachment chip before sending (*⚠ page 1 looks blank*). The model is also told that the
  page may be empty or the renderer may have missed its content. This helps spot PDFs saved
  from a web browser, which Windows' renderer can draw as white pages (#69). Attach an
  existing PDF again to check it.
- **Commands**: On Windows, sandboxed commands no longer leave a `sandbox.{…}` folder in
  the workspace's `.home\AppData\Local\Packages` each time they run. Their temporary files
  now go to the workspace's `.tmp` and tools' caches to `.home\AppData\Local`, as documented.
  Before, Windows sent both to a new folder for every command, so caches were never reused
  (#217). Folders left by earlier versions stay until the chat is deleted.
- **Commands**: On Windows, a command that uses PowerShell's own commands (`echo`,
  `Get-ChildItem`, `>` and the like) no longer waits while PowerShell searches every installed
  module for them. On a computer with large modules installed (such as Azure's Az modules),
  that search took about 17 seconds per command, more than half of the default 30-second
  timeout; it now takes a fraction of a second (#164). The network relay for sandboxed
  commands no longer searches either.
- **Commands**: On Windows, when the network relay for a sandboxed command can't be put in
  its job or resumed, its suspended process is now ended instead of left behind for the rest
  of the session (#165).

### Security

- **Tools**: On Windows, commands can no longer change git's hooks or configuration in the
  repositories of a read-write granted folder, which your own `git` would run outside the
  sandbox (#182). A repository a command creates there isn't covered, and an entry that
  appears in a protected place during a command is moved aside to `<name>.blocked`; see the
  feature guide.
- **Platform**: The Vite build tool is updated to 8.3.8 for GHSA-p4f5-76q4-ffq7 (code
  injection through a crafted request to a network-exposed dev server). Released apps were not
  affected: Vite only builds the bundle and its dev server isn't shipped. In development, the
  dev server listens on the network only when `TAURI_DEV_HOST` is set.

## 0.4.0 — 2026-12-10

### Added

- **Platform**: The macOS and Windows installs now include a third-party notices file,
  `licenses/THIRD-PARTY-NOTICES.txt`, with the license texts of every Rust crate and frontend
  package built into the app and the CLI, and of the Rust standard library, SQLite and
  Microsoft's WebView2 loader. It is generated from the lockfiles on every build, which fails
  on a dependency without a recognised license.
- **Platform**: A `NOTICE` file with OpenGent's copyright, which redistributions under
  Apache-2.0 must keep. The macOS and Windows installs carry it in their `licenses` folder, and
  the Windows installers show it on their license page.
- **Chat**: A reply that runs out of tool steps now says so and offers **Continue**, which
  picks the task up in the same chat. The explanation is saved with the reply, so it's still
  there after a reload. Previously such a reply just ended as *Done*.
- **Tools**: *Tool steps per reply* in *Settings → General* (default 25, up to 100), with an
  optional per-agent limit in the agent editor. Scheduled runs of an agent without its own
  limit use at most 8.
- **Platform**: `opengent run` exits with code `4` when the reply stopped at the tool step
  limit, and prints the command that continues it on stderr.
- **Chat**: A reply cut off by a token limit now says what was lost: a tool call that was cut
  off and not run, or reasoning with no answer. The notice is saved with the reply, so it's
  still there after a reload.
- **Tools**: Models can make canvases, interactive pages such as calculators and
  simulations, with the built-in `show_canvas` tool (*Show canvas*). A canvas is saved with
  the chat and turned on and off with charts in *Settings → Artifacts*. `opengent run`
  reports one as a `[canvas]` line.
- **Chat**: Canvases run in the chat. The canvas card's **Run preview** starts the page in a
  sandboxed frame, **Stop** unloads it, and **Source** shows its code as highlighted text.
  The card's maximize button spreads it over the chat area without restarting the page.
  Nothing runs until you click, and only one canvas runs at a time. Where the app can't
  confirm its window is locked down, a canvas shows only its source, with the reason;
  *Settings → General → About* shows this as **Canvas isolation**.
  On macOS, a canvas stuck in a loop no longer freezes the app for good: when the window
  stops answering for 10 seconds while a canvas runs, the app restarts the window's web
  process and reloads it with every canvas stopped.
- **Tools**: On macOS, `run_command` runs in a Seatbelt sandbox, with no opt-in needed:
  commands read only system locations (not the machine's data among them, such as
  `/Library/Preferences` or Homebrew's `var` and `etc`), the workspace and granted folders,
  write only to the workspace and read-write folders, and have no network. The sandbox is
  checked against a test policy before the first command and is reported unavailable if it
  doesn't hold. The *Run commands without a
  sandbox* switch and the **Not sandboxed** badge now appear only where no sandbox is
  available. Models are told what they can't reach and ask you to grant a folder instead of
  probing for it.
- **Tools**: On Windows 11 24H2 and later, `run_command` runs in a BaseContainer, Windows'
  kernel-enforced process sandbox (through Microsoft's MXC SDK), with no opt-in needed and
  the same limits as on macOS, plus no clipboard. It is never run with the weaker isolation
  that changes your folders' permissions. On Windows 10 and earlier Windows 11 versions,
  *Settings* says why there is no sandbox and the opt-in remains.
- **Tools**: On Windows, sandboxed commands can use the network once you turn on **Allow
  network for commands** in *Settings → Native tools → Commands* and confirm. Windows'
  sandbox can't stop them from looking up domain names, which can leak small amounts of
  data, so it's off until you allow it. Ports on this computer are reached only through the
  proxy there.
- **Tools**: Sandboxed commands can reach the domains you allow. Each command gets its own
  proxy, and the sandbox lets it connect to nothing else. Set *Network* in *Settings →
  Native tools → Commands* (*Off*, *Allowed domains only*, or the default *Allowed domains,
  ask about others*) along with allowed and blocked domains for every chat. Each chat or agent
  has its own list in the ⚒ Tools menu → *Native tools* → *Network*.
- **Chat**: When a command tries a domain no list allows, its card asks **Let this command
  reach …?** while the command waits, its time limit paused: *Allow* for the rest of the
  reply, *Always allow* in this chat or for this agent, or *Deny*. Scheduled runs never
  ask; they reach only the allowed domains.
- **Tools**: Commands can reach servers on your home or company network: allow the server's
  name together with its address or range (`192.168.1.20`, `10.0.0.0/8`).
- **Tools**: Network entries can list ports (`db.example.com:5432,5433`,
  `example.com:8000-8100`); without ports they still allow only 80 and 443. Under the new
  collapsed **Advanced** section you can allow services on this computer by port (a local
  database or dev server). Any program can connect to these, database clients included, and
  every other port stays closed.
- **Platform**: `opengent run` asks about such a domain on the terminal and refuses it
  without one or with `--json`.

### Changed

- **Tools**: On Windows, `run_command` starts PowerShell with its execution policy set to
  *Bypass* for that process, so script shims such as `npm.ps1` run whatever the machine's
  policy.
- **Chat**: The cut-off notice now names both causes — the model's output limit or the
  server's context window — and points to the provider's *Context window* setting.
- **Platform**: `opengent run` also exits with code `4` when the reply was cut off by a token
  limit, with a note on stderr.
- **Tools**: The default tool step limit rose from 8 to 25. At the limit, the reply now ends
  after that step's results instead of dropping the calls the model asked for next.
- **Tools**: The chart tool is renamed from `create_chart` to `show_chart` (*Show chart*),
  since it only shows the user a chart and changes nothing. Permissions you set for it in
  Settings, a chat or an agent carry over, and older chats keep showing their charts.
- **Tools**: *Settings → Artifacts* hides the tool permissions while artifacts are off,
  since they have no effect then.
- **Tools**: Models are told that git in a sandboxed command has no identity, and to commit
  with a name and email you give them instead of failing the first commit or inventing one
  (#185).

### Fixed

- **Platform**: Windows PDF page images now stay within their requested dimensions and pixel
  limit on high-DPI displays.
- **Platform**: When the app can't start (for example, its database was made by a newer
  version, or its data folder can't be read), it now shows the error and the data folder in a
  dialog, then quits. Previously it closed with no message.
- **Tools**: A command that reaches one domain over both HTTP and HTTPS at once now asks
  about it once. Previously it could show two identical questions, and if you allowed one and
  denied the other, the allow won for the rest of the reply.
- **Providers**: A tool call cut off by a token limit is never run. Gemini could previously
  run such a call; Anthropic replies sent it to the tool loop, where it failed, and the run
  kept going.
- **Tools**: On Windows, `run_command` now returns PowerShell's errors, warnings and
  `Write-Host` output as plain text, as a console shows them. Previously the model got them as
  serialized CLIXML, which was noisy and used up the output budget.

### Security

- **Agents**: An agent's group-wide *Allow* for native tools no longer covers `run_command`.
  Like *Settings*, it runs commands without asking only when `run_command` itself is set to
  *Allow*. The agent editor never offered this, but a saved agent could hold it (#113).
- **Tools**: Commands (macOS) and file tools can't change git hooks or configuration in a
  granted folder, which your own `git` would run unsandboxed; see #185 for commit identity.
- **Tools**: On macOS, `git` works in sandboxed commands: Apple's tool shims couldn't read
  Xcode's license record or a developer folder chosen with `xcode-select --switch`, and
  Homebrew's git couldn't read its system-wide settings.
- **Tools**: On macOS and on Windows 11 24H2 and later, a failed sandbox check no longer lets
  commands run unsandboxed when **Run commands without a sandbox** is on. Commands are refused
  while *Settings* shows *Check failed*, and the check is retried at most once a minute instead
  of lasting until the app restarts; *Settings* shows the result without a restart. The switch
  now applies only where the sandbox is missing (`sandbox-exec` on macOS, the BaseContainer on
  older Windows).
- **Tools**: A command's proxy decides each domain before looking up its address. It never
  connects to this computer or a cloud metadata address. It reaches a private network
  address only when an allowed entry is that address or its range, so a domain name alone
  can't be pointed at your router. Blocked domains win over every allowed list, on every
  port. A command's result names what it reached and what was refused.
  On Windows, a command can connect only to its own proxy's port: not to other services on
  the computer, the local network or the internet directly.
- **Tools**: On Windows, the *Allow network for commands* dialog, *Settings* and the feature
  guide now say that devices on a private network can connect to a server a command starts
  when Windows Firewall allows its program. A second device reached one on Windows 11 26H2
  (`mxc-sdk` 1.0.1); Windows' sandbox requires this for the proxy, so it can't be turned off
  (#167).
- **Platform**: The app window is hardened ahead of interactive HTML previews: it can no
  longer navigate anywhere but the app itself, WebRTC is off, and engine preconnects and
  DNS prefetching are off (macOS) or sent to a dead-end proxy (Windows). If the web content
  process crashes, the app page reloads instead of staying blank (up to three times a
  minute, so a page that crashes on load doesn't reload forever). Nothing changes in normal
  use: the window makes no network requests of its own.
- **Platform**: Canvases are served only to an isolated frame, from the app's own
  `artifact` scheme, at a link that opens one chat's canvas and is revoked when the frame
  stops, closes or its chat is deleted, with a policy that blocks every network request.
  The window may frame only that scheme, in the platform's own form, and on Windows the app
  page and its frames are now guarded separately: the page can't load a canvas and a frame
  can't load the app.
- **Chat**: The bundled DOMPurify sanitizer is updated to 3.5.0 for CVE-2026-140391 and
  CVE-2026-144292 (`SAFE_FOR_TEMPLATES` bypasses). OpenGent was not affected: it doesn't
  use that option, and it sanitizes HTML strings with `<form>` removed.

## 0.3.0 — 2026-12-03

### Added

- **Tools**: Built-in native tools that work without any MCP server: `read_file`,
  `list_files`, `preview_data` (CSV, TSV, JSON, JSON Lines), `write_file` and `edit_file`.
  Each chat gets a private workspace with copies of its attachments in `inputs/`, and you can
  grant folders from the ⚒ Tools menu or, for agents, the agent editor; a folder is read-only
  until you allow changes, which you confirm in a system dialog. Paths are relative and can't
  leave the workspace or a granted folder; a replaced file keeps its permission bits (and its
  ACL on macOS, its read-only attribute on Windows). Turn them on in the new *Settings →
  Native tools* section, which also sets the default permission and each tool's permission
  for every chat and agent (a tool disabled there stays off everywhere); agents use them only
  when you add them — see the [feature guide](docs/features.md#native-tools--workspace).
- **Tools**: Models can run shell commands with the new `run_command` native tool — bash on
  macOS, PowerShell on Windows — in the chat's workspace, with a 30-second default timeout
  (up to 10 minutes) and the exit code and output returned. There is no sandbox yet, so it
  is off until you turn on *Run commands without a sandbox* in *Settings → Native tools* and
  confirm in a system dialog; a **Not sandboxed** badge then shows on every command card and
  in the ⚒ Tools menu. Commands ask for approval by default, get only a minimal environment
  (no API keys or other app variables), and are stopped together with every process they
  started when they finish, time out or are cancelled. The command line honours the stored
  switch but can't turn it on — see the [feature guide](docs/features.md#commands).
- **Tools**: A finished `write_file` or `edit_file` card shows where the file is on disk, with
  **Reveal in Finder** / **Show in Explorer**, **Copy path** and **Copy cd command**, so you
  can run what the model saved. The path is shown only to you, never sent to the model.
- **Tools**: Models can show charts in a reply. The built-in `create_chart` tool draws a
  line, bar, area, scatter or pie chart below its tool call, from values the model passes
  or, with native tools on, from a CSV, TSV, JSON or JSON Lines file in the workspace. The
  file's rows are copied when the chart is made, so later edits don't change it. Point at a
  chart (or use the arrow keys) to see its values, or open **View data** for a table. An
  empty cell in the file is a break in a line or area, not a line drawn across it, and very
  small values are shown in full rather than rounded to 0. The
  app draws the chart from checked values with no charting library, and the model sees
  only counts and ranges, never the file's data. Charts from a file need `preview_data` set
  to *Allow*, and bar and pie charts take one value per category. On by default; turn it off or change its
  permission in the new *Settings → Artifacts* section or a chat's ⚒ Tools menu; agents use
  it once you add it — see the [feature guide](docs/features.md#charts).
- **Providers**: xAI (Grok) is a native provider type: add a connection with an xAI Console
  API key and pick from the models your key can call, with vision and reasoning flags taken
  from xAI's model listing. Runs use the Responses API statelessly (`store: false`), stream
  replies and tool calls, and replay each turn's encrypted reasoning items from local
  storage so Grok keeps its earlier thinking across turns and tool calls.
- **Platform**: An `opengent` command line for headless use: list models and MCP connections,
  run a prompt or an agent (reply on stdout, or run events as JSON lines), choose a chat's
  servers and tools with `--mcp` / `--tool` / `--no-mcp`, and add, list or remove agent
  schedules. It uses the app's data, keychain entries and stored tool permissions and never
  changes the app's configuration; *Ask* tools prompt on a terminal and are denied
  otherwise. Ctrl-C or a termination signal cancels a run cleanly. It isn't in the release
  downloads yet: build it with `cargo install --path crates/cli --locked` — see the
  [command-line guide](docs/cli.md).
- **Platform**: A Settings dialog for app-wide preferences, opened from *Settings* in the
  sidebar or with ⌘, / Ctrl+,. Its *General* section shows the version, the data folder and
  where secrets are stored; *Providers* and *Connections* are listed there too. Preferences
  are saved in `settings.json` in the data folder; a damaged file is set aside and the app
  starts with defaults.
- **Platform**: Settings → Appearance lets you keep the app in light or dark mode regardless
  of the OS setting, or follow the system (the default). The change applies immediately and
  is remembered.
- **Chat**: Models now know your OS, time zone and when each of your messages was sent, so
  they can answer date and time questions — in chats, agents and scheduled runs. On by
  default; turn it off with *Share environment with models* in *Settings → General*.
- **Platform**: The macOS and Windows installs now include OpenGent's license files
  (`LICENSE-MIT`, `LICENSE-APACHE`) in a `licenses` folder, the Windows installers show the
  license before installing, and the app's macOS info and Windows file properties carry the
  copyright. Notices for third-party dependencies are still to come.

### Changed

- **Chat**: Deleting a chat also deletes its native tools workspace (the files tools wrote
  and the copies of its attachments).

- **Platform**: ⌘, / Ctrl+, opens Settings instead of Providers; Providers is one click away
  in its list and keeps its own sidebar button. Tab now stays inside open dialogs, and closing
  one returns focus to where it was.

- **Chat**: Replies use more of the width in large or maximized windows and on high-resolution
  screens, so code and tables have more room. The default-size layout and the message box are
  unchanged.

- **Platform**: The app and the command line can share the data folder: opening the app no
  longer marks a reply another process is still generating as interrupted, only one reply per
  chat is generated at a time across processes, and a database from a newer version of the
  app is refused instead of used.

- **Agents**: The unattended-run instructions agents receive now cover script and
  command-line runs as well as schedules.

### Fixed

- **Tools**: Clicking a button in the ⚒ Tools menu, such as a connection's expand arrow, no
  longer sends the message you were typing.

- **Chat**: A reply stopped because nobody was listening any more (for example the window
  went away mid-reply) is now saved as stopped rather than interrupted.

- **Tools**: Retrying or editing a message now deletes the charts from the replies it
  replaces, and a chart from a reply that was stopped or failed before the chart was saved
  into it is deleted too. Charts like these that are already stored are removed the next
  time the app or the command line starts.

- **Platform**: `LICENSE-APACHE` now contains the unmodified Apache License 2.0 text; two
  reworded sentences (in the patent and warranty sections) are restored. `LICENSE-MIT`
  credits Sam Kerr and the OpenGent contributors.

### Security

- **Platform**: The bundled `cookie` crate (pulled in by Tauri) is updated to 0.18.3 for
  RUSTSEC-2026-0594 (repeated private-cookie nonces after `fork`). OpenGent was not
  affected: it doesn't enable or use private cookies and never forks.

## 0.2.2 — 2026-11-21

### Fixed

- **Chat**: Display math no longer flashes a red KaTeX parse error while a reply or Thinking
  block is still streaming; an unfinished formula shows as dimmed source and renders as soon
  as its closing delimiter arrives. A reply that was stopped or cut off keeps its unfinished
  formula as dimmed source instead of ending in an error.
- **Chat**: Scrolling up in a streaming Thinking block no longer stalls or snaps back, and
  formulas no longer render scattered or hide surrounding text while it streams. Long,
  math-heavy replies and reasoning stay responsive because only the changed text is redrawn.
- **Chat**: Square roots and other stretchy math symbols (long arrows, wide accents, braces)
  render again; their drawing was being removed by the HTML sanitizer.

## 0.2.1 — 2026-11-19

### Fixed

- **Chat**: On Windows, after a Thinking block collapsed, wheel scrolling could stop short of
  the rest of the reply and snap back to a stuck position until the chat was revisited.
- **Chat**: A horizontal scrollbar no longer flickers in a Thinking block while the model
  streams; indented or code-formatted reasoning now wraps to the block's width.

## 0.2.0 — 2026-11-16

### Added

- **Tools**: Remote MCP connections can sign in with OAuth in your browser (authorization
  code + PKCE, with automatic client registration or your own client ID), or use OAuth
  client credentials. Tokens stay in the OS credential store and refresh on their own.
- **Tools**: Connections and the ⚒ Tools menu show each server's own icon (inline PNG, JPEG
  or WebP only; nothing is downloaded), matched to the light or dark theme.
- **Tools**: A connection shows the instructions its server sends, with a switch to keep them
  out of the system prompt.
- **Chat**: Attach PDFs (up to 32 MiB) by picker or drag-and-drop. The first 20 pages are
  sent to vision-capable models as labeled page images, so layout, tables and scans come
  through; chips show a thumbnail of page 1 and the page count, and the composer shows
  while a PDF is being rendered. Password-protected and damaged PDFs are skipped with a reason.
- **Chat**: Each request carries at most 100 images and about 16 MiB of image data; once a
  chat's history exceeds that, older messages' images and PDF pages are replaced with a
  labeled placeholder instead of the request failing.

### Changed

- **Chat**: Finished reasoning blocks are now labeled **Thoughts** instead of **Thinking**,
  so they read differently from a block that is still streaming (**Thinking…**).
- **Tools**: **Save** in Connections now returns to the start screen; **Save & test** still
  stays on the connection to show the result.
- **Tools**: On/off controls in the ⚒ Tools menu, the agent editor and schedules are now
  toggle switches instead of checkboxes; a switch whose change fails flips back.
- **Tools**: Server instructions are no longer cut off at 600 characters on one line: the
  system prompt keeps their line breaks, up to 2,000 characters per server, cut at a line break.

### Fixed

- **Tools**: A remote server that needs authentication now shows a short message saying what
  to do instead of a raw transport error, and long errors no longer overflow the Connections
  dialog.
- **Tools**: Remote MCP servers such as GitHub's (`api.githubcopilot.com/mcp`) now connect —
  they negotiate the session down from the protocol version the client advertised and then
  rejected every request, so a valid PAT reported only "Transport channel closed".

### Security

- **Chat**: PDFs are parsed and drawn only by the operating system's own renderer
  (CoreGraphics on macOS, Windows.Data.Pdf on Windows), with caps on file size, pages and
  pixels per page; no PDF parser is bundled with the app. The renderer runs in the app's
  process, not a sandbox — see SECURITY.md for what that means.
- **Tools**: Server instructions are now sent to the model as a marked, untrusted block, with
  invisible characters removed, and only for chats and agents that can use that server's tools.
  If a server changes its instructions, or adds them after first connecting without any, they
  are left out until you accept the new version.
- **Tools**: Server icons larger than 512×512 pixels are ignored, so a tiny file can't make the
  app decode a huge image.

## 0.1.2 — 2026-11-15

### Fixed

- **Chat**: On Windows the chat could stop following a streaming reply, leaving the
  scrollbar short of the content. Browser scroll anchoring (Windows only — macOS never had
  it) is now off, and the view re-pins for late growth such as images, math layout and a
  Thinking block collapsing.
- **Platform**: Windows scrollbars are now overlay-style — thin and shown only while
  scrolling — matching how they already behaved on macOS.

## 0.1.1 — 2026-11-14

### Added

- **Chat**: Drag files from the file manager and drop them anywhere on the chat to attach
  them — same rules as the **⌁ Attach** picker, including per-file rejection reasons.
  Drops while the Agents view or a settings dialog is open are ignored with a notice.

### Changed

- **Chat**: Each reasoning step gets its own Thinking block, shown in order between tool calls
  and the answer, instead of one merged block above the reply.

### Fixed

- **Chat**: A Thinking block with wide code or tables no longer grows past the window edge.
- **Chat**: Scrolling up inside a streaming Thinking block is no longer snapped back to the
  bottom; returning to its bottom resumes following.

- **Tools**: The composer's ⚒ Tools menu now stays inside the window when it is small,
  shifting left and shrinking to fit instead of overflowing the right edge or top.
- **Platform**: The window now opens at about 80% of the screen's usable area, centred, instead
  of a fixed 1280 × 820 that overflowed high-DPI screens such as 4K at 300% scaling.
- **Providers**: **Save & test** stays on the form after a successful test so the discovered
  model list is visible; plain **Save** still returns to the picker.

## 0.1.0 — 2026-11-11

First release. It covers roadmap Phases 0–3 (foundation, persistence, OpenAI-compatible
providers, MCP agent loop), agents and schedules, and the first three native providers of
Phase 5. Installers are unsigned; see [installing a release](docs/releasing.md#installing-a-release).

### Added

**Chat**

- Streaming conversations with real run phases, Stop (Esc), Regenerate, copy buttons for
  replies and code blocks, live token usage, and *Jump to latest*.
- Sanitized Markdown with syntax-highlighted code, KaTeX math and a collapsible Thinking
  block for models that expose reasoning. Links open in the system browser.
- Attachments: text files as labeled excerpts and PNG/JPEG/GIF/WebP images for
  vision-capable models (up to 20 files, 2 MiB each), stored as deduplicated,
  content-addressed snapshots.
- Local chat history in SQLite with sidebar search, rename and delete. Replies are saved as
  they stream; a run interrupted by a quit or crash is recovered on the next launch.
- Context budgeting: when history exceeds the model's window the oldest turns are trimmed and
  the reply says so.

**Providers**

- **OpenAI-compatible** provider for any Chat Completions server, with presets for Ollama,
  LM Studio, vLLM / llama.cpp and OpenRouter.
- Native **OpenAI** provider (Responses API, stateless with `store: false`): reasoning
  summaries, encrypted reasoning carried across tool calls, built-in context limits per model
  family.
- Native **Google Gemini** provider (Interactions API, stateless with `store: false`): thought
  summaries, signed thoughts replayed across tool calls, automatic recovery of streams that
  close early.
- Native **Anthropic** provider (Messages API, stateless): adaptive thinking with summaries,
  signed thinking blocks replayed across tool calls, refusals reported so agent fallbacks
  engage.
- **Simulated** provider for trying the app with no account.
- Provider settings: a tile picker of provider types, Save & test with model discovery, API
  keys stored in the OS keychain, and Advanced settings for proxy endpoints, TLS (system /
  pinned CA / skip), context window, image input and token usage.
- Model list per provider with per-model context windows, automatic vision detection, and a
  *shown* toggle to hide models from the pickers.
- Provider continuation state (reasoning items, thought and thinking signatures) is stored
  locally, replayed only to the provider family it came from, and never shown or searched.

**Tools**

- MCP connections over **stdio** and **Streamable HTTP**, with background reconnect, pasted
  `mcpServers` JSON import, secret env/header values in the keychain, and Save & test.
- Per-tool permissions — *Always allow* / *Ask* / *Block* — enforced in Rust at dispatch.
  Access badges (Read-only / Write / Destructive / Unannotated) come from server annotations.
- Scoped permissions: connection settings are the defaults; chats override them from the
  composer's ⚒ Tools menu; agents own their set. A tool disabled in Connections is a hard
  ceiling.
- Approval cards with Allow once / Always allow / Deny and the call's arguments; unanswered
  approvals are denied after 15 minutes.
- Agent loop: model → approval → tool → result → model, up to 8 steps and 16 calls per step,
  with tool cards showing arguments and results.
- Tool loading modes: *All*, *On-demand* (a `find_tools` search tool) and *Auto*.

**Agents**

- Agents: name, description, default and fallback model, instructions, and per-agent tools
  and permissions. Write, destructive and unannotated tools start at *Ask*.
- Fallback model: takes over once per run when the default fails before producing output.
- Schedules: once, every N minutes/hours/days, or weekdays at a local time, with a per-schedule
  policy for missed runs (catch up once, or skip). Runs stream live and accept approvals when
  the chat is open.

**Platform**

- Native desktop app for macOS 12+ and Windows 10+ (Tauri 2, Svelte 5, Rust core), about
  6 MiB, with data under `~/.opengent` and no telemetry.
- Product identity from a single `product.json`.
- Tag-driven release workflow: universal macOS `.dmg`, Windows x64 `.exe` and `.msi`, and
  `SHA256SUMS.txt` on a draft GitHub release, gated on all version fields agreeing.

### Security

- Secrets (API keys, secret env/header values) exist only in the OS credential store and in
  Rust memory — never in the webview, SQLite, settings files or logs.
- The webview has no shell, filesystem or HTTP capability; a strict CSP applies, and external
  links open only `http(s)`/`mailto`/`tel` URLs in the OS default app.
- HTTPS is required for non-loopback endpoints. Neither provider nor remote MCP connections
  follow redirects, so credential headers stay on the configured origin.
- *Always allow* grants are pinned to the tool's definition per scope; a changed schema or
  description reverts the tool to *Ask*.
- Adding a stdio server, or changing its command, working directory or environment, requires
  a native confirmation dialog. Stdio servers get an allow-listed environment and are killed
  with their child processes on disconnect or quit.
- Server-supplied tool metadata and results are treated as untrusted and size-bounded before
  they reach the model.

### Known limitations

See [Known limitations](README.md#known-limitations) in the README.
