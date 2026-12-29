import { describe, expect, it } from "vitest";
import { RunHealth, type ModelRef } from "./model-health";
import { applyRunEvent, emptyTurn, isTerminal } from "./run-reducer";
import type { RunEvent } from "$lib/generated/bindings/RunEvent";

const base = { schema: 2, chat_id: "c", run_id: "r" };
const ev = (seq: number, payload: RunEvent["payload"]): RunEvent => ({ ...base, seq, payload });
const toolCall = (seq: number): RunEvent =>
  ev(seq, { type: "tool_call", call: { id: `c${seq}`, name: "fs__list", server: "fs", tool: "list", arguments: {} } });
const text = (seq: number, t: string) => ev(seq, { type: "text_delta", text: t });
const switched = (seq: number, provider_id: string, model: string) =>
  ev(seq, { type: "model_switched", provider_id, model, reason: "offline" });
const completed = (seq: number) => ev(seq, { type: "completed", stop_reason: "end_turn" });
const failed = (seq: number) => ev(seq, { type: "failed", message: "connection reset" });
const cancelled = (seq: number) => ev(seq, { type: "cancelled" });

const key = (provider: string, model: string) => `${provider}\u0000${model}`;

/** Plays a run the way the chat store does: the reducer decides the phase, the tracker the marks,
    and each mark lands in `health` (the picker's map). Returns the map after every event. */
function replay(selection: ModelRef, events: RunEvent[], initial: Record<string, boolean> = {}) {
  const health = { ...initial };
  const run = new RunHealth(selection);
  let turn = emptyTurn();
  const after: Record<string, boolean>[] = [];
  for (const event of events) {
    turn = applyRunEvent(turn, event);
    const seen = run.observe(event);
    if (seen) health[key(seen.providerId, seen.model)] = seen.ok;
    if (isTerminal(turn.phase)) {
      const end = run.finish(turn.phase);
      if (end) health[key(end.providerId, end.model)] = end.ok;
    }
    after.push({ ...health });
  }
  return after;
}

describe("RunHealth", () => {
  it("marks the model healthy on its first streamed text, once per run", () => {
    const h = new RunHealth({ provider_id: "p", model: "m" });
    expect(h.observe(ev(0, { type: "phase", phase: "generating" }))).toBeNull();
    expect(h.observe(text(1, "Hel"))).toEqual({ providerId: "p", model: "m", ok: true });
    expect(h.observe(text(2, "lo"))).toBeNull();
    expect(h.observe(ev(3, { type: "thinking_delta", text: "hm" }))).toBeNull();
    expect(h.observe(toolCall(4))).toBeNull();
  });

  it("counts thinking and tool calls as the model answering", () => {
    const thinking = new RunHealth({ provider_id: "p", model: "m" });
    expect(thinking.observe(ev(0, { type: "thinking_delta", text: "…" }))).toEqual({ providerId: "p", model: "m", ok: true });
    const tool = new RunHealth({ provider_id: "p", model: "m" });
    expect(tool.observe(toolCall(0))).toEqual({ providerId: "p", model: "m", ok: true });
    const writing = new RunHealth({ provider_id: "p", model: "m" });
    const started = ev(0, { type: "tool_call_started", name: "fs__list", server: "fs", tool: "list" });
    expect(writing.observe(started)).toEqual({ providerId: "p", model: "m", ok: true });
    expect(writing.observe(toolCall(1))).toBeNull();
  });

  it("says nothing before the model produces output", () => {
    const h = new RunHealth({ provider_id: "p", model: "m" });
    for (const payload of [
      { type: "phase", phase: "queued" },
      { type: "phase", phase: "preparing" },
      { type: "notice", message: "older messages trimmed" },
      { type: "usage", usage: { input_tokens: 1, output_tokens: 0, cache_read_tokens: null, cache_write_tokens: null } },
    ] as RunEvent["payload"][]) {
      expect(h.observe(ev(0, payload))).toBeNull();
    }
    expect(h.answering).toEqual({ provider_id: "p", model: "m" });
  });

  it("after a fallback switch, marks the default offline and the fallback healthy", () => {
    const h = new RunHealth({ provider_id: "p", model: "default" });
    expect(h.observe(switched(0, "q", "backup"))).toEqual({ providerId: "p", model: "default", ok: false });
    expect(h.answering).toEqual({ provider_id: "q", model: "backup" });
    expect(h.observe(text(1, "ok"))).toEqual({ providerId: "q", model: "backup", ok: true });
    expect(h.observe(text(2, "!"))).toBeNull();
  });
});

describe("model health over a run", () => {
  const sel = { provider_id: "p", model: "m" };

  it("an offline model turns green on first output, then red when it fails", () => {
    const after = replay(sel, [text(0, "par"), text(1, "tial"), failed(2)], { [key("p", "m")]: false });
    expect(after[0]?.[key("p", "m")]).toBe(true);
    expect(after[2]?.[key("p", "m")]).toBe(false);
  });

  it("a fallback that completes: default red, fallback green", () => {
    const after = replay({ provider_id: "p", model: "default" }, [switched(0, "q", "backup"), text(1, "ok"), completed(2)]);
    expect(after.at(-1)).toEqual({ [key("p", "default")]: false, [key("q", "backup")]: true });
  });

  it("a fallback that fails after output: both red", () => {
    const after = replay({ provider_id: "p", model: "default" }, [switched(0, "q", "backup"), text(1, "ok"), failed(2)]);
    expect(after[1]?.[key("q", "backup")]).toBe(true);
    expect(after.at(-1)).toEqual({ [key("p", "default")]: false, [key("q", "backup")]: false });
  });

  it("cancellation before output leaves the dot unchanged", () => {
    const after = replay(sel, [ev(0, { type: "phase", phase: "preparing" }), cancelled(1)], { [key("p", "m")]: false });
    expect(after.at(-1)).toEqual({ [key("p", "m")]: false });
  });

  it("cancellation after output keeps the green from the output", () => {
    const after = replay(sel, [text(0, "hi"), cancelled(1)], { [key("p", "m")]: false });
    expect(after.at(-1)).toEqual({ [key("p", "m")]: true });
  });

  it("a completion without streamed output marks the answering model green", () => {
    const after = replay(sel, [completed(0)], { [key("p", "m")]: false });
    expect(after.at(-1)).toEqual({ [key("p", "m")]: true });
  });
});
