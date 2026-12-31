<script lang="ts">
  import { mcpStore } from "$features/mcp/mcp-store.svelte";
  import ToolAccessBadge from "$features/mcp/ToolAccessBadge.svelte";
  import { hostLabel, isBuiltinCall, unsandboxedCall, writtenPath } from "$features/native/native";
  import UnsandboxedBadge from "$features/native/UnsandboxedBadge.svelte";
  import CommandArgs from "$features/native/CommandArgs.svelte";
  import { commandArgs, commandView } from "$features/native/command-view";
  import { nativeStore } from "$features/native/native-store.svelte";
  import { artifactStore } from "$features/artifacts/artifact-store.svelte";
  import { chatStore } from "./chat-store.svelte";
  import { toolTitle } from "./tool-status";
  import {
    commands,
    type ApprovalDecision,
    type NativeFileLocation,
    type PermissionScope,
    type ToolCallStatus,
  } from "$lib/ipc/commands";
  import { copyText } from "$lib/clipboard";
  import { isMac } from "$lib/platform";
  import type { ToolSegment } from "$lib/state/run-reducer";

  let { segment, runId, chatId }: { segment: ToolSegment; runId: string | null; chatId: string } = $props();

  const labels: Record<ToolCallStatus, string> = {
    pending_approval: "Waiting for approval",
    running: "Running",
    completed: "Done",
    failed: "Failed",
    denied: "Denied",
    blocked: "Disabled",
    cancelled: "Cancelled",
  };

  const awaiting = $derived(segment.status === "pending_approval" && runId !== null);
  // A running command asks whether it may reach a domain; it waits for the answer.
  const asking = $derived(runId !== null && segment.asks.length > 0);
  // No sandbox on this computer: a command runs (or ran) with the user's full permissions.
  const unsandboxed = $derived(unsandboxedCall(segment.call, nativeStore.status));
  const title = $derived(toolTitle(segment.call));

  // Server-declared hints for the approval prompt: looked up live so they reflect the
  // current tool definition. Untrusted metadata — informational only.
  // Built-in tools carry their own (compiled-in) access.
  const builtinArtifacts = $derived(isBuiltinCall(segment.call, artifactStore.status));
  const info = $derived(
    isBuiltinCall(segment.call, nativeStore.status)
      ? nativeStore.status?.tools.find((t) => t.name === segment.call.tool)
      : builtinArtifacts
        ? artifactStore.status?.tools.find((t) => t.name === segment.call.tool)
        : segment.call.server
        ? mcpStore.servers
            .find((s) => s.name === segment.call.server)
            ?.tools.find((t) => t.name === segment.call.tool)
        : undefined,
  );

  function pretty(v: unknown): string {
    if (v == null) return "";
    try {
      return JSON.stringify(v, null, 2);
    } catch {
      return String(v);
    }
  }

  // Mirrors the Rust flattening: text parts joined, binary parts labeled.
  function resultText(content: unknown): string {
    if (typeof content === "string") return content;
    if (!Array.isArray(content)) return pretty(content);
    const parts = content
      .map((p) => {
        if (p?.type === "text") return p.text ?? "";
        if (p?.type === "loaded_tools") return `Loaded: ${(p.names ?? []).join(", ")}`;
        if (p?.type === "artifact") return `[${p.kind ?? "artifact"} “${p.title ?? ""}” shown below]`;
        if (p?.type === "image" || p?.type === "audio") return `[${p.type} omitted]`;
        if (p?.type === "resource") return p.resource?.text ?? `[resource ${p.resource?.uri ?? ""}]`;
        return "";
      })
      .filter(Boolean);
    return parts.join("\n");
  }

  // The detail panel opens itself while approval is pending (users must see the
  // arguments they are approving) and stays closed otherwise.
  let manualOpen = $state<boolean | null>(null);
  const open = $derived(manualOpen ?? awaiting);
  // Argument/result formatting only runs when the panel is actually visible — results
  // can be tens of KB and re-stringifying them per streamed delta is wasteful.
  const argsText = $derived(open ? pretty(segment.call.arguments) : "");
  // A `run_command` call is shown formatted (the exact command, highlighted) unless this card
  // is switched to Raw; other tools show their JSON.
  const command = $derived(open ? commandArgs(segment.call, nativeStore.status) : null);
  let raw = $state(false);
  const output = $derived(open ? resultText(segment.content) : "");

  // "Always allow" is saved to the run's scope: the agent for agent chats, else this chat.
  const agent = $derived(chatStore.active ? chatStore.agentFor(chatStore.active) : null);
  const grantLabel = $derived(agent ? "Always allow for this agent" : "Always allow in this chat");
  // A chart from a file asks when `show_chart` or `preview_data` does, and the answer is saved
  // to whichever asked: the button names them, so nobody allows a tool unknowingly.
  const approval = $derived(awaiting ? segment.approval : undefined);
  const callGrantLabel = $derived(
    approval ? `Always allow ${approval.tools.join(" and ")} ${agent ? "for this agent" : "in this chat"}` : grantLabel,
  );
  const grantHint = $derived(
    agent
      ? `Saved to ${agent.name}'s tool permissions (change it in the agent editor or the ⚒ Tools menu).`
      : approval
        ? "Saved for this chat only (change it in the ⚒ Tools menu)."
      : isBuiltinCall(segment.call, nativeStore.status)
        ? "Saved for this chat only. The default for every chat is set in Settings → Native tools."
        : builtinArtifacts
          ? "Saved for this chat only. The default for every chat is set in Settings → Artifacts."
          : "Saved for this chat only. Defaults for every chat are set in Connections.",
  );

  // Where a completed write_file / edit_file call's file is now. Rust resolves the relative
  // path with the tools' own rules; nothing here reaches the model.
  const written = $derived(
    writtenPath(segment.call, nativeStore.status, segment.status === "completed" && !segment.isError),
  );
  let location = $state<NativeFileLocation | null | undefined>(undefined);
  let copied = $state<"path" | "cd" | null>(null);
  let copiedTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => {
    const path = written;
    location = undefined;
    if (!path) return;
    let live = true;
    commands
      .nativeFileLocation(chatId, path)
      .then((l) => live && (location = l))
      .catch(() => live && (location = null));
    return () => {
      live = false;
    };
  });
  $effect(() => () => clearTimeout(copiedTimer));

  async function copy(kind: "path" | "cd", text: string) {
    if (!(await copyText(text))) return;
    copied = kind;
    clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => (copied = null), 1500);
  }

  // A failed reveal may mean the file is gone, or only that the file manager couldn't open:
  // look the file up again rather than assume.
  let revealFailed = $state(false);
  async function reveal() {
    const path = written;
    if (!path) return;
    revealFailed = false;
    try {
      await commands.revealNativeFile(chatId, path);
    } catch {
      const now = await commands.nativeFileLocation(chatId, path).catch(() => null);
      if (written !== path) return;
      location = now;
      revealFailed = now !== null;
    }
  }

  function decide(decision: "allow_once" | "always_allow" | "deny") {
    if (runId) void mcpStore.approve(runId, segment.call.id, decision);
  }

  // A domain "always allowed" is saved to the same scope as tool permissions, by the command
  // (when it gets the answer): the scope's list is refreshed once the command has ended.
  const scope = $derived<PermissionScope>(agent ? { kind: "agent", id: agent.id } : { kind: "chat", id: chatId });
  const domainGrantHint = $derived(
    agent
      ? `Saved to ${agent.name}'s allowed domains (⚒ Tools menu → Native tools → Network).`
      : "Saved to this chat's allowed domains (⚒ Tools menu → Native tools → Network). Domains for every chat are set in Settings → Native tools.",
  );
  let answering = $state<string | null>(null);
  let savedTo = $state<PermissionScope | null>(null);
  $effect(() => {
    const s = savedTo;
    if (!s || segment.status === "running") return;
    savedTo = null;
    void nativeStore.domainsSaved(s);
  });

  async function answer(id: string, decision: ApprovalDecision) {
    if (!runId) return;
    const to = scope;
    answering = id;
    try {
      const open = await nativeStore.answerAsk(runId, id, decision);
      if (open && decision === "always_allow") savedTo = to;
    } catch {
      // The run ended meanwhile: its questions closed with it.
    } finally {
      if (answering === id) answering = null;
    }
  }
