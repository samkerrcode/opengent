// Pure reducer applying ordered RunEvents to an assistant turn. Kept free of Svelte so it is
// unit-testable and reusable by any view.
import type { RunEvent } from "$lib/generated/bindings/RunEvent";
import type { RunPhase } from "$lib/generated/bindings/RunPhase";
import type { StopReason } from "$lib/generated/bindings/StopReason";
import type { ToolCallInfo } from "$lib/generated/bindings/ToolCallInfo";
import type { ToolCallStatus } from "$lib/generated/bindings/ToolCallStatus";
import type { Usage } from "$lib/generated/bindings/Usage";

export const RUN_EVENT_SCHEMA = 2;

/** A question the running call put to the user: may its command reach `host` on `port`? */
export interface NetworkAsk {
  id: string;
  host: string;
  port: number;
}

export interface ToolSegment {
  kind: "tool";
  call: ToolCallInfo;
  status: ToolCallStatus;
  /** MCP-style result parts; null until the call finishes. */
  content: unknown;
  isError: boolean;
  /** Questions open while the call runs, oldest first. */
  asks: NetworkAsk[];
}
export type TurnSegment = { kind: "text"; text: string } | { kind: "thinking"; text: string } | ToolSegment;

/** A tool call the model is still writing, by the names its card will have. */
export type WritingCall = Pick<ToolCallInfo, "name" | "server" | "tool">;

export interface AssistantTurn {
  runId: string | null;
  phase: RunPhase;
  /** Ordered stream: text/thinking/tool segments as they were produced. */
  segments: TurnSegment[];
  /** The tool call whose arguments are streaming now. Only a status: calls arrive as segments
      once the model has finished its step, and nothing of it is stored. */
  writing: WritingCall | null;
  usage: Usage | null;
  stopReason: StopReason | null;
  error: string | null;
  notices: string[];
  /** Set when an agent's fallback model took over; the model that actually answered. */
  switchedModel: string | null;
  lastSeq: number;
  /** Set when a sequence gap was observed; the UI should request a snapshot (Phase 1+). */
  desynced: boolean;
}

export function emptyTurn(): AssistantTurn {
  return { runId: null, phase: "queued", segments: [], writing: null, usage: null, stopReason: null, error: null, notices: [], switchedModel: null, lastSeq: -1, desynced: false };
}

export function isTerminal(phase: RunPhase): boolean {
  return phase === "completed" || phase === "cancelled" || phase === "failed";
}

/** All assistant text across segments (for copy/export). */
export function turnText(turn: Pick<AssistantTurn, "segments">): string {
  return turn.segments.filter((s) => s.kind === "text").map((s) => s.text).join("\n\n");
}

// Copy-on-write updates: unchanged segments keep their object identity so Svelte doesn't
// re-render (or re-run markdown-it + DOMPurify on) them for every streamed delta.
function pushText(turn: AssistantTurn, kind: "text" | "thinking", delta: string) {
  const segs = turn.segments;
  const last = segs[segs.length - 1];
  if (last && last.kind === kind) {
    turn.segments = [...segs.slice(0, -1), { ...last, text: last.text + delta }];
  } else {
    turn.segments = [...segs, { kind, text: delta }];
  }
}

/** The newest call with this id, and where it is. An id is unique only within one step: some
 * servers number each response's calls from zero. A step's calls finish before the next step's
 * begin, so whatever names an id means the newest call that has it (as in Rust's recorder). */
export function findCall(segments: TurnSegment[], callId: string): { idx: number; seg: ToolSegment } | null {
  for (let idx = segments.length - 1; idx >= 0; idx--) {
    const seg = segments[idx];
    if (seg?.kind === "tool" && seg.call.id === callId) return { idx, seg };
  }
  return null;
}

function patchToolSegment(turn: AssistantTurn, callId: string, patch: Partial<ToolSegment>) {
  const found = findCall(turn.segments, callId);
  if (!found) return;
  const { idx, seg } = found;
  turn.segments = [...turn.segments.slice(0, idx), { ...seg, ...patch }, ...turn.segments.slice(idx + 1)];
}

function askList(turn: AssistantTurn, callId: string): NetworkAsk[] {
  return findCall(turn.segments, callId)?.seg.asks ?? [];
}

export function applyRunEvent(turn: AssistantTurn, event: RunEvent): AssistantTurn {
  if (event.schema !== RUN_EVENT_SCHEMA) {
    return { ...turn, phase: "failed", error: `unsupported event schema ${event.schema}` };
  }
  if (turn.runId !== null && turn.runId !== event.run_id) return turn;
  const next: AssistantTurn = { ...turn, runId: event.run_id, lastSeq: event.seq };
  if (event.seq !== turn.lastSeq + 1) next.desynced = true;

  const p = event.payload;
  switch (p.type) {
    case "phase":
      next.phase = p.phase;
      next.writing = null;
      break;
    case "text_delta":
    case "thinking_delta":
      pushText(next, p.type === "text_delta" ? "text" : "thinking", p.text);
      // The model moved on. Some servers stream stray whitespace beside a call.
      if (p.text.trim()) next.writing = null;
      break;
    case "usage":
      next.usage = p.usage;
      break;
    case "notice":
      next.notices = [...turn.notices, p.message];
      break;
    case "model_switched":
      next.switchedModel = p.model;
      next.notices = [...turn.notices, `The default model failed (${p.reason}). Continued with the fallback model ${p.model}.`];
      break;
    case "tool_call_started":
      next.writing = { name: p.name, server: p.server, tool: p.tool };
      break;
    case "tool_call":
      next.writing = null;
      next.segments = [...turn.segments, { kind: "tool", call: p.call, status: "running", content: null, isError: false, asks: [] }];
      break;
    case "tool_status":
      patchToolSegment(next, p.call_id, { status: p.status });
      break;
    case "tool_result":
      // Rust closes every question before the result; cleared here all the same.
      patchToolSegment(next, p.call_id, { status: p.status, content: p.content, isError: p.is_error, asks: [] });
      break;
    case "network_ask": {
      const ask = { id: p.id, host: p.host, port: p.port };
      patchToolSegment(next, p.call_id, { asks: [...askList(next, p.call_id), ask] });
      break;
    }
    case "ask_closed":
      patchToolSegment(next, p.call_id, { asks: askList(next, p.call_id).filter((a) => a.id !== p.id) });
      break;
    case "completed":
      next.phase = "completed";
      next.writing = null;
      next.stopReason = p.stop_reason;
      break;
    case "cancelled":
      next.phase = "cancelled";
      next.writing = null;
      break;
    case "failed":
      next.phase = "failed";
      next.writing = null;
      next.error = p.message;
      break;
  }
  return next;
}
