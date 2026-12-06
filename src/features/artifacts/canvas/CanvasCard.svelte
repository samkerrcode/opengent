<script lang="ts">
  // A stored canvas in the chat. Nothing runs until the user clicks Run preview, which mints
  // a fresh token and loads it in a sandboxed frame; Stop (or the card unmounting) removes
  // the frame and revokes the token. Source shows the page as inert text. Where isolation
  // isn't confirmed, only Source is offered.
  import type { ArtifactRef } from "../artifacts";
  import { artifactStore } from "../artifact-store.svelte";
  import { isolationStore } from "./isolation.svelte";
  import { canvasKey, canvasRunner } from "./runner.svelte";
  import { sourceView } from "./source";

  let { chatId, ref }: { chatId: string; ref: ArtifactRef } = $props();

  let tab = $state<"preview" | "source">("preview");
  let error = $state<string | null>(null);

  const key = $derived(canvasKey(chatId, ref.id));
  const title = $derived(ref.title || "Canvas");
  const isolation = $derived(isolationStore.status);
  const running = $derived(canvasRunner.running?.key === key ? canvasRunner.running : null);
  const starting = $derived(canvasRunner.starting === key);
  const entry = $derived(tab === "source" ? artifactStore.get(chatId, ref.id) : undefined);
  const html = $derived(entry?.artifact?.payload.kind === "canvas" ? entry.artifact.payload.spec.html : null);

  $effect(() => {
    void isolationStore.load();
  });

  // Leaving the chat (or the reply being replaced) stops the canvas and revokes its token.
  $effect(() => {
    const k = key;
    return () => canvasRunner.stop(k);
  });

  $effect(() => {
    if (tab === "source") void artifactStore.fetch(chatId, ref.id);
  });

  async function run() {
    error = null;
    tab = "preview";
    error = await canvasRunner.start(chatId, ref.id);
  }

  function stop() {
    canvasRunner.stop(key);
  }
</script>

<section class="canvas-card" aria-label="Canvas: {title}">
  <div class="head">
    <span class="kind">Canvas</span>
    <span class="title" {title}>{title}</span>
    <div class="tabs" role="tablist" aria-label="View">
      <button type="button" role="tab" aria-selected={tab === "preview"} onclick={() => (tab = "preview")}>Preview</button>
      <button type="button" role="tab" aria-selected={tab === "source"} onclick={() => (tab = "source")}>Source</button>
    </div>
    {#if running}
      <button type="button" class="btn-outline btn-sm" onclick={stop}>Stop</button>
    {:else if isolation.kind !== "unavailable"}
      <button
        type="button"
        class="btn-primary btn-sm"
        disabled={isolation.kind === "checking" || starting}
        title={isolation.kind === "checking" ? "Checking whether canvases can run on this computer…" : undefined}
        onclick={run}
      >
        {starting ? "Starting…" : "Run preview"}
      </button>
    {/if}
  </div>

  {#if error}
    <p class="note err" role="alert">Couldn't start the canvas: {error}</p>
  {/if}

  <!-- Hidden, not removed, while Source is open: a running canvas keeps its state. -->
  <div class="pane" hidden={tab !== "preview"}>
    {#if running}
      <div class="frame">
        <!-- Exactly `allow-scripts`: never same-origin, popups, top navigation or forms. -->
        <iframe sandbox="allow-scripts" src={running.url} {title} referrerpolicy="no-referrer"></iframe>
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

<style>
  .canvas-card {
    margin: 6px 0 10px;
    max-width: 760px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
    font-size: 13px;
    overflow: hidden;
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
