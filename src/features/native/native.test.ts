import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import type { CommandNetwork, NativeToolsStatus, ScopedServerView, ScopedToolView } from "$lib/ipc/commands";
import {
  activeBuiltins,
  commandsUnavailable,
  commandsUnavailableHint,
  displayPath,
  globalPolicy,
  hostLabel,
  isLocalEntry,
  localEntry,
  isBuiltinCall,
  nativeSource,
  nativeView,
  NATIVE_SERVER_ID,
  networkState,
  pythonRow,
  policyFallback,
  stricter,
  unsandboxedCall,
  withToolPolicy,
  writtenPath,
} from "./native";
import { snapshotAccess } from "$features/mcp/permissions";

const status: NativeToolsStatus = {
  enabled: true,
  server_id: NATIVE_SERVER_ID,
  name: "Native tools",
  workspaces_dir: "/tmp/w",
  max_folders: 16,
  sandbox: { backend: "none", enforced: false, failed: false, reason: "this build has no macOS sandbox backend yet", network: false, network_pending: false, network_resolves_names: false, python: null },
  commands_allowed: false,
  tools: [
    { name: "read_file", exposed: "read_file", title: "Read file", description: null, policy: "always_allow", access: "read_only", changed: false },
    { name: "write_file", exposed: "write_file", title: "Write file", description: null, policy: "always_allow", access: "modify", changed: false },
  ],
};

const tool = (name: string, over: Partial<ScopedToolView> = {}): ScopedToolView => ({
  name,
  in_scope: true,
  policy: "always_allow",
  overridden: false,
  ceiling: false,
  changed: false,
  ...over,
});

const view = (over: Partial<ScopedServerView> = {}): ScopedServerView => ({
  server_id: NATIVE_SERVER_ID,
  in_scope: true,
  default_policy: null,
  tools: [tool("read_file"), tool("write_file", { policy: "block" })],
  ...over,
});

describe("native tools", () => {
  it("counts only offered built-ins", () => {
    expect(activeBuiltins(view())).toBe(1);
    expect(activeBuiltins(view({ in_scope: false }))).toBe(0);
    expect(activeBuiltins(view({ tools: [tool("read_file", { ceiling: true })] }))).toBe(0);
    expect(activeBuiltins(undefined)).toBe(0);
  });

  it("finds the built-in view among MCP ones", () => {
    expect(nativeView([{ ...view(), server_id: "fs" }, view()])?.server_id).toBe(NATIVE_SERVER_ID);
    expect(nativeView(undefined)).toBeUndefined();
  });

  it("recognizes built-in calls by unprefixed name and label", () => {
    expect(isBuiltinCall({ name: "read_file", tool: "read_file", server: "Native tools" }, status)).toBe(true);
    expect(isBuiltinCall({ name: "fs__read_file", tool: "read_file", server: "Native tools" }, status)).toBe(false);
    expect(isBuiltinCall({ name: "read_file", tool: "read_file", server: "Native tools" }, null)).toBe(false);
  });

  it("starts agents with write tools at Ask", () => {
    const access = snapshotAccess(nativeSource(status));
    expect(access.server_id).toBe(NATIVE_SERVER_ID);
    expect(access.policies).toEqual({ read_file: "always_allow", write_file: "ask" });
  });

  it("keeps a tool disabled in Settings off for a new agent", () => {
    const blocked = { ...status, tools: status.tools.map((t) => (t.name === "write_file" ? { ...t, policy: "block" as const } : t)) };
    expect(snapshotAccess(nativeSource(blocked)).policies.write_file).toBe("block");
  });

  it("sets and resets per-tool policies without touching the input", () => {
    const base = { read_file: "ask" as const };
    expect(withToolPolicy(base, "write_file", "block")).toEqual({ read_file: "ask", write_file: "block" });
    expect(withToolPolicy(base, "read_file", null)).toEqual({});
    expect(base).toEqual({ read_file: "ask" });
  });
});

describe("run_command", () => {
  it("asks unless set, whatever the default", () => {
    expect(globalPolicy({ default_policy: "always_allow", tool_policies: {} }, "run_command")).toBe("ask");
    expect(globalPolicy({ default_policy: "always_allow", tool_policies: { run_command: "always_allow" } }, "run_command")).toBe("always_allow");
    expect(globalPolicy({ default_policy: "always_allow", tool_policies: {} }, "read_file")).toBe("always_allow");
    expect(globalPolicy({ default_policy: "ask", tool_policies: { read_file: "block" } }, "read_file")).toBe("block");
  });
});

