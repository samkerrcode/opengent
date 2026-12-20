<script lang="ts">
  // A stored canvas in the chat. Nothing runs until the user clicks Run preview, which mints
  // a fresh token and loads it in a sandboxed frame; Stop (or the card unmounting) removes
  // the frame and revokes the token. Source shows the page as inert text. Where isolation
  // isn't confirmed, only Source is offered.
  //
  // Export… saves the stored page as an .html file through the native save dialog (Rust reads
  // the page and owns the path). It runs nothing, so it's offered whether or not canvases can
  // run here. Until the user ticks "Don't show this again", a notice first says the saved file
  // runs outside the app's sandbox.
  //
  // Maximize lays the same card over the chat pane (sidebar still visible) with CSS alone:
  // the frame is never moved or re-created, so a running canvas keeps its state. A
  // placeholder holds the card's height in the transcript meanwhile, so nothing below jumps.
  // Restore, Escape or Stop puts it back. While maximized, keyboard focus is kept out of the
  // chat pane it covers (Safari 15.6 has no `inert`).
  import { tick } from "svelte";
  import { containFocus } from "$lib/focus-trap";
  import { commands, describeError } from "$lib/ipc/commands";
  import { nav } from "$lib/state/nav.svelte";
  import { settingsStore } from "$features/settings/settings-store.svelte";
  import type { ArtifactRef } from "../artifacts";
  import { artifactStore } from "../artifact-store.svelte";
  import { CANVAS_FRAME } from "./frame";
  import { isolationStore } from "./isolation.svelte";
  import { canvasKey, canvasRunner } from "./runner.svelte";
  import { sourceView } from "./source";

  let { chatId, ref }: { chatId: string; ref: ArtifactRef } = $props();
  const uid = $props.id();

  let tab = $state<"preview" | "source">("preview");
  let error = $state<string | null>(null);
  let maximized = $state(false);
  /** The card's height in the transcript, held by the placeholder while maximized. */
  let slotHeight = $state<number | null>(null);
  let card = $state<HTMLElement | null>(null);
  let sizeButton = $state<HTMLButtonElement | null>(null);
  let exportButton = $state<HTMLButtonElement | null>(null);
  let notice = $state<HTMLElement | null>(null);
  let noticeButton = $state<HTMLButtonElement | null>(null);
  /** The notice before an export is open. */
  let confirming = $state(false);
  let dontWarnAgain = $state(false);
  let exporting = $state(false);
  let exportError = $state<string | null>(null);
  // The chat pane the maximized card covers: its containing block.
  const contain = containFocus(
    () => card?.closest("main") ?? null,
    () => nav.modal !== null,
  );

  const key = $derived(canvasKey(chatId, ref.id));
  const title = $derived(ref.title || "Canvas");
  const isolation = $derived(isolationStore.status);
  const running = $derived(canvasRunner.running?.key === key ? canvasRunner.running : null);
  const starting = $derived(canvasRunner.starting === key);
  const entry = $derived(tab === "source" ? artifactStore.get(chatId, ref.id) : undefined);
  // Only something to look at is worth maximizing: a running (or starting) canvas, or Source.
  const canMaximize = $derived(tab === "source" || running !== null || starting);
  const html = $derived(entry?.artifact?.payload.kind === "canvas" ? entry.artifact.payload.spec.html : null);

  $effect(() => {
    void isolationStore.load();
  });

  // Leaving the chat (or the reply being replaced) stops the canvas and revokes its token.
  $effect(() => {
    const k = key;
    return () => canvasRunner.stop(k);
  });

  // Nothing left to show (the canvas was unloaded while its preview was maximized): restore.
  $effect(() => {
    if (maximized && !canMaximize) void setMaximized(false);
  });

  $effect(() => {
    if (tab === "source") void artifactStore.fetch(chatId, ref.id);
  });

  // One button that turns between Run preview and Stop, so the focused control is never
  // removed from under the keyboard.
  async function runOrStop() {
    if (running) {
      canvasRunner.stop(key);
      // Focus stays on this button (now Run preview), not the size button.
      void setMaximized(false, false);
      return;
    }
    if (starting) return;
    error = null;
    tab = "preview";
    error = await canvasRunner.start(chatId, ref.id);
  }

  async function exportClicked() {
    if (exporting) return;
    exportError = null;
    if (confirming) {
      noticeButton?.focus();
      return;
    }
    // Shown until turned off, including while settings haven't loaded.
    if (settingsStore.settings?.artifacts.warn_before_canvas_export ?? true) {
      dontWarnAgain = false;
      confirming = true;
      await tick();
      noticeButton?.focus();
      return;
    }
    await exportCanvas();
  }

  function closeNotice() {
    confirming = false;
    exportButton?.focus();
  }

  function confirmExport() {
    const remember = dontWarnAgain;
    closeNotice();
    void exportCanvas(remember);
  }

  /** The whole export, guarded as one: saving the notice choice, then the dialog. */
  async function exportCanvas(remember = false) {
    if (exporting) return;
    exporting = true;
    try {
      // Best effort: if it isn't stored, the notice just shows again next time.
      if (remember) await settingsStore.update({ artifacts: { warn_before_canvas_export: false } }).catch(() => {});
      await commands.exportCanvas(chatId, ref.id);
    } catch (e) {
      exportError = describeError(e);
    } finally {
      exporting = false;
    }
  }

  async function setMaximized(on: boolean, refocus = true) {
    if (on === maximized) return;
    slotHeight = on ? (card?.offsetHeight ?? null) : null;
    maximized = on;
    if (!refocus) return;
    // The button moves with the card; keep focus on it so the keyboard follows.
    await tick();
    sizeButton?.focus();
  }

  // Escape restores only when nothing else claimed it (menus, the composer's stop) and the key
  // came from the card or from nowhere in particular, not from a control in another part of the app.
  function onkeydown(e: KeyboardEvent) {
    // Escape in the export notice closes it (and the card stays maximized).
    if (confirming && e.key === "Escape" && !e.defaultPrevented && notice?.contains(e.target as Node | null)) {
      e.preventDefault();
      closeNotice();
      return;
    }
    if (!maximized || e.key !== "Escape" || nav.modal || e.defaultPrevented) return;
    const target = e.target as Node | null;
    const fromCard = target === document.body || target === document.documentElement || !!card?.contains(target);
    if (!fromCard) return;
    e.preventDefault();
    void setMaximized(false);
  }
