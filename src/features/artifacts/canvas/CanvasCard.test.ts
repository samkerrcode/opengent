// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushSync, mount, tick, unmount } from "svelte";

const mintCanvasToken = vi.fn();
const revokeCanvasToken = vi.fn();
const getIsolationStatus = vi.fn();
const getArtifact = vi.fn();
vi.mock("$lib/ipc/commands", () => ({
  commands: {
    mintCanvasToken: (chatId: string, id: string) => mintCanvasToken(chatId, id),
    revokeCanvasToken: (token: string) => revokeCanvasToken(token),
    getIsolationStatus: () => getIsolationStatus(),
    getArtifact: (chatId: string, id: string) => getArtifact(chatId, id),
  },
  describeError: (e: unknown) => String(e),
}));
vi.mock("$features/mcp/mcp-store.svelte", () => ({ mcpStore: { load: vi.fn() } }));

import CanvasCard from "./CanvasCard.svelte";
import { isolationStore } from "./isolation.svelte";
import { canvasRunner } from "./runner.svelte";

const HTML = `<script>parent.document.title = "x"</script><img src=x onerror="alert(1)"><b>hi</b>`;
let minted = 0;

const ref = (id: string) => ({ id, kind: "canvas", version: 1, title: `Canvas ${id}` });

async function settle() {
  for (let i = 0; i < 5; i++) await tick();
  flushSync();
}

function card(id = "a", chatId = "c1") {
  const target = document.createElement("div");
  document.body.appendChild(target);
  const view = mount(CanvasCard, { target, props: { chatId, ref: ref(id) } });
  flushSync();
  return { target, view };
}

const button = (target: HTMLElement, label: string) =>
  [...target.querySelectorAll("button")].find((b) => b.textContent?.trim() === label || b.getAttribute("aria-label") === label);

