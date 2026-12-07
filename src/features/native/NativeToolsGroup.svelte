<script lang="ts">
  import { onMount } from "svelte";
  import Switch from "$lib/components/Switch.svelte";
  import { nav } from "$lib/state/nav.svelte";
  import ToolAccessBadge from "$features/mcp/ToolAccessBadge.svelte";
  import ToolPolicySelect from "$features/mcp/ToolPolicySelect.svelte";
  import { mcpStore } from "$features/mcp/mcp-store.svelte";
  import { agentStore } from "$features/agents/agent-store.svelte";
  import { ownAccess, snapshotAccess, toolOn, toolPolicy, withTool } from "$features/mcp/permissions";
  import { describeError, type Agent, type AgentServerAccess, type PermissionScope, type ToolInfo, type ToolPolicy } from "$lib/ipc/commands";
  import { activeBuiltins, commandsUnavailable, commandsUnavailableHint, commandsUnsandboxed, nativeSource, nativeView, NATIVE_SERVER_ID, RUN_COMMAND } from "./native";
  import { nativeStore } from "./native-store.svelte";
  import UnsandboxedBadge from "./UnsandboxedBadge.svelte";
  import NativeFolders from "./NativeFolders.svelte";
  import NativeDomains from "./NativeDomains.svelte";
  import { ARTIFACTS_SERVER_ID } from "$features/artifacts/artifacts";
  import { artifactStore } from "$features/artifacts/artifact-store.svelte";

  // A built-in tool group in the ⚒ Tools menu: on/off and per-tool permissions in this chat
  // (or agent), plus the native tools' folders and their commands' allowed domains. Turned
  // on app-wide in its Settings section.
  let {
    scope,
    agent = null,
    chatId,
    onclose,
    group = "native",
  }: {
    scope: PermissionScope;
    agent?: Agent | null;
    chatId: string;
    onclose: () => void;
    group?: "native" | "artifacts";
  } = $props();

  let open = $state(false);
  let error = $state<string | null>(null);

  const isNative = $derived(group === "native");
  const serverId = $derived(isNative ? NATIVE_SERVER_ID : ARTIFACTS_SERVER_ID);
  const settingsSection = $derived(isNative ? "native_tools" : "artifacts");
  const settingsName = $derived(isNative ? "Settings → Native tools" : "Settings → Artifacts");

  onMount(() => {
    if (group === "native" && !nativeStore.status) void nativeStore.load();
    if (group === "artifacts" && !artifactStore.status) void artifactStore.loadStatus();
  });

  const status = $derived(isNative ? nativeStore.status : artifactStore.status);
  const isAgent = $derived(scope.kind === "agent");
  const view = $derived(nativeView(mcpStore.scopedFor(scope), serverId));
  const access = $derived<AgentServerAccess | null>(agent?.servers.find((a) => a.server_id === serverId) ?? null);
  const on = $derived(isAgent ? access !== null : (view?.in_scope ?? true));
  const own = $derived(access && status ? ownAccess(access, nativeSource(status)) : null);
  const active = $derived(activeBuiltins(view));
  // Commands can run in this scope without a sandbox: the badge stays on the group's row.
  const unsandboxed = $derived(
    isNative &&
      nativeStore.status !== null &&
      nativeStore.status.commands_allowed &&
      commandsUnsandboxed(nativeStore.status) &&
      on &&
      (view?.tools.some((t) => t.name === RUN_COMMAND && t.in_scope && !t.ceiling && t.policy !== "block") ?? false),
  );

  async function act(p: Promise<unknown>) {
    error = null;
    try {
      await p;
      if (isAgent) await agentStore.load();
    } catch (e) {
      error = describeError(e);
    }
  }

  function saveAccess(a: AgentServerAccess | null) {
    if (agent) void act(mcpStore.setAgentServerAccess(agent.id, serverId, a));
  }

  function toggle(v: boolean) {
    if (scope.kind === "chat") return void act(mcpStore.setChatServerEnabled(scope.id, serverId, v));
    if (!status) return;
    saveAccess(v ? (own ?? snapshotAccess(nativeSource(status))) : null);
  }

  function setChatTool(name: string, p: ToolPolicy | null) {
    if (scope.kind === "chat") void act(mcpStore.setChatToolPolicy(scope.id, serverId, name, p));
  }

  function setAgentTool(t: ToolInfo, p: ToolPolicy | "on") {
    if (own) saveAccess(withTool(own, t, p));
  }

  function openSettings() {
    onclose();
    nav.openSettings(settingsSection);
  }
</script>

