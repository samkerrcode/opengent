<script lang="ts">
  // One artifact a tool result references, fetched from storage and drawn by its kind.
  import ChartView from "./chart/ChartView.svelte";
  import { canRender, isKnownCanvas, type ArtifactRef } from "./artifacts";
  import { artifactStore } from "./artifact-store.svelte";

  let { chatId, ref }: { chatId: string; ref: ArtifactRef } = $props();

  const supported = $derived(canRender(ref));
  const entry = $derived(artifactStore.get(chatId, ref.id));

  $effect(() => {
    if (supported) void artifactStore.fetch(chatId, ref.id);
  });
</script>

{#if isKnownCanvas(ref)}
  <p class="note">“{ref.title || "Canvas"}” is an interactive canvas, saved with this chat. This version of the app can't run canvases yet.</p>
{:else if !supported}
  <p class="note">“{ref.title || "Artifact"}” was made by a newer version of this app and can't be shown here.</p>
{:else if entry?.artifact && entry.artifact.payload.kind === "chart"}
  <ChartView spec={entry.artifact.payload.spec} />
{:else if entry?.error}
  <p class="note err">The chart “{ref.title}” couldn't be loaded ({entry.error}).</p>
{:else}
  <div class="placeholder" aria-busy="true">Loading chart…</div>
{/if}

<style>
  .note {
    margin: 4px 0 8px;
    font-size: 12px;
    color: var(--fg-muted);
  }
  .err {
    color: var(--danger);
  }
  .placeholder {
    margin: 6px 0 10px;
    height: 120px;
    max-width: 760px;
    border: 1px dashed var(--border);
    border-radius: var(--radius-md);
    display: flex;
    align-items: center;
    justify-content: center;
    font-size: 12px;
    color: var(--fg-faint);
  }
</style>
