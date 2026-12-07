<script lang="ts">
  import { isMac } from "$lib/platform";
  import DomainList from "./DomainList.svelte";
  import { isLocalEntry, localEntry } from "./native";

  // The less common network settings, collapsed until the user opens them: ports on other
  // hosts (any entry can carry them) and services on this computer (`localhost:<port>`
  // entries, which macOS's sandbox opens to direct connections and Windows' reaches only
  // through the proxy). Entries go in the same list as the domains; Rust checks and stores
  // them.
  let {
    domains,
    whose,
    onadd,
    onremove,
  }: {
    /** The whole list; only its `localhost` entries are shown here. */
    domains: string[];
    /** "every chat's", "this chat's", … */
    whose: string;
    onadd: (entry: string) => Promise<unknown>;
    onremove: (entry: string) => Promise<unknown>;
  } = $props();

  const local = $derived(domains.filter(isLocalEntry));
</script>

<details class="advanced">
  <summary>Advanced: ports and services on this computer{local.length ? ` (${local.length})` : ""}</summary>
  <div class="body">
    <p class="hint">
      Entries without ports allow 80 and 443 (HTTP and HTTPS). Add ports to an entry for anything else:
      <code>db.example.com:5432</code>, <code>example.com:80,443</code> or <code>example.com:8000-8100</code>. Ports on
      other hosts work only for programs that use the proxy, as HTTP tools do; database clients and <code>ssh</code>
      connect directly and can't reach them.
    </p>
    <span class="k">Services on this computer</span>
    {#if isMac}
      <p class="hint">
        Ports of a database or server running here (localhost) that {whose} commands may connect to, with any program,
        database clients included. Every other port stays closed. For a remote database, run a tunnel to it here
        (<code>ssh -L 5432:db.internal:5432 …</code>) and add its local port.
      </p>
    {:else}
      <p class="hint">
        Ports of a server running here (localhost) that {whose} commands may reach through the proxy, as HTTP tools do.
        On Windows the sandbox can't open them to direct connections, so database clients can't reach them. Every other
        port stays closed.
      </p>
    {/if}
    <DomainList
      domains={local}
      label="Ports on this computer for {whose} commands"
      empty="None: commands can't reach anything on this computer."
      placeholder="5432 or 3000-3005"
      show={(d) => d.slice("localhost:".length)}
      onadd={(v) => onadd(localEntry(v))}
      {onremove}
    />
  </div>
</details>

<style>
  .advanced {
    font-size: 12px;
  }
  summary {
    cursor: pointer;
    color: var(--fg-muted);
    font-size: 12px;
  }
  .body {
    display: grid;
    gap: 4px;
    margin-top: 6px;
  }
  .k {
    font-size: 10.5px;
    text-transform: uppercase;
    letter-spacing: 0.06em;
    color: var(--fg-faint);
    margin-top: 4px;
  }
  .hint {
    margin: 0;
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--fg-faint);
  }
  code {
    font-family: var(--font-mono);
    font-size: 11px;
  }
</style>
