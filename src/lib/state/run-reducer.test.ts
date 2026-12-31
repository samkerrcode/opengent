import { describe, expect, it } from "vitest";
import { applyRunEvent, emptyTurn, isTerminal, turnText } from "./run-reducer";
import type { RunEvent } from "$lib/generated/bindings/RunEvent";

const base = { schema: 2, chat_id: "c", run_id: "r" };
const ev = (seq: number, payload: RunEvent["payload"]): RunEvent => ({ ...base, seq, payload });

describe("applyRunEvent", () => {
  it("accumulates text and tracks phases", () => {
    let t = emptyTurn();
    t = applyRunEvent(t, ev(0, { type: "phase", phase: "generating" }));
    t = applyRunEvent(t, ev(1, { type: "text_delta", text: "Hel" }));
    t = applyRunEvent(t, ev(2, { type: "text_delta", text: "lo" }));
    t = applyRunEvent(t, ev(3, { type: "completed", stop_reason: "end_turn" }));
    expect(turnText(t)).toBe("Hello");
    expect(t.phase).toBe("completed");
    expect(t.desynced).toBe(false);
    expect(isTerminal(t.phase)).toBe(true);
  });

  it("records a fallback model switch as a notice", () => {
    let t = emptyTurn();
    t = applyRunEvent(t, ev(0, { type: "model_switched", provider_id: "p", model: "backup", reason: "offline" }));
    t = applyRunEvent(t, ev(1, { type: "text_delta", text: "ok" }));
    expect(t.switchedModel).toBe("backup");
    expect(t.notices[0]).toContain("backup");
    expect(t.notices[0]).toContain("offline");
  });

  it("keeps text around tool calls in separate segments", () => {
    let t = emptyTurn();
    t = applyRunEvent(t, ev(0, { type: "text_delta", text: "Checking." }));
    t = applyRunEvent(
      t,
      ev(1, {
        type: "tool_call",
        call: { id: "c1", name: "fs__list", server: "fs", tool: "list", arguments: {} },
      }),
    );
    t = applyRunEvent(t, ev(2, { type: "tool_status", call_id: "c1", status: "pending_approval" }));
    t = applyRunEvent(
      t,
      ev(3, {
        type: "tool_result",
        call_id: "c1",
        content: [{ type: "text", text: "a" }],
        is_error: false,
        status: "completed",
      }),
    );
    t = applyRunEvent(t, ev(4, { type: "text_delta", text: "Done." }));
    expect(t.segments.map((s) => s.kind)).toEqual(["text", "tool", "text"]);
    const tool = t.segments[1];
    expect(tool?.kind).toBe("tool");
    if (tool?.kind === "tool") expect(tool.status).toBe("completed");
    expect(turnText(t)).toBe("Checking.\n\nDone.");
  });

  it("tracks the questions a running call asks until they close", () => {
    let t = emptyTurn();
    const call = { id: "c1", name: "run_command", server: "Native tools", tool: "run_command", arguments: {} };
    t = applyRunEvent(t, ev(0, { type: "tool_call", call }));
    t = applyRunEvent(t, ev(1, { type: "network_ask", call_id: "c1", id: "a1", host: "example.com", port: 443 }));
    t = applyRunEvent(t, ev(2, { type: "network_ask", call_id: "c1", id: "a2", host: "cdn.example.com", port: 8443 }));
    // A question for a call this turn doesn't have changes nothing.
    t = applyRunEvent(t, ev(3, { type: "network_ask", call_id: "zz", id: "a3", host: "x.test", port: 80 }));
    const asks = () => (t.segments[0]?.kind === "tool" ? t.segments[0].asks : null);
    expect(asks()).toEqual([
      { id: "a1", host: "example.com", port: 443 },
      { id: "a2", host: "cdn.example.com", port: 8443 },
    ]);
    t = applyRunEvent(t, ev(4, { type: "ask_closed", call_id: "c1", id: "a1", decision: "allow_once" }));
    expect(asks()?.map((a) => a.id)).toEqual(["a2"]);
    t = applyRunEvent(t, ev(5, { type: "tool_result", call_id: "c1", content: [], is_error: false, status: "completed" }));
    expect(asks()).toEqual([]);
    expect(t.segments).toHaveLength(1);
  });

  // Some OpenAI-compatible servers number each response's calls from zero.
  it("applies a reused call id to the newest call", () => {
    const call = (command: string) => ({ id: "call_0", name: "run_command", server: "Native tools", tool: "run_command", arguments: { command } });
    const result = (text: string): RunEvent["payload"] => ({
      type: "tool_result", call_id: "call_0", content: [{ type: "text", text }], is_error: false, status: "completed",
    });
    let t = emptyTurn();
    let seq = 0;
    const send = (payload: RunEvent["payload"]) => (t = applyRunEvent(t, ev(seq++, payload)));
    const tools = () => t.segments.filter((s) => s.kind === "tool");

    send({ type: "tool_call", call: call("ls") });
    send(result("first"));
    const first = tools()[0];
    expect(first).toMatchObject({ status: "completed", content: [{ text: "first" }] });

    send({ type: "tool_call", call: call("curl example.com") });
    send({ type: "tool_status", call_id: "call_0", status: "pending_approval" });
    expect(tools()[1]).toMatchObject({ status: "pending_approval", call: { arguments: { command: "curl example.com" } } });
    send({ type: "tool_status", call_id: "call_0", status: "running" });
    send({ type: "network_ask", call_id: "call_0", id: "a1", host: "example.com", port: 443 });
    send({ type: "network_ask", call_id: "call_0", id: "a2", host: "cdn.example.com", port: 443 });
    expect(tools()[1]?.asks.map((a) => a.id)).toEqual(["a1", "a2"]);
    send({ type: "ask_closed", call_id: "call_0", id: "a1", decision: "allow_once" });
    expect(tools()[1]?.asks.map((a) => a.id)).toEqual(["a2"]);
    send(result("second"));
    expect(tools()[1]).toMatchObject({ status: "completed", content: [{ text: "second" }], asks: [] });
    // Untouched, not only equal: a new object would render the first card again.
    expect(tools()[0]).toBe(first);
  });

  it("keeps thinking around tool calls in separate segments", () => {
    let t = emptyTurn();
    t = applyRunEvent(t, ev(0, { type: "thinking_delta", text: "Plan" }));
    t = applyRunEvent(t, ev(1, { type: "thinking_delta", text: " it." }));
    t = applyRunEvent(
      t,
      ev(2, {
        type: "tool_call",
        call: { id: "c1", name: "fs__list", server: "fs", tool: "list", arguments: {} },
      }),
    );
    t = applyRunEvent(t, ev(3, { type: "thinking_delta", text: "Next." }));
    expect(t.segments).toEqual([
      { kind: "thinking", text: "Plan it." },
      expect.objectContaining({ kind: "tool" }),
      { kind: "thinking", text: "Next." },
    ]);
  });

  describe("a tool call being written", () => {
    const started = (seq: number, tool = "list") =>
      ev(seq, { type: "tool_call_started", name: `fs__${tool}`, server: "fs", tool });
    const writing = () => applyRunEvent(applyRunEvent(emptyTurn(), ev(0, { type: "thinking_delta", text: "Plan" })), started(1));

    it("is a status beside the segments, and the latest one counts", () => {
      const t = writing();
      expect(t.writing).toEqual({ name: "fs__list", server: "fs", tool: "list" });
      expect(t.segments).toEqual([{ kind: "thinking", text: "Plan" }]);
      expect(applyRunEvent(t, started(2, "read")).writing?.tool).toBe("read");
    });

    it("ends with whatever comes next", () => {
      const call = { id: "c1", name: "fs__list", server: "fs", tool: "list", arguments: {} };
      const next: RunEvent["payload"][] = [
        { type: "tool_call", call },
        { type: "text_delta", text: "So" },
        { type: "thinking_delta", text: "Then" },
        { type: "phase", phase: "generating" },
        { type: "completed", stop_reason: "truncated_tool_call" },
        { type: "cancelled" },
        { type: "failed", message: "boom" },
      ];
      for (const payload of next) expect(applyRunEvent(writing(), ev(2, payload)).writing, payload.type).toBeNull();
    });

    it("outlasts token counts and stray whitespace", () => {
      const usage = { input_tokens: 1, output_tokens: 1, cache_read_tokens: null, cache_write_tokens: null };
      let t = applyRunEvent(writing(), ev(2, { type: "usage", usage }));
      t = applyRunEvent(t, ev(3, { type: "text_delta", text: "\n" }));
      expect(t.writing?.tool).toBe("list");
    });
  });

  it("flags sequence gaps", () => {
    let t = applyRunEvent(emptyTurn(), ev(0, { type: "phase", phase: "queued" }));
    t = applyRunEvent(t, ev(2, { type: "text_delta", text: "x" }));
    expect(t.desynced).toBe(true);
  });

  it("ignores events from another run", () => {
    let t = applyRunEvent(emptyTurn(), ev(0, { type: "text_delta", text: "a" }));
    t = applyRunEvent(t, { ...ev(1, { type: "text_delta", text: "b" }), run_id: "other" });
    expect(turnText(t)).toBe("a");
  });

  it("records failures", () => {
    const t = applyRunEvent(emptyTurn(), ev(0, { type: "failed", message: "boom" }));
    expect(t.phase).toBe("failed");
    expect(t.error).toBe("boom");
  });
});

describe("notices", () => {
  it("accumulates notices without touching text", () => {
    let t = applyRunEvent(emptyTurn(), ev(0, { type: "notice", message: "trimmed" }));
    t = applyRunEvent(t, ev(1, { type: "text_delta", text: "hi" }));
    expect(t.notices).toEqual(["trimmed"]);
    expect(turnText(t)).toBe("hi");
  });
});
