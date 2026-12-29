<script lang="ts">
  import { untrack } from "svelte";
  import type { PermissionScope } from "$lib/ipc/commands";
  import { settingsStore } from "$features/settings/settings-store.svelte";
  import DomainList from "./DomainList.svelte";
  import NetworkAdvanced from "./NetworkAdvanced.svelte";
  import { isLocalEntry, networkState } from "./native";
  import { nativeStore } from "./native-store.svelte";

  // The domains a chat's or agent's commands may reach, besides Settings' allowed domains.
  // Commands read the list when they start; Rust checks and stores every entry.
  let { scope }: { scope: PermissionScope } = $props();

  const domains = $derived(nativeStore.domainsFor(scope) ?? []);
  const native = $derived(settingsStore.settings?.native_tools);
  const mode = $derived(networkState(nativeStore.status, native));
  const whose = $derived(scope.kind === "agent" ? "this agent's" : "this chat's");
  const global = $derived(native?.allowed_domains.length ?? 0);

  $effect(() => {
    const s = scope;
    untrack(() => {
      void nativeStore.loadDomains(s);
      // A command may have had the network checked since; reloading doesn't start the check.
      if (nativeStore.status?.sandbox.network_pending) void nativeStore.load();
    });
  });
</script>

<div class="network">
  <span class="k">Network</span>
  {#if mode === "unsandboxed"}
    <p class="hint">No sandbox on this computer: commands run without one reach the network like any program you run, and no domain rules apply.</p>
  {:else if mode === "unavailable"}
    <p class="hint">Commands can't use the network on this computer: its sandbox can't keep them to the allowed domains.</p>
  {:else if mode === "lookups"}
    <p class="hint">
      Off on this computer until you allow it in Settings → Native tools: its sandbox can keep commands to the allowed
      domains, but can't stop them looking up any domain name.
    </p>
  {:else if mode}
    <p class="hint">
      {#if mode === "off"}
        Off in Settings → Native tools: commands get no network. These domains apply when it's turned on.
      {:else}
        Commands may reach the domains below{global ? `, and the ${global} allowed in Settings` : ""}, for {whose} runs.
        {native?.network === "ask" ? "For any other domain you're asked while the command waits." : "Other domains are refused."}
        {#if mode === "pending"}The first command that may use the network checks that the sandbox can hold it to this; until then none has network.{/if}
      {/if}
    </p>
    <DomainList
      domains={domains.filter((d) => !isLocalEntry(d))}
      label="Allowed domains for {whose} commands"
      empty="None yet."
      onadd={(d) => nativeStore.addDomain(scope, d)}
      onremove={(d) => nativeStore.removeDomain(scope, d)}
    />
    <NetworkAdvanced
      {domains}
      {whose}
      onadd={(d) => nativeStore.addDomain(scope, d)}
      onremove={(d) => nativeStore.removeDomain(scope, d)}
    />
  {/if}
</div>

<style>
  .network {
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
  .hint {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--fg-faint);
  }
</style>
