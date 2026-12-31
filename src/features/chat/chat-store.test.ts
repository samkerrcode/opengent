import { describe, expect, it } from "vitest";
import type { ContentBlock } from "$lib/generated/bindings/ContentBlock";
import type { StoredMessage } from "$lib/ipc/commands";
import { fromStored } from "./chat-store.svelte";

const reply = (blocks: ContentBlock[], status: StoredMessage["status"] = "complete"): StoredMessage => ({
  id: "m",
  chat_id: "c",
  seq: 1,
  run_id: "r",
  role: "assistant",
  status,
  blocks,
  model: "m",
  usage: null,
  error: null,
  end_reason: null,
  created_at: 0,
});

describe("fromStored", () => {
  // Some OpenAI-compatible servers number each response's calls from zero.
  describe("when a server reuses call ids", () => {
    const call = (path: string): ContentBlock => ({ type: "tool_call", id: "call_0", name: "fs__read", server: "fs", tool: "read", arguments: { path } });
    const result = (text: string, is_error = false): ContentBlock => ({
      type: "tool_result", call_id: "call_0", content: [{ type: "text", text }], is_error, status: is_error ? "failed" : "completed",
    });
    const tools = (m: StoredMessage) => {
      const item = fromStored(m);
      return item.kind === "assistant" ? item.turn.segments.filter((s) => s.kind === "tool") : [];
    };

    it("gives each call its own result", () => {
      const [first, second] = tools(reply([call("a"), result("A"), call("b"), result("no such file", true)]));
      expect(first).toMatchObject({ call: { arguments: { path: "a" } }, status: "completed", isError: false, content: [{ text: "A" }] });
      expect(second).toMatchObject({ call: { arguments: { path: "b" } }, status: "failed", isError: true, content: [{ text: "no such file" }] });
    });

    it("shows only the call without a result as cancelled", () => {
      const [first, second] = tools(reply([call("a"), result("A"), call("b")], "cancelled"));
      expect(first).toMatchObject({ status: "completed", content: [{ text: "A" }] });
      expect(second).toMatchObject({ status: "cancelled", content: null });
    });
  });
});
