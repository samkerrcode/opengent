import { beforeEach, describe, expect, it, vi } from "vitest";

const getArtifact = vi.fn();
vi.mock("$lib/ipc/commands", () => ({
  commands: { getArtifact: (chatId: string, id: string) => getArtifact(chatId, id) },
  describeError: (e: unknown) => String(e),
}));
vi.mock("$features/mcp/mcp-store.svelte", () => ({ mcpStore: { load: vi.fn() } }));

import { ArtifactStore } from "./artifact-store.svelte";

const artifact = (chatId: string, id: string) => ({ id, chat_id: chatId, title: `${chatId}:${id}` });

describe("ArtifactStore", () => {
  beforeEach(() => {
    getArtifact.mockReset();
    getArtifact.mockImplementation(async (chatId: string, id: string) => artifact(chatId, id));
  });

  it("caches each chat's artifact separately and fetches it once", async () => {
    const store = new ArtifactStore();
    await Promise.all([store.fetch("c1", "a"), store.fetch("c1", "a")]);
    await store.fetch("c1", "a");
    await store.fetch("c2", "a");
    expect(getArtifact.mock.calls).toEqual([
      ["c1", "a"],
      ["c2", "a"],
    ]);
    expect(store.get("c1", "a")?.artifact).toEqual(artifact("c1", "a"));
    expect(store.get("c2", "a")?.artifact).toEqual(artifact("c2", "a"));
    expect(store.get("c3", "a")).toBeUndefined();
  });

  it("forgets a deleted chat's artifacts, even one still loading", async () => {
    const store = new ArtifactStore();
    await store.fetch("gone", "a");
    await store.fetch("kept", "a");
    let finish: (v: unknown) => void = () => {};
    getArtifact.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)));
    const late = store.fetch("gone", "b");

    store.forgetChat("gone");
    finish(artifact("gone", "b"));
    await late;
    expect(store.get("gone", "a")).toBeUndefined();
    expect(store.get("gone", "b")).toBeUndefined();
    expect(store.get("kept", "a")?.artifact).toEqual(artifact("kept", "a"));

    // Nothing of it is asked for again.
    await store.fetch("gone", "a");
    expect(getArtifact).toHaveBeenCalledTimes(3);
    expect(store.get("gone", "a")).toBeUndefined();
  });

  it("keeps a failure so a re-rendering view doesn't retry forever", async () => {
    const store = new ArtifactStore();
    getArtifact.mockRejectedValueOnce("not found");
    await store.fetch("c1", "a");
    await store.fetch("c1", "a");
    expect(getArtifact).toHaveBeenCalledTimes(1);
    expect(store.get("c1", "a")).toEqual({ artifact: null, error: "not found" });
  });
});
