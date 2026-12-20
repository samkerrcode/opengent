import { describe, expect, it } from "vitest";
import { RunHealth } from "./model-health";
import type { RunEvent } from "$lib/generated/bindings/RunEvent";

const base = { schema: 2, chat_id: "c", run_id: "r" };
const ev = (seq: number, payload: RunEvent["payload"]): RunEvent => ({ ...base, seq, payload });
const toolCall = (seq: number): RunEvent =>
  ev(seq, { type: "tool_call", call: { id: `c${seq}`, name: "fs__list", server: "fs", tool: "list", arguments: {} } });

describe("RunHealth", () => {
  it("marks the model healthy on its first streamed text, once per run", () => {
    const h = new RunHealth({ provider_id: "p", model: "m" });
    expect(h.observe(ev(0, { type: "phase", phase: "generating" }))).toEqual([]);
    expect(h.observe(ev(1, { type: "text_delta", text: "Hel" }))).toEqual([{ providerId: "p", model: "m", ok: true }]);
    expect(h.observe(ev(2, { type: "text_delta", text: "lo" }))).toEqual([]);
    expect(h.observe(ev(3, { type: "thinking_delta", text: "hm" }))).toEqual([]);
    expect(h.observe(toolCall(4))).toEqual([]);
  });

  it("counts thinking and tool calls as the model answering", () => {
    const thinking = new RunHealth({ provider_id: "p", model: "m" });
    expect(thinking.observe(ev(0, { type: "thinking_delta", text: "…" }))).toEqual([{ providerId: "p", model: "m", ok: true }]);
    const tool = new RunHealth({ provider_id: "p", model: "m" });
    expect(tool.observe(toolCall(0))).toEqual([{ providerId: "p", model: "m", ok: true }]);
  });

  it("says nothing before the model produces output", () => {
    const h = new RunHealth({ provider_id: "p", model: "m" });
    for (const payload of [
      { type: "phase", phase: "queued" },
      { type: "phase", phase: "preparing" },
      { type: "notice", message: "older messages trimmed" },
      { type: "usage", usage: { input_tokens: 1, output_tokens: 0, cache_read_tokens: null, cache_write_tokens: null } },
    ] as RunEvent["payload"][]) {
      expect(h.observe(ev(0, payload))).toEqual([]);
    }
    expect(h.answering).toEqual({ provider_id: "p", model: "m" });
  });

  it("after a fallback switch, marks the default offline and the fallback healthy", () => {
    const h = new RunHealth({ provider_id: "p", model: "default" });
    expect(h.observe(ev(0, { type: "model_switched", provider_id: "q", model: "backup", reason: "offline" }))).toEqual([
      { providerId: "p", model: "default", ok: false },
    ]);
    expect(h.answering).toEqual({ provider_id: "q", model: "backup" });
    expect(h.observe(ev(1, { type: "text_delta", text: "ok" }))).toEqual([{ providerId: "q", model: "backup", ok: true }]);
    expect(h.observe(ev(2, { type: "text_delta", text: "!" }))).toEqual([]);
  });

  it("keeps following the answering model for a failure after output", () => {
    const h = new RunHealth({ provider_id: "p", model: "default" });
    h.observe(ev(0, { type: "model_switched", provider_id: "q", model: "backup", reason: "offline" }));
    h.observe(ev(1, { type: "text_delta", text: "partial" }));
    // The caller marks `answering` offline from the failed phase.
    expect(h.observe(ev(2, { type: "failed", message: "connection reset" }))).toEqual([]);
    expect(h.answering).toEqual({ provider_id: "q", model: "backup" });
  });
});
