// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from "vitest";
import { flushSync, mount, tick, unmount } from "svelte";

const updateSettings = vi.fn();
const getSettings = vi.fn();
const readGitIdentity = vi.fn();
vi.mock("$lib/ipc/commands", () => ({
  commands: {
    updateSettings: (patch: unknown) => updateSettings(patch),
    getSettings: () => getSettings(),
    readGitIdentity: () => readGitIdentity(),
  },
  describeError: (e: unknown) => String(e),
}));

import type { GitIdentity } from "$lib/ipc/commands";
import { settingsStore } from "$features/settings/settings-store.svelte";
import GitAuthor from "./GitAuthor.svelte";

type Stored = { native_tools: { git_author: GitIdentity | null }; appearance: { theme: string } };
const ADA = { name: "Ada Lovelace", email: "ada@example.com" };
// What Rust has stored: the store's optimistic copy is replaced by it, or rolled back to it.
let stored: Stored;

async function settle() {
  for (let i = 0; i < 5; i++) await tick();
  flushSync();
}

// Mounted as Settings mounts it: `author` follows the store, saves go through it.
function mountAuthor() {
  const target = document.createElement("div");
  document.body.appendChild(target);
  const view = mount(GitAuthor, {
    target,
    props: {
      get author() {
        return (settingsStore.settings as unknown as Stored | null)?.native_tools.git_author ?? null;
      },
      onsave: (git_author: GitIdentity | null) => settingsStore.update({ native_tools: { git_author } }),
    },
  });
  flushSync();
  const field = (label: string) => target.querySelector<HTMLInputElement>(`input[aria-label="${label}"]`)!;
  const button = (label: string) => [...target.querySelectorAll("button")].find((b) => b.textContent?.trim() === label)!;
  return {
    target,
    view,
    name: () => field("Git author name"),
    email: () => field("Git author email"),
    type(label: "Git author name" | "Git author email", value: string) {
      const input = field(label);
      input.value = value;
      input.dispatchEvent(new Event("input", { bubbles: true }));
      flushSync();
    },
    button,
  };
}

describe("GitAuthor", () => {
  beforeEach(() => {
    document.body.innerHTML = "";
    stored = { native_tools: { git_author: ADA }, appearance: { theme: "system" } };
    settingsStore.settings = structuredClone(stored) as never;
    updateSettings.mockReset().mockImplementation(async (patch: { native_tools: object }) => {
      stored = { ...stored, native_tools: { ...stored.native_tools, ...patch.native_tools } };
      return structuredClone(stored);
    });
    getSettings.mockReset().mockImplementation(async () => structuredClone(stored));
    readGitIdentity.mockReset();
  });

  it("shows what's saved, and follows it while nothing is edited", async () => {
    const ui = mountAuthor();
    expect(ui.name().value).toBe(ADA.name);
    expect(ui.email().value).toBe(ADA.email);
    settingsStore.settings = { ...stored, native_tools: { git_author: { name: "Bob", email: "bob@example.com" } } } as never;
    await settle();
    expect(ui.name().value).toBe("Bob");
    expect(ui.email().value).toBe("bob@example.com");
    unmount(ui.view);
  });

  it("keeps an unsaved edit when an unrelated setting changes", async () => {
    const ui = mountAuthor();
    ui.type("Git author name", "Ada King");
    // Another control saves: the store gets a new settings object with the same author.
    await settingsStore.update({ appearance: { theme: "dark" } } as never);
    await settle();
    expect(ui.name().value).toBe("Ada King");
    expect(ui.button("Save").disabled).toBe(false);
    unmount(ui.view);
  });

  it("keeps the draft when a save fails, so it can be corrected", async () => {
    // Rust refuses it (the browser's own email check passes).
    updateSettings.mockRejectedValueOnce("the name can't contain < or >");
    const ui = mountAuthor();
    ui.type("Git author name", "Ada <the first>");
    ui.type("Git author email", "ada@example.org");
    ui.button("Save").click();
    await settle();
    expect(updateSettings).toHaveBeenCalledTimes(1);
    expect(ui.target.querySelector('[role="alert"]')?.textContent).toBe("the name can't contain < or >");
    expect(ui.name().value).toBe("Ada <the first>");
    expect(ui.email().value).toBe("ada@example.org");
    // Corrected and saved: the fields show what was stored.
    ui.type("Git author name", " Ada King ");
    ui.button("Save").click();
    await settle();
    expect(stored.native_tools.git_author).toEqual({ name: "Ada King", email: "ada@example.org" });
    expect(ui.name().value).toBe("Ada King");
    expect(ui.button("Save").disabled).toBe(true);
    unmount(ui.view);
  });

  it("fills both fields from git settings, leaving a missing one empty", async () => {
    readGitIdentity.mockResolvedValue({ name: "Bob", email: null });
    const ui = mountAuthor();
    ui.button("Use my git settings").click();
    await settle();
    expect(ui.name().value).toBe("Bob");
    // Not Ada's email beside Bob's name.
    expect(ui.email().value).toBe("");
    expect(ui.button("Save").disabled).toBe(true);
    expect(ui.target.textContent).toContain("Your git settings have no email; enter it here.");
    unmount(ui.view);
  });

  it("turning it off saves the app as the author and closes the form", async () => {
    const ui = mountAuthor();
    ui.type("Git author name", "Draft");
    ui.target.querySelector<HTMLInputElement>('input[type="checkbox"], [role="switch"]')!.click();
    await settle();
    expect(stored.native_tools.git_author).toBeNull();
    expect(ui.target.querySelector("form")).toBeNull();
    // Turned on again: empty fields, not the old name or the dropped draft.
    ui.target.querySelector<HTMLInputElement>('input[type="checkbox"], [role="switch"]')!.click();
    flushSync();
    expect(ui.name().value).toBe("");
    expect(ui.email().value).toBe("");
    unmount(ui.view);
  });
});
