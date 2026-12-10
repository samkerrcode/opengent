<script lang="ts">
  import { onMount } from "svelte";
  import { listen } from "@tauri-apps/api/event";
  import { openUrl } from "@tauri-apps/plugin-opener";
  import { describeError, type AppInfo } from "$lib/ipc/commands";
  import { loadAppInfo } from "$lib/app-info";
  import { isMac } from "$lib/platform";
  import { product } from "$lib/generated/product";
  import Sidebar from "$features/history/Sidebar.svelte";
  import ChatView from "$features/chat/ChatView.svelte";
  import ProviderSettings from "$features/providers/ProviderSettings.svelte";
  import McpSettings from "$features/mcp/McpSettings.svelte";
  import SettingsDialog from "$features/settings/SettingsDialog.svelte";
  import { settingsStore } from "$features/settings/settings-store.svelte";
  import ContextMenu, { type ContextMenuItem } from "$lib/components/ContextMenu.svelte";
  import { copyText } from "$lib/clipboard";
  import { chatStore } from "$features/chat/chat-store.svelte";
  import { providerStore } from "$features/providers/provider-store.svelte";
  import { mcpStore } from "$features/mcp/mcp-store.svelte";
  import { nativeStore } from "$features/native/native-store.svelte";
  import { artifactStore } from "$features/artifacts/artifact-store.svelte";
  import { isolationStore } from "$features/artifacts/canvas/isolation.svelte";
  import { canvasRunner } from "$features/artifacts/canvas/runner.svelte";
  import { agentStore } from "$features/agents/agent-store.svelte";
  import AgentsView from "$features/agents/AgentsView.svelte";
  import AgentEditor from "$features/agents/AgentEditor.svelte";
  import { nav } from "$lib/state/nav.svelte";

  let appInfo = $state<AppInfo | null>(null);
  let bootError = $state<string | null>(null);

  onMount(async () => {
    // macOS sends ⌘, through the native menu (`OPEN_SETTINGS_EVENT`), not the webview.
    void listen("open-settings", () => nav.toggleSettings());
    // Every canvas frame lost its grant (isolation revoked, or a WebView2 process ended):
    // unload the running one and re-read whether canvases can still run.
    void listen("canvas-frames-reset", () => {
      canvasRunner.reset();
      void isolationStore.refresh();
    });
    // Can wait up to 10 s for the startup check, so it never holds up the first render.
    void isolationStore.load();
    try {
      appInfo = await loadAppInfo();
      void mcpStore.init();
      void nativeStore.load();
      void artifactStore.loadStatus();
      void chatStore.initBackground();
      await Promise.all([settingsStore.load(), providerStore.load(), chatStore.loadList(), agentStore.init()]);
    } catch (e) {
      bootError = describeError(e);
    }
    const empty = chatStore.chats.find((c) => c.summary.message_count === 0 && !c.summary.agent_id);
    if (empty) await chatStore.select(empty.summary.id);
    else await chatStore.newChat();
  });

  function onKeydown(e: KeyboardEvent) {
    const mod = e.metaKey || e.ctrlKey;
    if (!mod) return;
    if (e.key.toLowerCase() === "n") {
      e.preventDefault();
      nav.showChat();
      void chatStore.newChat();
    } else if (e.key === "," && !isMac) {
      // On macOS the menu owns ⌘,; handling it here too would toggle Settings twice.
      e.preventDefault();
      nav.toggleSettings();
    }
  }

  let ctxMenu = $state<{ x: number; y: number; items: ContextMenuItem[] } | null>(null);

  // Suppress the webview's browser-style context menu (Reload / Inspect Element) so the app
  // feels native. Editable fields keep their native editing menu; .selectable regions (chat
  // messages) get a minimal app-styled menu of real text operations instead — the native
  // text menu can't be filtered and would still leak "Inspect Element" in dev builds.
  function onContextMenu(e: MouseEvent) {
    const el = e.target as HTMLElement | null;
    if (el?.closest("input, textarea, [contenteditable='true']")) {
      ctxMenu = null;
      return;
    }
    e.preventDefault();
    const region = el?.closest(".selectable");
    if (!region) {
      ctxMenu = null;
      return;
    }
    const selection = window.getSelection()?.toString() ?? "";
    ctxMenu = {
      x: e.clientX,
      y: e.clientY,
      items: [
        {
          label: "Copy",
          disabled: !selection,
          action: () => void copyText(selection),
        },
        {
          label: "Select All",
          action: () => window.getSelection()?.selectAllChildren(region),
        },
      ],
    };
  }

  // Links in rendered Markdown open in the system browser; the webview never navigates.
  function onClick(e: MouseEvent) {
    const anchor = (e.target as HTMLElement | null)?.closest("a[href]");
    if (!anchor) return;
    e.preventDefault();
    const href = anchor.getAttribute("href") ?? "";
    if (/^https?:\/\//i.test(href)) void openUrl(href);
  }
</script>

<svelte:window onkeydown={onKeydown} oncontextmenu={onContextMenu} />
<svelte:document onclick={onClick} />

<div class="shell">
  <Sidebar {appInfo} />
  <main class="canvas" aria-label="Conversation">
    {#if bootError}
      <div class="boot-error" role="alert">
        <strong>{product.displayName} could not start.</strong>
        <span>{bootError}</span>
      </div>
    {:else if nav.view.kind === "agents"}
      <AgentsView />
    {:else if nav.view.kind === "agent"}
      {#key nav.view.agentId}
        <AgentEditor agentId={nav.view.agentId} onopenconnections={() => nav.openSettings("connections")} />
      {/key}
    {:else if chatStore.active}
      <ChatView chat={chatStore.active} onopenproviders={() => nav.openSettings("providers")} onopenconnections={() => nav.openSettings("connections")} />
    {/if}
    {#if chatStore.error}
      <div class="toast" role="alert">
        <span>{chatStore.error}</span>
        <button class="btn-ghost btn-sm" onclick={() => (chatStore.error = null)} aria-label="Dismiss">✕</button>
      </div>
    {/if}
  </main>
</div>

<!-- Settings comes first: when its rail opens Providers or Connections, it is torn down
     (restoring focus to its opener) before the next dialog captures that opener. -->
{#if nav.modal === "settings"}
  <SettingsDialog onclose={() => nav.closeModal()} />
{/if}

{#if nav.modal === "providers"}
  <ProviderSettings onclose={() => nav.closeModal()} />
{/if}

{#if nav.modal === "connections"}
  <McpSettings onclose={() => nav.closeModal()} />
{/if}

{#if ctxMenu}
  <ContextMenu x={ctxMenu.x} y={ctxMenu.y} items={ctxMenu.items} onclose={() => (ctxMenu = null)} />
{/if}

<style>
  .shell {
    display: grid;
    grid-template-columns: var(--sidebar-width) 1fr;
    /* Explicit bounded row: an implicit auto row can grow with the canvas's content past
       100% height, which scrolls the document and takes the sidebar with it. */
    grid-template-rows: minmax(0, 1fr);
    height: 100%;
    /* App shell never scrolls at the document level; inner regions scroll themselves. */
    overflow: hidden;
  }
  .canvas {
    position: relative;
    min-width: 0;
    /* Grid item min-height defaults to auto — without this it can force the row taller
       than the viewport and push the shell into document scroll. */
    min-height: 0;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  .toast {
    position: absolute;
    left: 50%;
    bottom: var(--space-4);
    transform: translateX(-50%);
    display: flex;
    align-items: center;
    gap: var(--space-2);
    padding: 8px 10px 8px 14px;
    border-radius: var(--radius-lg);
    background: var(--bg-elevated);
    border: 1px solid var(--danger);
    color: var(--danger);
    box-shadow: var(--shadow-2);
    font-size: 13px;
    z-index: 5;
    max-width: 70%;
  }
  .boot-error {
    margin: auto;
    display: grid;
    gap: var(--space-2);
    padding: var(--space-6);
    border: 1px solid var(--danger);
    border-radius: var(--radius-lg);
    max-width: 48ch;
  }
</style>
