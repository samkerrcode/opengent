// Whether canvases can run on this computer (`IsolationStatus`). The startup check can take
// up to 10 s, so the status is loaded in the background and never awaited by a render:
// until it arrives, cards show "Checking…" with Run preview disabled.
import { commands, describeError, type IsolationStatus } from "$lib/ipc/commands";

export type IsolationState =
  | { kind: "checking" }
  | { kind: "enforced" }
  | { kind: "unavailable"; reason: string };

export class IsolationStore {
  status = $state<IsolationState>({ kind: "checking" });
  private loading: Promise<void> | null = null;
  private seq = 0;

  /** Loads the status once; concurrent callers share the request. */
  load(): Promise<void> {
    return (this.loading ??= this.fetch());
  }

  /** Reads the status again (frames were reset, or a start was refused). Keeps showing the
   *  last known status meanwhile: the check has finished, so this answers at once. */
  refresh(): Promise<void> {
    this.loading = this.fetch();
    return this.loading;
  }

  private async fetch(): Promise<void> {
    const seq = ++this.seq;
    let next: IsolationState;
    try {
      next = fromStatus(await commands.getIsolationStatus());
    } catch (e) {
      next = { kind: "unavailable", reason: `the check failed: ${describeError(e)}` };
    }
    // A later read wins, even if the first one (waiting for the startup check) ends last.
    if (seq === this.seq) this.status = next;
  }
}

export function fromStatus(s: IsolationStatus): IsolationState {
  return s.enforced
    ? { kind: "enforced" }
    : { kind: "unavailable", reason: s.reason ?? "webview isolation is unavailable" };
}

export const isolationStore = new IsolationStore();
