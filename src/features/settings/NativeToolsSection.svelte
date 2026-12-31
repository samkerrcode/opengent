<script lang="ts">
  import { onMount, untrack } from "svelte";
  import {
    describeError,
    type CommandNetwork,
    type GitIdentity,
    type SettingsPatch,
    type ToolPolicy,
  } from "$lib/ipc/commands";
  import Switch from "$lib/components/Switch.svelte";
  import ToolAccessBadge from "$features/mcp/ToolAccessBadge.svelte";
  import ToolPolicySelect from "$features/mcp/ToolPolicySelect.svelte";
  import {
    commandsUnavailable,
    commandsUnavailableHint,
    commandsUnsandboxed,
    displayPath,
    globalPolicy,
    NATIVE_SERVER_ID,
    policyFallback,
    networkState,
    pythonRow,
    RUN_COMMAND,
    withToolPolicy,
  } from "$features/native/native";
  import { nativeStore } from "$features/native/native-store.svelte";
  import UnsandboxedBadge from "$features/native/UnsandboxedBadge.svelte";
  import DomainList from "$features/native/DomainList.svelte";
  import NetworkAdvanced from "$features/native/NetworkAdvanced.svelte";
  import GitAuthor from "$features/native/GitAuthor.svelte";
  import { product } from "$lib/generated/product";
  import { isLocalEntry } from "$features/native/native";
  import { settingsStore } from "./settings-store.svelte";
  import { isMac } from "$lib/platform";
  import SettingsGroup from "./SettingsGroup.svelte";
  import SettingRow from "./SettingRow.svelte";

  let enableError = $state<string | null>(null);
  let policyError = $state<string | null>(null);
  let commandsError = $state<string | null>(null);
  let networkError = $state<string | null>(null);
  let lookupsError = $state<string | null>(null);
  const sandbox = $derived(nativeStore.status?.sandbox);
  const native = $derived(settingsStore.settings?.native_tools);
  const overrides = $derived(native ? Object.keys(native.tool_policies).length : 0);
  // Commands can be given network here: the sandbox can hold them to the proxy, and where
  // they could also look up names, the user allowed that.
  const networkMode = $derived(networkState(nativeStore.status, native));
  const networkUsable = $derived(!!sandbox?.network && networkMode !== "lookups");
  // Only while there's no answer: a command may have had the network checked since.
  const checkError = $derived(sandbox?.network_pending ? nativeStore.networkCheckError : null);

  // Always fresh: the sandbox's status can change while the app runs (a failed check passes).
  onMount(() => {
    void nativeStore.load();
  });

  // This view shows whether commands can have network, so it's one of the two things that
  // have it checked (the other is a command that may use it). Also when a failed sandbox
  // check passes while this is open.
  $effect(() => {
    if (sandbox?.network_pending) untrack(() => void nativeStore.checkNetwork());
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

  // Rust checks the name and email; GitAuthor shows its reason.
  async function setGitAuthor(git_author: GitIdentity | null) {
    await settingsStore.update({ native_tools: { git_author } });
  }

  const setPolicies = (tool_policies: Record<string, ToolPolicy>) =>
    update({ native_tools: { tool_policies } }, (e) => (policyError = e));

  // Turning it on opens a native confirmation dialog in Rust; cancelling leaves it off.
  async function setUnsandboxed(on: boolean) {
    commandsError = null;
    try {
      await settingsStore.setUnsandboxedCommands(on);
    } catch (e) {
      commandsError = describeError(e);
    }
    await nativeStore.settingsChanged();
  }

  // Also confirmed in a native dialog in Rust; cancelling leaves it off.
  async function setNameLookups(on: boolean) {
    lookupsError = null;
    try {
      await settingsStore.setNameLookups(on);
    } catch (e) {
      lookupsError = describeError(e);
    }
    await nativeStore.settingsChanged();
  }

  // Rust stores each list canonical and refuses entries it can't allow; DomainList shows why.
  type DomainField = "allowed_domains" | "blocked_domains";
  async function setDomains(field: DomainField, list: string[]) {
    await settingsStore.update({ native_tools: { [field]: list } });
    await nativeStore.settingsChanged();
  }
  const addDomain = (field: DomainField) => (entry: string) => setDomains(field, [...(native?.[field] ?? []), entry]);
  const removeDomain = (field: DomainField) => (domain: string) =>
    setDomains(field, (native?.[field] ?? []).filter((d) => d !== domain));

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

{#if sandbox && native}
  <SettingsGroup
    title="Commands"
    description="Run command lets models run shell commands ({isMac ? 'bash' : 'PowerShell'}) in a chat's workspace. Each command stops when it finishes or times out (30 seconds by default, at most 10 minutes), together with every process it started."
  >
    <SettingRow
      label="Sandbox"
      description={sandbox.enforced
        ? `Commands run in a sandbox: they can read system programs, ${isMac ? "" : "a Python from python.org installed only for you, "}the workspace and the folders you grant, write only to the workspace and read-write folders, and reach the network only as set below.`
        : sandbox.failed
          ? `This computer has a sandbox, but it couldn't be checked: ${sandbox.reason ?? "unknown error"}. Commands are off until a check passes, and never run without the sandbox here. It's checked again when commands are next used, at most once a minute.`
          : `Not available: ${sandbox.reason ?? "no sandbox backend"}. Without a sandbox, commands can't be kept to the workspace and the folders you grant.`}
    >
      <span class="state" class:on={sandbox.enforced}>{sandbox.enforced ? "On" : sandbox.failed ? "Check failed" : "Unavailable"}</span>
    </SettingRow>
    {#if sandbox.python}
      {@const python = pythonRow(sandbox.python)}
      <SettingRow label="Python" description={python.description}>
        <span class="state" class:on={python.ok}>{python.state}</span>
      </SettingRow>
    {/if}
    {#if !sandbox.enforced && !sandbox.failed}
      <SettingRow
        label="Run commands without a sandbox"
        description="Commands run with your account's full permissions: folder limits and network rules don't apply to them, so a command can read, change or delete any of your files and reach the internet. Turning this on asks you to confirm. Each command still asks for approval unless you change Run command's permission below."
        error={commandsError}
      >
        {#if native.allow_unsandboxed_commands}<UnsandboxedBadge />{/if}
        <Switch
          checked={native.allow_unsandboxed_commands}
          onchange={(on) => void setUnsandboxed(on)}
          label="Run commands without a sandbox"
        />
      </SettingRow>
    {/if}
    <SettingRow
      label="Git commits"
      description={`Commands see none of your git settings. By default their commits list ${product.displayName} (${product.gitEmail}) as committer, so you can tell them apart in git log, and as author unless the repository sets its own or you choose yours here. Commands can read what you enter, so it can reach the model provider. Commits can't be signed.`}
      stacked
    >
      <GitAuthor author={native.git_author} onsave={setGitAuthor} />
    </SettingRow>
    {#if sandbox.enforced}
      {#if sandbox.network_resolves_names}
        <SettingRow
          label="Allow network for commands"
          description="On this computer the sandbox keeps commands to the app's proxy, which reaches only allowed domains, but it can't stop them from looking up any domain name (DNS). A command could use lookups to pass small amounts of data, such as a file in its workspace, to a server it can't otherwise reach. Devices on a private network can also connect to a server a command starts, if Windows Firewall allows that program. Until you turn this on, commands have no network here. Turning it on asks you to confirm."
          error={lookupsError}
        >
          <Switch
            checked={native.allow_name_lookups}
            disabled={sandbox.network_pending}
            onchange={(on) => void setNameLookups(on)}
            label="Allow network for commands"
          />
        </SettingRow>
      {/if}
      <SettingRow
        label="Network"
        description={checkError
          ? "Not known yet whether this computer's sandbox can keep commands to the allowed domains. No command has network until that has been checked."
          : sandbox.network_pending
            ? "Checking whether this computer's sandbox can keep commands to the allowed domains…"
            : !sandbox.network
              ? "Not available on this computer: its sandbox can't keep commands to the allowed domains, so commands have no network."
              : !networkUsable
                ? "Off until you allow network for commands above."
                : `Sandboxed commands reach the network only through the app's proxy, which lets a request through only to an allowed domain.${sandbox.network_resolves_names ? " They can still look up any domain name." : ""} With Ask, a chat asks you about any other domain while the command waits; scheduled agents and runs nobody watches refuse it.`}
        error={checkError ? `The check didn't finish: ${checkError}` : networkError}
        controlId="native-network"
      >
        {#if checkError}
          <button class="btn-outline btn-sm" onclick={() => void nativeStore.checkNetwork()}>Try again</button>
        {/if}
        <select
          id="native-network"
          value={networkUsable || networkMode === "pending" ? native.network : "off"}
          disabled={!networkUsable}
          onchange={(e) =>
            update({ native_tools: { network: e.currentTarget.value as CommandNetwork } }, (err) => (networkError = err))}
        >
          <option value="off">Off</option>
          <option value="allowed">Allowed domains only</option>
          <option value="ask">Allowed domains, ask about others</option>
        </select>
      </SettingRow>
      {#if networkUsable}
        <SettingRow
          label="Allowed domains"
          description="Every chat's and agent's commands may reach these, besides a chat's or agent's own (⚒ Tools menu → Native tools → Network). example.com is that host only; *.example.com is its subdomains. A server on your home or company network also needs its address or range here (192.168.1.20, 10.0.0.0/8). Ports and services on this computer are under Advanced."
          stacked
        >
          <DomainList
            domains={native.allowed_domains.filter((d) => !isLocalEntry(d))}
            label="Allowed domains for every chat"
            empty="None: only a chat's or agent's own domains are allowed."
            onadd={addDomain("allowed_domains")}
            onremove={removeDomain("allowed_domains")}
          />
        </SettingRow>
        <SettingRow
          label="Blocked domains"
          description="No command may reach these, on any port, whatever any allowed list says, and you're never asked about them. Addresses and ranges work too."
          stacked
        >
          <DomainList
            domains={native.blocked_domains}
            label="Blocked domains"
            empty="None."
            onadd={addDomain("blocked_domains")}
            onremove={removeDomain("blocked_domains")}
          />
        </SettingRow>
        <div class="advanced">
          <NetworkAdvanced
            domains={native.allowed_domains}
            whose="every chat's and agent's"
            onadd={addDomain("allowed_domains")}
            onremove={removeDomain("allowed_domains")}
          />
        </div>
      {/if}
    {/if}
  </SettingsGroup>
{/if}

<SettingsGroup
  title="Tool permissions"
  description="Defaults for every chat and agent. A chat or agent can choose Allow or Ask for itself, but can't turn on a tool disabled here. File tools never reach outside the workspace and the folders you grant; Run command does when it runs without a sandbox."
>
  <SettingRow
    label="Default permission"
    description="Used for each tool without its own permission below, except Run command, which asks before every command unless you choose otherwise."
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
        {@const policy = globalPolicy(native, t.name)}
        {@const follows = policyFallback(NATIVE_SERVER_ID, t.name)}
        {@const unavailable = commandsUnavailable(t.name, nativeStore.status)}
        <li class="tool" class:off={policy === "block" || unavailable}>
          <span class="tname" title={t.description ?? t.name}>{t.title ?? t.name}<small> {t.name}</small></span>
          {#if t.name === RUN_COMMAND}
            {#if unavailable}
              <span class="hint" title={commandsUnavailableHint(nativeStore.status, "above")}>not available</span>
            {:else if commandsUnsandboxed(nativeStore.status)}
              <UnsandboxedBadge />
            {/if}
          {/if}
          {#if !own && follows.some((f) => native.tool_policies[f])}
            <span class="hint" title="Without a permission of its own, this tool takes the stricter of {follows.join(' and ')}: it reads contents and shows names as they do">as {follows.join(", ")}</span>
          {/if}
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
  .advanced {
    padding: var(--space-3) var(--space-4);
  }
  .state {
    font-size: 12px;
    color: var(--warning);
  }
  .state.on {
    color: var(--success);
  }
  .hint {
    flex: none;
    font-size: 11px;
    color: var(--fg-faint);
  }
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
