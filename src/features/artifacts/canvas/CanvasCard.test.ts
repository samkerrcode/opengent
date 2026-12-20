// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushSync, mount, tick, unmount } from "svelte";

const mintCanvasToken = vi.fn();
const revokeCanvasToken = vi.fn();
const getIsolationStatus = vi.fn();
const getArtifact = vi.fn();
const exportCanvas = vi.fn();
const updateSettings = vi.fn();
vi.mock("$lib/ipc/commands", () => ({
  commands: {
    mintCanvasToken: (chatId: string, id: string) => mintCanvasToken(chatId, id),
    exportCanvas: (...args: unknown[]) => exportCanvas(...args),
    updateSettings: (patch: unknown) => updateSettings(patch),
    getSettings: async () => settingsStore.settings,
    revokeCanvasToken: (token: string) => revokeCanvasToken(token),
    getIsolationStatus: () => getIsolationStatus(),
    getArtifact: (chatId: string, id: string) => getArtifact(chatId, id),
  },
  describeError: (e: unknown) => String(e),
}));
vi.mock("$features/mcp/mcp-store.svelte", () => ({ mcpStore: { load: vi.fn() } }));

import { settingsStore } from "$features/settings/settings-store.svelte";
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

function card(id = "a", chatId = "c1", parent: HTMLElement = document.body) {
  const target = document.createElement("div");
  parent.appendChild(target);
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
    exportCanvas.mockReset().mockResolvedValue(true);
    updateSettings.mockReset().mockImplementation(async (patch: { artifacts?: object }) => {
      const current = settingsStore.settings as unknown as { artifacts: object };
      return { ...current, artifacts: { ...current.artifacts, ...patch.artifacts } };
    });
    settingsStore.settings = null;
  });

  const withExportWarning = (on: boolean) => {
    settingsStore.settings = {
      artifacts: { enabled: true, default_policy: "always_allow", tool_policies: {}, warn_before_canvas_export: on },
    } as never;
  };
  const notice = (target: HTMLElement) => target.querySelector<HTMLElement>('[aria-label="Before you export"]');
  const noticeButton = (target: HTMLElement, label: string) =>
    [...(notice(target)?.querySelectorAll("button") ?? [])].find((b) => b.textContent?.trim() === label);

  it("offers Export… whether or not canvases can run here", async () => {
    getIsolationStatus.mockResolvedValue({ enforced: false, reason: "WebRTC could not be turned off" });
    await isolationStore.refresh();
    const { target, view } = card();
    await settle();
    expect(button(target, "Run preview")).toBeUndefined();
    expect(button(target, "Export…")).toBeDefined();
    unmount(view);
  });

  it("explains the export runs outside the sandbox before exporting; Cancel exports nothing", async () => {
    withExportWarning(true);
    const { target, view } = card();
    await settle();
    const exportButton = button(target, "Export…")!;
    exportButton.click();
    await settle();
    expect(notice(target)?.textContent).toContain("outside the app's sandbox");
    expect(document.activeElement).toBe(noticeButton(target, "Export…"));
    expect(exportCanvas).not.toHaveBeenCalled();

    noticeButton(target, "Cancel")!.click();
    await settle();
    expect(notice(target)).toBeNull();
    expect(exportCanvas).not.toHaveBeenCalled();
    expect(document.activeElement).toBe(exportButton);
    unmount(view);
  });

  it("shows the notice while settings are still loading", async () => {
    const { target, view } = card();
    button(target, "Export…")!.click();
    await settle();
    expect(notice(target)).not.toBeNull();
    expect(exportCanvas).not.toHaveBeenCalled();
    unmount(view);
  });

  it("exports by chat and artifact id only, never the page or a path", async () => {
    withExportWarning(true);
    const { target, view } = card();
    button(target, "Export…")!.click();
    await settle();
    noticeButton(target, "Export…")!.click();
    await settle();
    expect(exportCanvas).toHaveBeenCalledTimes(1);
    expect(exportCanvas.mock.calls[0]).toEqual(["c1", "a"]);
    expect(notice(target)).toBeNull();
    expect(updateSettings).not.toHaveBeenCalled();
    expect(mintCanvasToken).not.toHaveBeenCalled();
    unmount(view);
  });

  it("stops showing the notice once told not to", async () => {
    withExportWarning(true);
    const { target, view } = card();
    button(target, "Export…")!.click();
    await settle();
    notice(target)!.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click();
    noticeButton(target, "Export…")!.click();
    await settle();
    expect(updateSettings).toHaveBeenCalledWith({ artifacts: { warn_before_canvas_export: false } });
    expect(exportCanvas).toHaveBeenCalledTimes(1);

    button(target, "Export…")!.click();
    await settle();
    expect(notice(target)).toBeNull();
    expect(exportCanvas).toHaveBeenCalledTimes(2);
    unmount(view);
  });

  it("exports once while the notice choice is still being saved, however often it's clicked", async () => {
    withExportWarning(true);
    let saved: (v: unknown) => void = () => {};
    updateSettings.mockImplementationOnce(() => new Promise((resolve) => (saved = resolve)));
    const { target, view } = card();
    button(target, "Export…")!.click();
    await settle();
    notice(target)!.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click();
    noticeButton(target, "Export…")!.click();
    await settle();
    // The choice already shows as off, so these would export straight away if unguarded.
    const exportButton = button(target, "Export…")!;
    expect(exportButton.getAttribute("aria-disabled")).toBe("true");
    exportButton.click();
    exportButton.click();
    await settle();
    expect(exportCanvas).not.toHaveBeenCalled();

    saved({ ...(settingsStore.settings as object) });
    await settle();
    expect(exportCanvas).toHaveBeenCalledTimes(1);
    expect(exportButton.getAttribute("aria-disabled")).toBeNull();
    unmount(view);
  });

  it("still exports when the notice choice can't be saved", async () => {
    withExportWarning(true);
    updateSettings.mockRejectedValueOnce("settings.json is read-only");
    const { target, view } = card();
    button(target, "Export…")!.click();
    await settle();
    notice(target)!.querySelector<HTMLInputElement>('input[type="checkbox"]')!.click();
    noticeButton(target, "Export…")!.click();
    await settle();
    expect(exportCanvas).toHaveBeenCalledTimes(1);
    expect(target.querySelector('[role="alert"]')).toBeNull();
    unmount(view);
  });

  it("describes the confirm button with the warning, separately for each card", async () => {
    withExportWarning(true);
    const one = card("a");
    const two = card("b");
    for (const { target } of [one, two]) {
      button(target, "Export…")!.click();
      await settle();
    }
    const ids = [one, two].map(({ target }) => {
      const id = noticeButton(target, "Export…")!.getAttribute("aria-describedby")!;
      const warning = document.getElementById(id);
      expect(target.contains(warning)).toBe(true);
      expect(warning?.textContent).toContain("runs outside the app's sandbox");
      expect(warning?.textContent).toContain("Only open it if you trust its contents.");
      return id;
    });
    expect(ids[0]).not.toBe(ids[1]);
    unmount(one.view);
    unmount(two.view);
  });

  it("says why an export failed, and nothing when the dialog was cancelled", async () => {
    withExportWarning(false);
    exportCanvas.mockResolvedValueOnce(false).mockRejectedValueOnce("the disk is full");
    const { target, view } = card();
    button(target, "Export…")!.click();
    await settle();
    expect(target.querySelector('[role="alert"]')).toBeNull();
    button(target, "Export…")!.click();
    await settle();
    expect(target.querySelector('[role="alert"]')?.textContent).toContain("Couldn't export the canvas: the disk is full");
    unmount(view);
  });

  it("closes the notice on Escape without restoring a maximized card", async () => {
    withExportWarning(true);
    const { target, view } = card();
    button(target, "Run preview")!.click();
    await settle();
    button(target, "Maximize canvas")!.click();
    await settle();
    button(target, "Export…")!.click();
    await settle();
    noticeButton(target, "Cancel")!.dispatchEvent(
      new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true }),
    );
    await settle();
    expect(notice(target)).toBeNull();
    expect(target.querySelector("section")!.classList.contains("maximized")).toBe(true);
    expect(exportCanvas).not.toHaveBeenCalled();
    unmount(view);
  });

  it("runs nothing until Run preview, then loads an allow-scripts frame", async () => {
    const { target, view } = card();
    await settle();
    expect(mintCanvasToken).not.toHaveBeenCalled();
    expect(target.querySelector("iframe")).toBeNull();

    button(target, "Run preview")!.click();
    await settle();
    const frame = target.querySelector("iframe")!;
    // Literal values, not CANVAS_FRAME: a change to the shared constant must fail here too.
    expect(frame.getAttribute("sandbox")).toBe("allow-scripts");
    expect(frame.getAttribute("referrerpolicy")).toBe("no-referrer");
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
    document.body.dispatchEvent(new KeyboardEvent("keydown", { key: "Escape", bubbles: true }));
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

  it("turns one button between Run preview and Stop, so focus stays on it", async () => {
    const { target, view } = card();
    await settle();
    const toggle = button(target, "Run preview")!;
    toggle.focus();
    toggle.click();
    await settle();
    expect(button(target, "Stop")).toBe(toggle);
    expect(document.activeElement).toBe(toggle);

    button(target, "Maximize canvas")!.click();
    await settle();
    toggle.focus();
    toggle.click();
    await settle();
    expect(target.querySelector("section")!.classList.contains("maximized")).toBe(false);
    expect(button(target, "Run preview")).toBe(toggle);
    expect(document.activeElement).toBe(toggle);
    unmount(view);
  });

  it("ignores clicks while starting", async () => {
    let finish: (v: unknown) => void = () => {};
    mintCanvasToken.mockImplementationOnce(() => new Promise((resolve) => (finish = resolve)));
    const { target, view } = card();
    await settle();
    const toggle = button(target, "Run preview")!;
    toggle.click();
    await settle();
    expect(toggle.textContent?.trim()).toBe("Starting…");
    expect(toggle.getAttribute("aria-disabled")).toBe("true");
    toggle.click();
    await settle();
    expect(mintCanvasToken).toHaveBeenCalledTimes(1);
    finish({ url: "artifact://localhost/c1/a/t9", token: "t9" });
    await settle();
    expect(button(target, "Stop")).toBe(toggle);
    unmount(view);
  });

  it("restores on Escape only when the key is unclaimed and comes from the card or the page", async () => {
    const { target, view } = card();
    const outside = document.createElement("textarea");
    document.body.appendChild(outside);
    button(target, "Run preview")!.click();
    await settle();
    button(target, "Maximize canvas")!.click();
    await settle();
    const section = target.querySelector("section")!;
    const esc = () => new KeyboardEvent("keydown", { key: "Escape", bubbles: true, cancelable: true });

    outside.dispatchEvent(esc());
    await settle();
    expect(section.classList.contains("maximized")).toBe(true);

    const claimed = (e: Event) => e.preventDefault();
    document.body.addEventListener("keydown", claimed);
    document.body.dispatchEvent(esc());
    document.body.removeEventListener("keydown", claimed);
    await settle();
    expect(section.classList.contains("maximized")).toBe(true);

    button(target, "Source")!.dispatchEvent(esc());
    await settle();
    expect(section.classList.contains("maximized")).toBe(false);
    unmount(view);
  });

  it("keeps focus out of the chat pane while maximized", async () => {
    const main = document.createElement("main");
    const composer = document.createElement("textarea");
    const sidebar = document.createElement("button");
    document.body.append(sidebar, main);
    const { target, view } = card("a", "c1", main);
    main.appendChild(composer);
    button(target, "Run preview")!.click();
    await settle();
    button(target, "Maximize canvas")!.click();
    await settle();

    // Focus landing in the covered pane (e.g. Tab out of the frame's end) comes back.
    composer.focus();
    expect(document.activeElement).toBe(button(target, "Preview"));
    // The sidebar isn't covered.
    sidebar.focus();
    expect(document.activeElement).toBe(sidebar);

    // Tab wraps from the last control (the frame) to the first; Shift+Tab the other way.
    const frame = target.querySelector("iframe")!;
    frame.focus();
    const tab = (shiftKey = false) => {
      const e = new KeyboardEvent("keydown", { key: "Tab", shiftKey, bubbles: true, cancelable: true });
      document.activeElement!.dispatchEvent(e);
    };
    tab();
    expect(document.activeElement).toBe(button(target, "Preview"));
    tab(true);
    expect(document.activeElement).toBe(frame);

    button(target, "Restore canvas size")!.click();
    await settle();
    composer.focus();
    expect(document.activeElement).toBe(composer);
    unmount(view);
  });
});
