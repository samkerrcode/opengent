<script lang="ts">
  import { untrack } from "svelte";
  import Switch from "$lib/components/Switch.svelte";
  import type { PermissionScope } from "$lib/ipc/commands";
  import { displayPath } from "./native";
  import { nativeStore } from "./native-store.svelte";

  // Folders granted to a chat's or agent's native tools. Folders are picked natively and
  // addressed by alias; paths are shown for the user only. `chatId` adds "Open workspace".
  let { scope, chatId = null }: { scope: PermissionScope; chatId?: string | null } = $props();

  const folders = $derived(nativeStore.foldersFor(scope) ?? []);
  let busy = $state(false);

  $effect(() => {
    const s = scope;
    untrack(() => void nativeStore.loadFolders(s));
  });

  async function run(p: () => Promise<unknown>) {
    busy = true;
    try {
      await p();
    } catch {
      // Shown through `nativeStore.error`.
    } finally {
      busy = false;
    }
  }
</script>

<div class="folders">
  <span class="k">Folders</span>
  {#each folders as f (f.name)}
    <div class="folder">
      <span class="alias" title={displayPath(f.path)}>@{f.name}</span>
      <span class="path" title={displayPath(f.path)}>{displayPath(f.path)}</span>
      <Switch
        small
        checked={f.writable}
        disabled={busy}
        label="Allow changes in @{f.name}"
        title={f.writable ? "Read-write: write tools may change files here" : "Read-only: tools can only read files here"}
        onchange={(v) => run(() => nativeStore.setWritable(scope, f.name, v))}
      />
      <span class="mode">{f.writable ? "read-write" : "read-only"}</span>
      <button type="button" class="rm" disabled={busy} aria-label="Remove @{f.name}" title="Remove this folder" onclick={() => run(() => nativeStore.removeFolder(scope, f.name))}>✕</button>
    </div>
  {:else}
    <p class="hint">Only the chat workspace. Add a folder to let the tools read files in it (read-only until you allow changes).</p>
  {/each}
  {#if nativeStore.error}<p class="err">{nativeStore.error}</p>{/if}
  <div class="acts">
    <button type="button" class="act" disabled={busy || folders.length >= (nativeStore.status?.max_folders ?? Infinity)} onclick={() => run(() => nativeStore.addFolder(scope))}>Add folder…</button>
    {#if chatId}
      <button type="button" class="act" onclick={() => chatId && nativeStore.openWorkspace(chatId)}>Open workspace folder</button>
    {/if}
  </div>
</div>

<style>
  .folders {
    display: grid;
    gap: 4px;
    font-size: 12px;
  }
  .k {
    font-size: 10.5px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--fg-faint);
  }
  .folder {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .alias {
    flex: none;
    font-weight: 500;
  }
  .path {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--fg-faint);
  }
  .mode {
    flex: none;
    width: 62px;
    font-size: 11px;
    color: var(--fg-faint);
  }
  .rm {
    flex: none;
    padding: 0 4px;
    font-size: 11px;
    color: var(--fg-faint);
  }
  .rm:hover {
    color: var(--danger);
  }
  .hint {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--fg-faint);
  }
  .err {
    margin: 0;
    font-size: 11.5px;
    color: var(--danger);
  }
  .acts {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
  }
  .act {
    font-size: 11.5px;
    padding: 2px 4px;
    color: var(--accent);
  }
</style>
