// Fetched artifacts, cached by chat and id (they never change once stored, and an artifact
// is only ever read through its own chat), and the artifact tools' status from
// Settings → Artifacts.
import { commands, describeError, type Artifact, type ArtifactToolsStatus } from "$lib/ipc/commands";
import { mcpStore } from "$features/mcp/mcp-store.svelte";

type Entry = { artifact: Artifact | null; error: string | null };

const key = (chatId: string, id: string) => `${chatId}/${id}`;

export class ArtifactStore {
  status = $state<ArtifactToolsStatus | null>(null);
  entries = $state<Record<string, Entry>>({});
  private pending = new Map<string, Promise<void>>();
  /** Deleted chats: nothing of theirs is fetched or cached again (chat ids are never reused). */
  private forgotten = new Set<string>();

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

  get(chatId: string, id: string): Entry | undefined {
    return this.entries[key(chatId, id)];
  }

  /** Loads a chat's artifact once; concurrent callers share the request. A failure is kept
   *  too, so the view's effect re-running on it can never start another request. */
  fetch(chatId: string, id: string): Promise<void> {
    const k = key(chatId, id);
    if (this.entries[k] || this.forgotten.has(chatId)) return Promise.resolve();
    const running = this.pending.get(k);
    if (running) return running;
    const store = (entry: Entry) => {
      if (!this.forgotten.has(chatId)) this.entries[k] = entry;
    };
    const p = commands
      .getArtifact(chatId, id)
      .then((artifact) => store({ artifact, error: null }))
      .catch((e) => store({ artifact: null, error: describeError(e) }))
      .finally(() => this.pending.delete(k));
    this.pending.set(k, p);
    return p;
  }

  /** The chat was deleted: drop its artifacts, including any still being fetched. */
  forgetChat(chatId: string) {
    this.forgotten.add(chatId);
    const prefix = `${chatId}/`;
    for (const k of Object.keys(this.entries)) {
      if (k.startsWith(prefix)) delete this.entries[k];
    }
  }
}

export const artifactStore = new ArtifactStore();
