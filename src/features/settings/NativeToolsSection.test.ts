// @vitest-environment jsdom
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { flushSync, mount, tick, unmount } from "svelte";

const getStatus = vi.fn();
const checkNetwork = vi.fn();
vi.mock("$lib/ipc/commands", () => ({
  commands: {
    getNativeToolsStatus: () => getStatus(),
    checkCommandNetwork: () => checkNetwork(),
  },
  describeError: (e: unknown) => String(e),
}));

import type { NativeToolsStatus } from "$lib/ipc/commands";
import { nativeStore } from "$features/native/native-store.svelte";
import { settingsStore } from "./settings-store.svelte";
import NativeToolsSection from "./NativeToolsSection.svelte";

const status = (network: boolean, network_pending: boolean): NativeToolsStatus => ({
  enabled: true,
  server_id: "builtin:native",
  name: "Native tools",
  workspaces_dir: "/tmp/w",
  max_folders: 16,
  sandbox: { backend: "test", enforced: true, failed: false, reason: null, network, network_pending, network_resolves_names: false, python: null },
  commands_allowed: true,
  tools: [],
});
const PENDING = () => status(false, true);

async function settle() {
  for (let i = 0; i < 10; i++) await tick();
  flushSync();
}

/** A request the test answers itself. */
function held() {
  let resolve!: (s: NativeToolsStatus) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<NativeToolsStatus>((res, rej) => ([resolve, reject] = [res, rej]));
  return { promise, resolve, reject };
}

describe("the network check in Settings", () => {
  let view: ReturnType<typeof mount>;
  const select = () => document.querySelector<HTMLSelectElement>("#native-network")!;
  const retry = () => [...document.querySelectorAll("button")].find((b) => b.textContent?.trim() === "Try again");
  const alert = () => document.querySelector('[role="alert"]')?.textContent;

  beforeEach(() => {
    getStatus.mockReset().mockImplementation(async () => PENDING());
    checkNetwork.mockReset();
    nativeStore.status = PENDING();
    nativeStore.networkCheckError = null;
    settingsStore.settings = {
      native_tools: {
        enabled: true, tool_policies: {}, git_author: null, allow_unsandboxed_commands: false,
        allow_name_lookups: false, network: "ask", allowed_domains: [], blocked_domains: [],
      },
    } as never;
  });
  afterEach(() => {
    void unmount(view);
    document.body.innerHTML = "";
  });

  const open = async () => {
    view = mount(NativeToolsSection, { target: document.body });
    await settle();
  };

  it("is asked for once, however often the status reloads as pending", async () => {
    const check = held();
    checkNetwork.mockReturnValue(check.promise);
    await open();
    await nativeStore.load();
    await settle();
    expect(getStatus).toHaveBeenCalledTimes(2);
    expect(checkNetwork).toHaveBeenCalledTimes(1);
    expect(document.body.textContent).toContain("Checking whether");
    expect(select().disabled).toBe(true);

    check.resolve(status(true, false));
    await settle();
    expect(select().disabled).toBe(false);
    expect(checkNetwork).toHaveBeenCalledTimes(1);
  });

  it("shows a check that broke off, and tries again when asked", async () => {
    const first = held();
    checkNetwork.mockReturnValueOnce(first.promise).mockResolvedValueOnce(status(true, false));
    await open();
    first.reject("worker panicked");
    await settle();
    expect(alert()).toContain("worker panicked");
    expect(document.body.textContent).not.toContain("Checking whether");
    expect(select().disabled).toBe(true);
    // Not by itself: it could break off every time.
    expect(checkNetwork).toHaveBeenCalledTimes(1);

    retry()!.click();
    await settle();
    expect(checkNetwork).toHaveBeenCalledTimes(2);
    expect(alert()).toBeUndefined();
    expect(retry()).toBeUndefined();
    expect(select().disabled).toBe(false);
  });

  it("shows a sandbox that can't confine the network as unavailable, not as an error", async () => {
    checkNetwork.mockResolvedValue(status(false, false));
    getStatus.mockImplementation(async () => (checkNetwork.mock.calls.length ? status(false, false) : PENDING()));
    await open();
    expect(document.body.textContent).toContain("Not available on this computer");
    expect(alert()).toBeUndefined();
    expect(retry()).toBeUndefined();
    expect(select().disabled).toBe(true);
  });

  it("shows the Python commands get only where the sandbox decides it", async () => {
    checkNetwork.mockResolvedValue(status(true, false));
    await open();
    expect(document.body.textContent).not.toContain("get as python");
    const shown = status(true, false);
    shown.sandbox.python = { found: true, minor: 9, on_path: false, store_minor: 12 };
    nativeStore.status = shown;
    await settle();
    expect(document.body.textContent).toContain("Your Python 3.12 is from the Microsoft Store");
  });
});
