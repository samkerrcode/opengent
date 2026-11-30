<script lang="ts">
  import { onMount } from "svelte";
  import { describeError, type SettingsPatch, type ToolPolicy } from "$lib/ipc/commands";
  import Switch from "$lib/components/Switch.svelte";
  import ToolAccessBadge from "$features/mcp/ToolAccessBadge.svelte";
  import ToolPolicySelect from "$features/mcp/ToolPolicySelect.svelte";
  import { displayPath, withToolPolicy } from "$features/native/native";
  import { nativeStore } from "$features/native/native-store.svelte";
  import { settingsStore } from "./settings-store.svelte";
  import SettingsGroup from "./SettingsGroup.svelte";
  import SettingRow from "./SettingRow.svelte";

  let enableError = $state<string | null>(null);
  let policyError = $state<string | null>(null);
  const native = $derived(settingsStore.settings?.native_tools);
  const overrides = $derived(native ? Object.keys(native.tool_policies).length : 0);

  onMount(() => {
    if (!nativeStore.status) void nativeStore.load();
  });

  async function update(patch: SettingsPatch, setError: (e: string | null) => void) {
    setError(null);
    try {
      await settingsStore.update(patch);
    } catch (e) {
      setError(describeError(e));
    }
    await nativeStore.settingsChanged();
  }

  const setPolicies = (tool_policies: Record<string, ToolPolicy>) =>
    update({ native_tools: { tool_policies } }, (e) => (policyError = e));

  function setTool(name: string, policy: ToolPolicy | null) {
    if (native) void setPolicies(withToolPolicy(native.tool_policies, name, policy));
  }
</script>

<SettingsGroup title="Built-in file tools">
  <SettingRow
    label="Enable native tools"
    description="Lets models read, list, preview, write and edit files in each chat's private workspace and in folders you grant from the ⚒ Tools menu. File contents a tool reads are sent to the model provider like any message. Plain chats get them by default; agents only when you add them in the agent's tools."
    error={enableError}
  >
    {#if native}
      <Switch
        checked={native.enabled}
        onchange={(on) => update({ native_tools: { enabled: on } }, (e) => (enableError = e))}
        label="Enable native tools"
      />
    {/if}
  </SettingRow>
  {#if nativeStore.status}
    <SettingRow
      label="Workspaces"
      description="Each chat gets its own folder here, with copies of its attachments in inputs/. Deleting a chat deletes its workspace."
      stacked
    >
      <span class="path selectable">{displayPath(nativeStore.status.workspaces_dir)}</span>
    </SettingRow>
  {/if}
</SettingsGroup>

<SettingsGroup
  title="Tool permissions"
  description="Defaults for every chat and agent. A chat or agent can choose Allow or Ask for itself, but can't turn on a tool disabled here. Tools never reach outside the workspace and the folders you grant."
>
  <SettingRow
    label="Default permission"
    description="Used for each tool without its own permission below."
    error={policyError}
    controlId="native-default-policy"
  >
    {#if native}
      <select
        id="native-default-policy"
        value={native.default_policy}
        onchange={(e) =>
          update({ native_tools: { default_policy: e.currentTarget.value as ToolPolicy } }, (err) => (policyError = err))}
      >
        <option value="always_allow">Allow</option>
        <option value="ask">Ask</option>
      </select>
      {#if overrides}
        <button class="btn-ghost btn-sm" onclick={() => setPolicies({})} title="Clear per-tool choices so every tool follows the default">Reset all</button>
      {/if}
    {/if}
  </SettingRow>
  {#if native && nativeStore.status}
    <ul class="tools" aria-label="Permission for each native tool">
      {#each nativeStore.status.tools as t (t.name)}
        {@const own = native.tool_policies[t.name]}
        {@const policy = own ?? native.default_policy}
        <li class="tool" class:off={policy === "block"}>
          <span class="tname" title={t.description ?? t.name}>{t.title ?? t.name}<small> {t.name}</small></span>
          <ToolAccessBadge access={t.access} />
          {#if own}
            <button class="ovr" title="Set for this tool — click to use the default permission" onclick={() => setTool(t.name, null)}>●</button>
          {/if}
          <ToolPolicySelect value={policy} label="Permission for {t.name}" onchange={(p) => setTool(t.name, p)} />
        </li>
      {/each}
    </ul>
  {/if}
</SettingsGroup>

<style>
  select {
    width: auto;
    padding: 4px 8px;
    font-size: 13px;
  }
  .path {
    flex: 1;
    min-width: 0;
    font-family: var(--font-mono);
    font-size: 12px;
    color: var(--fg);
    overflow-wrap: anywhere;
  }
  .tools {
    list-style: none;
    margin: 0;
    padding: var(--space-2) var(--space-4);
    display: grid;
    gap: 4px;
  }
  .tool {
    display: flex;
    align-items: center;
    gap: 8px;
    font-size: 13px;
    min-height: 26px;
  }
  .tool.off .tname {
    opacity: 0.5;
  }
  .tname {
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .tname small {
    font-family: var(--font-mono);
    font-size: 11px;
    color: var(--fg-faint);
  }
  .ovr {
    flex: none;
    padding: 0 2px;
    font-size: 9px;
    color: var(--accent);
  }
  .tool :global(.policy) {
    font-size: 12px;
    padding: 3px 8px;
  }
</style>
