// Agent tool permissions, edited in the agent editor and an agent chat's ⚒ Tools menu.
// Rust resolves and enforces them (`mcp/permissions.rs`); these helpers only build the
// `AgentServerAccess` the UI saves.
import type { AgentServerAccess, ToolInfo, ToolPolicy } from "$lib/ipc/commands";
import { policyFallback, stricter, type ToolSource } from "$features/native/native";

/** What an agent starts with for a tool, copied from the connection. Allow carries over
 * only for read-only tools: agents can run unattended, so tools that may change things
 * must be allowed for the agent explicitly. */
export function snapshotPolicy(t: ToolInfo): ToolPolicy {
  if (t.policy === "always_allow") return t.access === "read_only" ? "always_allow" : "ask";
  return t.policy;
}

/** The agent's access for a server, copied from the connection's current permissions.
 * New tools default to Ask. `prev` with a legacy allow-list keeps unlisted tools off. */
export function snapshotAccess(s: ToolSource, prev?: AgentServerAccess | null): AgentServerAccess {
  const allow = prev?.tools ?? null;
  const policies: Record<string, ToolPolicy> = {};
  for (const t of s.tools) policies[t.name] = allow && !allow.includes(t.name) ? "block" : snapshotPolicy(t);
  return { server_id: s.id, tools: null, default_policy: allow ? "block" : "ask", policies };
}

/** Legacy access (no own permissions yet) converted to agent-owned permissions. */
export function ownAccess(a: AgentServerAccess, s: ToolSource | undefined): AgentServerAccess {
  return a.default_policy === null && s ? snapshotAccess(s, a) : a;
}

/** The agent's permission for a tool: its own entry; else, unless *New tools* is Off, the
 * stricter of its permissions for the tools it follows (`search_files` → `read_file` and
 * `list_files`, each its entry or *New tools*); else *New tools*. Mirrors
 * `ScopePolicies::policy_for`. */
export function toolPolicy(a: AgentServerAccess, name: string): ToolPolicy {
  if (a.tools && !a.tools.includes(name)) return "block";
  const own = a.policies[name];
  if (own) return own;
  const fallback = a.default_policy ?? "ask";
  const from = policyFallback(a.server_id, name);
  if (from.length === 0 || a.default_policy === "block" || a.default_policy === null) return fallback;
  return from.map((t) => a.policies[t] ?? fallback).reduce(stricter);
}

export function toolOn(a: AgentServerAccess, name: string): boolean {
  return toolPolicy(a, name) !== "block";
}

export function withTool(a: AgentServerAccess, t: ToolInfo, policy: ToolPolicy | "on"): AgentServerAccess {
  const p = policy === "on" ? (snapshotPolicy(t) === "block" ? "ask" : snapshotPolicy(t)) : policy;
  return { ...a, policies: { ...a.policies, [t.name]: p } };
}

/** Tools the agent runs without asking, and how many of them aren't read-only. */
export function allowedSummary(a: AgentServerAccess, s: ToolSource): { allowed: number; risky: number } {
  let allowed = 0;
  let risky = 0;
  for (const t of s.tools) {
    if (t.policy === "block" || toolPolicy(a, t.name) !== "always_allow") continue;
    allowed++;
    if (t.access !== "read_only") risky++;
  }
  return { allowed, risky };
}
