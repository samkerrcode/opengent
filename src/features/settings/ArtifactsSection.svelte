<script lang="ts">
  import { onMount } from "svelte";
  import { describeError, type SettingsPatch, type ToolPolicy } from "$lib/ipc/commands";
  import Switch from "$lib/components/Switch.svelte";
  import ToolAccessBadge from "$features/mcp/ToolAccessBadge.svelte";
  import ToolPolicySelect from "$features/mcp/ToolPolicySelect.svelte";
  import { withToolPolicy } from "$features/native/native";
  import { artifactStore } from "$features/artifacts/artifact-store.svelte";
  import { settingsStore } from "./settings-store.svelte";
  import SettingsGroup from "./SettingsGroup.svelte";
  import SettingRow from "./SettingRow.svelte";

  let enableError = $state<string | null>(null);
  let policyError = $state<string | null>(null);
  let exportError = $state<string | null>(null);
  const artifacts = $derived(settingsStore.settings?.artifacts);
  const overrides = $derived(artifacts ? Object.keys(artifacts.tool_policies).length : 0);

  onMount(() => {
    if (!artifactStore.status) void artifactStore.loadStatus();
  });

  /** `affectsTools`: the change can alter which artifact tools are offered or how (not the
   *  export notice), so the tool status and scope views are reloaded. */
  async function update(patch: SettingsPatch, setError: (e: string | null) => void, affectsTools = true) {
    setError(null);
    try {
      await settingsStore.update(patch);
    } catch (e) {
      setError(describeError(e));
    }
    if (affectsTools) await artifactStore.settingsChanged();
  }

  const setPolicies = (tool_policies: Record<string, ToolPolicy>) =>
    update({ artifacts: { tool_policies } }, (e) => (policyError = e));

  function setTool(name: string, policy: ToolPolicy | null) {
    if (artifacts) void setPolicies(withToolPolicy(artifacts.tool_policies, name, policy));
  }
</script>

<SettingsGroup title="Charts and canvases">
  <SettingRow
    label="Let models show charts and canvases"
    description="Models can draw a line, bar, area, scatter or pie chart below their reply. The chart is drawn by the app from validated values. With native tools on, a chart can read a data file in the workspace or a granted folder without its contents being sent to the model. A canvas is an interactive page a model writes, such as a calculator or a simulation; it is saved with the chat. Plain chats get both by default; agents only when you add them in the agent's tools."
    error={enableError}
  >
    {#if artifacts}
      <Switch
        checked={artifacts.enabled}
        onchange={(on) => update({ artifacts: { enabled: on } }, (e) => (enableError = e))}
        label="Let models show charts and canvases"
      />
    {/if}
  </SettingRow>
  <SettingRow
    label="Warn before exporting a canvas"
    description="Export… on a canvas saves its page as an HTML file. Opened in a browser, that file runs outside the app's sandbox, with a website's usual access to the internet. When this is on, the app says so before each export."
    error={exportError}
  >
    {#if artifacts}
      <Switch
        checked={artifacts.warn_before_canvas_export}
        onchange={(on) => update({ artifacts: { warn_before_canvas_export: on } }, (e) => (exportError = e), false)}
        label="Warn before exporting a canvas"
      />
    {/if}
  </SettingRow>
</SettingsGroup>

{#if artifacts?.enabled}
  <SettingsGroup
    title="Tool permissions"
    description="Defaults for every chat and agent. A chat or agent can choose Allow or Ask for itself, but can't turn on a tool disabled here."
  >
    <SettingRow
      label="Default permission"
      description="Used for each tool without its own permission below."
      error={policyError}
      controlId="artifacts-default-policy"
    >
      {#if artifacts}
        <select
          id="artifacts-default-policy"
          value={artifacts.default_policy}
          onchange={(e) =>
            update({ artifacts: { default_policy: e.currentTarget.value as ToolPolicy } }, (err) => (policyError = err))}
        >
          <option value="always_allow">Allow</option>
          <option value="ask">Ask</option>
        </select>
        {#if overrides}
          <button class="btn-ghost btn-sm" onclick={() => setPolicies({})} title="Clear per-tool choices so every tool follows the default">Reset all</button>
        {/if}
      {/if}
    </SettingRow>
    {#if artifacts && artifactStore.status}
      <ul class="tools" aria-label="Permission for each artifact tool">
        {#each artifactStore.status.tools as t (t.name)}
          {@const own = artifacts.tool_policies[t.name]}
          {@const policy = own ?? artifacts.default_policy}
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
{/if}

<style>
  select {
    width: auto;
    padding: 4px 8px;
    font-size: 13px;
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
