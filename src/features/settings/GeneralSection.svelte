<script lang="ts">
  import { onMount } from "svelte";
  import { describeError, type AppInfo } from "$lib/ipc/commands";
  import { loadAppInfo } from "$lib/app-info";
  import { isolationStore } from "$features/artifacts/canvas/isolation.svelte";
  import { copyText } from "$lib/clipboard";
  import { aboutVersion, BUILD_COMMIT } from "$lib/version";
  import Switch from "$lib/components/Switch.svelte";
  import { settingsStore } from "./settings-store.svelte";
  import SettingsGroup from "./SettingsGroup.svelte";
  import SettingRow from "./SettingRow.svelte";
  import {
    MAX_SCHEDULED_RUN_MINUTES,
    MAX_TOOL_STEPS,
    parseScheduledRunMinutes,
    parseToolSteps,
    UNATTENDED_TOOL_STEPS,
  } from "./tool-steps";

  let info = $state<AppInfo | null>(null);
  let error = $state<string | null>(null);
  let shareError = $state<string | null>(null);

  async function setShareEnvironment(on: boolean) {
    shareError = null;
    try {
      await settingsStore.update({ general: { share_environment: on } });
    } catch (e) {
      shareError = describeError(e);
    }
  }
  let stepsError = $state<string | null>(null);
  // Applied on change (blur or Enter), not per keystroke: "2" on the way to "25" would
  // otherwise be stored. An invalid entry shows an error and reverts to the stored value.
  async function setToolSteps(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    stepsError = null;
    const steps = parseToolSteps(input.value);
    if (steps === null) {
      stepsError = `Enter a whole number from 1 to ${MAX_TOOL_STEPS}.`;
      input.value = String(settingsStore.settings?.general.max_tool_steps ?? "");
      return;
    }
    try {
      await settingsStore.update({ general: { max_tool_steps: steps } });
    } catch (err) {
      stepsError = describeError(err);
      input.value = String(settingsStore.settings?.general.max_tool_steps ?? "");
    }
  }
  let minutesError = $state<string | null>(null);
  async function setScheduledRunMinutes(e: Event) {
    const input = e.currentTarget as HTMLInputElement;
    minutesError = null;
    const minutes = parseScheduledRunMinutes(input.value);
    if (minutes === null) {
      minutesError = `Enter a whole number from 0 to ${MAX_SCHEDULED_RUN_MINUTES}.`;
      input.value = String(settingsStore.settings?.general.scheduled_run_minutes ?? "");
      return;
    }
    try {
      await settingsStore.update({ general: { scheduled_run_minutes: minutes } });
    } catch (err) {
      minutesError = describeError(err);
      input.value = String(settingsStore.settings?.general.scheduled_run_minutes ?? "");
    }
  }
  let copied = $state(false);
  let copiedTimer: ReturnType<typeof setTimeout> | undefined;

  const isolation = $derived(isolationStore.status);

  onMount(() => {
    void isolationStore.load();
    loadAppInfo().then(
      (i) => (info = i),
      (e) => (error = describeError(e)),
    );
    return () => clearTimeout(copiedTimer);
  });

  async function copyPath() {
    if (!info || !(await copyText(info.data_root))) return;
    copied = true;
    clearTimeout(copiedTimer);
    copiedTimer = setTimeout(() => (copied = false), 1500);
  }
</script>

<SettingsGroup title="Models">
  <SettingRow
    label="Share environment with models"
    description="Tells models your OS version, time zone and the local time each of your messages was sent, so they can answer questions about dates and give advice for your system. Applies to replies started after a change; turning it on also sends the send times of a chat's earlier messages."
    error={shareError}
  >
    {#if settingsStore.settings}
      <Switch
        checked={settingsStore.settings.general.share_environment}
        onchange={setShareEnvironment}
        label="Share environment with models"
      />
    {/if}
  </SettingRow>
</SettingsGroup>

<SettingsGroup title="Replies">
  <SettingRow
    label="Tool steps per reply"
    description={`How many rounds of tool calls a reply may take before it stops and offers Continue. Higher lets long tasks finish in one go; lower bounds cost and runaway loops. Agents can set their own; scheduled runs of an agent without one use at most ${UNATTENDED_TOOL_STEPS}. 1–${MAX_TOOL_STEPS}.`}
    controlId="max-tool-steps"
    error={stepsError}
  >
    {#if settingsStore.settings}
      <input
        id="max-tool-steps"
        class="steps"
        type="number"
        min="1"
        max={MAX_TOOL_STEPS}
        step="1"
        value={settingsStore.settings.general.max_tool_steps}
        onchange={setToolSteps}
      />
    {/if}
  </SettingRow>
  <SettingRow
    label="Time limit for scheduled runs"
    description={`Minutes a scheduled run may take in all before it is stopped, so one that gets stuck doesn't go on unnoticed. What it wrote is kept, and you can continue it from its chat. 0 turns the limit off. 0–${MAX_SCHEDULED_RUN_MINUTES}.`}
    controlId="scheduled-run-minutes"
    error={minutesError}
  >
    {#if settingsStore.settings}
      <input
        id="scheduled-run-minutes"
        class="steps"
        type="number"
        min="0"
        max={MAX_SCHEDULED_RUN_MINUTES}
        step="1"
        value={settingsStore.settings.general.scheduled_run_minutes}
        onchange={setScheduledRunMinutes}
      />
    {/if}
  </SettingRow>
</SettingsGroup>

<SettingsGroup title="About">
  {#if info}
    <SettingRow label="Version">
      <span class="value selectable">{aboutVersion(info, BUILD_COMMIT)}</span>
    </SettingRow>
    <SettingRow label="Data folder" description="Chats, attachments and settings are stored here." stacked>
      <span class="value path selectable">{info.data_root}</span>
      <button class="btn-outline btn-sm" onclick={copyPath}>{copied ? "Copied" : "Copy"}</button>
    </SettingRow>
    <SettingRow
      label="Keychain"
      description={info.secret_backend === "memory"
        ? "The OS keychain is unavailable: API keys and tokens are kept in memory and lost when the app quits."
        : "Where API keys and tokens are stored."}
    >
      <span class="value" class:warn={info.secret_backend === "memory"}>{info.secret_backend}</span>
    </SettingRow>
  {:else if error}
    <SettingRow label="Unavailable" {error}><span></span></SettingRow>
  {/if}
  <SettingRow
    label="Canvas isolation"
    description={isolation.kind === "unavailable"
      ? `Canvases show only their source on this computer: ${isolation.reason}.`
      : isolation.kind === "checking"
        ? "Checking that the app's window is locked down for canvases…"
        : "The app's window is locked down, so canvases can run in their sandbox."}
  >
    <span class="value" class:warn={isolation.kind === "unavailable"} role="status">
      {isolation.kind === "enforced" ? "enforced" : isolation.kind === "checking" ? "checking…" : "unavailable"}
    </span>
  </SettingRow>
</SettingsGroup>

<style>
  .value {
    color: var(--fg);
  }
  .path {
    flex: 1;
    min-width: 0;
    font-family: var(--font-mono);
    font-size: 12px;
    overflow-wrap: anywhere;
  }
  .warn {
    color: var(--danger);
  }
  .steps {
    width: 80px;
  }
</style>
