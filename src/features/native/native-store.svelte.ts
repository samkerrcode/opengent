// Built-in native tools: their status (from Settings) and each scope's granted folders and
// allowed network domains. Rust is authoritative; every mutation returns the stored list.
// Permissions live in the MCP store's scoped views (`builtin:native` is one more server there).
import {
  commands,
  describeError,
  type ApprovalDecision,
  type NativeFolder,
  type NativeToolsStatus,
  type PermissionScope,
} from "$lib/ipc/commands";
import { mcpStore, scopeKey } from "$features/mcp/mcp-store.svelte";
import { agentStore } from "$features/agents/agent-store.svelte";

/** While the sandbox's check has failed, how often the status is reloaded. Rust rechecks a
 * failed check when the status is next asked for after `RECHECK_AFTER` (60 s), so this both
 * drives the recheck and shows its result without a restart. */
export const FAILED_RELOAD_MS = 20_000;

class NativeStore {
  status = $state<NativeToolsStatus | null>(null);
  /** Folders per scope, keyed by `scopeKey`. */
  folders = $state<Record<string, NativeFolder[]>>({});
  /** Allowed network domains per scope, keyed by `scopeKey`. */
  domains = $state<Record<string, string[]>>({});
  error = $state<string | null>(null);
  /** Why the last network check didn't finish. Not its answer: a sandbox that can't hold
   * commands to the proxy is `status.sandbox.network` false, and stays so. This can be retried. */
  networkCheckError = $state<string | null>(null);
  private networkCheck: Promise<void> | null = null;
  private reloadTimer: ReturnType<typeof setTimeout> | null = null;

  get enabled(): boolean {
    return this.status?.enabled ?? false;
  }

  async load() {
    try {
      this.status = await commands.getNativeToolsStatus();
    } catch (e) {
      this.error = describeError(e);
    }
    this.scheduleReload();
  }

  /** Has the sandbox's network checked, if nothing has yet, and shows the result. Only for
   * a view that needs the answer: it can take seconds and start test processes. Calls made
   * meanwhile share the one request. */
  checkNetwork(): Promise<void> {
    this.networkCheck ??= this.runNetworkCheck().finally(() => (this.networkCheck = null));
    return this.networkCheck;
  }

  private async runNetworkCheck() {
    this.networkCheckError = null;
    try {
      this.status = await commands.checkCommandNetwork();
    } catch (e) {
      this.networkCheckError = describeError(e);
    }
    this.scheduleReload();
  }

  /** A failed sandbox check can pass later, in the background: keep reloading until it
   * does. One timer at a time; a load in the meantime replaces it. */
  private scheduleReload() {
    if (this.reloadTimer !== null) clearTimeout(this.reloadTimer);
    this.reloadTimer = null;
    if (!this.status?.sandbox.failed) return;
    this.reloadTimer = setTimeout(() => {
      this.reloadTimer = null;
      void this.load();
    }, FAILED_RELOAD_MS);
  }

  /** Settings → Native tools changed: refresh the status and every tracked scope view. */
  async settingsChanged() {
    await Promise.all([this.load(), mcpStore.load()]);
  }

  foldersFor(scope: PermissionScope): NativeFolder[] | undefined {
    return this.folders[scopeKey(scope)];
  }

  async loadFolders(scope: PermissionScope) {
    try {
      this.folders[scopeKey(scope)] = await commands.listNativeFolders(scope);
    } catch (e) {
      this.error = describeError(e);
    }
  }

  private async mutate(scope: PermissionScope, p: Promise<NativeFolder[]>) {
    this.error = null;
    try {
      this.folders[scopeKey(scope)] = await p;
      // An agent's folders are part of the agent.
      if (scope.kind === "agent") await agentStore.load();
    } catch (e) {
      this.error = describeError(e);
      throw e;
    }
  }

  addFolder(scope: PermissionScope) {
    return this.mutate(scope, commands.addNativeFolder(scope));
  }

  setWritable(scope: PermissionScope, name: string, writable: boolean) {
    return this.mutate(scope, commands.setNativeFolderWritable(scope, name, writable));
  }

  removeFolder(scope: PermissionScope, name: string) {
    return this.mutate(scope, commands.removeNativeFolder(scope, name));
  }

  domainsFor(scope: PermissionScope): string[] | undefined {
    return this.domains[scopeKey(scope)];
  }

  async loadDomains(scope: PermissionScope) {
    try {
      this.domains[scopeKey(scope)] = await commands.listNativeDomains(scope);
    } catch (e) {
      this.error = describeError(e);
    }
  }

  /** Rejects with Rust's reason for an entry it can't allow; the caller shows it. */
  async addDomain(scope: PermissionScope, entry: string) {
    this.domains[scopeKey(scope)] = await commands.addNativeDomain(scope, entry);
    if (scope.kind === "agent") await agentStore.load();
  }

  async removeDomain(scope: PermissionScope, domain: string) {
    this.domains[scopeKey(scope)] = await commands.removeNativeDomain(scope, domain);
    if (scope.kind === "agent") await agentStore.load();
  }

  /** Answers a command's question about a domain. `false`: it had already closed (timed
   * out, or the command ended). "Always allow" makes the command save the domain to the run's
   * scope; call `domainsSaved` once the command has ended to show it. */
  answerAsk(runId: string, askId: string, decision: ApprovalDecision) {
    return commands.resolveToolAsk(runId, askId, decision);
  }

  /** A command saved a domain to `scope`'s list ("always allow"): refresh what shows it. */
  async domainsSaved(scope: PermissionScope) {
    if (this.domainsFor(scope)) await this.loadDomains(scope);
    if (scope.kind === "agent") await agentStore.load();
  }

  async openWorkspace(chatId: string) {
    this.error = null;
    try {
      await commands.openWorkspaceFolder(chatId);
    } catch (e) {
      this.error = describeError(e);
    }
  }
}

export const nativeStore = new NativeStore();
