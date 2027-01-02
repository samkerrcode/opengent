# Feature guide

Everything OpenGent can do today, organized by where you find it in the app. This is the
reference for **what exists and how to use it**. It is not a history: what changed and when is
in the [changelog](../CHANGELOG.md), what's planned is on the [roadmap](../README.md#roadmap),
and the security model is in [SECURITY.md](../SECURITY.md).

Each feature is described the same way:

| Part | Answers |
|---|---|
| **What** | What the feature does, in a sentence or two |
| **How to use** | Where it is in the app and the steps to use it |
| **How it works** | Behavior worth knowing: what is stored, what is sent, what happens in edge cases |
| **Limits** | Caps, unsupported cases and known gaps |

## At a glance

| Area | Feature | In short |
|---|---|---|
| [Chat](#chat) | [Conversations](#conversations) | Streaming replies with Stop, Regenerate, copy and live token usage; a reply cut off by a token limit says so and what was lost |
| | [Rich rendering](#rich-rendering) | Sanitized Markdown, code highlighting, KaTeX math, reasoning blocks |
| | [Attachments](#attachments) | Text files, images (PNG, JPEG, GIF, WebP) and PDFs in a prompt — picker or drag-and-drop |
| | [History & search](#history--search) | Chats saved locally, searchable, recovered after a crash |
| [Models & providers](#models--providers) | [Provider types](#provider-types) | OpenAI, Google Gemini, Anthropic, xAI, any OpenAI-compatible server, Simulated |
| | [Provider settings](#provider-settings) | Add, test and manage connections; keys go to the OS keychain |
| | [Model list & hiding](#model-list--hiding) | Discovered models with their context windows and tool support, per-model overrides, hide the ones you don't use |
| | [Reasoning continuity](#reasoning-continuity) | A model's reasoning carries across tool calls |
| | [Environment context](#environment-context) | Models know your OS, time zone and when each message was sent |
| [Tools](#tools-mcp-connections) | [Native tools & workspace](#native-tools--workspace) | Built-in file tools in a private per-chat workspace and folders you grant — no MCP server needed; cards show where a saved file is, with Reveal, Copy path and Copy cd command |
| | [Searching files](#searching-files) | `search_files` finds text in files, or files by name, in the workspace and granted folders — no commands needed, the same on macOS and Windows |
| | [Commands](#commands) | `run_command` runs shell commands in the chat's workspace — in a sandbox on macOS and on Windows 11 24H2 or later; elsewhere, without one and only after you opt in. Their git commits need no setup and are marked as the app's |
| | [Network for commands](#network-for-commands) | Sandboxed commands reach only the domains you allow, through the app's proxy; in a chat you're asked about any other domain while the command waits |
| | [Charts](#charts) | Line, bar, area, scatter and pie charts in a reply, from values or a data file |
| | [Canvases](#canvases) | Interactive pages a model writes, such as calculators and simulations; run in a sandbox only when you click **Run preview**, with **Source** to read the code and **Export…** to save it as an HTML file |
| | [Connections](#connections) | MCP servers over stdio or Streamable HTTP, with OAuth sign-in or client credentials |
| | [Tool permissions](#tool-permissions) | *Allow* / *Ask* / *Disable* per tool, enforced in Rust |
| | [Scopes](#permission-scopes) | Defaults per connection, overrides per chat, own set per agent |
| | [Approvals](#approvals) | Allow once / Always allow / Deny on a card showing the arguments; commands shown highlighted, exactly as they run |
| | [Tool loading](#tool-loading) | All, on-demand (`find_tools`), or automatic |
| [Agents](#agents) | [Agents](#agents) | Reusable role with models, instructions and its own tools |
| | [Fallback model](#fallback-model) | A second model takes over when the first can't start |
| | [Schedules](#schedules) | Run an agent once, on an interval, or on weekdays, with a time limit |
| [Command line](#command-line) | [`opengent`](#command-line-opengent) | List models and connections, run prompts and agents, manage schedules from a terminal |
| [Settings](#settings) | [Settings dialog](#settings-dialog) | App-wide preferences and About details (the version, marked *Unreleased* on builds that aren't a release) in one dialog, ⌘, / Ctrl+, |
| [Privacy & data](#privacy--data) | [Local data](#local-data) | Everything under `~/.opengent`; no account, no telemetry |
| | [Secrets](#secrets) | API keys and tokens only in the OS credential store |
| [Appearance](#appearance) | [Activity indicator & theme](#activity-indicator--theme) | Live run phases, System / Light / Dark theme setting, reduced motion |
| | [Window size](#window-size) | Opens at about 80% of the screen, centred, at any display scaling; replies widen in large windows |

Keyboard shortcuts: **⌘N / Ctrl+N** new chat · **⌘, / Ctrl+,** settings · **Esc**
stop the current reply or close a dialog · **Shift+Enter** new line in the composer.

---

## Chat

### Conversations

**What.** A conversation with the model you pick, streamed token by token. Each reply shows
its real phases — generating, awaiting approval, calling a tool — as they happen.

**How to use.**

- Type in the composer and press Enter. Choose the provider and model in the composer's model
  picker; the choice applies per message, so you can switch models mid-chat.
- **Stop** (or Esc) cancels a reply. **Regenerate** retries the last one.
- Copy a whole reply with the button under it, or a single code block with the button on the
  block.
- Scroll up at any time to read earlier text while a reply streams; **Jump to latest ↓** (or
  scrolling back to the bottom) resumes following.
- Click a chat's title to rename it.

**How it works.** The chat history is held locally and the model receives it on every turn.
Each request repeats the one before it and adds what is new, so a provider that caches prompts
can reuse the part it has already read. That includes changes you make during a chat, such as
granting a folder, allowing a domain or turning off a tool: the model gets a short note about
the change with your next message, and what it was told before is left as it was. You don't see
these notes in the chat. Some changes still make the provider read the chat again: switching
the model, adding or removing tools, editing an agent's instructions, a connected server's
instructions coming or going, and changing *Share environment with models*. The notes are
stored with the chat and sent again with it, like the rest of its history, also to another
provider if you switch: taking away a folder or a domain changes what the model can reach from
then on, not what the chat already told it. They name folders by their alias, never their path.
When the history no longer fits the model's context
window, or shortening long tool results would free more than half of the room for it, the
chat is trimmed: long tool results and text attachments are shortened and images left out,
oldest first, and only if that isn't enough are the oldest turns left out, with an "older
messages were left out" notice. Trimming frees about a third of the room at once, so it happens now and then rather
than on every message, and what was left out stays out. Token usage is shown when the provider
reports it. A streaming caret marks where the next token will appear, including inside lists,
tables, blockquotes and code blocks.

The dot beside a model in the picker shows whether it answers: red after a reply to it failed,
green again as soon as the model starts its next reply (the first text, thinking or tool call),
red again if that reply then fails. Stopping a reply doesn't turn it red. Opening the picker
also checks that each provider's server is reachable.

A reply cut off by a token limit ends with *Response was cut off: the model reached its
output limit or the server's context window*. Local servers report both the same way, so a
cut-off reply on a local model often means the server serves a smaller context than the
provider's *Context window* setting — lower the setting to match the server. The notice also
says what was lost: *A tool call was cut off and not run* (the call's arguments were
incomplete, so it was dropped instead of run), or *The model was still thinking when it was
cut off* (the reply has reasoning but no answer). The notice is saved with the reply and is
still there after a reload or restart.

**Limits.** One reply at a time per chat. Turns are left out whole; there is no
summarization of older history yet. Trimming happens when you send a message, not during a
reply, so a reply that runs many tools with large results can still outgrow the window.
Switching to a model with another context window, or changing the tools or an agent's
instructions, can move the point where the chat is trimmed.

### Rich rendering

**What.** Replies render as Markdown: headings, lists, tables, links, syntax-highlighted code
blocks, and math via KaTeX (`$…$`, `$$…$$`, `\(…\)`, `\[…\]` and math fences). Models that
expose reasoning get collapsible reasoning blocks inline with the reply, one for each
reasoning step, in the order they happened (for example: thinking, tool call, thinking, answer).
Each block is labeled **Thinking…** while the model reasons and **Thoughts** once it's done.

**How it works.** Rendering is sanitized: raw HTML in model output is disabled and the result
is filtered again before display. Links open in your default browser — the app window never
navigates. A reasoning block is open while the model reasons and collapses once it moves on to a
tool call or the answer. Long reasoning scrolls inside the block and follows the newest text;
scroll up inside it to read earlier reasoning, and scroll back to its bottom to resume
following. Code in a reasoning block wraps to the block's width; in replies, wide code scrolls
sideways inside its block, and wide tables and display math scroll sideways in both. A formula
whose closing delimiter hasn't arrived yet shows as dimmed source and renders as math once it
does — including when a reply ends mid-formula after being stopped or cut off. A complete
formula that's still invalid shows a parse error. Saved chats reopen with the same layout.

**Limits.** No raw HTML, embedded media or diagrams. What appears in a reasoning block depends
on the provider: some send full reasoning, most hosted models send a summary.

### Attachments

**What.** Attach text files, images and PDFs to a message. Text is included in the prompt
as labeled excerpts; images go to models that can see them; PDFs are sent as pictures of
their pages, so the model sees layout, tables, charts and scans as well as the words.

**How to use.** Click **⌁ Attach** and pick up to 20 files, or drag files from your file
manager and drop them anywhere on the chat — an overlay confirms the drop while you hover.
Dropped files follow the same rules as picked ones. Attached files appear as chips (images
as thumbnails, PDFs with a small picture of page 1 and their page count) in the composer and
in the sent message. While a PDF is being turned into page images the composer says so
(*Rendering report.pdf…*). Files that can't be used are skipped individually, each with a
reason. Drops are ignored while the Agents view or a settings dialog is open.

| Kind | Accepted | Notes |
|---|---|---|
| Text | Any UTF-8 text file | SVG counts as text |
| Images | PNG, JPEG, GIF, WebP | Needs a vision-capable model |
| PDFs | Any PDF that opens without a password | Needs a vision-capable model; the first 20 pages are sent |
| Not yet | HEIC/HEIF, BMP, TIFF, Office and other documents, non-UTF-8 text | Skipped with a reason |

**Which models accept images.** PDFs follow the same rule, because their pages are sent as
images. Decided per provider and model, in this order:

1. **Your setting** — Provider settings → Advanced → *Image input*: *Auto-detect* (default),
   *Supported*, or *Not supported*. Anything other than Auto-detect wins outright.
2. **What the server reports** — detected when you Save & test a provider or refresh its
   models (native providers, OpenRouter, LM Studio, Ollama and llama.cpp report it). Capable models are
   marked "· vision" in the picker.
3. **The model's name** — well-known vision families (GPT-4o and later, Claude 3 and later,
   Gemini, LLaVA, Qwen-VL, Pixtral, Gemma 3 and similar) count as capable even when the
   server says nothing.

**How it works.** Files are copied into `~/.opengent/attachments` when attached, so later
edits to the original don't change the chat. Identical files are stored once. Images and
PDFs are identified by their content, not their extension. Images and PDFs picked while a
text-only model is selected are skipped straight away. If you switch to a text-only model
with images or PDFs pending, they are flagged and Send is blocked until you remove them;
reopening an old chat with images or PDFs on a text-only model replaces each one with a
labeled placeholder rather than dropping it silently.

When [native tools](#native-tools--workspace) are on for the chat, each attachment is also
copied into the chat's workspace (`inputs/`) before the model's first request, and the model
is told where: every attachment it sees carries its workspace path, such as
`inputs/notes.txt`. Asked to change or reuse an attached file, the model works on that copy
instead of writing out the file again. The path stays the same for the rest of the chat.

A PDF is turned into page images once, when you attach it, by the PDF renderer built into
the operating system (CoreGraphics on macOS, Windows.Data.Pdf on Windows), running inside
the app itself. Each page is drawn on a white background at up to 1,568 pixels on its longer
side and about 1.15 megapixels in total — roughly what vision models look at anyway — and
stored next to the original, so every later message in the chat reuses the same images.
Each page reaches the model labeled with its document and page number, so pages from
several PDFs in one message stay apart. The chip shows what will be sent: *PDF · 12 pages*,
or *PDF · pages 1–20 of 57* when the document is longer than the page limit; the model is
told about the cut too. Attaching the same PDF again reuses the stored pages, unless the
earlier import was cut short (see below) or an app update changed how pages are drawn —
then it is rendered again, and earlier messages with that PDF use the new pages too.

A page that comes out almost entirely white is flagged: the chip says so (*⚠ page 3 looks
blank*), and the model is told that the page image may be missing content rather than
being an empty page. Either the page really is empty, or the operating system's renderer
could not draw it. Windows' renderer is known to draw some PDFs saved from a web browser
("Save as PDF") as white pages. If the PDF shows content in another viewer, attach a
screenshot of the page instead.

One request carries at most 100 images and about 16 MiB of image data, counting attached
images and PDF pages together, so a chat full of PDFs stays within what providers accept.
A new message always gets the room it needs: when the allowance is spent, the images of the
oldest messages are left out, with some to spare for the next ones, and the model is told
which attachments were omitted. They stay out; attach a file again to bring it back into view.

A text file is sent with every message, up to its first 60,000 characters, until the chat
outgrows the model's context window and is [trimmed](#chat). Then long text files in older
messages are cut to their first 2,000 characters, oldest first, before any message is left out.
Files in the message you just sent, and files of 2,200 characters or less, are never cut this
way. The model is told that the rest was left out. With native tools on, it can read or
search the copy in `inputs/`; otherwise attach the file again to send it as before, up to its
first 60,000 characters.

**Limits.** 20 files per message. Text files and images: 2 MiB each. PDFs: 32 MiB each.
A text file at the 60,000-character limit is about 20,000 tokens. Once an older one is cut, the
model sees the workspace copy as it is now, with any edits made since, not the original. Reading
it back needs your approval if *Read file* is set to *Ask*, and `read_file` shows only the start
of a very long line, such as minified JSON; `search_files` can still find text in it.
Each image counts as roughly 1,500 tokens of context, and so does each PDF page — a 20-page
PDF is about 30,000 tokens, re-sent with every message until the chat is trimmed, so long
PDFs need a model with a large context window. Only the first 20 pages of a PDF are
sent; split a longer document to cover the rest. Rendering stops early if a PDF takes more
than 30 seconds, keeping the pages finished by then; the time is checked between pages, so
a single very complex page can take longer. Password-protected and damaged PDFs are skipped
with a reason, as are files that do not begin with the PDF marker `%PDF-`. Text in a PDF is
read by the model from the page images, not extracted, so text-only models cannot use PDFs
yet and very small print may be misread. Each PDF keeps its original plus its page images
on disk (typically 2–8 MiB for 20 pages); attachments are not deleted from disk yet, even
when their chat is. A dropped PDF is rendered before the app checks whether the chat's model
can use it. On Linux and other platforms without a built-in renderer, PDFs are skipped.
On Windows, some PDFs come out partly drawn or blank; blank pages are flagged, but a page
that is only missing part of its content is not.

### History & search

**What.** Every chat is saved locally as it streams and listed in the sidebar. The app opens
on a fresh chat.

**How to use.** Use **Search chats** in the sidebar to search titles, message text and
reasoning. Rename a chat by clicking its title; delete it from the sidebar.

**How it works.** A reply is saved while it streams, so quitting or crashing mid-reply loses
nothing already received: on the next launch the turn is shown as interrupted and can be
regenerated. Search does not match tool arguments or internal ids.

**Limits.** No export/import, folders or pinning yet. Deleting a chat is permanent and also
deletes its [native tools workspace](#native-tools--workspace).

---

## Models & providers

### Provider types

A **provider** is a saved connection to a model service. You can add several of the same type
(for example personal and work keys).

| Type | Connects to | Key | Reasoning shown | Model limits |
|---|---|---|---|---|
| **OpenAI** | OpenAI Platform (Responses API) | API key | Summaries | Built-in table per model family |
| **Google Gemini** | Google AI Studio (Interactions API) | API key | Thought summaries | Reported by Google |
| **Anthropic** | Anthropic API (Messages API) | API key | Thinking summaries | Reported by Anthropic |
| **xAI** | xAI API (Responses API) | API key | Detailed summaries | Reported reasoning, built-in context table |
| **OpenAI-compatible** | Any Chat Completions server: Ollama, LM Studio, vLLM, llama.cpp, OpenRouter, a company gateway | Optional | When the server streams it | Set by you, or reported |
| **Simulated** | Nothing — built in | None | — | — |

All types support streaming, tool calling (including several calls in one step) and image
input where the model does. More native providers are on the
[roadmap](../README.md#planned-features).

**Slow or unreachable servers.** A server that can't be reached within 15 seconds fails the
reply with *could not connect*. Otherwise the app allows up to 3 minutes (xAI: 3 minutes 45
seconds, OpenAI-compatible: 90 seconds) for the reply to start, and as long again for each
next part of it, before it reports that nothing came. The time for the reply to start includes
connecting and sending the request, so large attachments on a slow connection count towards
it. There is no limit on a reply's total time, except in [scheduled runs](#schedules): a slow
model can keep writing for as long as something keeps arriving. You can stop the reply at any
time.

#### OpenAI

**What.** GPT and o-series models with reasoning summaries, tools and image input.

**How to use.** Create a key at [platform.openai.com](https://platform.openai.com) → *API
keys*. Choose the **OpenAI** tile, paste the key, **Save & test**, then pick a default model.

**How it works.** OpenGent uses the Responses API because OpenAI's newer models restrict or
drop tool calling on Chat Completions. Requests are stateless (`store: false`): the full local
history is sent each turn and OpenAI keeps no conversation. OpenAI doesn't report model
limits, so context windows and output caps come from a built-in table; your own setting
always wins.

**Limits.** API keys only — no Azure OpenAI, organization/project headers or OAuth. OpenAI's
built-in tools (web search, file search, code interpreter, computer use) and structured
outputs aren't offered. Reasoning effort is the model default. A dropped connection fails the
turn. Models newer than the built-in table use your context-window setting, or 8K.
To use Chat Completions against OpenAI instead, add an *OpenAI-compatible* provider with the
same URL.

#### Google Gemini

**What.** Gemini models, and Gemma models served by the Gemini API, with thought summaries,
tools and image input.

**How to use.** Create a key in [Google AI Studio](https://aistudio.google.com) → *Get API
key*. Choose the **Google Gemini** tile, paste the key, **Save & test**, then pick a default
model. 

**How it works.** Requests are stateless (`store: false`): the full local history is sent
each turn and Google keeps no conversation. Thought tokens are counted as output in usage.
If Google's stream closes early on a long reply, OpenGent resumes or retries it once before
reporting an error. Gemini caches repeated prompt prefixes implicitly when consecutive requests 
share a stable `system_instruction`, `tools` list, and leading history; the token count under 
a reply shows how much was cached (`total_cached_tokens`).

**Limits.** AI Studio API keys only — no Vertex AI, OAuth or application default
credentials. Google's built-in tools (Search, code execution, URL context) and structured
output aren't offered. Thinking level is the server default. A resumed stream may briefly
repeat text already shown. Short prompts aren't cached implicitly: the minimum prefix is 2,048 tokens
on Gemini 2.5 models and 4,096 on Gemini 3 and 4. Explicit cached content (`cachedContents`) isn't used.


#### Anthropic

**What.** Claude models with thinking summaries, reasoning between tool calls, tools and
image input.

**How to use.** Create a key in the [Anthropic Console](https://console.anthropic.com) →
*API keys*. Choose the **Anthropic** tile, paste the key, **Save & test**, then pick a default
model.

**How it works.** The Messages API is stateless: the full local history is sent each turn and
Anthropic keeps no conversation. Claude 4.6 and later decide for themselves how much to
think; older models answer directly. A refusal is reported with Anthropic's explanation, which
lets an agent's fallback model take over.

Each request asks Anthropic to cache the chat up to that point, so the next one pays the full
price only for what is new. The cache lasts 5 minutes and every use renews it; after a longer
pause the next message is read, and cached, again. Writing to the cache costs a quarter more
than normal input, and reading from it a tenth of the normal price or less. The token count
under a reply shows how much of the prompt was *cached*.

**Limits.** API keys only — no Bedrock, Vertex or OAuth. Anthropic's built-in tools (web
search, code execution), citations and batches aren't offered. Thinking budgets can't be
set. A dropped connection fails the turn. Short prompts aren't cached: the minimum is 512 to
4,096 tokens, depending on the model. Trimming the chat, switching models or changing the tools
on offer (also when a tool loads on demand) makes Anthropic read all or part of the chat again
once. The 1-hour cache isn't offered. On the Claude 5.1 generation, trimming the chat or changing its tools or folders can
discard earlier reasoning — the turn still succeeds, with less continuity. Zero data retention is arranged with Anthropic
per organization; see [SECURITY.md](../SECURITY.md#data-handling-by-provider).

#### xAI

**What.** Grok models with tools and image input; reasoning models keep their thinking
across tool calls.

**How to use.** Create a key in the [xAI Console](https://console.x.ai) → *API keys*.
Choose the **xAI** tile, paste the key, **Save & test**, then pick a default model.

**How it works.** xAI speaks the Responses protocol, so the adapter is the same one OpenAI
uses with xAI's own endpoints and model rules. Requests are stateless (`store: false`):
the full local history is sent each turn and no conversation is stored for later retrieval.
xAI still keeps API requests for 30 days for abuse review unless your team has Zero Data
Retention turned on; see [SECURITY.md](../SECURITY.md#data-handling-by-provider). Reasoning
models return their thinking as encrypted reasoning items, which are kept locally and
replayed so Grok stays aware of its earlier reasoning across turns. Models are listed with
the vision and reasoning flags xAI reports; context windows come from a built-in table per
model family and your own setting always wins. A single request may run up to 15 minutes,
as xAI recommends for high-effort reasoning.

**Limits.** API keys only — no management keys, OAuth or US regional endpoint preset
(you can enter `https://us.api.x.ai/v1` as the base URL yourself). xAI's built-in tools
(web and X search, code execution), file search, batches, prompt caching (planned for
[Phase 6](../README.md#roadmap)) and `previous_response_id` chaining aren't offered.
Reasoning effort is the model default. A dropped connection fails the turn. Grok's thinking
content stays encrypted — only its summary (when returned) is readable. Images must be JPEG
or PNG; GIF and WebP attachments are replaced by a note telling the model they were
omitted. Models newer than the built-in table use your context-window setting, or 8K.
**Cost:** xAI bills a request whose prompt reaches 200K tokens at about twice the normal
rate for all of its tokens. OpenGent fills most of Grok's 500K–2M windows before trimming
history, so a long chat crosses that threshold without warning — set a lower context window on the provider or
model to stay under it.

#### OpenAI-compatible

**What.** Any server that speaks the OpenAI Chat Completions protocol — the way to run fully
local models or to go through a gateway your organization approves.

**How to use.** Choose the **OpenAI-compatible** tile and either pick a *Quick setup* preset
or enter a base URL ending in `/v1`.

| Preset | Base URL |
|---|---|
| Ollama | `http://localhost:11434/v1` |
| LM Studio | `http://localhost:1234/v1` |
| vLLM / llama.cpp | `http://localhost:8000/v1` |
| OpenRouter | `https://openrouter.ai/api/v1` |

An API key is only needed for hosted gateways or servers started with one.

**How it works.** Models are discovered from the server's `/models` list. Reasoning is shown
when the server streams it (`reasoning_content` or `reasoning`).

Each model's context window and tool support are read from what the server reports, where it
reports them:

| Server | Context window | Tool support |
|---|---|---|
| OpenRouter | The model's context length | Whether the model accepts tools |
| Hugging Face router | The smallest window among the backends serving the model, or the pinned backend's for `model:provider` | Yes while any serving backend takes tools, or the pinned backend's |
| vLLM | The served maximum (`--max-model-len`) | — |
| llama.cpp, the Llama app | The window each request gets (`--ctx-size` per slot) | — |
| LM Studio | The loaded model's window, else the model's maximum | — |
| Ollama | — | Whether the model's template takes tools |

A model reported as unable to call tools gets none in its chats, instead of a request the
server would reject; the model picker marks it *no tools*. A model name the server doesn't
list but whose model it does, such as a Hugging Face routing policy (`model:fastest`) or an
OpenRouter variant (`model:online`), uses that model's values; a listed variant
(`model:free`, an Ollama `name:tag`) uses only its own. Values a server reports wrongly or
implausibly (a window above 10M tokens, a number sent as text, a malformed capability list)
are ignored. Discovery runs again each time the model picker opens, so the picker and the
next reply use a restarted server's new window.

**Limits.** Capabilities vary by server: tool calling and image input depend on the model and
on what the server implements. Servers that report no context window use your setting, or 8K.
LM Studio loads a model on first use with its own context setting, which can be smaller than
the model's maximum the app assumes before then; Ollama serves less context than its models
support and doesn't report how much. For both, set a context window on the provider or the
model, or long replies are cut off — see [Conversations](#conversations). A model reported
as unable to call tools can't be given them.

#### Simulated

**What.** A built-in provider that streams canned replies, so you can try the interface with
no account, key or network. It is always available in the model picker.

### Provider settings

**What.** One place to add, test, edit and remove provider connections.

**How to use.** Click **Providers** in the sidebar, or open **Settings** (⌘, / Ctrl+,) and
choose **Providers**. The dialog opens on a picker: one tile per
provider type next to **Your providers**, the list of saved connections.

1. Click a tile. The form asks only for the essentials: name, API key (with *Show* and *Get
   an API key ↗*), default model — plus base URL and presets for OpenAI-compatible servers.
2. **Save & test** saves, connects and lists the provider's models, then stays on the form
   so the discovered list is right there for choosing a default model. **Save** stores the
   connection without testing and returns to the picker.
3. **← All providers** returns to the picker, asking first if you have unsaved edits.

**Advanced settings** holds what most setups never touch:

| Setting | Purpose |
|---|---|
| Base URL (built-in types) | Point a native provider at a proxy or gateway |
| TLS verification | *System* (default), a *pinned CA* certificate, or *skip verification* |
| Context window | A provider-wide cap on how much history is sent |
| Image input | *Auto-detect*, *Supported* or *Not supported* |
| Token usage | Ask the server to report usage (OpenAI-compatible) |
| Models | The model list, per-model context windows and the *shown* toggles |

The section opens by itself, marked *customized*, when a saved provider changes any of these.

**How it works.** API keys go straight to the OS keychain and are never shown again; when
editing a provider, leave the key field blank to keep the stored key. Removing a provider
deletes its key from the keychain. HTTPS is required unless the server is on this machine. Redirects are
never followed, so a key can't be forwarded to another host — if a base URL redirects, the
error tells you to use the final address. A failed save keeps everything you typed.

**Limits.** The picker has no search or categories yet.

### Model list & hiding

**What.** Each provider keeps the list of models it discovered, with their limits. Hide the
ones you don't use to keep the model picker short.

**How to use.** Provider settings → **Advanced settings** → *Models*. Untick *shown* to hide a
model from the chat picker and the agent model dropdowns; set a per-model context window when
the default is wrong.

**How it works.** The context window for a model is the first of: your per-model value → your
provider-wide setting → the value the provider reports → 8K. The model picker shows the
window that applies next to each model (*128K*), and a model row's default choice names the
reported window (*Reported · 128K*). Hiding is a listing preference,
not a block: the model you currently have selected, and agents or schedules already using a
hidden model, keep working. Hidden models survive a model refresh.

**Limits.** The provider's default model can't be hidden. Changing a provider's type clears
its hidden list.

### Reasoning continuity

**What.** OpenAI, Gemini, Anthropic and xAI return protected reasoning data that must be sent back
on the next request for the model to continue its line of thought across tool calls. OpenGent
stores and replays it for you.

**How it works.** The data is saved locally with the message it belongs to and replayed only
to the same provider family. It is never displayed, never searched, and never sent to a
different vendor. Switching a chat to another provider simply leaves it out — the readable
reasoning text stays in the chat either way.

**Limits.** Continuity applies only while you stay with the same provider family. Unusually
large reasoning blocks (over 64 KiB) aren't stored; the model then reasons afresh on the next
turn.

### Environment context

**What.** Models are told your operating system, your time zone and when each of your messages
was sent, so they can answer questions like "what's due tomorrow?" and give advice that fits
your system. It works in every chat and agent, in scheduled runs, and with or without tools.

**How to use.** On by default. Turn it off with **Share environment with models** in
**Settings → General**. A change applies to replies started after it.

**How it works.** The system prompt gets one short line, for example
`macOS 12.6, America/Toronto. User messages start with their local send time.` On Windows the
version reads like `Windows 11 (build 22631)`. Each of your messages is sent with its local send
time in front, for example `[Sun 2026-11-22 14:35]`, taken from when the message was stored and
shown in the time zone rules in effect at that moment, so a clock change doesn't alter earlier
messages. A scheduled run's prompt carries the time the schedule fired. The stamps are added only
to what the model receives: they aren't saved in the chat or shown in it. Because the system
prompt has no clock and a message's stamp never changes, requests stay cache-friendly from turn
to turn. With the setting off nothing is collected and requests are exactly as they would be
without this feature.

**Limits.** No hostname, username, home folder, locale, screen or hardware details are sent. If
the OS version can't be read it is left out; if the time zone name can't be read the current UTC
offset (e.g. `UTC-05:00`) is used instead. Turning the setting on in an existing chat also sends
the send times of its earlier messages. A configured fallback model receives the same
information. It costs roughly 20 tokens per request plus about 10 per user message.

---

## Tools (MCP connections)

Tools are built in ([native tools](#native-tools--workspace), [charts](#charts),
[canvases](#canvases)) or come from
[MCP](https://modelcontextprotocol.io) servers you connect. The model proposes a call; your
permissions decide whether it runs.

### Native tools & workspace

**What.** Built-in file tools that work without any MCP server. Every chat has its own
private **workspace** folder, with copies of the chat's attachments in `inputs/`; you can
also grant folders from your disk, read-only or read-write.

| Tool | Does | Badge |
|---|---|---|
| `read_file` | Reads a UTF-8 text file, 2,000 lines at a time | Read-only |
| `list_files` | Lists a folder (two levels by default); at the workspace root also the granted folders | Read-only |
| `preview_data` | Summarizes a CSV, TSV, JSON array or JSON Lines file: columns with types, row count, first 5 rows | Read-only |
| `search_files` | Finds lines of text in files, or files by name, in a file or folder (see [Searching files](#searching-files)) | Read-only |
| `write_file` | Creates or replaces a text file, creating missing folders | Modifies |
| `edit_file` | Replaces an exact piece of text in a file (once, or every occurrence) | Modifies |

*Modifies* means the tool can create, replace or edit files but never deletes them.

**How to use.**

1. Turn on **Enable native tools** in *Settings → Native tools*. Under *Tool permissions*,
   *Default permission* (*Allow* or *Ask*, default *Allow*) applies to each tool without its
   own setting, and each tool can be set to *Allow*, *Ask* or *Disable* (● marks a tool's own
   setting; click it, or *Reset all*, to follow the default again). *Search files* takes the
   stricter of *Read file* and *List files* until you give it a setting of its own (marked
   *as read_file, list_files* once either has one). These are the
   defaults for every chat and agent: a chat or agent can choose *Allow* or *Ask* for itself,
   but a tool disabled here stays off everywhere.
2. In a chat, open ⚒ **Tools**: *Native tools* is listed first. Turn it off for the chat,
   expand it to set each tool to *Allow* / *Ask* / *Disable*, and manage **Folders**:
   **Add folder…** opens a folder picker; new folders are read-only until you switch them to
   read-write, which asks you to confirm in a system dialog; ✕ removes one. **Open workspace folder** shows the chat's workspace in Finder
   or Explorer. If native tools are off app-wide, the menu shows *Enable in Settings…*.
3. Agents use native tools only once you add them: tick **Native tools** in the agent
   editor's *Tools* card (or turn them on in an agent chat's ⚒ Tools menu). A saved agent's
   folders are granted in the same card and are shared by all its chats and schedules.

Ask the model to work with files by name: "summarize inputs/report.csv", "write the plan to
plan.md", "fix the typo in @website/index.html". The model knows where each attached file is,
so "fix the typos in the file I attached" works too.

When a `write_file` or `edit_file` call finishes, its card shows where the file is on your
disk (shortened with `~`) with **Reveal in Finder** (**Show in Explorer** on Windows),
**Copy path**, and **Copy cd command**, which copies a command that changes to the file's
folder — paste it in a terminal, then run the command the model suggested. If the file, the
workspace or the folder's grant is gone, the card says *No longer available*. On Windows
the command is `pushd "…"`, which works in PowerShell and Command Prompt. A folder name
containing `%`, `$`, `` ` ``, `[`, `]` or typographic quotes gets `Set-Location -LiteralPath '…'`
instead, which works in PowerShell only. A folder name containing control characters (such
as a line break) gets no cd command.

**How it works.** Paths are always relative: `notes.txt` is in the chat's workspace and
`@name/src/app.js` is in the granted folder called `name` (its folder name, made unique).
`@` is only for granted folders: if the model writes `@inputs/data.csv`, no folder is granted
as `inputs` and `inputs/` exists in the workspace, the error tells it to use `inputs/data.csv`
instead. A file gets the same hint (`@notes.txt` → `notes.txt`), but not when more path follows
it, so a retry can't be steered onto a different file.
Absolute paths, `..`, `~` and (on Windows) drive letters and `file:stream` paths are
rejected, and a symlink can't lead a tool out
of the workspace or a granted folder, so tools never touch anything else on your disk — and
your folder paths aren't shown to the model. Write tools need a read-write folder (the
workspace always is); writes go to a temporary file first and replace the target in one
step. A replaced file keeps its permission bits on macOS and Linux, its access-control list
on macOS, and its read-only attribute on Windows; Windows access-control lists and Linux
ACLs or extended attributes are not kept, so the new file gets the folder's defaults.
Granted folders are checked again whenever a reply starts: a folder that was moved,
deleted or replaced is left out with a notice. Your home folder, a drive root, the app's
data folder and any folder containing them can't be granted. The workspace is created on the
first tool call, or when a reply that can use native tools starts in a chat with
attachments: those are copied into `inputs/` then. Each attachment keeps the file name it was
first given for the rest of the chat, and the model is shown that path with the attachment
(and told the copy may have changed since). If an attachment can't be copied, the model gets
no path for it in that reply. A second attachment with the same name gets
a numbered one (`notes (2).txt`). An attachment's copy that was edited is left as it is; one
that was deleted is copied again at the next reply. Files the model writes stay in the
workspace for the rest of the chat. **Deleting a
chat deletes its workspace.** Permissions work like any other tool's (see
[Scopes](#permission-scopes)) and are enforced in Rust at every call; turning native tools
off in Settings stops them immediately, also in replies already running. The location on a tool
card is worked out by the app with the same rules, from the folders granted now; it is shown
only to you and never sent to the model. Built-in tool
definitions are always sent, even when MCP tools are loaded on demand.

File contents a tool reads are sent to your model provider, like the rest of the chat. The
command line uses native tools under the same settings and permissions.

**Limits.**

| Limit | Value |
|---|---|
| Folders per chat or agent | 16 |
| `read_file` | UTF-8 text only (other files are reported with their size), files up to 16 MiB; of a single line longer than one result (minified JSON, a one-line CSV) only the start is shown |
| `write_file` / `edit_file` | Files up to 2 MiB |
| `preview_data` | Files up to 5 MB; cells cut at 200 characters |
| `list_files` | 500 entries per call, up to 6 levels; symlinks are listed, not followed |
| `search_files` | See [Searching files](#searching-files) |

There is no total size limit on a workspace. If the app quits in the middle of a write, a
hidden `.<name>.<id>.tmp` file can be left next to the target. The file tools don't reach
the network; running commands is a separate tool (see [Commands](#commands)). Folder access
is checked when a path is used, so a folder another program swaps for a symlink at that
very moment is a remaining edge case. In a granted folder, nothing inside a `.git` folder
can be written (in any letter case, and the other spellings git treats as `.git`): git runs
its hooks and configured commands outside any sandbox. Reading works; the workspace has no
such limit. This holds for the file tools; commands are held to a similar rule by the
sandbox, which on Windows protects only the repositories it finds (see
[Commands](#commands), *Limits*).

### Searching files

**What.** `search_files` finds lines of text in files, or files by name, in the chat's
workspace or a granted folder. It is a read-only native tool: it doesn't run commands, so it
works the same on macOS and Windows, with or without a sandbox, and while *Run command* is
off.

**How to use.** Ask in your own words: "where is `RunCoordinator` defined in @project?",
"which of the attached logs mention a timeout?", "list every `Cargo.toml` in @project", "find
the riverfront videos in @GoPro". The
model chooses what to search. A long attachment is only partly sent to the model (60,000
characters), but its copy in `inputs/` is complete, so "find the section on pricing in the
report I attached" works past that point too.

**How it works.**

- **Text** is matched line by line: as written by default, ignoring letter case unless the
  model asks to match it, or as a regular expression. Results are grouped by file, with each
  path as the model writes it (`inputs/…`, `@name/…`) and line numbers counted from 1, so the
  model can read around a hit with `read_file`. A line longer than 500 characters is shortened
  to the part around the match. The model can also ask for only the names of the matching
  files, for the number of matching lines in each, or for up to 5 lines around each match.
- **File names**: a pattern such as `*.md` or `*.{ts,tsx}` matches a file's name in any
  folder; one with a `/`, such as `src/**/*.rs`, matches its path under the searched folder.
  Letter case is ignored on both platforms. Without text to find, the matching files are
  listed (with their sizes) and not opened, whatever their type: videos, images, archives.
  A text search can't look inside those files, so it lists the ones whose names contain the
  text instead (up to 20, with a count of the rest).
- **What's searched**: the workspace and then every granted folder, unless the model names
  one file or folder (`.` is the workspace alone). Folders are read in name order. Hidden entries (names starting with `.`, including `.git` folders and
  `.env` files) and anything `.gitignore` files exclude are left out unless the model names
  them as the path; the model can also include git-ignored files explicitly. Only
  `.gitignore` files inside the workspace or the granted folder count: none above a granted
  folder, and no global excludes file. A folder search never follows symlinks or Windows
  junctions; a path the model names may lead through one only to somewhere inside the same
  workspace or granted folder, as with `read_file`. OneDrive folders are searched, but files
  kept only online are skipped rather than downloaded (named directly, they get an error
  asking to make them available on this computer). Binary files, files that aren't UTF-8 (including UTF-16, which Windows
  PowerShell 5.1 writes by default) and files over 16 MiB are skipped; named directly, they
  get the same error as with `read_file`.
- **Results** start with a summary line that says how much was found and whether the search
  was complete. When a limit stopped it, the summary names the limit and how to narrow the
  search. Skipped and left-out entries are counted on the next line. A folder search shows
  at most 10 matching lines of each file and counts the rest, so one long document can't fill
  the results and hide every other file; naming the file shows them all. A search of one
  folder that finds nothing says that leaving the folder out searches everything.

**Permissions.** `search_files` reads file contents as `read_file` does and shows file names
and sizes as `list_files` does, from the same folders. So where it has no permission of its
own, it takes the stricter of theirs:

- **In Settings**, the stricter of *Read file* and *List files*: setting either to *Ask* or
  *Disable* does the same for searching.
- **In a chat's ⚒ Tools menu**, their choices for the chat can only make searching stricter
  than in Settings: allowing reading in a chat doesn't allow searching there if Settings asks.
- **In an agent**, the stricter of the agent's own *Read file* and *List files* permissions,
  so an agent saved before this tool existed searches the way it reads and lists files, also
  on a schedule, where nobody is there to approve a call. An agent whose *New tools* is *Off*
  doesn't get it until you turn it on. An agent whose permissions are copied after this tool
  exists (a new agent, or a connection turned off and on again in one) gets a *Search files*
  permission of its own like every other tool, so this applies only to agents without one.

Give *Search files* a permission of its own to set it apart. A tool disabled in Settings stays
off everywhere, as always.

**Limits.**

| Limit | Value |
|---|---|
| Results | 50 per call by default, up to 200 (matching lines, or files when listing) |
| Output | About 8,000 characters per call, less for models with small context windows |
| Line shown | 500 characters, around the match |
| Context | Up to 5 lines before and after each match |
| Per call | 25,000 folder entries read, 64 MiB of files read, 5 seconds |
| File size | 16 MiB, as for `read_file` |

Matching is one line at a time: a pattern can't span lines. A line longer than 1 MiB (minified
code, for instance) is searched 1 MiB at a time, so the time limit holds inside it; there, a
regular-expression match longer than 64 KiB can be missed, and the result says so. Only the first 8 KiB of a file are checked for binary
content, so a mostly-text file with a NUL byte further on can show a few matches before the
search reaches it. A `.gitignore` file over 64 KiB is ignored; the ones read count towards
the 64 MiB, and when too little is left to read one, the search stops there rather than
leave its rules out. Results come in the same order
every time for a complete search; when the folder-entry limit stops one, which entries were
read depends on the file system. PDF text isn't searched. A search of everything shares one
set of limits, so a large granted folder can use them up; the result then names the folders
it didn't reach, and naming one searches it alone.

### Commands

**What.** `run_command` lets a model run a shell command in the chat's workspace: **bash**
on macOS, **Windows PowerShell** on Windows. It gets back the exit code and the command's
output. It is one more native tool, with the *Executes* badge: what a call does depends on the
command, so it can read, change or delete files in any folder it can write to (the workspace
and read-write granted folders). Like every tool that isn't read-only, it defaults to *Ask*.

> **Sandbox on macOS and Windows 11 24H2 or later.** There, commands run in a sandbox that
> keeps them to the workspace and the folders you grant, and lets them reach only the
> domains you allow (see [The macOS sandbox](#the-macos-sandbox), [The Windows
> sandbox](#the-windows-sandbox) and [Network for commands](#network-for-commands)). Windows 10
> and earlier versions of Windows 11 have no sandbox, so there commands can only run
> **unsandboxed**, with your account's full permissions, and only after you turn that on.
> An unsandboxed command can read, change or delete any of your files and reach the
> internet; folder limits and network rules don't apply to it. A model can be tricked into
> running a harmful command by text it reads (a web page, a file, a tool result), so check
> each command before you allow it, sandboxed or not.

**How to use.**

1. Turn on native tools (see [Native tools & workspace](#native-tools--workspace)).
2. In *Settings → Native tools → Commands*, *Sandbox* shows whether a sandbox is available
   and, if not, why. When it is (macOS, Windows 11 24H2 or later), there is nothing to turn
   on. While none is available, turn on **Run commands without a sandbox** and confirm in
   the system dialog.
   Turning it off needs no confirmation; from then on commands are refused, also in replies
   already running (one already running finishes).
3. Ask for something that needs a command: "count the lines in inputs/log.txt with wc",
   "run the tests in @project". Each call asks for approval by default: **Run command**
   follows *Ask* unless you give it its own permission, whatever the *Default permission*
   in Settings or an agent's *New tools* setting is. You can choose *Allow* for it per tool,
   chat or agent like any other tool.

While commands run unsandboxed, a red **Not sandboxed** badge is shown on every
`run_command` card (including while it waits for approval), next to *Native tools* in the
⚒ Tools menu, and next to the switch in Settings. Without a sandbox and until you turn the
switch on, *Run command* is listed as *not available* and isn't offered to models at all.
With the sandbox, the switch and the badge aren't shown.

A `run_command` card shows the command as it will run: real line breaks, shell highlighting
(bash, or PowerShell on Windows) and line numbers for a script, with **Working directory**
(the chat workspace unless the call names one) and **Timeout** below it. Characters that
wouldn't show as themselves — tabs and other control characters, right-to-left overrides and
other bidi controls, zero-width characters and spaces other than a plain space — are drawn as
small boxed markers (`␉`, `U+202E`, `U+00A0`, …; hover one for its code point), and so are
combining marks that could disguise the character before them (a strike-through or accent
on a plain letter, one with nothing before it, more than two on one letter). Letters and
digits that could pass for plain ones — a Cyrillic `а` inside an otherwise Latin word such as
`exаmple.com`, fullwidth or mathematical letters anywhere — keep their look but get a wavy
underline. The command is always shown left to right in the order it runs, so it can't look
different from what executes. A word written wholly in another script isn't flagged, nor is
an accented letter written as one character (`é`) unless it sits in a Latin word. **Raw** above it shows the call's arguments as JSON; **Formatted** goes back.
The choice is per card. Very long commands (over 20,000 characters) are shown without
highlighting, still with markers.

**How it works.** A command runs in the workspace root, or in `workdir` (a relative path or
`@folder/...`, checked like any native tool path). `workdir` is the only way a command
reaches a granted folder: the shell doesn't know `@name`, and the model is never told where a
folder is on disk. The model is told so. A command whose text names a granted folder as
`@name` (such as `find @Videos -name '*.mp4'`) isn't run or put to you for approval. Instead
the model gets an error telling it to set `workdir` to `@Videos` and use relative paths. If
`@Videos` meant something else there (an npm scope, a CSS rule), the model can send the same
command again unchanged and it runs as written. A command works in one granted folder at a
time. `WORKSPACE` holds the workspace's location (`$env:WORKSPACE` in PowerShell), so a
command in a read-only folder can still write its output there. In a command's result (its
output, the sandbox's notes and timeout messages), the app replaces the paths it recognizes
with what the model calls them: a granted folder becomes `@name`, the workspace `$WORKSPACE`
(`$env:WORKSPACE` on Windows), and the rest of the app's data folder (where commands' git
settings live) `[app data]`. A path inside a granted folder shows as `@name/…`, which the file
tools accept, but a name that only starts the same way (`Videos2`, `Videos.bak`) is left alone.
This reduces accidental disclosure of local paths, such as your account name, but it is
redaction, not a security boundary. A path the command encodes or escapes, one cut in two by
the output limit, or one in a file's contents read with the file tools still reaches the model.
It gets a small, fixed environment:
`PATH` and `LANG` from the app (on Windows also the system variables Windows programs need,
such as `SystemRoot`, `PATHEXT` and the `ProgramFiles` and `ProgramData` locations, plus
`PSModulePath` set to Windows PowerShell's own module folders), with `HOME` (and on Windows the user-profile and
AppData variables) pointing at a private `.home` folder and the temporary folder at `.tmp`,
both in the workspace. Nothing else from the app's environment is passed on. PowerShell
runs with its execution policy set to *Bypass* for that process only, so script shims such as
`npm.ps1` work whatever the machine's policy. It also loads PowerShell's two core command
modules (`Microsoft.PowerShell.Utility` and `Microsoft.PowerShell.Management`) by name before
the command runs. Otherwise PowerShell searches every installed module for commands such as
`Write-Output` or `Get-ChildItem`, which takes seconds per command on a computer with large
modules installed (such as Azure's Az modules). There is no input: interactive prompts fail.
Output and errors are returned together, in the order they were written (in the Windows
sandbox, in the order they arrive, which can differ slightly).

Each command runs as its own process group (a job object on Windows). When it finishes,
times out or is cancelled — or you stop the reply — every process it started is stopped
too, so background processes and servers don't keep running. The permission and the
switch are checked at every call, in Rust. The [command line](#command-line-opengent) runs
commands under the same stored switch and permissions, and can't turn the switch on.

**Git commits.** Commands see none of your git settings, so the app gives git an identity,
and commits work without the model setting one. By default, commits a command makes (and
its rebases, merges and tags) list OpenGent as their *committer*
(`372967604+opengent-bot@users.noreply.github.com`, the no-reply address of the project's
GitHub account [opengent-bot](https://github.com/opengent-bot)), so you can tell them apart:
`git log --format='%an / %cn'` shows both names, and GitHub links the committer to that
account. The account has no access to your repositories; only its address is used. This is
attribution, not proof of where a commit came from: like any git identity, a command can
set another. Its *author* is the
`user.name` and `user.email` the repository's own configuration sets, if it sets them;
otherwise OpenGent, or you, if you choose:

1. In *Settings → Native tools → Commands → Git commits*, turn on **Author commits as me**.
2. Enter a name and email, or click **Use my git settings** to fill them in from your own
   git settings (`user.name` and `user.email`; the app runs `git config --global` itself,
   outside any sandbox, and reads only those two values).
3. Click **Save**. It applies from the next command, in every chat and agent, schedules and
   the command line included (a command-line run already under way picks it up too). Turn
   the switch off to go back to OpenGent: your name and email are removed from the app's
   git settings for commands at once, and no command started afterwards puts them back.

The app keeps the author in one git settings file of its own, in its data folder
(`command-git/gitconfig`), and points every command's git at it as its global settings
(with `GIT_CONFIG_GLOBAL`; the committer is set with `GIT_COMMITTER_NAME` and
`GIT_COMMITTER_EMAIL`). Nothing is added to the workspace, so a repository there can't
commit the file and no file of yours is replaced. The sandbox lets commands read that file
but not change it: `git config --global` fails with *Permission denied*, and models are told
to use `git config --file ~/.gitconfig` instead (settings the command keeps in
`~/.gitconfig`, its `.home`, are still read). A command run [without a
sandbox](#commands) can change the file, like anything else of yours; the app writes it
again before the next command. Models are told not to set another identity
unless you ask: an identity given for one commit (`git -c user.name=…`, `--author`) still
becomes its author, but never its committer. Because commands can read the file, **a command
can read the name and email you save** and pass them to the model, and so to its provider;
nothing is shared until you save them.

#### The macOS sandbox

On macOS every command runs under Seatbelt, the sandbox built into the macOS kernel (the
mechanism under the App Sandbox), through the system's `/usr/bin/sandbox-exec`. No
virtual machine or container is involved: the command runs on your Mac with your tools, but
the kernel refuses whatever its rules don't allow. The rules start from "deny everything"
and allow only:

| | Allowed |
|---|---|
| Read | System locations: `/System`, `/Library`, `/Applications`, `/usr`, `/bin`, `/sbin`, `/opt` (Homebrew), `/etc` and the time zone data — but not the data kept among them (see below); the workspace; the folders you granted; the app's [git settings for commands](#commands) |
| Write | The workspace (including its private `.home` and `.tmp`) and the folders you granted read-write — in those, except git's configuration and hooks (see below) |
| Never | The app's data folder (other chats' workspaces, the database, settings), except this chat's own workspace and the commands' git settings inside it |
| Network | Only the command's own proxy, which reaches the domains you allow (see [Network for commands](#network-for-commands)); no other internet, no local servers, no DNS. With network access *Off*, nothing |
| Other | Starting programs it can read, user and group names (`whoami`), hardware and OS facts (CPU count, OS version), signalling its own processes; with network access, the system's certificate trust services and Homebrew's certificate bundles, for HTTPS |

Everything else is refused with *Operation not permitted*: your home folder and other
users' folders, `/Volumes`, shared temporary folders, other apps' services (no Finder,
clipboard, keychain, Apple events or `open`), and programs that run as another user
(`sudo`, `ps`, `top`). Within the system locations, the folders that hold this Mac's data
rather than software are refused as well: `/Library/Application Support`,
`/Library/Preferences` (network configuration among it), `/Library/Logs`,
`/Library/Keychains`, and Homebrew's `etc` and `var` (`/opt/homebrew/…` and `/usr/local/…`:
service configuration and data, such as a local database's files). A folder you grant inside
one of them is still allowed (Xcode's license record in `/Library/Preferences` is readable, so
`/usr/bin/git` and the other tool shims work when Xcode is installed, and so are Homebrew git's
system-wide `gitconfig` and `gitattributes`, which git stops without — a command can read
anything kept there, such as an access token in an `http.extraHeader` setting). Every process a command starts stays inside the same sandbox, also
after it exits. Of the folders above the workspace and granted folders, a command can see
only the folders themselves (as `pwd` and `realpath` need), not what's in them.

Models are told up front what they can't reach, and that `~` in a command is the
workspace's private `.home`, not your home folder. When the sandbox refuses something, the
result says so. Asked about files elsewhere (say, a folder on your Desktop), a model should
ask you to grant that folder in the ⚒ Tools menu rather than try command after command.

Before the first command, the app checks once that the sandbox works: that it blocks a
program outright, and that a test layout like a real chat's holds (a granted file can be
read, the workspace written; a file outside the grants, a file in a denied folder and a
read-only folder can't be read or written; a protected `.git` folder can't be made). Only if `sandbox-exec` is missing (a future macOS could remove it) does *Sandbox* show
*Unavailable* with the reason, and commands fall back to the opt-in above. If it's there but a
check fails (a busy Mac can make a test command time out), *Sandbox* shows *Check failed* with
the reason and commands are refused — they never fall back to running unsandboxed, even with
**Run commands without a sandbox** on. The check runs again in the background, at most once a
minute, while the app is open or when commands are next used; once it passes, *Settings* and the
Tools menu update on their own and commands run sandboxed, with no restart needed. A check that
passed holds until the app quits. A command is never run unsandboxed while the sandbox is on.

Whether the sandbox can hold a command to its proxy is checked separately, once, when it's
first needed (see [Network for commands](#network-for-commands)): that a command can connect
to its proxy's port and to no other, nor to a private network address, and is told apart from
other programs there. If that fails, commands run sandboxed with no network.

What this means in practice: tools that come with macOS, the Xcode command line tools and
Homebrew work, but programs installed in your home folder (nvm, pyenv, rustup, `~/.local`)
can't be read — grant their folder read-only if a command needs one. Downloads and package
installs (`pip install`, `npm install`) work only once their domains are allowed (see
[Network for commands](#network-for-commands)); `brew` can't write its own folders. Apple's tool shims (`/usr/bin/git`,
`cc`) keep a small lookup cache in the workspace's `.tmp`, so their first call in a chat
takes a second or two longer.

**Git repositories in granted folders.** Git runs hooks and commands named in a
repository's configuration (`core.fsmonitor`, `core.hooksPath`, aliases) as you, outside
any sandbox — and your shell prompt or editor may run `git status` on its own when you open
the folder. So in a folder you granted read-write, a command can't create, rename or delete
a `.git` folder or file anywhere in it, and inside one can't write `config`,
`config.worktree`, `commondir`, `hooks/` or `info/attributes` (also those of submodules
and linked worktrees), in any letter case. Nor can it create, move or delete the folders
that hold them (`info`, `modules`, `worktrees`, and a submodule's or worktree's own git
folder), so a prepared copy can't be swapped in. Everything else git needs works: `git add`,
`commit`, `switch`, `merge`, `rebase`, `stash`, also inside submodules. Refused there:
`git init` and `git clone`, `git config`, `git remote add`, `git submodule add`,
`git worktree add` and `prune`, and `git push -u` or `git branch -u` (they save tracking
settings in the configuration) — run those yourself. Inside a submodule, a branch can't be
named `config`, `info`, `hooks`, `modules` or `worktrees`. The chat's workspace has no such
limit, so a command can clone or set up a repository there. Commits work without setting an
identity (see *Git commits* under [Commands](#commands)). This applies on Windows too.

#### The Windows sandbox

On Windows 11 version 24H2 and later, every command runs in a BaseContainer, the process
sandbox built into the Windows kernel, started through Microsoft's MXC SDK. No virtual
machine or container image is involved: the command runs on your PC with your installed
tools, but Windows refuses whatever its rules don't allow. The rules start from "deny
everything" and allow only:

| | Allowed |
|---|---|
| Read | Windows itself; `Program Files`, `Program Files (x86)` and `ProgramData`; the workspace; the folders you granted; a Python from python.org installed only for you, with its packages (see *Python on Windows* below); the app's [git settings for commands](#commands) |
| Write | The workspace (including its private `.home` and `.tmp`) and the folders you granted read-write — in those, except the configuration and hooks of the git repositories found there (see below) |
| Never | Your home folder (except that Python), other folders and drives, the app's data folder (other chats' workspaces, the database, settings), except this chat's own workspace and the commands' git settings inside it |
| Network | Nothing until you turn on **Allow network for commands** (see below). Then only the command's own proxy, which reaches the domains you allow (see [Network for commands](#network-for-commands)); no other internet, no local servers (`localhost` included, except through the proxy), no devices on your network. Name lookups (DNS) work, and devices on a private network can connect to a server the command starts if Windows Firewall allows its program (see below) |
| Other | No clipboard, no typing or clicking into other windows |

Everything else is refused with *Access is denied* (or the program's own words for it, such
as *Access to the path … is denied* or *EPERM*). Every process a command starts runs in the
same container and is stopped with it.

Windows gives each container a folder of its own in `.home\AppData\Local\Packages` and
points the temporary-folder and `LOCALAPPDATA` variables at it. The command's shell sets
them back to `.tmp` and `.home\AppData\Local` before your command runs, so temporary files
and tools' caches stay where they are for every other command. When the command ends, the
container's folder is removed if the app can tell it apart from other folders there. If it
can't, the folder is left alone. Folders left by earlier versions, or by a command the app
was closed during, stay until the chat is deleted.

Models are told up front what they can't reach, and that `~`, `$HOME` and
`$env:USERPROFILE` are the workspace's private `.home`, not your home folder. When the
sandbox refuses something, the result says so.

Before the first command, the app checks that Windows has the BaseContainer and runs a
test command in it, which must be able to write its own folder and must be refused reading
the folder beside it. On Windows 10 and Windows 11 before 24H2, which have no BaseContainer,
*Sandbox* shows *Unavailable* with the reason, and commands fall back to the opt-in above.
Where Windows has the BaseContainer but the test fails (a busy computer can make it time
out), *Sandbox* shows *Check failed* with the reason and commands are refused — they never
fall back to running unsandboxed, even with **Run commands without a sandbox** on. The check
runs again in the background, at most once a minute, while the app is open or when commands
are next used; once it passes, *Settings* and the Tools menu update on their own and
commands run sandboxed, with no restart needed. A run that started while the check had
failed has no `run_command`; the next one does. A check that passed holds until the app
quits. When the network is first needed (see [Network for commands](#network-for-commands)),
it also checks, once, that a sandboxed command can reach a stand-in proxy through its relay
(see below), with data going both ways, and can reach neither another service on this
computer (IPv4 or IPv6), nor your router, nor the internet directly; if not, commands get no
network. For the router, the app first connects to it once itself
(port 80, sending nothing): if it doesn't answer, being refused would prove nothing, so that
part is skipped, and that is logged. With the first test it also checks that git's configuration can be protected (see below) in a
test repository; if not, a command with a read-write folder that holds a repository is refused
(grant that folder read-only instead), and the reason is logged. Each command is checked again before it starts: Windows can also run sandboxed
programs with weaker isolation that works by changing the permissions of your folders while
they run, and the app never allows that — such a command is refused, not run another way.
The SDK's telemetry is turned off for every command.

If the app is killed or crashes while a command runs, Windows ends the command and removes
its sandbox. What the app couldn't tidy up is removed later: an empty folder in the chat's
workspace the next time the app or the command line starts with no other copy running, the
network relay's own profile when a relay next starts, and the sandbox check's test folders
in your temporary folder at a start more than an hour later. A sandbox folder in a workspace
that holds other files is left alone.

What this means in practice: programs installed for all users work (Windows' own tools,
Git, Node.js, Python or .NET installed in `Program Files`), and so does a Python from
python.org installed only for you (see below). Other programs installed only for you can't
run: those under `AppData` (`AppData\Roaming\npm` global npm packages, Scoop) or in your home
folder (`.cargo`, `.rustup`). Grant their folder read-only if a command needs one — keeping in
mind that such folders can also hold credentials (for example `.cargo\credentials.toml`), which
commands can then read. Downloads and package installs work only once their domains are
allowed. A command takes about half a second longer to start than unsandboxed.

**Python on Windows.** Which Python a sandboxed command can use:

| Python | In the sandbox |
|---|---|
| python.org installer, for all users (`Program Files`) | Works |
| python.org installer, only for you (`AppData\Local\Programs\Python\Python3…`) | Works, as `python` |
| Installed by the Python install manager, from python.org or the Microsoft Store (`AppData\Local\Python\pythoncore-3…`) | Works, as `python`; the manager's own commands (`py`, `pymanager`) don't |
| The older Python packages in the Microsoft Store (*Python 3.13* and the like) | Doesn't run: Windows won't start packaged apps in this sandbox |
| Others in your own folders (uv, pyenv, Conda) | Not found; grant the folder read-only and run its `python.exe` by its full path |

Before each command the app looks for the ones installed only for you, so one you just
installed works without a restart. A Python your `PATH` leads to first is still the one used;
otherwise `python` is the newest found (free-threaded builds aren't offered). Commands can
read all of those installs, because a virtual environment needs the one it was made with, but
not change them, and nothing else in `AppData` becomes visible, not even names. The packages
in an install are readable; its `pip.ini` isn't, as it can hold a package index's password, so
commands' pip doesn't use the settings in it. `python -m pip install` puts packages in the
workspace's `.home`, or use a virtual environment (`python -m venv`); plain `pip` may be
missing or belong to another Python. Output shows these folders as `[Python]`. If a command
finds no Python, the model is told what works here and how you can install one.

If your own Python is from the Microsoft Store and you also have an older one from python.org,
commands use the older one. *Settings → Native tools → Commands → Python* shows the version
commands get, and warns when your Store Python is newer. If pip leaves out a package because
it needs a newer Python than commands have, the model is told so and how you can install one,
for example with `winget install --id Python.Python.3.12 --scope user`. If the older one is on
your `PATH`, also uninstall it or put the new one ahead of it, then restart the app. The
version is read from the folder's name, so it isn't known for a Python in a folder of another
name; then there's no warning.

When the sandbox is first checked, the app also tests that a folder can be opened up inside a
hidden one this way; if not, a Python installed only for you isn't offered, and that is logged.

What the Windows sandbox can't hide: a command can read (not change) the whole registry,
your own part of it (`HKEY_CURRENT_USER`) included, and everything in `ProgramData`. Both can
hold private data: some programs keep tokens, license keys or connection strings there, and
saved sessions and recent-file lists live in your part of the registry. A command can't send
them anywhere it isn't allowed to reach, but it can print them into the chat, where the model
(and so its provider) sees them. It can see the size and dates of some files it can't read; and it can
list folder and file names — not contents — on the drives of the workspace and granted
folders. In your home folder and the app's data folder it sees only the names of the
folders along the way to the workspace and granted folders (your home folder's top-level
folders, OneDrive included, for instance, but nothing inside them; a link such as a junction
is hidden only as well as the folder it points to). About 500 folders are hidden at most,
those in your home folder and the app's data folder first: past that (with very many chats,
or a granted folder that sits beside hundreds of others) the names in the rest become
listable.

**Git repositories in granted folders.** For the same reason as on macOS (see [The macOS
sandbox](#the-macos-sandbox)), a command can't change what git runs or reads its settings
from in a repository in a folder you granted read-write. Windows' sandbox has rules only for
paths, not for names, so before each command the app looks through each read-write folder
for repositories: `.git` folders and `.git` files (a submodule's or linked worktree's), up
to 8 folders deep, 5,000 folders and 256 repositories (submodules and linked worktrees
included) per command, without entering `node_modules`, `target`, `.venv`, `venv`,
`__pycache__`, `.tox`, `.gradle`, `.next`, `bower_components`, `AppData`, `.cache`,
`.cargo`, `.rustup`, `.npm`, `.nuget` or `.m2`. In each repository's git folder,
and in those of its submodules and linked worktrees, the command can't change `config`,
`config.worktree`, `commondir`, `hooks`, `info` (`info/exclude` included) or what's in
`modules` and `worktrees` beyond the submodules' and worktrees' own working files, nor any
`.git` file. Each git folder is kept open until the command ends, so it can't be renamed or
removed — nor can a folder that holds it: renaming or moving a project folder with a
repository in it fails while a command runs. These hold however a path is spelled (any letter
case, the short name `GIT~1`, trailing dots or spaces, an alternate data stream such as
`config:x`) and through a junction, symbolic link or hard link. An entry that didn't exist
when the command started (`commondir`, say, or a new submodule's folder) can't be stopped from
being created. When the command ends, the app tries to move any that now exist aside to
`<name>.blocked` (or `<name>.blocked-2` and so on; it never replaces a file), where git doesn't
read them, and the command's result lists each one and where it went. If one can't be moved
(another program has it open, say), the result says so instead and asks you to remove it
before you run git in that folder. The app can't tell who made such an entry: if you (or your
editor) add a submodule, linked worktree, hooks folder or the like to that repository while a
command is running, it's moved aside too — move it back from `<name>.blocked` once the command
has ended. If you stop the run while a command is running, its result isn't shown; what was
moved aside is still recorded in the app's log. Common git operations still work there: `git
add`, `commit`, `switch`, `merge`, `rebase`, `stash` and branches named `config`, also in
submodules and linked worktrees. Refused there, as on macOS: `git config`,
`git remote add`, `git submodule add`, `git worktree add` and `prune`, and `git push -u` or
`git branch -u` — run those yourself. Unlike macOS, a command can create a repository in a
granted folder (`git init`, `git clone`); it's protected from the next command on, but
whatever the command put in it stays (see *Limits* under [Commands](#commands)). Looking
through a folder with many subfolders adds up to a few tenths of a second to each command's
start (about 0.3 seconds for a whole home folder).

**Network on Windows.** Windows' sandbox can't let a command connect to just one port on
this computer: once local connections are open, all of them are. So the app starts a small
relay for each command that may use the network, in a sandbox of its own, and the
command may connect to that relay and nothing else; the relay passes each connection to the
command's proxy. Windows ties one thing to this setup that the app can't turn off: the
command can look up any domain name (DNS), even one it may not connect to. A lookup can carry
a little data to whoever runs that name's DNS server, so a command could pass small amounts of
data from its workspace to a server it can't otherwise reach. The same setup lets devices on
a network Windows treats as private (home or work) connect to a server a command starts,
such as a development server, wherever Windows Firewall allows that program (an inbound
rule for it, as Windows adds when you choose *Allow* in its firewall prompt). Such a server
can show those devices whatever the command can read. Programs on this computer still can't
connect to it. For these reasons commands have no network on Windows until you turn on **Allow network for commands** in *Settings → Native
tools → Commands* and confirm in the dialog that follows; then *Network* below it works as
described in [Network for commands](#network-for-commands). Turning it off takes effect from
the next command. Other differences from macOS:

- Ports on this computer that you allow (`localhost:<port>`) are reached only through the
  proxy, by programs that use it such as `curl`. Database clients and other programs that
  connect directly can't reach them.
- Starting a relay takes about two seconds, so once a command has used one, the app starts
  the next command's relay in the background. Each relay still serves one command only; one
  nobody uses within five minutes is stopped, as it is when the app quits. The first such
  command after the app opens, of an `opengent run`, or after a pause waits for its relay.

**Limits.**

| Limit | Value |
|---|---|
| Time per command | 30 seconds by default; the model can ask for up to 10 minutes |
| Output returned | Up to about 100 KB (less for models with small context windows): the start and the end, with how much was left out in between |
| Shells | `/bin/bash -c` on macOS; `powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command` (Windows PowerShell 5.1) on Windows |

Commits can't be signed: your GPG and SSH keys and their agents are out of a command's
reach. In a repository that requires signing (`commit.gpgsign`), a command's commit fails,
and models are told to tell you rather than turn signing off. Identities your own git
settings choose per repository (with `includeIf`) aren't seen: commands get the one name and
email you saved, unless the repository's own configuration sets them. The identity needs
git 2.32 or later, which reads `GIT_CONFIG_GLOBAL`; with an older git a commit still fails
with *Author identity unknown*, and models are told to say so.

On Windows, the command is passed to PowerShell base64-encoded and decoded by a short
script before it runs. On a computer where application control (WDAC or AppLocker) puts
PowerShell in *Constrained Language Mode*, that script may not be allowed to run, and then
every command fails. This hasn't been tested on such a computer.

A process that detaches itself from its process group (for example with `setsid` on macOS)
escapes the stop at the end; its later output is reported missing (on macOS it stays
sandboxed). The app stops reading that output about two seconds after the command ends, so
such a process gets a broken-pipe error, which ends many programs, if it prints again;
redirecting its output to a file avoids that. A sandboxed command can still read system-wide files under the locations listed
above and the command lines (not the environment) of your other running programs, which
macOS doesn't let a sandbox hide; avoid passing secrets as command-line arguments. It can
also tell whether a path outside the sandbox exists (a missing one reads *No such file*, an
existing one *Operation not permitted*), though not what it contains, and `launchctl print
gui/<your user id>` lists the services running in your session. `PATH` is the app's own:
started from Finder, that is the system default, so programs installed elsewhere (such as
Homebrew's) need their full path.

On Windows, git's configuration in read-write granted folders is protected only in the
repositories found when each command starts (see [The Windows
sandbox](#the-windows-sandbox)). Not protected: a repository a command creates there (with
`git init`, `git clone` or by hand — its hooks and configuration are the command's, and stay
after it ends), one deeper than 8 folders, in a skipped folder (such as `node_modules`) or
past the 5,000-folder limit; and an entry that didn't exist when a command started (such as
`.git/commondir`), from the moment the command creates it until it ends and the app moves it
aside — git run in that folder meanwhile, by you, your shell prompt or your editor, would use
it — and one the app couldn't move aside, until you remove it (the result says which). The
file tools refuse writes inside `.git` on every platform. Grant a repository
read-only unless a command needs to change it, and keep **Run command** on *Ask* in a
read-write one so you see each command first.

On macOS, git's configuration in read-write granted folders is protected (see [The macOS
sandbox](#the-macos-sandbox)), but not every way a command can leave something your own
tools later run: a repository set up in the workspace and then moved into a granted folder,
a symlink in a granted folder that leads to one in the workspace, or a folder laid out as a
bare repository (`HEAD`, `objects/`, `refs/`, `config`) — which git uses if you run it inside
that folder (`git config --global safe.bareRepository explicit` turns that off). Hooks kept
outside `.git` stay writable: a repository whose `core.hooksPath` points into the project
(husky's `.husky/_` is one, and is ignored by git so it doesn't show in `git diff`), or whose
`.git/hooks` is a link into it. So does an unfinished rebase's to-do list
(`.git/rebase-merge/git-rebase-todo`), whose `exec` lines run on `git rebase --continue`. On
a Mac OS Extended (HFS+) volume, which ignores some invisible characters in names, a
command may be able to make a folder git reads as `.git`; APFS, the default since macOS
10.13, doesn't. Files your tools load from a project (`.envrc`, `.vscode/tasks.json`,
`package.json` scripts, a `Makefile`) can be changed like any other file; they show up in
`git diff`. The same holds on Windows, where a folder laid out as a bare repository, hooks kept
outside `.git` and an unfinished rebase's to-do list aren't protected either. Review what a
model changed before you run a project's tools, and look out for new folders you didn't
expect.

### Network for commands

**What.** Sandboxed commands can't reach the network on their own. Each command gets a
small proxy, started by the app for that command and stopped with it, and the sandbox lets
the command connect to that proxy and nothing else. The proxy lets a request through only
to a domain you allow: `curl https://api.github.com`, `git clone` or `pip install` work
once their domains are on a list; anything else gets *403 Forbidden* with the reason. In a
chat, you can be asked about a domain while the command waits, and allow it without
changing any setting or sending the prompt again.

**How to use.**

1. On Windows, first turn on **Allow network for commands** in *Settings → Native tools →
   Commands* and confirm (see [Network on Windows](#the-windows-sandbox) for why it starts
   off). On macOS there is nothing to turn on.
2. In *Settings → Native tools → Commands*, choose **Network**:
   - **Allowed domains, ask about others** (the default): allowed domains are reached; for
     any other, a chat asks you.
   - **Allowed domains only**: any other domain is refused at once.
   - **Off**: commands get no network at all.
3. Below it, **Allowed domains** apply to every chat and agent, and **Blocked domains** are
   never reached, whatever any list says, and never asked about.
4. For one chat or agent, open the ⚒ Tools menu → *Native tools* → **Network** and add
   domains there. In a plain chat the list belongs to that chat; in an agent's chat it
   belongs to the agent, so its scheduled runs use it too.
5. When a command in a chat tries a domain no list covers, its card shows **Let this
   command reach example.com?**:
   - **Allow**: for the rest of this reply.
   - **Always allow in this chat** / **Always allow for this agent**: also added to that
     chat's or agent's list in the ⚒ Tools menu.
   - **Deny**: refused for the rest of this reply, without asking again.

   The command waits for your answer, with its time limit paused. A question you don't
   answer within 15 minutes, or that is still open when the command ends, is refused.

   An answer covers the domain on both HTTP and HTTPS (or, for another port, that port).
   While a question is open, other connections it would cover, from this command or
   another, wait for the same answer instead of asking again.

Scheduled agents and other runs nobody watches never ask: the lists decide, and anything
else is refused at once. The [command line](#command-line-opengent) asks in a terminal
(*y* allows for this reply) and refuses when it can't ask (`--json`, or no terminal).

How to write an entry:

| Entry | Allows |
|---|---|
| `example.com` | That host only |
| `*.example.com` | Every subdomain of `example.com`, at any depth — not `example.com` itself (add both for both) |
| `example.com:8443` | Only the ports listed; without any, an entry allows 80 and 443 (HTTP and HTTPS). Lists and ranges work: `db.example.com:5432,5433`, `example.com:8000-8100` |
| `203.0.113.7` | An IP address, public or on your network (`192.168.1.20`). With ports (`192.168.1.20:8443`), only those |
| `192.168.1.0/24` | Addresses in a range on a private network (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, `100.64.0.0/10`, `fd00::/8`, …). With ports (`192.168.1.0/24:8080`), only those |
| `localhost:5432` | A service on this computer, on the ports listed (required; at most 64 per entry). `127.0.0.1:5432` and `[::1]:5432` mean the same |

In *Blocked domains*, an entry without ports blocks every port, and addresses and ranges
work too.

Ports and services on this computer are under **Advanced**, collapsed below the lists in
Settings and in the ⚒ Tools menu: type a port (`5432`, `3000-3005`) to allow a service on
this computer. You can also type any entry with its ports in the main list.

**Databases and other non-web programs.** Database clients (`psql`, `mysql`,
`redis-cli`), `ssh` and most drivers connect directly and ignore the proxy. Neither sandbox
can let a direct connection through to a chosen remote host, and commands can't look up
names themselves, so these programs can't reach other computers, even with ports on an
entry. Ports on other hosts work for programs that use the proxy, such as `curl` and HTTP
clients. A **service on this computer** is different on macOS: each `localhost` port you
allow is opened in the sandbox itself, so any program can connect to it. On Windows it is
reached only through the proxy, like a remote host (see [Network on
Windows](#the-windows-sandbox)). To reach a remote database,
run a tunnel or proxy to it on this computer and allow its local port. For example,
`ssh -L 5432:db.internal:5432 you@bastion`, or a cloud provider's database proxy, plus
`localhost:5432`.

A pasted URL is reduced to its domain (`https://Example.com/docs` becomes `example.com`).
`localhost` without a port, other names under `.localhost`, reserved addresses (such as
`169.254.169.254` or `0.0.0.0`), a
range with public addresses in it, `*` alone and a wildcard over a whole top-level domain
(`*.com`) are refused. A change applies from the next command, including one later in the
same reply.

**Servers on your network.** To reach an internal API, a NAS or a company service, allow
its name *and* its address or range. For example, `nas.home.arpa` with `192.168.1.20`, or
`*.corp.example` with `10.0.0.0/8`. A name alone never reaches a private address, because
whoever controls a name's DNS chooses its addresses: a wildcard that covers a subdomain
someone else controls (or a name a command asks you about) could otherwise be pointed at
your router or another device on your network. A command asking for a private address or
port no entry covers, or for a port on this computer no `localhost` entry lists, is refused
without a question. Ranges are per list, so a range in a chat's list applies only to that
chat.

Ports on an address or range entry limit it: `10.0.0.5:5432` opens that one port, for an
allowed name that resolves there too, so a name and its address must both cover the port
(`nas.home.arpa:8443` with `192.168.1.20:8443`). Without ports, the entry opens every port
of the address to an allowed name, and the name's own entry decides the port. For a command
that asks for the address itself it covers 80 and 443, like any entry without ports.

Allowed entries add up: `10.0.0.5:5432` doesn't narrow a `10.0.0.0/8` that is also allowed,
in the same list or another. To close a port a wider entry opens, block it (`10.0.0.5:22` in
*Blocked domains*): blocked entries always win.

**How it works.** Programs find the proxy through the standard variables (`HTTPS_PROXY`,
`HTTP_PROXY`, `ALL_PROXY`, and their lowercase forms on macOS); Node's own `fetch` is told to
use them too, and on Windows so are PowerShell's `Invoke-WebRequest` and
`Invoke-RestMethod`. A program that ignores these variables gets no network.

The proxy serves only its own command, including programs the command leaves running in the
background while it works. Connections from anything else on this computer, other commands
included, are closed before anything is read from them.

For each request, the proxy decides the domain before it looks up its address — a DNS
lookup can itself carry data out. Blocked domains come first, then Settings' and the chat's
or agent's allowed domains, then your answers in this reply. An allowed name is then
resolved and the proxy checks each address before it connects. A public address is fine.
A private one (`10.x`, `192.168.x`, …) needs an address entry that covers it and, if the
entry lists ports, that port, and this computer a `localhost` entry listing that port (`localhost` is never looked up). Link-local
and cloud metadata addresses (such as `169.254.169.254`), multicast and other
special-purpose ranges are never reached, whatever the lists say. The connection goes to
the address that was checked. HTTPS is passed through still encrypted, so the proxy sees
the domain and port, never the content.

The app checks that this computer's sandbox really holds a command to its proxy only when
that is first needed: when the first command that may use the network starts, or when you
open *Settings → Native tools*, where *Network* says it's checking until it's done. That
command waits for the check (its time limit hasn't started yet), and the result holds until
the app quits. No command has network before the check has passed. If it fails, commands run
without network, *Network* in Settings says it isn't available, each command's result tells
the model, and the reason is logged. If the check itself breaks off, Settings shows the error
and **Try again**, and the next command that may use the network also starts it again. If commands never use the network, nothing is checked.

A command's result tells the model which domains it reached and which were refused and
why, and the model is told with your message which domains are allowed (up to 30: this
chat's or agent's own first, then those in Settings, the newest first; any that *Blocked domains* closes are left out) and whether you'll be asked, so it can name a domain for you to allow rather than try other ways. Models can't change
the lists; only you can, in Settings, in the ⚒ Tools menu or by answering a question.

**Limits.**

| Limit | Value |
|---|---|
| Domains per list | 200 |
| Questions per command | 8; after that, other domains are refused without asking |
| Connections at once, per command | 128 |
| Waiting for an answer | 15 minutes, then refused |
| Connecting to a site | Up to 10 seconds per address and 20 seconds in all, trying up to 4 of its addresses; then the request fails |

- An allowed address or range on your network without ports is open to commands on every
  port, for every allowed name that resolves into it. Keep ranges as narrow as the servers
  you need, and add the ports when you know them.
- An allowed domain is trusted with whatever a command sends it. `*.example.com` also
  covers subdomains you don't control on a site that hosts other people's content (such as
  `*.github.io`); prefer exact domains.
- The proxy checks the domain the command asked for. It doesn't look inside encrypted
  traffic, so it can't stop a server on an allowed domain from passing requests on
  elsewhere (as some content delivery networks can).
- Only TCP through the proxy: no UDP, `ping` or direct DNS lookups — except on Windows,
  where a command can look up any name once network is allowed (see [Network on
  Windows](#the-windows-sandbox)).
- On Windows, once network is allowed, devices on a private network can connect to a
  server a command starts if Windows Firewall allows its program (see [Network on
  Windows](#the-windows-sandbox)). Check *Windows Security → Firewall & network protection
  → Allow an app through firewall* for programs your commands run, such as `node`,
  `python` or PowerShell.
- On macOS, a `localhost` port you allow is open to every program a command starts, without going
  through the proxy, so the result doesn't list those connections. Whatever listens there
  (a database with its data, a dev server) is in reach of a command, so allow only the
  services a task needs.
- On macOS, HTTPS certificate checks go through the system's trust services, which run
  outside the sandbox and can contact Apple to check a certificate.
- On macOS, a command's proxy knows the command by its sandbox. A hostile program already
  running as you could imitate that sandbox to use the proxy while the command runs; it
  would be held to the same rules.
- Commands run [without a sandbox](#commands) don't go through the proxy: they reach the
  network like any program you run.

### Charts

**What.** A model can show a chart in its reply, drawn below the tool call that made it:
line, bar, area, scatter or pie, with a title, axis labels and a unit. It uses the values
the model passes or, with [native tools](#native-tools--workspace) on, a CSV, TSV, JSON
array or JSON Lines file from the chat's workspace or a granted folder. The data in a file
never has to pass through the conversation. Charts from a file need `preview_data` set to
*Allow*: a chart reads the file without asking, so while `preview_data` is set to *Ask* or
*Disable* the model can only chart values it passes itself. Choosing *Always allow* once
when it asks turns file charts on for that chat's later turns.

**How to use.**

1. Charts are on by default. Ask for one ("chart revenue by quarter", "plot
   inputs/visits.csv by day"), or the model makes one when a trend or comparison is
   clearer as a picture. It then states the takeaway in text.
2. Point at a chart to see its values. With the keyboard, Tab to it and use the arrow
   keys (Home and End jump to the ends). **View data** opens a table of every value.
   A value that's missing from the file shows as *no value*.
3. *Settings → Artifacts* turns charts off app-wide and sets the `show_chart`
   permission (*Allow* by default, or *Ask*, or *Disable*); the permissions are shown
   only while artifacts are on. In a chat, ⚒ **Tools** lists
   *Artifacts* below *Native tools*: turn it off for the chat or change the permission
   there. Agents can make charts once you tick **Artifacts** in the agent editor's *Tools*
   card.

**How it works.** The model calls the built-in `show_chart` tool. Its input is checked
against a small fixed format (chart type, title, labels, unit and numeric values) and the
app draws the chart itself. Nothing the model writes is shown as markup, and charts use no
external charting library. For a data file, the model normally calls `preview_data` first
to learn the columns, then names the file and its x and y columns. The app reads the rows
and stores a copy in the chat: **later edits to the file don't change the chart**, and its
caption says where the data came from. An empty cell in a y column is a missing value: line
and area charts break there instead of drawing straight across, and the x value keeps its
place on the axis (bar, scatter and pie charts leave it out). Values keep at least 4 decimals
and 6 significant digits, so small numbers such as 0.00004 never show as 0; below 0.000001
they're written in scientific notation (`4e-8`). The model gets back only the number of
points, how many are missing, and each series' minimum and maximum (with the same digits),
not the values. Charts are saved with the chat and
deleted with it, or with the reply that shows them when you retry or edit an earlier
message. In the [command line](#command-line-opengent) a chart is reported as a
`[chart]` line with those ranges.

**Limits.**

| Limit | Value |
|---|---|
| Series per chart | 12 |
| Points per series given inline | 200 |
| Rows in a data file | 5,000 (larger files are refused; the model is asked to aggregate first) |
| Columns read from a CSV or TSV file | The first 100, the same ones `preview_data` describes |
| Data file size | 5 MB |
| Bars per series | 200 |
| Pie slices | 50 (one series, no negative values) |
| Title | 120 characters; labels and the unit 60 |

Every x value in a chart is a number, or every x value is text. Text values such as dates
are shown as categories in the order they first appear, not on a time axis. A bar or pie
chart takes one value per category in each series: a file that repeats a category (for
example one row per sale) is refused, and the model is asked to aggregate it first. Bars are
grouped side by side, not stacked, and areas overlap. Charts can't be exported as images
yet. Models that don't support tool calls can't make charts. Chats from 0.3 show the tool
under its old name, `create_chart`; their charts still show, and a permission you set for
it then applies to `show_chart`.

### Canvases

**What.** A model can make something for you to operate rather than read, such as a
calculator, a simulation or a small game, as one self-contained HTML page. It appears on a
card below the tool call that made it, is saved with the chat, and runs in the chat only
when you start it. For a picture of data the model uses a [chart](#charts) instead.

**How to use.**

1. Canvases are on with charts: *Settings → Artifacts* (**Let models show charts and
   canvases**) turns both off app-wide and sets the `show_canvas` permission. In a chat,
   ⚒ **Tools** → *Artifacts* turns it off or changes the permission, and agents get it when
   you tick **Artifacts** in the agent editor's *Tools* card.
2. Ask for something interactive ("make a tip calculator", "simulate a bouncing ball with
   a gravity slider"). The model then says what the canvas does and how to use it.
3. On the canvas card, click **Run preview** to start it. Nothing runs on its own: not when
   the reply arrives, nor when you reopen the chat or scroll to the card. Drag the frame's
   bottom edge to make it taller. While it runs (or under **Source**), the maximize button
   at the top right of the card spreads the card over the whole chat area; a running
   canvas carries on where it was.
   Click it again, press **Esc** or **Stop** to put the card back. While it is spread out,
   Tab moves only between the card's controls and the page in it; the sidebar stays usable.
4. **Stop** unloads it; **Run preview** starts it again from the beginning. Starting a
   canvas stops any other one that is running, and leaving the chat stops it too.
5. **Source** shows the page's code, highlighted and selectable. It is shown as text and
   never run. A running canvas keeps running while you read its source.
6. **Export…** saves the page as an `.html` file, to keep it after the chat is gone, share
   it or put it on a website. The first time, the card explains that the saved page runs
   outside the app's sandbox when you open it in a browser; click **Export…** there to go
   on, or tick **Don't show this again** first (*Settings → Artifacts → Warn before
   exporting a canvas* turns it back on). Then pick where to save it; the name starts as the
   canvas title. Export works even where canvases can't run.

**How it works.** The model calls the built-in `show_canvas` tool with a title and the
page. The app checks the size and stores the page with the chat; it is deleted with the
chat, or with the reply that made it when you retry or edit an earlier message. The model
is told what works in a canvas, gets back only a short confirmation, and never sees it run.
The page is never shown as part of the app: it runs in a sandboxed frame that can run
scripts but can't reach the app, its storage or other windows, submit forms or open
popups. Each start asks the app for a new link that opens just that chat's canvas and
stops working when you stop it, leave the chat, or delete the chat; every request goes
through a policy that blocks network access.

The app checks at startup that its window is locked down for canvases (navigation limited
to the app, WebRTC off, the engine's own connections blocked). Until the check finishes,
**Run preview** is disabled and the card says *Checking…*. If it can't be confirmed, the
card shows only **Source**, with the reason, and *Settings → General → About* shows
**Canvas isolation** as *unavailable* with the same reason; include it in bug reports. If
the lockdown fails later while the app runs (Windows), the running canvas is unloaded and
canvases switch to source only until the app restarts.

On macOS a canvas runs in the same web process as the app window, so a canvas that never
pauses (a script stuck in a loop) would freeze the whole window. While a canvas runs, the
app checks about once a second that the window still answers. If it hasn't answered
promptly for 10 seconds, the app ends that web process and reloads the window, with every
canvas stopped. Your chats and settings are kept, but a reply the window was writing
stops where it got to (scheduled agent runs carry on), and text you had typed and not yet
sent is lost. A window that is only busy for a few seconds is left alone,
and nothing is checked while no canvas runs. If the window keeps crashing, the app stops
reloading it after three times in a minute; restart the app then. In
the [command line](#command-line-opengent) a canvas is reported as a `[canvas]` line with
its title; the page itself is never printed.

Exporting runs nothing: the app reads the page from the chat and writes it exactly as the
model wrote it to the place you chose in the system's save dialog, which asks before
replacing a file. An existing file is replaced only once the new one is completely saved,
so an export that fails (a full disk, for example) leaves it as it was. Characters a file
name can't have are replaced, and long titles are shortened. Opened in a browser, the saved file is an ordinary web page: it can use the
internet, load scripts and other files from any site, open windows and keep data, like any
website, and none of the protections above apply. Only open pages you trust.

**Limits.**

| Limit | Value |
|---|---|
| Page size | 512 KB, one HTML file |
| Title | 120 characters |

A canvas can't load anything from outside the page: no scripts, stylesheets, fonts or
images from the web (so no CDN libraries); images and fonts work only embedded as `data:`
URIs. It has no network and no storage, so its state is lost when it stops or the chat is
reopened, and it can't read workspace files: any data it needs is written into the page.
Dialogs (`alert`, `confirm`, `prompt`), forms, opening links and downloads don't work, and
the clipboard may not. One canvas runs at a time. Pages longer than 200,000 characters, or
so dense with tags that highlighting would hold up the app, are shown in Source without
highlighting. Models that don't support tool calls can't make
canvases. Models are asked to declare the page's character set (`<meta charset="utf-8">`),
but one may not; an exported page without it may show accented letters and symbols wrongly
in a browser. The app saves the page unchanged.

### Connections

**What.** A connection is one MCP server: a **local command** (stdio) or a **remote server**
(Streamable HTTP).

**How to use.** Open **Connections** (sidebar → ⚒) and add a server:

| Kind | You provide | Example |
|---|---|---|
| Local command | Command, optional working directory and environment variables | `npx -y @modelcontextprotocol/server-everything` |
| Remote server | URL, optional authentication and headers | `https://example.com/mcp` |

- Paste a standard `{"mcpServers": {…}}` JSON config to prefill the form.
- Mark an environment variable or header as *secret* to keep its value in the OS keychain.
- **Save & test** saves, connects and reports "connected · N tools discovered" or the error,
  keeping the connection open so you can set its tool permissions. **Save** alone saves and
  returns to the Connections start screen; it reconnects only if the command, directory,
  environment, URL, authentication or headers changed.
- **First start of a local server** — commands such as `uvx` and `npx` download the server's
  packages the first time, which can take minutes. While it starts, the connection shows the
  elapsed time and the command's latest output. **Cancel** stops it, along with anything it
  started; **Reconnect**, or the next launch of the app, tries again. You can work on other
  connections meanwhile.
- A server that provides an icon shows it next to the connection's name in Connections and
  in the ⚒ Tools menu, in its light or dark variant to match the app's theme; otherwise the
  name's first letter is shown. The name you gave the connection is always the label.
- **Server instructions** — some servers send tips on using their tools (for example
  GitHub's on pagination and pull request reviews). A connected server's instructions are
  shown in its connection with an **Add to the system prompt** switch.
- **Authentication** (remote servers) — pick one:
  - *None*: no sign-in, or credentials you add as headers (for example an
    `Authorization: Bearer …` personal access token).
  - *OAuth — sign in with browser*: press **Sign in**; the server's sign-in page opens in
    your browser and the connection comes up when you approve. Leave **Client ID** blank to
    let the app register itself with the server, or enter the ID (and secret, if the
    server issued one) of an app you registered. **Scopes** narrows or widens what you
    grant. **Callback port** fixes the redirect URI `http://127.0.0.1:<port>/callback` for
    servers that need it registered exactly. **Sign out** forgets the sign-in on this
    device; it doesn't revoke the tokens at the server.
  - *OAuth — client credentials*: a client ID and secret are exchanged for a token without a
    browser, for service accounts.
  Custom headers stay available in every mode, except `Authorization` with OAuth.
- The **Enabled** switch turns a connection off everywhere. To turn it off for a single chat
  or agent, use the ⚒ Tools menu instead (see [Scopes](#permission-scopes)).

**How it works.** Servers connect in the background and reconnect when they drop; a status
dot and the server's recent error output show failures. Adding a local command, or changing
its command, working directory or environment, must be confirmed in a native OS dialog, so a
server can never be installed silently. Local servers are stopped, along with any processes
they started, when you disconnect, cancel or quit, also while they are still starting.

A local server has 5 minutes from launch to finish starting, downloads included; a command
that exits before that fails right away, with its last output shown. Remote servers have 30
seconds to respond. Nothing waits for a slow start: a chat uses the servers that are connected
when you send a message, and scheduled runs wait at most 30 seconds after the app opens.

OAuth follows the MCP authorization spec: the app discovers the server's authorization
server, uses PKCE, and receives the redirect on a temporary listener on `127.0.0.1` that
closes after the sign-in (or after 5 minutes). Tokens and client secrets are kept in the OS
credential store; signed-in connections reconnect at launch without a browser and refresh
expired tokens on their own. A browser only ever opens when you press **Sign in** —
startup, reconnects and scheduled runs never start one; a connection whose sign-in expired
shows "sign-in required". Client-credentials tokens are renewed shortly before they expire
(retrying briefly if the authorization server can't be reached), and again after a new
secret or scopes are saved.
Errors are reported in one line, such as "This server requires authentication" with what to
do next.

Server icons are used only when the server sends them inline as PNG, JPEG or WebP images;
the app never downloads an icon from a URL. Server instructions are written by the server,
so they are treated as untrusted: invisible and control characters are removed, and they are
sent to the model in a clearly marked block that tells it they are hints about that server's
own tools and can't override its rules, your permissions or your requests. They're included
only in chats and agents that can call at least one of the server's tools. What a server
sends on its first connect is accepted automatically; if it later changes its instructions,
or starts sending them after first connecting without any, they are left out and marked
"changed" until you review them and turn the switch on. Pointing a connection at a different
command, directory or URL counts as a new server, so its first instructions are accepted
again (unless you turned them off).

**Limits.** OAuth endpoints that redirect aren't followed, and an authorization server on a
private or loopback address is only accepted for a server on this machine. Client
credentials support a client secret only (no signed-JWT client authentication) and need
tokens that live longer than about a minute. When a server asks for more scopes, the message
names them; add them and sign in again. Icons over 16 KiB or 512×512 pixels, SVG icons and
icons at a URL aren't shown. Server instructions are kept up to 8,000 characters; the system prompt carries
up to 2,000 per server and 6,000 in total, cut at a line break and marked as truncated. Filtering
can't make instructions safe on its own — tool permissions remain the safeguard, so turn off
instructions from servers you don't fully trust. A local server runs with your user account's privileges —
permissions are a consent layer, not a sandbox, so only add servers you trust.

### Tool permissions

**What.** Every tool has one of three permissions:

| Permission | Effect |
|---|---|
| **Allow** (*Always allow*) | Runs without asking |
| **Ask** | Pauses the reply on an approval card |
| **Disable** (*Block*) | Never offered to the model |

**How to use.** In a connection, **Tool permissions** lists every tool the server reported
with a permission choice, *Default for new tools*, and *Reset all to default*. Changes save
immediately. Each tool carries a badge taken from the server's own description:

| Badge | Meaning |
|---|---|
| Read-only | The server says the tool only reads |
| Write | The server says it changes things, non-destructively |
| Destructive | The server says it can delete or overwrite |
| Unannotated | The server says nothing — treat as potentially destructive; *Ask* is the safe choice |

**How it works.** Permissions are enforced in Rust when a call is dispatched, not in the
interface. Badges are information only and never grant anything. An *Allow* is tied to the
tool's exact definition: if the server later changes the tool's description or inputs, it
drops back to *Ask* and shows a "changed" badge. The tool list is remembered, so permissions
stay editable while a server is disabled or offline. A model that calls a disabled tool is
told it is disabled.

**Limits.** Per server: up to 500 tools; tools with oversized descriptions or input schemas
are skipped.

### Permission scopes

**What.** Connection permissions are the **defaults**. Chats and agents can adjust them
without affecting anything else.

| Scope | Where to edit | Behavior |
|---|---|---|
| **Connection** (defaults) | Connections → Tool permissions | Applies everywhere unless overridden. *Disable* here is a hard ceiling nothing can lift |
| **Chat** | Composer → ⚒ Tools ("Tools · this chat") | Turn a server off for this chat, or set a tool to Allow / Ask / Disable. New chats start with no overrides |
| **Agent** | Agent editor, or ⚒ Tools in an agent chat | The agent has its own tools and permissions (see [Agents](#agents)) |

**How to use.** In the ⚒ Tools menu, overridden tools show a dot; click it, or *Reset to
defaults*, to follow Connections again. Tools disabled in Connections show "off in
Connections".

**How it works.** Every call is re-checked against its scope, so turning a server or tool off
mid-reply blocks its next call. If a chat or agent is deleted while it is running, its
remaining tool calls all require approval.

### Approvals

**What.** When a tool set to *Ask* is called, the reply pauses on an approval card showing
the tool, its arguments and its badge. A `run_command` call shows its command formatted and
highlighted, with a **Formatted / Raw** switch for the JSON arguments (see
[Commands](#commands)); other tools show their arguments as JSON.

**How to use.** Choose **Allow once**, **Always allow**, or **Deny**. *Always allow* is saved
for the current chat or agent only — never to the global defaults.

**How it works.** A denial is reported back to the model so it can continue without the
tool. Calls with malformed arguments are rejected before you are asked.

**Limits.** An unanswered approval is denied automatically after 15 minutes. A call whose
arguments take more than about 3 MB isn't run; the model is told they were too large. A
response whose calls together take more than 16 MB is stopped with an error.

### Tool loading

**What.** Controls how many tool definitions are sent with each request — relevant once you
connect many servers.

**How to use.** ⚒ Tools → *Tool loading*:

| Mode | Behavior |
|---|---|
| **Auto** (default) | Sends everything while it's small; switches to on-demand past about 6k tokens of definitions or a quarter of the context window |
| **Always load all** | Sends every enabled tool's definition with each request |
| **On-demand** | Sends only a `find_tools` search tool; the model looks tools up by keyword |

**How it works.** Tools found through `find_tools` stay loaded in later messages. Up to 32 can
be loaded; one more unloads those unused the longest, down to 24, and the model finds them
again when it needs them. If the model calls a real tool that isn't loaded yet, it is loaded on the spot
and the model retries.

### Tool calls in a reply

**What.** Tool calls appear as cards inside the reply, with status, arguments and result.
While the model is still writing a call, which can take a while for a canvas or a large file,
a line in its place says so: *Creating canvas…*, *Writing file…*, or *Preparing* and the
tool's name.

**How to use.** A reply that uses up its tool steps ends with *Stopped at the tool step limit
before the model finished* and a **Continue** button. Continue sends "Continue the task." in
the same chat, so the model picks up from where it stopped instead of starting over. Change
the limit in **Settings → General → Replies** (*Tool steps per reply*), or per agent in the
agent editor's *Tools* section.

**How it works.** The model can call tools, read the results and continue, repeatedly, within
one reply. A *tool step* is one model turn whose tool calls are run. When a reply has used
its steps, it ends after that step's results, before the model is asked again, so no call
it requested is left unrun. A step's calls run once the model has finished writing all of them,
so the line names the call being written now, and the cards follow. It shows only the tool, not
the arguments, and isn't saved. After a result, three dots show that the model is working on
what comes next. The explanation is saved with the reply and is still there after
a reload or restart. Very long results are shortened before they are stored and sent back to
the model; later turns repeat them as they are until the chat is trimmed (see
[Chat](#chat)), which shortens the oldest further. A cancelled or timed-out call is
cancelled on the server too.

**Limits.**

| Limit | Value |
|---|---|
| Tool steps per reply | 25 by default; 1–100 in Settings or per agent. Scheduled runs of an agent without its own limit use at most 8 |
| Calls per step | 16, run one after another |
| Tool result kept | Up to 40k characters or a quarter of the context window; 2k once the chat is trimmed |
| Images and other binary results | Passed to the model as a text placeholder |

---

## Agents

**What.** An agent is a reusable assistant: a name and description, a default model with an
optional fallback, your instructions, and its own selection of tools and permissions. Agent
chats look like regular chats, labeled with the agent's name.

**How to use.** Click **Agents** in the sidebar, then *Create your first agent* (or open an
existing card with **Configure**). The editor has four sections:

| Section | Contents |
|---|---|
| Identity | Name and description |
| Models | Default model, optional fallback |
| Instructions | Your system prompt for the agent |
| Tools | Tick **Native tools** or a connection to add it; **Edit tools & permissions…** turns each tool on or off and sets *Allow* or *Ask*; *New tools* decides what happens to tools the server adds later (*Ask* or *Off*); a saved agent's native tool folders are granted here too; optional *Tool steps per reply* (empty = the global setting) |

**Save & start chat** opens a new chat with the agent; **Chat** on a card does the same. The
same tool controls are available in an agent chat's ⚒ Tools menu and save straight to the
agent.

**How it works.** Adding a connection copies its current defaults: read-only tools keep
*Allow*, everything else starts at *Ask*, because agents can run unattended. The card shows
how many tools run without asking and highlights when some of them can make changes. *Reset
to connection defaults* copies them again. Your instructions are added to a built-in agent
prompt that covers operating rules and the handling of untrusted tool output. An agent only
sees the connections you gave it, and tools disabled in Connections stay disabled.

**Limits.** An agent can't auto-allow tools a server adds later; each *Allow* is an explicit
choice. One exception: *Search files*, which reads and lists only what *Read file* and *List
files* can, takes the stricter of the agent's permissions for those two until it has its own
— unless the agent's *New tools* is *Off* (see [Searching files](#searching-files)). Turning a connection off and on again in an agent
re-copies the defaults. Image attachments follow the default model's capabilities. Deleting
an agent deletes its schedules and stops its running chats; the chats themselves remain as
plain chats.

### Fallback model

**What.** If the default model can't start a reply — connection, authentication or model
error, or a refusal — the agent's fallback model answers instead.

**How it works.** The switch happens at most once per reply, and the reply is labeled with
the model that produced it. History is sized for the smaller of the two models' context
windows. In the model picker, the default model's dot then turns red and the fallback's turns
green once it answers. Tools follow the default model: a fallback its provider reports as
unable to call tools continues the reply without them.

**Limits.** No switch after the first model has produced output, since that would duplicate
text. When the default model can't call tools, the fallback gets none either.

### Schedules

**What.** Run an agent with a preset prompt automatically. Each run opens a new chat, marked
⏱ in the sidebar.

**How to use.** In a saved agent's editor, **Add schedule** and set the prompt, the repeat
rule and the missed-run policy. Each schedule shows its next run and last outcome (with a link
to the chat), and has a pause toggle, **Run now**, Edit and Delete.

| Repeat | Fires |
|---|---|
| Once | At a date and time |
| Interval | Every N minutes, hours or days, counted from when it was saved or last ran |
| Weekdays | On chosen days at a local time (daylight-saving aware) |

| Missed-run policy | When the app was closed or the computer asleep |
|---|---|
| Run it once when the app is back | Any number of missed runs become a single catch-up run |
| Skip it | Waits for the next scheduled time |

**How it works.** A run counts as missed when it is noticed more than 2 minutes late. At
launch, the scheduler waits briefly for connections so catch-up runs have their tools. The
agent is told the run is unattended and not to wait for answers. If you have the chat open
you see the run live and can answer its approval prompts. When you continue a scheduled chat
yourself, the agent is told that you are there again.

A scheduled run is stopped once it has taken 2 hours in all, so one that gets stuck doesn't go
on unnoticed, cost money and hold up other replies. What it wrote is kept. Its reply ends with
*Stopped at the time limit for scheduled runs* and a **Continue** button, and the schedule's
last outcome says *Stopped at the time limit*. Change the limit in **Settings → General →
Replies** (*Time limit for scheduled runs*, up to 1,440 minutes; 0 turns it off). It applies to
runs started after the change, **Run now** included. Time spent waiting for another reply to
finish first doesn't count; time spent waiting for an approval does.

**Limits.** Schedules fire only while the app is open. A tool that needs approval is denied
after 15 minutes if nobody answers. The time limit is the same for all schedules, and doesn't
apply to chats or to `opengent run`. Commands in a scheduled run never ask about a domain:
they reach only the allowed domains (see [Network for commands](#network-for-commands)).
No OS notifications yet.

---

## Command line

### Command line (`opengent`)

**What.** A standalone `opengent` binary for headless use: list your models and MCP
connections, run a prompt (optionally with an agent) and print the reply, and manage agent
schedules. It uses the same data folder, providers, connections, permissions and keychain
entries as the app, and works with the app open or closed.

**How to use.** Installing it, every option, scripting with `--json` and troubleshooting are
in the [command-line guide](cli.md); in short:

| Command | Does |
|---|---|
| `opengent models [--json]` | Lists providers and their models; *active* marks the model last picked in the app |
| `opengent mcp list [--tools] [--json]` | Lists connections (name, id, transport, on/off, default permission); `--tools` adds each server's last known tools and their connection-level permission |
| `opengent run [options] <prompt>` | Runs one prompt. The reply goes to stdout; notices and tool activity go to stderr. Without a prompt argument, piped stdin is read |
| `opengent schedule add --agent <name> (--at … \| --every …) [--skip-missed] <prompt>` | Adds an agent schedule. `--at "2026-12-01 09:00"` or `--at 09:00` (local time); `--every 30m`, `2h`, `1d`, `weekdays@09:00`, `mon,thu@18:30`, `daily@07:15` |
| `opengent schedule list [--agent <name>] [--json]` / `schedule remove <id>` | Lists or deletes schedules |
| `opengent help` / `version` | Usage (also `--help` or `-h` after any command) and the version |

`run` options:

- `--model <provider>/<model>` — provider name (case-insensitive) or id, then the model;
  `--model <provider>` uses its default model. Without it, a continued chat keeps its model,
  and a new one uses the model last picked in the app.
- `--agent <name>` — runs with an agent: its models, servers, tools and permissions.
- `--chat <id>` — continues a chat. A new chat's id is printed on stderr. Chats made from the
  command line are ordinary chats in the app's sidebar.
- `--mcp <server>` (repeatable) — only these connections are on for the chat.
  `--tool <server>/<tool>` (repeatable) — only these tools of that server; its other tools are
  disabled for the chat. `--no-mcp` — no connections. These work like the chat's ⚒ Tools
  menu and are saved on the chat, so the app shows what the run used and a later `--chat` run
  keeps it. They only select: they never set Allow or Ask, and can't turn on a server or tool
  that is off in Connections. Agent runs can't use them.
- `--json` — prints every run event as one JSON line (the same events the app receives).

Exit codes: `0` the reply was stored complete, `1` the run or command failed, `2` usage
error, `3` cancelled (Ctrl-C, a termination signal, or the output was closed).

`OPENGENT_DATA_DIR` points it at another data folder, like the app. `OPENGENT_LOG` (for
example `debug`) adds diagnostics on stderr; without it only warnings are shown.

**How it works.**

- **Permissions** are the ones stored in the app. A tool set to *Allow* (in Connections, a
  chat's Tools menu or an agent) runs without a prompt, also without a terminal — as long as
  its definition matches the one approved in the app. A tool whose definition changed, or that
  the app has never listed, asks instead and a note says to review it in Connections.
  *Disable* is never offered. *Ask* prompts on the terminal for **allow once** or **deny**
  when stdin and stderr are both terminals and `--json` isn't used; otherwise the call is
  denied immediately and named on stderr. There is no *Always allow* on the command line.
  A prompt whose arguments are too long to show in full says how much is hidden.
- **Network.** A command that tries a domain no list covers (with *Network* set to ask)
  prompts on the same terminal, **y** allowing it for the rest of the reply; without a
  terminal, or with `--json`, it is refused at once and named on stderr (see [Network for
  commands](#network-for-commands)).
- **Configuration is read-only.** `providers.json`, `mcp.json` and `settings.json` are never
  written, so the command line can't undo a change made in the app meanwhile; servers,
  permissions and settings are edited in the app. App settings such as *Share environment
  with models* apply to command-line runs, as they were when the run started; the one
  exception is the [git author](#commands), which every command reads afresh, so turning
  it off in the app reaches a run already under way.
- **MCP**: only the servers the run can use are connected, for at most 30 seconds; a server
  that isn't ready by then is left out with a warning. Nothing is connected when the model
  can't call tools. Server instructions the app hasn't accepted are left out.
- **Sharing the data folder.** One reply is generated per chat at a time, across the app and
  every command-line process: a second run in a busy chat fails with a clear message. Opening
  the app during a command-line run (or the reverse) doesn't interrupt the other's reply.
- **Agents** run unattended when nobody can answer prompts: they are told not to wait for the
  user.
- **Output.** On a terminal, control characters and escape sequences in model output, tool
  names and arguments are removed — and invisible characters in names — so a tool can't
  disguise what an approval prompt asks or rewrite earlier lines. Piped stdout and `--json`
  are passed through unchanged. A reader that goes away (`| head`) ends the command quietly.
- **Ctrl-C** cancels the run and waits for the cancellation to be saved; a second Ctrl-C quits
  at once. SIGTERM and SIGHUP (Ctrl-Break on Windows) do the same, so a run stopped by
  `timeout` or a service manager is stored as cancelled rather than left unfinished. While
  servers are still connecting, any of them stops the command before a chat is created.
- `models` and `mcp list` read only the config files: no database, no connection, no keychain
  access, so they work while the database is busy or before it exists.

**Limits.**

- Not included in the release downloads yet; build it from source
  (`cargo install --path crates/cli --locked`, see the [guide](cli.md#install)).
- On macOS a new or rebuilt (unsigned) binary triggers a keychain prompt the first time it
  reads a stored key.
- Connections can't be added or changed, and nothing can be attached to a prompt.
- Schedules are stored for the app, which fires them while it is open; there is no headless
  scheduler.
- If a process is killed mid-reply while another one keeps the data folder open, that chat
  reports busy until a process next starts alone.
- OAuth token refreshes aren't coordinated between processes: if the app and a command-line
  run refresh the same connection at the same moment against a server that rotates refresh
  tokens, one of them can be signed out (sign in again in the app).

---

## Settings

### Settings dialog

**What.** One dialog for app-wide preferences, with a list of sections on the left and the
selected section on the right.

**How to use.** Click **Settings** at the bottom of the sidebar, or press ⌘, (macOS) /
Ctrl+, (Windows); the shortcut closes it again, as do Esc and a click outside. Sections:

| Section | What's there |
|---|---|
| **General** | *Models*: **Share environment with models** ([environment context](#environment-context)). *Replies*: **Tool steps per reply** ([tool calls in a reply](#tool-calls-in-a-reply)) and **Time limit for scheduled runs** ([schedules](#schedules)). *About*: the app version (see below), the data folder (with *Copy*), where secrets are stored (macOS Keychain or Windows Credential Manager) and whether canvases can run (**Canvas isolation**: *checking…*, *enforced* or *unavailable* with the reason; see [Canvases](#canvases)) |
| **Appearance** | *Theme*: System, Light or Dark (see [Activity indicator & theme](#activity-indicator--theme)) |
| **Native tools** | **Enable native tools**, where chat workspaces live, their *Default permission* (Allow or Ask) and each tool's permission (Allow, Ask or Disable) for every chat and agent (see [Native tools & workspace](#native-tools--workspace)) |
| **Artifacts** | **Let models show charts and canvases**, **Warn before exporting a canvas**, the *Default permission*, and `show_chart`'s and `show_canvas`'s permissions for every chat and agent (see [Charts](#charts), [Canvases](#canvases)) |
| **Providers** | Opens the [provider settings](#provider-settings) dialog |
| **Connections** | Opens the [Connections](#connections) dialog |

**How it works.** Changes apply as soon as you make them, except the name and email under
*Native tools → Commands → Git commits*, which have their own **Save** button. If a
change can't be saved, the control returns to its previous value and the reason is shown
next to it. Preferences are kept in `settings.json` in the data folder and contain no
secrets. If the file is missing the defaults are used;
if it is damaged it is kept next to the original as `settings.json.corrupt-<time>` and the
app starts with defaults.

The version, in *About* and at the bottom of the sidebar, says whether the app is a release.
A published release shows its version (`0.5.0`), and a release candidate its candidate tag
(`0.5.1-rc.1`). Any other build (one built from source, or a test installer that wasn't
released) is unreleased and shows a `+dev` version: the sidebar shows `v0.5.0+dev` with an
**Unreleased** marker, and *About* shows *0.5.0+dev (Unreleased)* with the commit it was built
from when that was known. The number is the version in its source code, usually the last
release, so it doesn't say which release the build comes before or after. Mention the whole
version, which you can select and copy in *About*, when you report a problem.

**Limits.** Later features add their own sections. Providers and Connections still open as separate dialogs. There is no search, import or
export, and settings are app-wide (not per chat); agents can override the tool step limit.

---

## Privacy & data

### Local data

**What.** OpenGent has no account, no cloud service of its own and no telemetry. The only
network traffic is to the providers and MCP servers you configure.

| Data | Location |
|---|---|
| Chats, messages, agents, schedules | SQLite database in `~/.opengent` |
| Attachments | `~/.opengent/attachments` |
| Chat workspaces (native tools) | `~/.opengent/workspaces/<chat id>`, deleted with the chat |
| Provider and connection settings | JSON files in `~/.opengent` (no secrets) |
| App-wide preferences | `~/.opengent/settings.json` (no secrets) |
| Commands' git settings (author name and email) | `~/.opengent/command-git/gitconfig` |
| API keys, secret headers and variables, OAuth tokens and client secrets | OS credential store |

**How it works.** With a local model (Ollama, LM Studio, vLLM, llama.cpp) nothing leaves
your machine. Hosted providers receive the conversation for each request and are used in
their stateless mode; what each vendor may retain is covered in
[SECURITY.md](../SECURITY.md#data-handling-by-provider). Unless you turn off
[environment context](#environment-context), requests also include your OS version, time zone
and the send time of each of your messages.

**Limits.** Local chat data isn't encrypted by the app; it relies on your OS account and disk
encryption. Per-chat encryption is on the [roadmap](../README.md#planned-features).

### Secrets

**What.** API keys and secret connection values live only in the macOS Keychain or Windows
Credential Manager.

**How it works.** Secrets never reach the interface, the database, settings files or logs.
Settings record only *that* a key exists. To replace a key, type a new one over it; removing
a provider deletes its key.

---

## Appearance

### Activity indicator & theme

**What.** A radar symbol next to each reply spins while the model is working and stops when
the reply ends; the label beside it names the current phase. The app follows your system's
light or dark theme unless you choose one for the app.

**How to use.** Open Settings → Appearance and pick a *Color mode*: **System** (the default)
follows your OS, **Light** and **Dark** keep the app in that mode whatever the OS uses. The
change applies at once, with no restart, and is remembered across restarts.

**How it works.** The choice is applied to the app window itself, so everything that
follows light or dark follows it: colors, code highlighting, the light and dark variants of
MCP server icons, and on Windows the title bar. It is saved in `settings.json` in the data
folder. Turning on your OS's reduced-motion setting stops the rotation.
Scrollbars are thin overlays drawn over the content and shown while you scroll, on both
macOS and Windows.

**Limits.** The indicator shows activity, not progress. The theme is app-wide: there are no
per-chat themes or custom accent colors. Overlay scrollbars on Windows need WebView2 Runtime 125 or newer; older runtimes keep the
classic scrollbar.

### Window size

**What.** The app window opens at a size that fits the screen it appears on, centred in the
area not taken by the taskbar or Dock.

**How it works.** The window takes about 80% of the screen's usable width and height, measured
after display scaling, so a 4K screen at 300% gets the same proportion as a 1080p screen at
100%. It is never smaller than 900 × 600 unless the screen itself is smaller, in which case it
fills the usable area. Resize it freely once it is open.

The conversation keeps a comfortable reading width at the default size. In a larger or
maximized window it widens gradually, up to about 160 characters per line, so code, tables
and lists get more room. The message box keeps the same width at every size. Like the window,
this is measured after display scaling: a 4K screen at 300% looks the same as a 1080p screen,
and at 100% it gets the widest conversation.

**Limits.** The last size and position are not remembered; every launch starts at the default.
