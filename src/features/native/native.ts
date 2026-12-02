// Built-in native tools as the UI sees them. Rust (`agent-core/src/native`) owns them and
// enforces every permission; these helpers only adapt them to the MCP-shaped permission UI.
import type { NativeToolsStatus, ScopedServerView, ToolCallInfo, ToolInfo, ToolPolicy } from "$lib/ipc/commands";

/** Reserved server id of the built-in tools in chat overrides and agent access. */
export const NATIVE_SERVER_ID = "builtin:native";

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