describe("search_files", () => {
  it("takes the stricter of read_file and list_files until it has its own", () => {
    expect(globalPolicy({ default_policy: "always_allow", tool_policies: {} }, "search_files")).toBe("always_allow");
    expect(globalPolicy({ default_policy: "always_allow", tool_policies: { read_file: "ask" } }, "search_files")).toBe("ask");
    expect(globalPolicy({ default_policy: "always_allow", tool_policies: { list_files: "ask" } }, "search_files")).toBe("ask");
    expect(globalPolicy({ default_policy: "always_allow", tool_policies: { read_file: "block" } }, "search_files")).toBe("block");
    expect(globalPolicy({ default_policy: "ask", tool_policies: { read_file: "always_allow" } }, "search_files")).toBe("ask");
    expect(globalPolicy({ default_policy: "ask", tool_policies: { read_file: "always_allow", list_files: "always_allow" } }, "search_files")).toBe(
      "always_allow",
    );
    expect(globalPolicy({ default_policy: "ask", tool_policies: { read_file: "block", search_files: "always_allow" } }, "search_files")).toBe(
      "always_allow",
    );
    expect(globalPolicy({ default_policy: "ask", tool_policies: { read_file: "always_allow" } }, "list_files")).toBe("ask");
    expect(policyFallback("fs", "search_files")).toEqual([]);
    expect(policyFallback(NATIVE_SERVER_ID, "list_files")).toEqual([]);
  });

  it("matches the fallbacks Rust pins in policy-fallback.json", () => {
    const pinned = JSON.parse(readFileSync(new URL("./policy-fallback.json", import.meta.url), "utf8")) as Record<string, string[]>;
    for (const [tool, from] of Object.entries(pinned)) expect(policyFallback(NATIVE_SERVER_ID, tool)).toEqual(from);
    for (const tool of ["read_file", "list_files", "preview_data", "write_file", "edit_file", "run_command"]) {
      expect(pinned[tool]).toBeUndefined();
      expect(policyFallback(NATIVE_SERVER_ID, tool)).toEqual([]);
    }
  });

  it("orders policies by what they let through", () => {
    expect(stricter("always_allow", "ask")).toBe("ask");
    expect(stricter("block", "ask")).toBe("block");
    expect(stricter("ask", "always_allow")).toBe("ask");
  });

  it("is unavailable until commands are allowed", () => {
    expect(commandsUnavailable("run_command", status)).toBe(true);
    expect(commandsUnavailable("read_file", status)).toBe(false);
    expect(commandsUnavailable("run_command", { commands_allowed: true })).toBe(false);
  });

  it("says why commands are unavailable", () => {
    expect(commandsUnavailableHint(status, "above")).toBe("Needs a sandbox, or Run commands without a sandbox turned on above");
    expect(commandsUnavailableHint({ sandbox: { ...status.sandbox, failed: true } }, "above")).toMatch(/couldn't be checked/);
  });

  it("badges command calls only while no sandbox enforces them", () => {
    const call = { name: "run_command", tool: "run_command", server: "Native tools" };
    expect(unsandboxedCall(call, status)).toBe(true);
    expect(unsandboxedCall(call, { ...status, sandbox: { backend: "seatbelt", enforced: true, failed: false, reason: null, network: true, network_pending: false, network_resolves_names: false, python: null } })).toBe(false);
    // A sandbox that failed its check runs no commands at all: nothing runs unsandboxed.
    const failed = { ...status, sandbox: { ...status.sandbox, backend: "mxc", failed: true, reason: "a test command timed out" } };
    expect(unsandboxedCall(call, failed)).toBe(false);
    expect(unsandboxedCall({ ...call, tool: "read_file", name: "read_file" }, status)).toBe(false);
    expect(unsandboxedCall({ name: "sh__run_command", tool: "run_command", server: "sh" }, status)).toBe(false);
    expect(unsandboxedCall(call, null)).toBe(false);
  });
});

describe("displayPath", () => {
  it("drops the Windows verbatim prefix", () => {
    expect(displayPath("\\\\?\\C:\\Users\\me\\Docs")).toBe("C:\\Users\\me\\Docs");
    expect(displayPath("\\\\?\\UNC\\server\\share\\x")).toBe("\\\\server\\share\\x");
  });
  it("leaves other paths alone", () => {
    expect(displayPath("/Users/me/Docs")).toBe("/Users/me/Docs");
    expect(displayPath("C:\\Users\\me")).toBe("C:\\Users\\me");
    expect(displayPath("\\\\server\\share")).toBe("\\\\server\\share");
  });
});

describe("writtenPath", () => {
  const call = (tool: string, args: unknown, server = "Native tools") => ({ name: tool, tool, server, arguments: args });
  it("returns the path of a completed native write or edit", () => {
    expect(writtenPath(call("write_file", { path: "a.py" }), status, true)).toBe("a.py");
    expect(writtenPath(call("edit_file", { path: "@proj/x.rs" }), status, true)).toBe("@proj/x.rs");
  });
  it("ignores unfinished calls, other tools, MCP look-alikes and bad arguments", () => {
    expect(writtenPath(call("write_file", { path: "a.py" }), status, false)).toBeNull();
    expect(writtenPath(call("read_file", { path: "a.py" }), status, true)).toBeNull();
    expect(writtenPath({ name: "fs__write_file", tool: "write_file", server: "fs", arguments: { path: "a" } }, status, true)).toBeNull();
    expect(writtenPath(call("write_file", { path: 3 }), status, true)).toBeNull();
    expect(writtenPath(call("write_file", null), status, true)).toBeNull();
    expect(writtenPath(call("write_file", { path: "a.py" }), null, true)).toBeNull();
  });
});

describe("network", () => {
  const sandbox = (enforced: boolean, network: boolean, network_resolves_names = false, failed = false, network_pending = false) => ({
    sandbox: { backend: "test", enforced, failed, reason: null, network, network_pending, network_resolves_names, python: null },
  });
  const settings = (network: CommandNetwork, allow_name_lookups = false) => ({ network, allow_name_lookups });

  it("follows Settings only where the sandbox can hold commands to a proxy", () => {
    expect(networkState(null, settings("ask"))).toBeNull();
    expect(networkState(sandbox(true, true), undefined)).toBeNull();
    expect(networkState(sandbox(false, false), settings("ask"))).toBe("unsandboxed");
    expect(networkState(sandbox(false, false, false, true), settings("ask"))).toBe("unavailable");
    expect(networkState(sandbox(true, false), settings("ask"))).toBe("unavailable");
    for (const mode of ["off", "allowed", "ask"] as const) expect(networkState(sandbox(true, true), settings(mode))).toBe(mode);
    // Where commands can also look up names, network waits for the user's opt-in.
    expect(networkState(sandbox(true, true, true), settings("ask"))).toBe("lookups");
    expect(networkState(sandbox(true, true, true), settings("ask", true))).toBe("ask");
  });

  it("is pending, never on, until the sandbox's network was checked", () => {
    const pending = (resolves: boolean) => sandbox(true, false, resolves, false, true);
    expect(networkState(pending(false), settings("ask"))).toBe("pending");
    expect(networkState(pending(false), settings("allowed"))).toBe("pending");
    // No network whatever the check would say.
    expect(networkState(pending(false), settings("off"))).toBe("off");
    expect(networkState(pending(true), settings("ask"))).toBe("lookups");
    expect(networkState(pending(true), settings("ask", true))).toBe("pending");
  });

  it("names a host with its port only when it isn't HTTP's or HTTPS's", () => {
    expect(hostLabel("example.com", 443)).toBe("example.com");
    expect(hostLabel("example.com", 80)).toBe("example.com");
    expect(hostLabel("example.com", 8080)).toBe("example.com:8080");
    expect(hostLabel("[2606:4700::1111]", 8443)).toBe("[2606:4700::1111]:8443");
  });

  it("turns typed ports into entries for this computer", () => {
    expect(localEntry("5432")).toBe("localhost:5432");
    expect(localEntry(" 3000 - 3005, 8080 ")).toBe("localhost:3000-3005,8080");
    expect(localEntry("127.0.0.1:5432")).toBe("127.0.0.1:5432");
    expect(isLocalEntry("localhost:5432")).toBe(true);
    expect(isLocalEntry("example.com:5432")).toBe(false);
  });
});

describe("the Python commands get", () => {
  const python = (minor: number | null, store_minor: number | null, on_path = false) => ({ found: true, minor, on_path, store_minor });

  it("is only named when it isn't older than the Store's", () => {
    const row = pythonRow(python(12, null));
    expect(row).toMatchObject({ state: "3.12", ok: true });
    expect(row.description).not.toContain("winget");
    expect(pythonRow(python(null, null, true))).toMatchObject({ state: "Found", ok: true });
  });

  it("comes with a warning when the user's Store Python is newer", () => {
    const row = pythonRow(python(9, 12));
    expect(row).toMatchObject({ state: "3.9", ok: false });
    expect(row.description).toContain("Your Python 3.12 is from the Microsoft Store");
    expect(row.description).toContain("Python.Python.3.12 --scope user");
    expect(row.description).not.toContain("PATH");
    expect(pythonRow(python(9, 12, true)).description).toContain("first on your PATH");
  });

  it("can be missing, with or without a Store one", () => {
    const none = { found: false, minor: null, on_path: false };
    const row = pythonRow({ ...none, store_minor: null });
    expect(row).toMatchObject({ state: "None found", ok: false });
    expect(row.description).not.toContain("Store");
    expect(row.description).toContain("Python.Python.3.14");
    expect(pythonRow({ ...none, store_minor: 12 }).description).toContain("commands have none");
  });
});
