<script lang="ts">
  import { onMount } from "svelte";
  import { describeError, type SettingsPatch, type ToolPolicy } from "$lib/ipc/commands";
  import Switch from "$lib/components/Switch.svelte";
  import { nativeStore } from "$features/native/native-store.svelte";
  import { settingsStore } from "./settings-store.svelte";
  import SettingsGroup from "./SettingsGroup.svelte";
  import SettingRow from "./SettingRow.svelte";

  let enableError = $state<string | null>(null);
  let policyError = $state<string | null>(null);
  const native = $derived(settingsStore.settings?.native_tools);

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
  <SettingRow
    label="Default permission"
    description="Used for each native tool unless a chat or agent sets its own. Tools never reach outside the workspace and the folders you grant."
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
    {/if}
  </SettingRow>
  {#if nativeStore.status}
    <SettingRow
      label="Workspaces"
      description="Each chat gets its own folder here, with copies of its attachments in inputs/. Deleting a chat deletes its workspace."
      stacked
    >
      <span class="path selectable">{nativeStore.status.workspaces_dir}</span>
    </SettingRow>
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
</style>
