// Fetched artifacts, cached by id (they never change once stored), and the artifact tools'
// status from Settings → Artifacts.
import { commands, describeError, type Artifact, type ArtifactToolsStatus } from "$lib/ipc/commands";
import { mcpStore } from "$features/mcp/mcp-store.svelte";

type Entry = { artifact: Artifact | null; error: string | null };

class ArtifactStore {
  status = $state<ArtifactToolsStatus | null>(null);
  entries = $state<Record<string, Entry>>({});
  private pending = new Map<string, Promise<void>>();

  async loadStatus() {
    try {
      this.status = await commands.getArtifactToolsStatus();
    } catch {
      // Not fatal: the Tools menu and Settings show nothing for the group.
    }
  }

  /** Settings → Artifacts changed: refresh the status and every tracked scope view. */
  async settingsChanged() {
    await Promise.all([this.loadStatus(), mcpStore.load()]);
  }

  get(id: string): Entry | undefined {
    return this.entries[id];
  }

  /** Loads an artifact once; concurrent callers share the request. A failure is kept too,
   *  so the view's effect re-running on it can never start another request. */
  fetch(chatId: string, id: string): Promise<void> {
    if (this.entries[id]) return Promise.resolve();
    const running = this.pending.get(id);
    if (running) return running;
    const p = commands
      .getArtifact(chatId, id)
      .then((artifact) => {
        this.entries[id] = { artifact, error: null };
      })
      .catch((e) => {
        this.entries[id] = { artifact: null, error: describeError(e) };
      })
      .finally(() => this.pending.delete(id));
    this.pending.set(id, p);
    return p;
  }
}

export const artifactStore = new ArtifactStore();