describe("CanvasCard", () => {
  beforeEach(async () => {
    document.body.replaceChildren();
    canvasRunner.stopAll();
    minted = 0;
    mintCanvasToken.mockReset().mockImplementation(async (c: string, a: string) => {
      minted += 1;
      return { url: `artifact://localhost/${c}/${a}/t${minted}`, token: `t${minted}` };
    });
    revokeCanvasToken.mockReset().mockResolvedValue(undefined);
    getArtifact.mockReset().mockImplementation(async (chatId: string, id: string) => ({
      id,
      chat_id: chatId,
      version: 1,
      title: "T",
      created_at: 0,
      payload: { kind: "canvas", spec: { title: "T", html: HTML } },
    }));
    getIsolationStatus.mockReset().mockResolvedValue({ enforced: true, reason: null });
    await isolationStore.refresh();
  });

  it("runs nothing until Run preview, then loads an allow-scripts frame", async () => {
    const { target, view } = card();
    await settle();
    expect(mintCanvasToken).not.toHaveBeenCalled();
    expect(target.querySelector("iframe")).toBeNull();

    button(target, "Run preview")!.click();
    await settle();
    const frame = target.querySelector("iframe")!;
    expect(frame.getAttribute("sandbox")).toBe("allow-scripts");
    expect(frame.getAttribute("src")).toBe("artifact://localhost/c1/a/t1");
    unmount(view);
  });

  it("Stop removes the frame and revokes its token; running again mints a new one", async () => {
    const { target, view } = card();
    button(target, "Run preview")!.click();
    await settle();
    button(target, "Stop")!.click();
    flushSync();
    expect(target.querySelector("iframe")).toBeNull();
    expect(revokeCanvasToken).toHaveBeenCalledWith("t1");

    button(target, "Run preview")!.click();
    await settle();
    expect(target.querySelector("iframe")?.getAttribute("src")).toBe("artifact://localhost/c1/a/t2");
    unmount(view);
    expect(revokeCanvasToken).toHaveBeenCalledWith("t2");
  });

  it("starting one canvas stops the other", async () => {
    const one = card("a");
    const two = card("b");
    button(one.target, "Run preview")!.click();
    await settle();
    button(two.target, "Run preview")!.click();
    await settle();
    expect(one.target.querySelector("iframe")).toBeNull();
    expect(two.target.querySelector("iframe")).not.toBeNull();
    expect(revokeCanvasToken).toHaveBeenCalledWith("t1");
    unmount(one.view);
    unmount(two.view);
  });

  it("shows the source as inert text", async () => {
    const { target, view } = card();
    button(target, "Source")!.click();
    await settle();
    const code = target.querySelector("pre code")!;
    expect(code.textContent).toBe(HTML);
    expect(target.querySelector("script, img, b, iframe")).toBeNull();
    expect(mintCanvasToken).not.toHaveBeenCalled();
    unmount(view);
  });

  it("offers only Source where isolation is unavailable, and says why", async () => {
    getIsolationStatus.mockResolvedValue({ enforced: false, reason: "WebRTC could not be turned off" });
    await isolationStore.refresh();
    const { target, view } = card();
    await settle();
    expect(button(target, "Run preview")).toBeUndefined();
    expect(target.textContent).toContain("WebRTC could not be turned off");
    expect(button(target, "Source")).toBeDefined();
    unmount(view);
  });

  it("keeps Run preview disabled while the check is pending", async () => {
    let finish: (v: unknown) => void = () => {};
    getIsolationStatus.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)));
    const pending = isolationStore.refresh();
    isolationStore.status = { kind: "checking" };
    const { target, view } = card();
    expect(button(target, "Run preview")?.disabled).toBe(true);
    expect(target.textContent).toContain("Checking");
    finish({ enforced: true, reason: null });
    await pending;
    flushSync();
    expect(button(target, "Run preview")?.disabled).toBe(false);
    unmount(view);
  });

  it("maximizes without reloading the frame, and restores with the button, Escape or Stop", async () => {
    const { target, view } = card();
    button(target, "Run preview")!.click();
    await settle();
    const frame = target.querySelector("iframe")!;
    const section = target.querySelector("section")!;

    button(target, "Maximize canvas")!.click();
    await settle();
    expect(section.classList.contains("maximized")).toBe(true);
    expect(target.querySelector("iframe")).toBe(frame);
    expect(mintCanvasToken).toHaveBeenCalledTimes(1);
    expect(document.activeElement).toBe(button(target, "Restore canvas size"));

    button(target, "Restore canvas size")!.click();
    await settle();
    expect(section.classList.contains("maximized")).toBe(false);
    expect(target.querySelector("iframe")).toBe(frame);

    button(target, "Maximize canvas")!.click();
    await settle();
    window.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape" }));
    await settle();
    expect(section.classList.contains("maximized")).toBe(false);

    button(target, "Maximize canvas")!.click();
    await settle();
    button(target, "Stop")!.click();
    await settle();
    expect(section.classList.contains("maximized")).toBe(false);
    expect(target.querySelector("iframe")).toBeNull();
    unmount(view);
  });

  it("offers maximize only while running or on Source, and restores when the canvas unloads", async () => {
    const { target, view } = card();
    await settle();
    expect(button(target, "Maximize canvas")).toBeUndefined();
    button(target, "Source")!.click();
    await settle();
    expect(button(target, "Maximize canvas")).toBeDefined();
    button(target, "Run preview")!.click();
    await settle();
    button(target, "Maximize canvas")!.click();
    await settle();
    canvasRunner.reset();
    await settle();
    expect(target.querySelector("section")!.classList.contains("maximized")).toBe(false);
    expect(button(target, "Maximize canvas")).toBeUndefined();
    unmount(view);
  });

  it("keeps the view maximized when switching to Source", async () => {
    const { target, view } = card();
    button(target, "Run preview")!.click();
    await settle();
    button(target, "Maximize canvas")!.click();
    await settle();
    button(target, "Source")!.click();
    await settle();
    expect(target.querySelector("section")!.classList.contains("maximized")).toBe(true);
    expect(target.querySelector("pre code")?.textContent).toBe(HTML);
    unmount(view);
  });
});
