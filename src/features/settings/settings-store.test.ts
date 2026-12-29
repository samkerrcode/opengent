import { describe, expect, it } from "vitest";
import { applyPatch } from "./settings-store.svelte";
import type { Settings } from "$lib/ipc/commands";

const NETWORK = { network: "ask" as const, allowed_domains: [] as string[], blocked_domains: [] as string[], git_author: null };

describe("applyPatch", () => {
  // A second field in each section shows the merge keeps fields it isn't given.
  const base = { general: { share_environment: true }, appearance: { theme: "system", font_size: 14 } } as unknown as Settings;

  it("replaces only the named fields and leaves the input untouched", () => {
    const next = applyPatch(base, { appearance: { theme: "dark" } }) as unknown as Record<string, Record<string, unknown>>;
    expect(next.appearance).toEqual({ theme: "dark", font_size: 14 });
    expect(next.general).toBe((base as unknown as Record<string, object>).general);
    expect((base as unknown as Record<string, Record<string, unknown>>).appearance!.theme).toBe("system");
  });

  it("sets the theme the Appearance pane sends", () => {
    const settings: Settings = {
      general: { share_environment: true, max_tool_steps: 25, scheduled_run_minutes: 120 },
      appearance: { theme: "system" },
      native_tools: { enabled: false, default_policy: "always_allow", tool_policies: {}, allow_unsandboxed_commands: false, allow_name_lookups: false, ...NETWORK },
      artifacts: { enabled: true, default_policy: "always_allow", tool_policies: {}, warn_before_canvas_export: true },
    };
    expect(applyPatch(settings, { appearance: { theme: "light" } }).appearance.theme).toBe("light");
    expect(settings.appearance.theme).toBe("system");
  });

  it("turns native tools on without touching their default", () => {
    const settings: Settings = {
      general: { share_environment: true, max_tool_steps: 25, scheduled_run_minutes: 120 },
      appearance: { theme: "system" },
      native_tools: { enabled: false, default_policy: "ask", tool_policies: { write_file: "block" }, allow_unsandboxed_commands: false, allow_name_lookups: false, ...NETWORK },
      artifacts: { enabled: true, default_policy: "always_allow", tool_policies: {}, warn_before_canvas_export: true },
    };
    expect(applyPatch(settings, { native_tools: { enabled: true } }).native_tools).toEqual({
      enabled: true,
      default_policy: "ask",
      tool_policies: { write_file: "block" },
      allow_unsandboxed_commands: false,
      allow_name_lookups: false,
      ...NETWORK,
    });
  });
});