{#if status}
  <div class="group">
    <div class="srow">
      <button
        type="button"
        class="expand"
        class:open
        onclick={() => (open = !open)}
        disabled={!status.enabled || !on}
        aria-label={isNative ? "Native tool permissions and folders" : "Artifact tool permissions"}
      >›</button>
      <span class="dot" class:ok={status.enabled && on} aria-hidden="true"></span>
      <span class="glyph" aria-hidden="true">{isNative ? "▤" : "◫"}</span>
      <span class="sname">{status.name}</span>
      {#if status.enabled && unsandboxed}<UnsandboxedBadge />{/if}
      <span class="scount">
        {#if !status.enabled}off in Settings{:else if !on}{isAgent ? "not used by agent" : "off in this chat"}{:else}{active} of {status.tools.length} tools{/if}
      </span>
      {#if status.enabled}
        <Switch
          small
          checked={on}
          label={isNative ? "Use native tools" : "Use artifact tools"}
          title={on ? (isAgent ? "Stop using in this agent" : "Turn off for this chat") : (isAgent ? "Use in this agent" : "Turn on for this chat")}
          onchange={toggle}
        />
      {:else}
        <button type="button" class="enable" onclick={openSettings}>Enable in Settings…</button>
      {/if}
    </div>
    {#if error}<p class="err">{error}</p>{/if}
    {#if open && status.enabled && on}
      <div class="sub">
        {#each status.tools as t (t.name)}
          {@const st = view?.tools.find((x) => x.name === t.name)}
          {@const agentOn = own ? toolOn(own, t.name) : false}
          {@const unavailable = isNative && nativeStore.status !== null && commandsUnavailable(t.name, nativeStore.status)}
          {@const ceiling = t.policy === "block" || unavailable}
          <div class="tool" class:off={ceiling || (isAgent ? !agentOn : st?.policy === "block")} title={t.description ?? t.name}>
            {#if isAgent && own && !ceiling}
              <Switch small checked={agentOn} label="Use {t.name}" onchange={(v) => setAgentTool(t, v ? "on" : "block")} />
            {/if}
            <span class="tname">{t.title ?? t.name}</span>
            {#if isNative && t.name === RUN_COMMAND && !unavailable && commandsUnsandboxed(nativeStore.status)}<UnsandboxedBadge />{/if}
            <ToolAccessBadge access={t.access} />
            {#if unavailable}
              <span class="ceil" title={commandsUnavailableHint(nativeStore.status!, `in ${settingsName}`)}>not available</span>
            {:else if ceiling}
              <span class="ceil" title="Disabled in {settingsName} — no chat or agent can turn it on">off in Settings</span>
            {:else if isAgent && own}
              {#if agentOn}
                <ToolPolicySelect value={toolPolicy(own, t.name)} allowDisable={false} label="Permission for {t.name}" onchange={(p) => setAgentTool(t, p)} />
              {/if}
            {:else if st}
              {#if st.overridden}
                <button type="button" class="ovr" title="Set for this chat — click to use the default from Settings" onclick={() => setChatTool(t.name, null)}>●</button>
              {/if}
              <ToolPolicySelect value={st.policy} label="Permission for {t.name}" onchange={(p) => setChatTool(t.name, p)} />
            {/if}
          </div>
        {/each}
        {#if isNative}<NativeFolders {scope} {chatId} />{/if}
        {#if isNative && nativeStore.status?.commands_allowed}<NativeDomains {scope} />{/if}
      </div>
    {/if}
  </div>
{/if}

<style>
  .group {
    border-radius: var(--radius-md);
    margin-bottom: 2px;
  }
  .group:hover {
    background: var(--bg-hover);
  }
  .srow {
    display: flex;
    align-items: center;
    gap: 7px;
    padding: 5px 6px;
  }
  .expand {
    width: 18px;
    padding: 0;
    justify-content: center;
    color: var(--fg-faint);
    transition: transform var(--motion-fast) var(--ease);
    display: inline-flex;
  }
  .expand.open {
    transform: rotate(90deg);
  }
  .expand:disabled {
    visibility: hidden;
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    flex: none;
    background: var(--border-strong);
  }
  .dot.ok {
    background: var(--success);
  }
  .glyph {
    width: 16px;
    text-align: center;
    font-size: 12px;
    color: var(--fg-muted);
  }
  .sname {
    font-size: 13px;
    font-weight: 500;
    white-space: nowrap;
  }
  .scount {
    margin-left: auto;
    font-size: 11px;
    color: var(--fg-faint);
    flex: none;
  }
  .enable {
    font-size: 11px;
    padding: 1px 6px;
    color: var(--accent);
  }
  .err {
    margin: 0 6px 4px 31px;
    font-size: 11.5px;
    color: var(--danger);
  }
  .sub {
    margin: 0 6px 6px 31px;
    padding: 6px 8px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg);
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: 4px;
  }
  .tool {
    display: flex;
    align-items: center;
    gap: 6px;
    font-size: 12px;
  }
  .tool.off .tname {
    opacity: 0.5;
  }
  .tname {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .ceil {
    flex: none;
    font-size: 11px;
    color: var(--fg-faint);
  }
  .ovr {
    flex: none;
    padding: 0 2px;
    font-size: 9px;
    color: var(--accent);
  }
  .sub :global(.folders),
  .sub :global(.network) {
    margin-top: 4px;
    padding-top: 6px;
    border-top: 1px solid var(--border);
  }
</style>