</script>

<svelte:window {onkeydown} />

<div class="slot" style:height={slotHeight === null ? undefined : `${slotHeight}px`}>
<section class="canvas-card" class:maximized aria-label="Canvas: {title}" bind:this={card} {@attach maximized ? contain : null}>
  <div class="head">
    <span class="kind">Canvas</span>
    <span class="title" {title}>{title}</span>
    <div class="tabs" role="tablist" aria-label="View">
      <button type="button" role="tab" aria-selected={tab === "preview"} onclick={() => (tab = "preview")}>Preview</button>
      <button type="button" role="tab" aria-selected={tab === "source"} onclick={() => (tab = "source")}>Source</button>
    </div>
    <!-- While exporting it stays enabled (aria-disabled, the click is ignored) to keep focus. -->
    <button
      type="button"
      class="btn-sm btn-ghost"
      bind:this={exportButton}
      aria-disabled={exporting ? "true" : undefined}
      aria-expanded={confirming}
      title="Save the page as an HTML file"
      onclick={exportClicked}
    >
      Export…
    </button>
    {#if running || isolation.kind !== "unavailable"}
      <!-- While starting it stays enabled (aria-disabled, the click is ignored) to keep focus. -->
      <button
        type="button"
        class="btn-sm {running ? 'btn-outline' : 'btn-primary'}"
        disabled={!running && isolation.kind === "checking"}
        aria-disabled={!running && starting ? "true" : undefined}
        title={!running && isolation.kind === "checking" ? "Checking whether canvases can run on this computer…" : undefined}
        onclick={runOrStop}
      >
        {running ? "Stop" : starting ? "Starting…" : "Run preview"}
      </button>
    {/if}
    {#if canMaximize || maximized}
    <button
      type="button"
      class="icon"
      bind:this={sizeButton}
      aria-label={maximized ? "Restore canvas size" : "Maximize canvas"}
      title={maximized ? "Restore (Esc)" : "Maximize"}
      onclick={() => setMaximized(!maximized)}
    >
      {#if maximized}
        <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M6 2.5V6H2.5M10 2.5V6h3.5M13.5 10H10v3.5M2.5 10H6v3.5"/></svg>
      {:else}
        <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 6V2.5H6M10 2.5h3.5V6M13.5 10v3.5H10M6 13.5H2.5V10"/></svg>
      {/if}
    </button>
    {/if}
  </div>

  {#if confirming}
    <div class="notice" role="group" aria-label="Before you export" bind:this={notice}>
      <div id="{uid}-warning">
        <p><strong>The exported page runs outside the app's sandbox.</strong></p>
        <p>
          When opened in a browser, it can access the internet, load external scripts, open windows and
          store data. Only open it if you trust its contents.
        </p>
      </div>
      <label class="check">
        <input type="checkbox" bind:checked={dontWarnAgain} />
        Don't show this again
      </label>
      <div class="actions">
        <button
          type="button"
          class="btn-sm btn-primary"
          bind:this={noticeButton}
          aria-describedby="{uid}-warning"
          onclick={confirmExport}
        >
          Export…
        </button>
        <button type="button" class="btn-sm btn-ghost" onclick={closeNotice}>Cancel</button>
      </div>
    </div>
  {/if}

  {#if error}
    <p class="note err" role="alert">Couldn't start the canvas: {error}</p>
  {/if}
  {#if exportError}
    <p class="note err" role="alert">Couldn't export the canvas: {exportError}</p>
  {/if}

  <!-- Hidden, not removed, while Source is open: a running canvas keeps its state. -->
  <div class="pane" hidden={tab !== "preview"}>
    {#if running}
      <div class="frame">
        <!-- CANVAS_FRAME: exactly `allow-scripts`, no referrer (shared with the harness). -->
        <iframe {...CANVAS_FRAME} src={running.url} {title}></iframe>
      </div>
    {:else if isolation.kind === "unavailable"}
      <p class="note">
        Canvases can't run on this computer: {isolation.reason}. You can still read the page under Source.
      </p>
    {:else if isolation.kind === "checking"}
      <p class="note">Checking whether canvases can run on this computer…</p>
    {:else}
      <p class="note">
        An interactive page the model wrote. It runs only when you start it, in a sandbox with no
        access to the app, your files or the network.
      </p>
    {/if}
  </div>

  {#if tab === "source"}
    <div class="pane">
      {#if html !== null}
        <pre class="source selectable"><code class="hljs" {@attach sourceView(html)}></code></pre>
      {:else if entry?.error}
        <p class="note err">The source couldn't be loaded ({entry.error}).</p>
      {:else if entry?.artifact}
        <p class="note err">This artifact isn't a canvas.</p>
      {:else}
        <p class="note" aria-busy="true">Loading source…</p>
      {/if}
    </div>
  {/if}
</section>
</div>

<style>
  .slot {
    margin: 6px 0 10px;
  }
  .canvas-card {
    max-width: 760px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
    font-size: 13px;
    overflow: hidden;
  }
  /* Over the chat pane (main.canvas is the containing block; the transcript's scroller
     isn't positioned, so the card neither scrolls nor clips with it). Below the drop overlay. */
  .canvas-card.maximized {
    position: absolute;
    inset: var(--space-3);
    z-index: 3;
    max-width: none;
    display: flex;
    flex-direction: column;
    box-shadow: var(--shadow-2);
  }
  .maximized .pane {
    flex: 1;
    min-height: 0;
    display: flex;
    flex-direction: column;
  }
  .maximized .pane[hidden] {
    display: none;
  }
  .maximized .frame {
    flex: 1;
    height: auto;
    max-height: none;
    resize: none;
  }
  .maximized .source {
    flex: 1;
    max-height: none;
  }
  .head button[aria-disabled="true"] {
    opacity: 0.45;
    pointer-events: none;
  }
  /* As tall as the toolbar's buttons (the head's row), and square. */
  .icon {
    flex: none;
    align-self: stretch;
    width: 28px;
    padding: 0;
    display: flex;
    align-items: center;
    justify-content: center;
    border-radius: var(--radius-sm);
    color: var(--fg-muted);
  }
  .icon svg {
    display: block;
  }
  .icon:hover {
    background: var(--bg-hover);
    color: var(--fg);
  }
  .head {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 6px 8px 6px 10px;
    border-bottom: 1px solid var(--border);
  }
  .kind {
    flex: none;
    font-size: 11px;
    color: var(--fg-faint);
    text-transform: uppercase;
    letter-spacing: 0.04em;
  }
  .title {
    flex: 1;
    min-width: 0;
    font-weight: 500;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tabs {
    display: flex;
    flex: none;
    gap: 2px;
  }
  .tabs button {
    padding: 2px 8px;
    border-radius: var(--radius-sm);
    font-size: 12px;
    color: var(--fg-muted);
  }
  .tabs button[aria-selected="true"] {
    background: var(--bg-hover);
    color: var(--fg);
  }
  .tabs button:not([aria-selected="true"]):hover {
    color: var(--fg);
  }
  .note {
    margin: 0;
    padding: 10px;
    font-size: 12px;
    color: var(--fg-muted);
  }
  .err {
    color: var(--danger);
  }
  .notice {
    flex: none;
    display: grid;
    gap: 8px;
    padding: 10px;
    border-bottom: 1px solid var(--border);
    font-size: 12px;
  }
  .notice p {
    margin: 0;
    color: var(--fg-muted);
  }
  .notice p + p {
    margin-top: 4px;
  }
  .notice strong {
    color: var(--fg);
    font-weight: 600;
  }
  .check {
    display: flex;
    align-items: center;
    gap: 6px;
    color: var(--fg-muted);
  }
  .check input {
    margin: 0;
  }
  .actions {
    display: flex;
    gap: 8px;
  }
  .frame {
    height: 420px;
    min-height: 160px;
    max-height: 80vh;
    resize: vertical;
    overflow: hidden;
  }
  iframe {
    display: block;
    width: 100%;
    height: 100%;
    border: 0;
    /* Pages that set no background expect a white one, whatever the app's theme. */
    background: #fff;
  }
  .source {
    margin: 0;
    max-height: 420px;
    overflow: auto;
    padding: 10px;
    background: var(--code-bg);
    font-size: 12px;
    line-height: 1.5;
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
</style>
