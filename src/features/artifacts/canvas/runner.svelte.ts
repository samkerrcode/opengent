// The one running canvas. Starting a preview stops any other (on macOS frames share the
// app's main thread; on Windows each costs renderer memory). Each start mints a fresh token;
// Stop removes the frame and then revokes its token.
import { commands, describeError } from "$lib/ipc/commands";
import { isolationStore } from "./isolation.svelte";

export type RunningCanvas = { key: string; url: string; token: string };

export const canvasKey = (chatId: string, artifactId: string) => `${chatId}/${artifactId}`;

export class CanvasRunner {
  running = $state<RunningCanvas | null>(null);
  /** The canvas whose token is being minted. */
  starting = $state<string | null>(null);
  /** Bumped by every start and stop, so a mint that finishes late knows it was superseded. */
  private generation = 0;

  isRunning(key: string): boolean {
    return this.running?.key === key;
  }

  /** Starts a canvas, stopping whichever one runs. Resolves to an error message, or null. */
  async start(chatId: string, artifactId: string): Promise<string | null> {
    const key = canvasKey(chatId, artifactId);
    this.stopAll();
    const generation = ++this.generation;
    this.starting = key;
    try {
      const frame = await commands.mintCanvasToken(chatId, artifactId);
      if (generation !== this.generation) {
        revoke(frame.token);
        return null;
      }
      this.running = { key, url: frame.url, token: frame.token };
      return null;
    } catch (e) {
      // Isolation may have been revoked since the status was read.
      void isolationStore.refresh();
      return generation === this.generation ? describeError(e) : null;
    } finally {
      if (generation === this.generation) this.starting = null;
    }
  }

  /** Stops `key` if it is running or starting (Stop, or its card unmounting). */
  stop(key: string) {
    if (this.running?.key === key || this.starting === key) this.stopAll();
  }

  /** Stops whatever runs: the frame leaves the DOM first, then its token is revoked. */
  stopAll() {
    this.generation++;
    this.starting = null;
    const running = this.running;
    this.running = null;
    if (running) revoke(running.token);
  }

  /** The host dropped every frame's grant (`canvas-frames-reset`): unload without revoking. */
  reset() {
    this.generation++;
    this.starting = null;
    this.running = null;
  }
}

function revoke(token: string) {
  // Best effort: the token also ends with the chat, an isolation reset, or its age cap.
  commands.revokeCanvasToken(token).catch(() => {});
}

export const canvasRunner = new CanvasRunner();
