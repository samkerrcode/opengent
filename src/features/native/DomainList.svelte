<script lang="ts">
  import { describeError } from "$lib/ipc/commands";

  // An editable list of network domain rules. Rust checks every entry and stores it in its
  // canonical form (`https://Example.com/x` → `example.com`); this only collects what the
  // user types and shows Rust's reason when an entry can't be allowed.
  let {
    domains,
    label,
    empty,
    onadd,
    onremove,
    disabled = false,
    placeholder = "example.com, *.example.com or 192.168.1.0/24",
    show = (d: string) => d,
  }: {
    domains: string[];
    /** Names the input (and its list) for assistive tech. */
    label: string;
    /** Shown when the list is empty. */
    empty: string;
    onadd: (entry: string) => Promise<unknown>;
    onremove: (domain: string) => Promise<unknown>;
    disabled?: boolean;
    placeholder?: string;
    /** How an entry is shown (the stored text is what's removed). */
    show?: (domain: string) => string;
  } = $props();

  let draft = $state("");
  let busy = $state(false);
  let error = $state<string | null>(null);

  async function run(p: () => Promise<unknown>, after?: () => void) {
    busy = true;
    error = null;
    try {
      await p();
      after?.();
    } catch (e) {
      error = describeError(e);
    } finally {
      busy = false;
    }
  }

  function add(e: SubmitEvent) {
    e.preventDefault();
    const entry = draft.trim();
    if (entry) void run(() => onadd(entry), () => (draft = ""));
  }
</script>

<div class="domains">
  <ul aria-label={label}>
    {#each domains as d (d)}
      <li class="domain">
        <span class="name selectable" title={d}>{show(d)}</span>
        <button type="button" class="rm" disabled={busy || disabled} aria-label="Remove {show(d)}" title="Remove" onclick={() => run(() => onremove(d))}>✕</button>
      </li>
    {:else}
      <li class="hint">{empty}</li>
    {/each}
  </ul>
  <form class="add" onsubmit={add}>
    <input
      type="text"
      bind:value={draft}
      {placeholder}
      aria-label={label}
      disabled={busy || disabled}
      spellcheck="false"
      autocapitalize="off"
      autocomplete="off"
      maxlength="300"
    />
    <button type="submit" class="btn-ghost btn-sm" disabled={busy || disabled || !draft.trim()}>Add</button>
  </form>
  {#if error}<p class="err" role="alert">{error}</p>{/if}
</div>

<style>
  .domains {
    flex: 1;
    display: grid;
    gap: 4px;
    min-width: 0;
  }
  ul {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: 2px;
  }
  .domain {
    display: flex;
    align-items: center;
    gap: 6px;
    min-width: 0;
  }
  .name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    font-family: var(--font-mono);
    font-size: 11.5px;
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
    font-size: 11.5px;
    line-height: 1.4;
    color: var(--fg-faint);
  }
  .add {
    display: flex;
    gap: 6px;
    align-items: center;
  }
  input {
    flex: 1;
    min-width: 0;
    padding: 3px 6px;
    font-size: 12px;
    font-family: var(--font-mono);
  }
  .err {
    margin: 0;
    font-size: 11.5px;
    color: var(--danger);
    overflow-wrap: anywhere;
  }
</style>
