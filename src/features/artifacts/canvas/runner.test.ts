import { beforeEach, describe, expect, it, vi } from "vitest";

const mintCanvasToken = vi.fn();
const revokeCanvasToken = vi.fn();
const getIsolationStatus = vi.fn();
vi.mock("$lib/ipc/commands", () => ({
  commands: {
    mintCanvasToken: (chatId: string, id: string) => mintCanvasToken(chatId, id),
    revokeCanvasToken: (token: string) => revokeCanvasToken(token),
    getIsolationStatus: () => getIsolationStatus(),
  },
  describeError: (e: unknown) => String(e),
}));

import { CanvasRunner } from "./runner.svelte";
import { IsolationStore } from "./isolation.svelte";

let minted = 0;
const frame = (chatId: string, id: string) => {
  minted += 1;
  return { url: `artifact://localhost/${chatId}/${id}/t${minted}`, token: `t${minted}` };
};

describe("CanvasRunner", () => {
  beforeEach(() => {
    minted = 0;
    mintCanvasToken.mockReset().mockImplementation(async (c: string, a: string) => frame(c, a));
    revokeCanvasToken.mockReset().mockResolvedValue(undefined);
    getIsolationStatus.mockReset().mockResolvedValue({ enforced: true, reason: null });
  });

  it("mints a fresh token for every run, and Stop revokes it", async () => {
    const runner = new CanvasRunner();
    expect(await runner.start("c1", "a")).toBeNull();
    expect(runner.running).toEqual({ key: "c1/a", url: "artifact://localhost/c1/a/t1", token: "t1" });
    expect(runner.isRunning("c1/a")).toBe(true);

    runner.stop("c1/a");
    expect(runner.running).toBeNull();
    expect(revokeCanvasToken).toHaveBeenCalledWith("t1");

    await runner.start("c1", "a");
    expect(runner.running?.token).toBe("t2");
  });

  it("runs one canvas at a time", async () => {
    const runner = new CanvasRunner();
    await runner.start("c1", "a");
    await runner.start("c1", "b");
    expect(revokeCanvasToken.mock.calls).toEqual([["t1"]]);
    expect(runner.running?.key).toBe("c1/b");
    // Stopping a canvas that isn't running leaves the running one alone.
    runner.stop("c1/a");
    expect(runner.running?.key).toBe("c1/b");
  });

  it("revokes a token that arrives after its start was stopped or superseded", async () => {
    const runner = new CanvasRunner();
    let finish: (v: unknown) => void = () => {};
    mintCanvasToken.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)));
    const late = runner.start("c1", "a");
    expect(runner.starting).toBe("c1/a");
    runner.stop("c1/a");
    expect(runner.starting).toBeNull();
    finish({ url: "u", token: "late" });
    expect(await late).toBeNull();
    expect(runner.running).toBeNull();
    expect(revokeCanvasToken).toHaveBeenCalledWith("late");
  });

  it("reports a refused start and re-reads the isolation status", async () => {
    const runner = new CanvasRunner();
    mintCanvasToken.mockRejectedValueOnce("canvases can't run on this computer");
    expect(await runner.start("c1", "a")).toBe("canvases can't run on this computer");
    expect(runner.running).toBeNull();
    expect(runner.starting).toBeNull();
    expect(getIsolationStatus).toHaveBeenCalled();
  });

  it("drops the frame without revoking when the host reset every frame", async () => {
    const runner = new CanvasRunner();
    await runner.start("c1", "a");
    runner.reset();
    expect(runner.running).toBeNull();
    expect(revokeCanvasToken).not.toHaveBeenCalled();
  });
});

describe("IsolationStore", () => {
  beforeEach(() => getIsolationStatus.mockReset());

  it("starts as checking and loads the status once", async () => {
    const store = new IsolationStore();
    let finish: (v: unknown) => void = () => {};
    getIsolationStatus.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)));
    const first = store.load();
    const second = store.load();
    expect(store.status).toEqual({ kind: "checking" });
    finish({ enforced: false, reason: "WebRTC could not be turned off" });
    await Promise.all([first, second]);
    expect(getIsolationStatus).toHaveBeenCalledTimes(1);
    expect(store.status).toEqual({ kind: "unavailable", reason: "WebRTC could not be turned off" });
  });

  it("keeps the newest status when an older read ends last", async () => {
    const store = new IsolationStore();
    let finishFirst: (v: unknown) => void = () => {};
    getIsolationStatus.mockImplementationOnce(() => new Promise((resolve) => (finishFirst = resolve)));
    getIsolationStatus.mockResolvedValueOnce({ enforced: false, reason: "revoked" });
    const first = store.load();
    await store.refresh();
    finishFirst({ enforced: true, reason: null });
    await first;
    expect(store.status).toEqual({ kind: "unavailable", reason: "revoked" });
  });

  it("treats a failed check as unavailable", async () => {
    const store = new IsolationStore();
    getIsolationStatus.mockRejectedValueOnce("ipc down");
    await store.load();
    expect(store.status).toEqual({ kind: "unavailable", reason: "the check failed: ipc down" });
  });
});
