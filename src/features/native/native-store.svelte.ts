// Built-in native tools: their status (from Settings) and each scope's granted folders.
// Rust is authoritative; every mutation returns the stored folder list. Permissions live in
// the MCP store's scoped views (`builtin:native` is one more server there).
import { commands, describeError, type NativeFolder, type NativeToolsStatus, type PermissionScope } from "$lib/ipc/commands";
import { mcpStore, scopeKey } from "$features/mcp/mcp-store.svelte";
import { agentStore } from "$features/agents/agent-store.svelte";

class NativeStore {
  status = $state<NativeToolsStatus | null>(null);
  /** Folders per scope, keyed by `scopeKey`. */
  folders = $state<Record<string, NativeFolder[]>>({});
  error = $state<string | null>(null);

  get enabled(): boolean {
    return this.status?.enabled ?? false;
  }

  async load() {
    try {
      this.status = await commands.getNativeToolsStatus();
    } catch (e) {
      this.error = describeError(e);
    }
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
