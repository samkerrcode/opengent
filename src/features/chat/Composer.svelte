<script lang="ts">
  import { untrack } from "svelte";
  import ModelPicker from "$features/providers/ModelPicker.svelte";
  import ToolsMenu from "$features/mcp/ToolsMenu.svelte";
  import { mcpStore } from "$features/mcp/mcp-store.svelte";
  import {
    BLANK_PAGES_HINT,
    attachmentDataUrl,
    attachmentKind,
    blankPagesLabel,
    blockedReason,
    charsLabel,
    goesAsPreview,
    pdfLabel,
    type FileReading,
  } from "$lib/attachments";
  import type { Agent, AttachmentMeta, PermissionScope } from "$lib/ipc/commands";
  import type { PendingAttachment } from "./chat-store.svelte";

  let {
    busy,
    pending,
    onsend,
    onstop,
    onattach,
    onremoveattachment,
    onsendinfull,
    fileReading,
    onopenproviders,
    onopenconnections,
    chatId,
    agent = null,
    supportsImages,
    importing = null,
    onopenagent,
  }: {
    busy: boolean;
    chatId: string;
    pending: PendingAttachment[];
    agent?: Agent | null;
    supportsImages: boolean;
    /** What is being imported right now (a PDF being rendered), or null. */
    importing?: string | null;
    onopenagent?: () => void;
    onsend: (text: string) => void;
    onstop: () => void;
    onattach: () => void;
    onremoveattachment: (id: string) => void;
    /** Sends a large text file itself (`on`), or as a preview. */
    onsendinfull: (id: string, on: boolean) => void;
    /** What decides whether a large text file goes as a preview. */
    fileReading: FileReading;
    onopenproviders: () => void;
    onopenconnections: () => void;
  } = $props();

  let value = $state("");
  let textarea = $state<HTMLTextAreaElement | null>(null);
  let toolsOpen = $state(false);

  // Agent chats use the agent's tool permissions; plain chats their own overrides.
  const scope = $derived<PermissionScope>(agent ? { kind: "agent", id: agent.id } : { kind: "chat", id: chatId });
  const activeTools = $derived(mcpStore.activeToolCountFor(scope));
  $effect(() => {
    const s = scope;
    untrack(() => void mcpStore.loadScope(s));
  });

  export function focus() {
    textarea?.focus();
  }

  // Pending images and PDFs the current model can't accept — e.g. attached under a vision
  // model before switching to a text-only one. Sending would fail, so flag them (with the
  // reason) and hold Send.
  const unsupported = $derived(
    new Map(
      pending.flatMap((a): [string, string][] => {
        const reason = blockedReason(a, { images: supportsImages });
        return reason ? [[a.id, reason]] : [];
      }),
    ),
  );
  const canSend = $derived(!busy && unsupported.size === 0 && (value.trim().length > 0 || pending.length > 0));

  function submit() {
    if (!canSend) return;
    onsend(value.trim());
    value = "";
    textarea?.focus();
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key === "Enter" && !e.shiftKey && !e.isComposing) {
      e.preventDefault();
      submit();
    }
    if (e.key === "Escape" && busy) {
      // Claimed, so a maximized canvas doesn't also restore on the same key.
      e.preventDefault();
      onstop();
    }
  }

  function fmtMeta(a: AttachmentMeta) {
    switch (attachmentKind(a)) {
      case "image":
        return `${Math.max(1, Math.round(a.size_bytes / 1024))} KiB`;
      case "pdf":
        return pdfLabel(a.page_count, a.pages_rendered);
      default:
        return charsLabel(a.char_count);
    }
  }

  $effect(() => {
    void value;
    if (textarea) {
      textarea.style.height = "auto";
      textarea.style.height = `${Math.min(textarea.scrollHeight, 220)}px`;
    }
  });
</script>

