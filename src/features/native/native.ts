// Built-in native tools as the UI sees them. Rust (`agent-core/src/native`) owns them and
// enforces every permission; these helpers only adapt them to the MCP-shaped permission UI.
import type {
  CommandNetwork,
  CommandPython,
  NativeToolsSettings,
  NativeToolsStatus,
  ScopedServerView,
  ToolCallInfo,
  ToolInfo,
  ToolPolicy,
} from "$lib/ipc/commands";
import { product } from "$lib/generated/product";

/** Reserved server id of the built-in tools in chat overrides and agent access. */
export const NATIVE_SERVER_ID = "builtin:native";

/** The built-in tool that runs shell commands. */
export const RUN_COMMAND = "run_command";

/** The built-in tool that searches files; until set, it follows `read_file` and `list_files`. */
export const SEARCH_FILES = "search_files";

const NO_FALLBACK: readonly string[] = [];

/** The tools whose permissions `name` takes, the stricter of them, where it has none of its
 * own. Mirrors `native::policy_fallback`; both are pinned by `policy-fallback.json`. */
export function policyFallback(serverId: string, name: string): readonly string[] {
  return serverId === NATIVE_SERVER_ID && name === SEARCH_FILES ? ["read_file", "list_files"] : NO_FALLBACK;
}

const RANK: Record<ToolPolicy, number> = { always_allow: 0, ask: 1, block: 2 };

/** The one that lets less through: Block over Ask over Allow. Mirrors `ToolPolicy::stricter`. */
export function stricter(a: ToolPolicy, b: ToolPolicy): ToolPolicy {
  return RANK[b] > RANK[a] ? b : a;
}

/** A native tool's policy in Settings: its own entry, else (`search_files`) the stricter of
 * the policies of the tools it follows, else the default — except `run_command`, which asks
 * unless set. Mirrors `NativeToolsSettings::policy`. */
export function globalPolicy(native: Pick<NativeToolsSettings, "default_policy" | "tool_policies">, name: string): ToolPolicy {
  const own = native.tool_policies[name];
  if (own) return own;
  if (name === RUN_COMMAND) return "ask";
  const from = policyFallback(NATIVE_SERVER_ID, name);
  if (from.length === 0) return native.default_policy;
  return from.map((t) => native.tool_policies[t] ?? native.default_policy).reduce(stricter);
}

/** `run_command` can't be offered: no sandbox confines commands and the user hasn't allowed
 * running them without one, or this computer's sandbox failed its check. */
export function commandsUnavailable(name: string, status: Pick<NativeToolsStatus, "commands_allowed">): boolean {
  return name === RUN_COMMAND && !status.commands_allowed;
}

/** Commands run without a sandbox on this computer (it has none). Not where its sandbox
 * failed its check: commands don't run at all there. */
export function commandsUnsandboxed(status: Pick<NativeToolsStatus, "sandbox"> | null): boolean {
  return status !== null && !status.sandbox.enforced && !status.sandbox.failed;
}

/** Why `run_command` isn't available, for its "not available" hint. */
export function commandsUnavailableHint(status: Pick<NativeToolsStatus, "sandbox">, where: string): string {
  return status.sandbox.failed
    ? "This computer's sandbox couldn't be checked; commands are off until a check passes"
    : `Needs a sandbox, or Run commands without a sandbox turned on ${where}`;
}

/** A `run_command` call that runs, or ran, without a sandbox: its card carries the badge. */
export function unsandboxedCall(
  call: Pick<ToolCallInfo, "name" | "tool" | "server">,
  status: Pick<NativeToolsStatus, "name" | "sandbox"> | null,
): boolean {
  return isBuiltinCall(call, status) && call.tool === RUN_COMMAND && commandsUnsandboxed(status);
}

/** What commands may reach on the network here: `unsandboxed` (no sandbox: nothing holds
 * them to a proxy, so no rule applies), `unavailable` (the sandbox can't hold them to one,
 * or it failed its check: no network), `lookups` (it can't also stop them looking up domain
 * names, and the user hasn't allowed that: no network), `off` (in Settings), `pending`
 * (whether the sandbox can hold them to a proxy hasn't been checked yet: no command has
 * network before that passes), else the mode from Settings. `null` until the status and
 * settings are known. Mirrors `NativeTools::commands_network`. */
export type NetworkState = "unsandboxed" | "unavailable" | "lookups" | "pending" | CommandNetwork;

export function networkState(
  status: Pick<NativeToolsStatus, "sandbox"> | null,
  native: Pick<NativeToolsSettings, "network" | "allow_name_lookups"> | undefined,
): NetworkState | null {
  if (!status || !native) return null;
  if (!status.sandbox.enforced) return status.sandbox.failed ? "unavailable" : "unsandboxed";
  if (!status.sandbox.network && !status.sandbox.network_pending) return "unavailable";
  if (status.sandbox.network_resolves_names && !native.allow_name_lookups) return "lookups";
  if (native.network !== "off" && status.sandbox.network_pending) return "pending";
  return native.network;
}

