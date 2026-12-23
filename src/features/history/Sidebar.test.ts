// @vitest-environment jsdom
import { afterEach, describe, expect, it, vi } from "vitest";
import { flushSync, mount, unmount } from "svelte";

vi.mock("$lib/ipc/commands", () => ({ commands: {}, describeError: (e: unknown) => String(e) }));

import type { AppInfo } from "$lib/ipc/commands";
import Sidebar from "./Sidebar.svelte";

let view: Record<string, unknown> | null = null;

function status(label: string, released: boolean): HTMLElement {
  const appInfo: AppInfo = {
    product: {
      display_name: "App",
      slug: "app",
      data_dir_name: ".app",
      identifier: "dev.app",
      version: "0.5.0",
      label,
      released,
      description: "",
      git_email: "app@noreply.invalid",
    },
    data_root: "/d",
    secret_backend: "Windows Credential Manager",
    platform: "windows",
    debug_build: false,
  };
  view = mount(Sidebar, { target: document.body, props: { appInfo } });
  flushSync();
  return document.querySelector<HTMLElement>(".status")!;
}

const text = (el: Element) => el.textContent!.replace(/\s+/g, " ").trim();

afterEach(async () => {
  if (view) await unmount(view);
  view = null;
});

describe("sidebar version line", () => {
  it("keeps a release or candidate on one line, unmarked", () => {
    const el = status("0.5.0-rc.1", true);
    expect(text(el)).toBe("v0.5.0-rc.1 · Windows Credential Manager");
    expect(el.children).toHaveLength(0);
  });

  it("puts an unreleased build's version and marker above the credential store", () => {
    const el = status("0.5.0+dev", false);
    expect([...el.children].map(text)).toEqual(["v0.5.0+dev Unreleased", "Windows Credential Manager"]);
    expect(el.querySelector<HTMLElement>(".unreleased")!.title).toContain("0.5.0+dev");
  });
});