<form class="composer" onsubmit={(e) => (e.preventDefault(), submit())}>
  <div class="box">
    {#if pending.length}
      <ul class="pending" aria-label="Attachments for this message">
        {#each pending as a (a.id)}
          {@const blank = attachmentKind(a) === "pdf" ? blankPagesLabel(a.blank_pages) : null}
          {@const large = goesAsPreview(a, fileReading)}
          <li class="file" class:unsupported={unsupported.has(a.id)} class:warn={blank !== null && !unsupported.has(a.id)} class:large>
            {#if attachmentKind(a) !== "text"}
              <!-- Images show themselves; PDFs a small image of page 1. -->
              {#await attachmentDataUrl(a.id) then url}
                {#if url}<img class="file-thumb" src={url} alt="" />{/if}
              {/await}
            {:else}
              <span class="file-icon" aria-hidden="true">▤</span>
            {/if}
            <span
              class="file-name"
              title={unsupported.has(a.id) ? `${a.name}: ${unsupported.get(a.id)}` : a.name}
            >{a.name}</span>
            <span class="file-meta">{fmtMeta(a)}</span>
            <button type="button" class="file-remove" aria-label="Remove {a.name}" onclick={() => onremoveattachment(a.id)}>✕</button>
            {#if blank}
              <!-- Its own line, so the file name and Remove keep their room; the hint is
                   read out too, not only shown on hover. -->
              <span class="file-warning" title={BLANK_PAGES_HINT}>
                <span aria-hidden="true">⚠</span>
                {blank}<span class="visually-hidden">. {BLANK_PAGES_HINT}</span>
              </span>
            {/if}
            {#if large}
              <span class="file-form">
                {a.send_in_full ? "Sent in full, as far as it fits" : "Large: sent as a preview the model can read on from"}
                <button
                  type="button"
                  class="file-form-switch"
                  aria-label="{a.send_in_full ? 'Send a preview of' : 'Send in full:'} {a.name}"
                  onclick={() => onsendinfull(a.id, !a.send_in_full)}
                >{a.send_in_full ? "Send a preview" : "Send in full"}</button>
              </span>
            {/if}
          </li>
        {/each}
      </ul>
    {/if}
    {#if importing}
      <p class="importing" role="status">{importing}</p>
    {/if}
    <label class="visually-hidden" for="composer-input">Message</label>
    <textarea
      id="composer-input"
      bind:this={textarea}
      bind:value
      rows="1"
      placeholder={pending.length ? "Ask about the attached files…" : "Message… (Shift+Enter for a new line)"}
      onkeydown={onKeydown}
      autocomplete="off"
      spellcheck="true"
    ></textarea>
    <div class="row">
      <div class="context">
        {#if agent}
          <!-- Agent chats always answer with the agent's configured models. -->
          <button
            type="button"
            class="chip accent agent-chip"
            onclick={onopenagent}
            title={`${agent.name} answers with ${agent.default_model.model}${agent.fallback_model ? ` (fallback: ${agent.fallback_model.model})` : ""}. Click to configure.`}
          >
            ◆ {agent.name} · {agent.default_model.model}
          </button>
        {:else}
          <ModelPicker {onopenproviders} />
        {/if}
        <button
          type="button"
          class="chip"
          onclick={onattach}
          disabled={busy || importing !== null}
          title={supportsImages
            ? "Attach text files or images (up to 2 MiB each) or PDFs (up to 32 MiB each)"
            : "Attach text files (up to 2 MiB each) — the selected model does not accept images or PDFs"}
        >
          ⌁ Attach{pending.length ? ` (${pending.length})` : ""}
        </button>
        <span class="tools-anchor">
          <button
            type="button"
            class="chip"
            class:accent={activeTools > 0}
            onclick={() => (toolsOpen = !toolsOpen)}
            aria-expanded={toolsOpen}
            title={agent ? `Tools and permissions for ${agent.name}` : "Tools and permissions for this chat"}
          >
            ⚒ Tools{activeTools ? ` · ${activeTools}` : ""}
          </button>
          {#if toolsOpen}
            <ToolsMenu {scope} {agent} {chatId} {onopenconnections} onclose={() => (toolsOpen = false)} />
          {/if}
        </span>
      </div>
      {#if busy}
        <button type="button" class="btn-outline stop" onclick={onstop} title="Stop (Esc)">
          <span class="stop-icon" aria-hidden="true"></span> Stop
        </button>
      {:else}
        <button
          type="submit"
          class="btn-primary send"
          disabled={!canSend}
          title={unsupported.size ? "Remove the unsupported attachments to send" : "Send (Enter)"}
        >
          Send <span aria-hidden="true">↵</span>
        </button>
      {/if}
    </div>
  </div>
  <p class="hint">Responses can be wrong. Check important details.</p>
</form>

<style>
  .composer {
    padding: 0 var(--space-6) var(--space-3);
    background: linear-gradient(to bottom, transparent, var(--bg) 30%);
  }
  .box {
    max-width: var(--measure);
    margin: 0 auto;
    background: var(--bg-elevated);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-xl);
    padding: var(--space-3) var(--space-3) var(--space-2);
    display: grid;
    gap: var(--space-2);
    box-shadow: var(--shadow-1);
    transition: border-color var(--motion-fast) var(--ease), box-shadow var(--motion-fast) var(--ease);
  }
  .box:focus-within {
    border-color: var(--accent);
    box-shadow: 0 0 0 3px var(--accent-soft);
  }
  .pending {
    list-style: none;
    margin: 0;
    padding: 0 var(--space-1);
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
  }
  .file {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    font-size: 12.5px;
    padding: 4px 6px 4px 9px;
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
    border: 1px solid var(--border);
    max-width: 260px;
  }
  .file-icon {
    color: var(--accent);
  }
  .file-thumb {
    width: 22px;
    height: 22px;
    object-fit: cover;
    border-radius: var(--radius-sm);
    flex: none;
  }
  .file-name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .file-meta {
    color: var(--fg-faint);
    white-space: nowrap;
  }
  .file.unsupported {
    border-color: var(--danger);
  }
  .file.warn {
    flex-wrap: wrap;
    max-width: min(100%, 360px);
    border-color: var(--warning-border);
    background: var(--warning-soft);
  }
  .file-warning {
    flex-basis: 100%;
    min-width: 0;
    color: var(--warning);
    font-size: 11.5px;
    overflow-wrap: anywhere;
  }
  .file.large {
    flex-wrap: wrap;
    max-width: min(100%, 360px);
  }
  .file-form {
    flex-basis: 100%;
    min-width: 0;
    color: var(--fg-faint);
    font-size: 11.5px;
  }
  .file-form-switch {
    padding: 0 4px;
    font-size: inherit;
    color: var(--accent);
    border-radius: var(--radius-sm);
  }
  .file-form-switch:hover {
    background: var(--accent-soft);
  }
  .file.unsupported .file-name {
    color: var(--danger);
    text-decoration: line-through;
  }
  .importing {
    margin: 0;
    padding: 0 var(--space-2);
    font-size: 12.5px;
    color: var(--fg-faint);
  }
  .file-remove {
    padding: 0 4px;
    color: var(--fg-faint);
    border-radius: var(--radius-sm);
  }
  .file-remove:hover {
    color: var(--danger);
    background: var(--danger-soft);
  }
  textarea {
    width: 100%;
    resize: none;
    border: none;
    background: transparent;
    outline: none;
    max-height: 220px;
    padding: var(--space-1) var(--space-2);
    font-size: 15px;
    line-height: 1.5;
    user-select: text;
    -webkit-user-select: text;
  }
  textarea::placeholder {
    color: var(--fg-faint);
  }
  textarea:focus-visible {
    box-shadow: none;
  }
  .row {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .context {
    display: flex;
    gap: 6px;
    flex-wrap: wrap;
    align-items: center;
    min-width: 0;
  }
  .agent-chip {
    max-width: 280px;
    overflow: hidden;
    text-overflow: ellipsis;
  }
  .tools-anchor {
    position: relative;
    display: inline-flex;
  }
  .send,
  .stop {
    border-radius: 999px;
    padding: 6px 14px;
  }
  .stop-icon {
    width: 9px;
    height: 9px;
    background: currentColor;
    border-radius: 2px;
  }
  .hint {
    max-width: var(--measure);
    margin: var(--space-2) auto 0;
    text-align: center;
    font-size: 11.5px;
    color: var(--fg-faint);
  }
</style>