/** The Python 3.N suggested to someone who needs one. Mirrors `command::SUGGESTED_PYTHON`. */
const SUGGESTED_PYTHON = 14;

/** Settings' Python row: the Python sandboxed commands get, and what to do when it's older
 * than the user's Microsoft Store one (which can't run in the sandbox) or there's none. */
export function pythonRow(python: CommandPython): { state: string; ok: boolean; description: string } {
  const { found, minor, on_path, store_minor: store } = python;
  const state = !found ? "None found" : minor === null ? "Found" : `3.${minor}`;
  const ok = found && store === null;
  if (ok) return { state, ok, description: "The Python commands get as python." };
  const why =
    store === null
      ? "Commands can use a Python from python.org, installed for you or for everyone."
      : `Your Python 3.${store} is from the Microsoft Store, which can't run in the sandbox, so commands ${found ? "use this older one" : "have none"}.`;
  const install = `To give them ${found ? "a newer one" : "one"}, install it from python.org, for example with: winget install --id Python.Python.3.${store ?? SUGGESTED_PYTHON} --scope user.`;
  const then = on_path ? ` The older one comes first on your PATH: also uninstall it or put the new one ahead of it, then restart ${product.displayName}.` : "";
  return { state, ok, description: `${why} ${install}${then}` };
}

/** A host as a question names it: the port only when it isn't HTTP's or HTTPS's (an IPv6
 * address already comes in brackets). */
export function hostLabel(host: string, port: number): string {
  return port === 80 || port === 443 ? host : `${host}:${port}`;
}

/** What the permission helpers need from a tool server (an MCP server view or the built-ins). */
export type ToolSource = { id: string; tools: ToolInfo[] };

export function nativeSource(status: Pick<NativeToolsStatus, "server_id" | "tools">): ToolSource {
  return { id: status.server_id, tools: status.tools };
}

/** A built-in group's view among a scope's server views (the native tools by default). */
export function nativeView(views: ScopedServerView[] | undefined, serverId: string = NATIVE_SERVER_ID): ScopedServerView | undefined {
  return views?.find((v) => v.server_id === serverId);
}

/** Settings → Native tools per-tool policies with one tool set, or reset to the default (`null`). */
export function withToolPolicy(
  policies: Partial<Record<string, ToolPolicy>>,
  name: string,
  policy: ToolPolicy | null,
): Record<string, ToolPolicy> {
  const next = { ...policies } as Record<string, ToolPolicy>;
  if (policy === null) delete next[name];
  else next[name] = policy;
  return next;
}

/** Built-in tools a scope's runs are offered: none when off in Settings or in the scope. */
export function activeBuiltins(view: ScopedServerView | undefined): number {
  if (!view?.in_scope) return 0;
  return view.tools.filter((t) => t.in_scope && !t.ceiling && t.policy !== "block").length;
}

/** Built-ins are exposed under their own name (no `server__` prefix) and labeled with
 * the built-in display name. */
export function isBuiltinCall(call: Pick<ToolCallInfo, "name" | "tool" | "server">, status: Pick<NativeToolsStatus, "name"> | null): boolean {
  return status !== null && call.server === status.name && call.name === call.tool;
}

/** A path as the user knows it: Windows canonical paths come back verbatim (`\\?\C:\…`,
 * `\\?\UNC\server\share\…`); drop that prefix for display only. */
export function displayPath(path: string): string {
  if (path.startsWith("\\\\?\\UNC\\")) return "\\\\" + path.slice(8);
  if (path.startsWith("\\\\?\\")) return path.slice(4);
  return path;
}

/** Tools whose completed calls show where the file they wrote is. */
const LOCATED_TOOLS = new Set(["write_file", "edit_file"]);

/** The relative `path` of a completed, successful `write_file` / `edit_file` call, else null. */
export function writtenPath(
  call: Pick<ToolCallInfo, "name" | "tool" | "server" | "arguments">,
  status: Pick<NativeToolsStatus, "name"> | null,
  done: boolean,
): string | null {
  if (!done || !isBuiltinCall(call, status) || !LOCATED_TOOLS.has(call.tool)) return null;
  const path = (call.arguments as { path?: unknown } | null)?.path;
  return typeof path === "string" && path.trim() ? path : null;
}

/** A `localhost:<ports>` entry (Rust stores every spelling of this computer this way). */
export function isLocalEntry(entry: string): boolean {
  return entry.startsWith("localhost:");
}

/** What the user typed for a service on this computer, as an entry: `5432` or `3000-3005`
 * becomes `localhost:5432`; anything naming the host already is left for Rust to check. */
export function localEntry(input: string): string {
  const v = input.trim();
  return /^[\d\s,-]+$/.test(v) ? `localhost:${v.replace(/\s+/g, "")}` : v;
}