</script>

<div class="tool-card" class:error={segment.isError} class:awaiting={awaiting || asking}>
  <button class="head" onclick={() => (manualOpen = !open)} aria-expanded={open}>
    <span class="chev" aria-hidden="true">›</span>
    <span class="wrench" aria-hidden="true">⚒</span>
    <span class="title" title={segment.call.name}>{title}</span>
    {#if unsandboxed}<UnsandboxedBadge title="This command runs with your account's full permissions: folder limits and network rules don't apply to it." />{/if}
    {#if info}<ToolAccessBadge access={info.access} />{/if}
    <span class="status" data-status={asking ? "pending_approval" : segment.status}>
      {asking ? "Waiting for you" : labels[segment.status]}
    </span>
  </button>

  {#if awaiting}
    <div class="approve" role="group" aria-label="Approve tool call">
      <span class="q">
        {#if approval}
          Create a chart from <code class="host file selectable" {@attach commandView(approval.reads, null)}></code>?
        {:else}
          Allow this call?
        {/if}
      </span>
      <button class="btn-primary btn-sm" onclick={() => decide("allow_once")}>Allow</button>
      <button class="btn-outline btn-sm" onclick={() => decide("always_allow")} title={grantHint}>{callGrantLabel}</button>
      <button class="btn-ghost btn-sm" onclick={() => decide("deny")}>Deny</button>
    </div>
  {/if}

  {#if runId !== null}
    {#each segment.asks as ask (ask.id)}
      {@const target = hostLabel(ask.host, ask.port)}
      <div class="approve" role="group" aria-label="Network access for {target}">
        <span class="q">Let this command reach <code class="host selectable" title={target}>{target}</code>?</span>
        <button class="btn-primary btn-sm" disabled={answering === ask.id} onclick={() => answer(ask.id, "allow_once")} title="Allowed until this reply ends">Allow</button>
        <button class="btn-outline btn-sm" disabled={answering === ask.id} onclick={() => answer(ask.id, "always_allow")} title={domainGrantHint}>{grantLabel}</button>
        <button class="btn-ghost btn-sm" disabled={answering === ask.id} onclick={() => answer(ask.id, "deny")} title="Refused until this reply ends">Deny</button>
      </div>
    {/each}
  {/if}

  {#if written && location !== undefined}
    <div class="location">
      {#if location}
        <span class="where selectable" title={location.path}>{location.display}</span>
        <div class="actions">
          <button class="btn-ghost btn-sm" onclick={reveal}>{isMac ? "Reveal in Finder" : "Show in Explorer"}</button>
          <button class="btn-ghost btn-sm" onclick={() => location && copy("path", location.path)}>
            {copied === "path" ? "Copied" : "Copy path"}
          </button>
          {#if location.cd_command}
            {@const cd = location.cd_command}
            <button class="btn-ghost btn-sm" onclick={() => copy("cd", cd)} title={cd}>
              {copied === "cd" ? "Copied" : "Copy cd command"}
            </button>
          {/if}
        </div>
        {#if revealFailed}<span class="gone" role="status">Couldn't open the file manager</span>{/if}
      {:else}
        <span class="gone">No longer available</span>
      {/if}
    </div>
  {/if}

  {#if open}
    <div class="detail selectable">
      {#if command}
        <div class="kv">
          <div class="k-row">
            <span class="k">Arguments</span>
            <div class="view" role="group" aria-label="Arguments view">
              <button type="button" aria-pressed={!raw} onclick={() => (raw = false)}>Formatted</button>
              <button type="button" aria-pressed={raw} onclick={() => (raw = true)}>Raw</button>
            </div>
          </div>
          {#if raw}<pre>{argsText}</pre>{:else}<CommandArgs args={command} />{/if}
        </div>
      {:else if argsText && argsText !== "null"}
        <div class="kv"><span class="k">Arguments</span><pre>{argsText}</pre></div>
      {/if}
      {#if output}
        <div class="kv"><span class="k">{segment.isError ? "Error" : "Result"}</span><pre>{output}</pre></div>
      {/if}
    </div>
  {/if}
</div>

<style>
  .tool-card {
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
    font-size: 13px;
    overflow: hidden;
  }
  .tool-card.error {
    border-color: var(--danger);
  }
  .tool-card.awaiting {
    border-color: var(--warning);
  }
  .head {
    display: flex;
    align-items: center;
    gap: 7px;
    width: 100%;
    padding: 7px 10px;
    text-align: left;
    font-size: 12.5px;
  }
  .chev {
    color: var(--fg-faint);
    transition: transform var(--motion-fast) var(--ease);
    display: inline-block;
  }
  .head[aria-expanded="true"] .chev {
    transform: rotate(90deg);
  }
  .wrench {
    color: var(--fg-faint);
    font-size: 11px;
  }
  .title {
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .status {
    margin-left: auto;
    flex: none;
    font-size: 11px;
    color: var(--fg-faint);
  }
  .status[data-status="pending_approval"] {
    color: var(--warning);
  }
  .status[data-status="running"] {
    color: var(--accent);
  }
  .status[data-status="failed"],
  .status[data-status="denied"],
  .status[data-status="blocked"] {
    color: var(--danger);
  }
  .approve {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: 8px 10px;
    border-top: 1px solid var(--border);
    background: var(--bg-elevated);
    flex-wrap: wrap;
  }
  .q {
    font-size: 12.5px;
    color: var(--fg-muted);
    margin-right: auto;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .host {
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--fg);
  }
  /* A path is the model's text: a very long one scrolls instead of pushing the buttons away. */
  .file {
    display: inline-block;
    max-width: 100%;
    max-height: 5em;
    overflow-y: auto;
    vertical-align: bottom;
  }
  /* As in `CommandArgs`: characters that would disguise the path. */
  .file :global(.mark) {
    padding: 0 2px;
    border: 1px solid var(--warning);
    border-radius: 3px;
    color: var(--warning);
    font-size: 10.5px;
  }
  .file :global(.mixed) {
    text-decoration: underline wavy var(--warning);
  }
  .location {
    display: flex;
    align-items: center;
    flex-wrap: wrap;
    gap: 4px var(--space-2);
    padding: 4px 10px 6px 30px;
    font-size: 12px;
  }
  .where {
    font-family: var(--font-mono);
    color: var(--fg-muted);
    overflow-wrap: anywhere;
    min-width: 0;
  }
  .gone {
    color: var(--fg-faint);
  }
  .actions {
    display: flex;
    gap: 2px;
    flex-wrap: wrap;
  }
  .detail {
    border-top: 1px solid var(--border);
    padding: 8px 10px;
    display: grid;
    gap: var(--space-2);
    max-height: 320px;
    overflow-y: auto;
    overflow-x: hidden;
  }
  .kv {
    display: grid;
    gap: 4px;
  }
  .k-row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .view {
    display: flex;
    gap: 2px;
  }
  .view button {
    padding: 1px 7px;
    border-radius: var(--radius-sm);
    font-size: 11px;
    color: var(--fg-muted);
  }
  .view button[aria-pressed="true"] {
    background: var(--bg-hover);
    color: var(--fg);
  }
  .view button:not([aria-pressed="true"]):hover {
    color: var(--fg);
  }
  .k {
    font-size: 10.5px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--fg-faint);
  }
  pre {
    margin: 0;
    font-size: 12px;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    max-height: 200px;
    overflow-y: auto;
  }
</style>
