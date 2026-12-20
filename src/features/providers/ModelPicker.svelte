<script lang="ts">
  import { providerStore } from "./provider-store.svelte";
  import { formatTokens, modelFacts } from "./models";
  import type { ProviderConfig } from "$lib/ipc/commands";

  let { onopenproviders }: { onopenproviders: () => void } = $props();

  /** Marker shown for models the provider knows accept images (auto-detected or forced). */
  function isVision(p: ProviderConfig, model: string) {
    return p.image_support === "always" || (p.image_support === "auto" && p.vision_models.includes(model));
  }

  /** Status dot class: simulated = warning, offline = red, reachable = green, unprobed = faint.
      Model-level run outcomes win over the provider's server-level probe — a listed model
      that never responds shows red even though the server itself is up. */
  function dotClass(p: ProviderConfig | null, model?: string): string {
    if (!p) return "unknown";
    if (p.kind === "simulated") return "sim";
    const h = model !== undefined ? (providerStore.health[`${p.id}\u0000${model}`] ?? providerStore.health[p.id]) : providerStore.health[p.id];
    return h === false ? "off" : h === undefined ? "unknown" : "";
  }

  const groups = $derived(
    providerStore.providers
      .map((p) => {
        const models = new Set<string>(providerStore.visibleModels(p));
        if (p.default_model) models.add(p.default_model);
        if (providerStore.active?.provider_id === p.id) models.add(providerStore.active.model);
        return { provider: p, models: [...models].sort() };
      })
      .filter((g) => g.models.length > 0),
  );

  let open = $state(false);

  function toggle() {
    open = !open;
    // Re-probe on open so the dots reflect the servers' current reachability.
    if (open) providerStore.checkAllHealth();
  }

  async function choose(providerId: string, model: string) {
    open = false;
    await providerStore.select(providerId, model);
  }

  function manage() {
    open = false;
    onopenproviders();
  }
</script>

<svelte:window onkeydown={(e) => e.key === "Escape" && (open = false)} />

<div class="picker-wrap">
  {#if open}<div class="menu-backdrop" role="presentation" onclick={() => (open = false)}></div>{/if}
  <button type="button" class="picker" title="Provider and model" aria-haspopup="listbox" aria-expanded={open} onclick={toggle}>
    <span class="dot {dotClass(providerStore.activeProvider, providerStore.active?.model)}" aria-hidden="true"></span>
    <span class="sel-name">{providerStore.active?.model ?? "Choose a model…"}</span>
    <svg class="caret" viewBox="0 0 10 6" width="9" height="6" aria-hidden="true">
      <path d="M1 1l4 4 4-4" fill="none" stroke="currentColor" stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round" />
    </svg>
  </button>
  {#if open}
    <div class="menu" role="listbox" aria-label="Provider and model">
      {#each groups as g (g.provider.id)}
        <div class="group" role="presentation">{g.provider.name}</div>
        {#each g.models as m (m)}
          {@const sel = providerStore.active?.provider_id === g.provider.id && providerStore.active.model === m}
          {@const facts = modelFacts(g.provider, m)}
          {@const ctx = facts.contextWindow}
          <button type="button" class="opt" role="option" aria-selected={sel} onclick={() => choose(g.provider.id, m)}>
            <span class="dot {dotClass(g.provider, m)}" aria-hidden="true"></span>
            <span class="opt-name">{m}</span>
            {#if !facts.callsTools}<span class="tag" title="The provider reports that this model can't call tools, so it is offered none">no tools</span>{/if}
            {#if isVision(g.provider, m)}<span class="tag">vision</span>{/if}
            {#if ctx}<span class="tag" title="Context window: {ctx.toLocaleString()} tokens">{formatTokens(ctx)}</span>{/if}
            {#if sel}<span class="check" aria-hidden="true">✓</span>{/if}
          </button>
        {/each}
      {/each}
      <div class="sep" role="separator"></div>
      <button type="button" class="opt manage" onclick={manage}>Manage providers…</button>
    </div>
  {/if}
</div>

<style>
  .picker-wrap {
    position: relative;
  }
  .picker {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 4px 9px;
    border-radius: 999px;
    background: var(--bg-sunken);
    border: 1px solid transparent;
    max-width: 280px;
    font-size: 12.5px;
  }
  .picker:hover,
  .picker:focus-visible {
    border-color: var(--border-strong);
  }
  .sel-name {
    max-width: 220px;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .caret {
    color: var(--fg-faint);
    flex: none;
  }
  .dot {
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--success);
    flex: none;
  }
  .dot.sim {
    background: var(--warning);
  }
  .dot.off {
    background: var(--danger);
  }
  .dot.unknown {
    background: var(--fg-faint);
  }
  .menu-backdrop {
    position: fixed;
    inset: 0;
    z-index: 40;
  }
  .menu {
    position: absolute;
    bottom: calc(100% + 8px);
    left: 0;
    z-index: 41;
    min-width: 240px;
    max-width: 340px;
    max-height: min(320px, 55vh);
    overflow-y: auto;
    background: var(--bg-elevated);
    border: 1px solid var(--border-strong);
    border-radius: var(--radius-lg);
    box-shadow: var(--shadow-2);
    padding: 4px;
  }
  .group {
    font-size: 11px;
    color: var(--fg-faint);
    padding: 6px 10px 2px;
  }
  .opt {
    display: flex;
    align-items: center;
    gap: 8px;
    width: 100%;
    padding: 6px 10px;
    border-radius: var(--radius-md);
    font-size: 13px;
    text-align: left;
  }
  .opt:hover {
    background: var(--bg-hover);
  }
  .opt-name {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .tag {
    font-size: 11px;
    color: var(--fg-faint);
    white-space: nowrap;
    font-variant-numeric: tabular-nums;
  }
  .check {
    color: var(--accent);
  }
  .sep {
    border-top: 1px solid var(--border);
    margin: 4px 0;
  }
  .manage {
    color: var(--fg-muted);
  }
</style>
