// Provider connections and the active provider/model selection. Mirrors Rust state; Rust is
// authoritative and this store re-fetches after every mutation.
import { commands, describeError, type ActiveSelection, type Capabilities, type KindSpec, type ProviderConfig, type ProviderInput, type ProviderKind } from "$lib/ipc/commands";

class ProviderStore {
  providers = $state<ProviderConfig[]>([]);
  /** Kinds the user can add (static per build; fetched once). */
  kinds = $state<KindSpec[]>([]);
  active = $state<ActiveSelection | null>(null);
  loaded = $state(false);
  error = $state<string | null>(null);
  /** Capability snapshots keyed `provider_id\u0000model`; refreshed on load/select/test. */
  caps = $state<Record<string, Capabilities>>({});
  /** Last connectivity probe: `provider_id` for server reachability, `provider_id\u0000model`
      for model-level run outcomes (a listed model that never responds counts as offline). */
  health = $state<Record<string, boolean>>({});

  kindSpec(kind: ProviderKind): KindSpec | undefined {
    return this.kinds.find((k) => k.kind === kind);
  }

  /** Models offered in pickers: the provider's listing minus the ones the user hid. */
  visibleModels(p: ProviderConfig): string[] {
    return p.models.filter((m) => !p.hidden_models.includes(m));
  }

  get activeProvider(): ProviderConfig | null {
    return this.providers.find((p) => p.id === this.active?.provider_id) ?? null;
  }

  /** Whether the active model accepts image attachments (fail closed until resolved). */
  get supportsImages(): boolean {
    return this.active ? (this.caps[`${this.active.provider_id}\u0000${this.active.model}`]?.images ?? false) : false;
  }

  /** Image support for a specific provider+model (agent chats); fail closed until known. */
  supportsImagesFor(providerId: string, model: string): boolean {
    return this.caps[`${providerId}\u0000${model}`]?.images ?? false;
  }

  /** What is known of a specific provider+model; undefined until fetched. */
  capsFor(providerId: string, model: string): Capabilities | undefined {
    return this.caps[`${providerId}\u0000${model}`];
  }

  /** Fetches and caches capabilities for a provider+model if not already known. */
  async ensureCapabilities(providerId: string, model: string) {
    const key = `${providerId}\u0000${model}`;
    if (this.caps[key]) return;
    try {
      const c = await commands.getModelCapabilities(providerId, model);
      this.caps = { ...this.caps, [key]: c };
    } catch {
      // Unknown → images stay disabled.
    }
  }

  async refreshCapabilities() {
    const sel = this.active;
    if (!sel) return;
    try {
      const c = await commands.getModelCapabilities(sel.provider_id, sel.model);
      this.caps = { ...this.caps, [`${sel.provider_id}\u0000${sel.model}`]: c };
    } catch {
      // Unknown capability → supportsImages stays false (fail closed).
    }
  }

  async load() {
    try {
      [this.providers, this.active] = await Promise.all([commands.listProviders(), commands.getActiveSelection()]);
      if (!this.kinds.length) this.kinds = await commands.listProviderKinds();
      if (!this.active) {
        const first = this.providers[0];
        if (first?.default_model) await this.select(first.id, first.default_model);
      }
      void this.refreshCapabilities();
      this.checkAllHealth();
      this.error = null;
    } catch (e) {
      this.error = describeError(e);
    } finally {
      this.loaded = true;
    }
  }

  async select(providerId: string, model: string) {
    const selection = { provider_id: providerId, model };
    await commands.setActiveSelection(selection);
    this.active = selection;
    void this.refreshCapabilities();
  }

  /** Capabilities depend on provider settings and discovery; drop that provider's snapshots. */
  private invalidateCaps(id: string) {
    this.caps = Object.fromEntries(Object.entries(this.caps).filter(([k]) => !k.startsWith(`${id}\u0000`)));
  }

  async save(input: ProviderInput): Promise<ProviderConfig> {
    const saved = await commands.saveProvider(input);
    this.invalidateCaps(saved.id);
    await this.load();
    return saved;
  }

  async remove(id: string) {
    await commands.deleteProvider(id);
    this.invalidateCaps(id);
    await this.load();
  }

  async test(id: string) {
    const result = await commands.testProvider(id);
    this.invalidateCaps(id);
    await this.load();
    return result;
  }

  /** Probes in flight, by provider: a second request joins the first (reopening the picker
      while a slow server, such as Ollama with many models, is still answering). */
  private probing = new Map<string, Promise<void>>();

  /** Probes one provider's model listing; updates the picker's status dot. */
  checkHealth(id: string): Promise<void> {
    const running = this.probing.get(id);
    if (running) return running;
    const probe = this.probe(id).finally(() => this.probing.delete(id));
    this.probing.set(id, probe);
    return probe;
  }

  private async probe(id: string) {
    let ok = false;
    try {
      ok = (await commands.testProvider(id)).ok;
    } catch {
      // Unreachable.
    }
    this.health = { ...this.health, [id]: ok };
    if (ok) await this.syncDiscovered(id);
  }

  /** A successful probe re-ran discovery in Rust, which stores the provider's models and their
      metadata (context windows, tool support, vision) that the picker and runs read: re-read
      that provider and refetch its capability snapshots. Not `load()`, which would probe
      again. */
  private async syncDiscovered(id: string) {
    try {
      const fresh = (await commands.listProviders()).find((p) => p.id === id);
      if (!fresh) return;
      this.providers = this.providers.map((p) => (p.id === id ? fresh : p));
      const prefix = `${id}\u0000`;
      const keys = Object.keys(this.caps).filter((k) => k.startsWith(prefix));
      const snapshots = await Promise.all(keys.map(async (k) => [k, await commands.getModelCapabilities(id, k.slice(prefix.length))] as const));
      this.caps = { ...this.caps, ...Object.fromEntries(snapshots) };
    } catch {
      // The previous values stay until the next load.
    }
  }

  /** Fire-and-forget probe of every configured provider (simulated is always reachable). */
  checkAllHealth() {
    for (const p of this.providers) {
      if (p.kind === "simulated") this.health = { ...this.health, [p.id]: true };
      else void this.checkHealth(p.id);
    }
  }

  /** Model-level outcome: a run whose model starts answering (or completes) clears the flag, a
      failed one marks the model offline until a later run answers. Server may be up while the
      model is stopped. */
  markHealth(providerId: string, model: string, ok: boolean) {
    const key = `${providerId}\u0000${model}`;
    // A run marks its model on first output and again on completion: skip the no-op copy.
    if (this.health[key] === ok) return;
    this.health = { ...this.health, [key]: ok };
  }
}

export const providerStore = new ProviderStore();
