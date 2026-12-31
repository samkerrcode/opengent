// @vitest-environment jsdom
import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it, vi } from "vitest";
import type { RunEvent } from "$lib/generated/bindings/RunEvent";
import { applyRunEvent, emptyTurn, type AssistantTurn as Turn, type ToolSegment } from "$lib/state/run-reducer";
import { mcpStore } from "$features/mcp/mcp-store.svelte";
import AssistantTurn from "./AssistantTurn.svelte";

let app: ReturnType<typeof mount> | undefined;
function show(patch: Partial<Turn>) {
  const turn: Turn = { ...emptyTurn(), phase: "generating", ...patch };
  app = mount(AssistantTurn, { target: document.body, props: { turn, chatId: "c", model: "m", onretry: () => {} } });
  flushSync();
}
afterEach(async () => {
  if (app) await unmount(app);
  app = undefined;
});

const status = () => document.querySelector(".writing")?.textContent?.trim() ?? null;
const thinking = () => document.querySelector<HTMLDetailsElement>("details.thinking-block")!;
const dots = () => document.querySelector(".thinking") !== null;
const plan: Turn["segments"] = [{ kind: "thinking", text: "Plan" }];
const writing = { name: "fs__read", server: "fs", tool: "read" };
const done: ToolSegment = {
  kind: "tool",
  call: { id: "c1", ...writing, arguments: {} },
  status: "completed",
  content: [],
  isError: false,
  asks: [],
};

describe("AssistantTurn", () => {
  it("keeps the thinking block open while the model reasons", () => {
    show({ segments: plan });
    expect(thinking().open).toBe(true);
    expect(thinking().querySelector("summary")?.textContent).toBe("Thinking…");
    expect(status()).toBeNull();
  });

  it("closes it and names the tool while a call is written", () => {
    show({ segments: plan, writing });
    expect(thinking().open).toBe(false);
    expect(thinking().querySelector("summary")?.textContent).toBe("Thoughts");
    expect(status()).toBe("Preparing fs · read…");
    expect(document.querySelector(".stream-cursor")).toBeNull();
    expect(dots()).toBe(false);
  });

  it("shows it is waiting after a tool's result, below the card", () => {
    show({ segments: [{ kind: "text", text: "Reading." }, done] });
    expect(dots()).toBe(true);
    const card = document.querySelector(".tool-card")!;
    expect(card.compareDocumentPosition(document.querySelector(".thinking")!)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("shows one sign of progress at a time as a run goes on", () => {
    const props = $state({ turn: emptyTurn(), chatId: "c", model: "m", onretry: () => {} });
    app = mount(AssistantTurn, { target: document.body, props });
    let seq = 0;
    const send = (payload: RunEvent["payload"]) => {
      props.turn = applyRunEvent(props.turn, { schema: 2, chat_id: "c", run_id: "r", seq: seq++, payload });
      flushSync();
    };
    const cards = () => document.querySelectorAll(".tool-card").length;
    const canvas = { name: "show_canvas", server: null, tool: "show_canvas" };

    send({ type: "phase", phase: "generating" });
    expect(dots()).toBe(true);
    send({ type: "thinking_delta", text: "Plan" });
    expect(thinking().open).toBe(true);
    send({ type: "tool_call_started", ...canvas });
    expect([thinking().open, status(), dots(), cards()]).toEqual([false, "Preparing show_canvas…", false, 0]);
    send({ type: "usage", usage: { input_tokens: 1, output_tokens: 1, cache_read_tokens: null, cache_write_tokens: null } });
    expect(status()).toBe("Preparing show_canvas…");
    send({ type: "tool_call", call: { id: "c1", ...canvas, arguments: {} } });
    send({ type: "phase", phase: "calling_tools" });
    expect([status(), dots(), cards()]).toEqual([null, false, 1]);
    send({ type: "tool_result", call_id: "c1", content: [], is_error: false, status: "completed" });
    send({ type: "phase", phase: "generating" });
    expect([status(), dots(), cards()]).toEqual([null, true, 1]);
    send({ type: "text_delta", text: "Done." });
    expect(dots()).toBe(false);
    send({ type: "completed", stop_reason: "end_turn" });
    expect([thinking().open, status(), dots(), cards()]).toEqual([false, null, false, 1]);
  });

  it("asks for approval on the call it is for when a server reuses call ids", () => {
    const call = (command: string) => ({ id: "call_0", name: "sh__run", server: "sh", tool: "run", arguments: { command } });
    const events: RunEvent["payload"][] = [
      { type: "tool_call", call: call("ls") },
      { type: "tool_result", call_id: "call_0", content: [], is_error: false, status: "completed" },
      { type: "tool_call", call: call("rm -r build") },
      { type: "tool_status", call_id: "call_0", status: "pending_approval" },
    ];
    show(events.reduce((t, payload, seq) => applyRunEvent(t, { schema: 2, chat_id: "c", run_id: "r", seq, payload }), emptyTurn()));
    const asking = [...document.querySelectorAll(".tool-card")].filter((c) => c.querySelector(".approve"));
    expect(asking).toHaveLength(1);
    expect(asking[0]?.textContent).toContain("rm -r build");
  });

  // The answer names the call by id, which a later call may reuse.
  it("sends one answer per approval, and lets a failed one be sent again", async () => {
    const approve = vi.spyOn(mcpStore, "approve").mockRejectedValueOnce(new Error("ipc")).mockResolvedValue(true);
    show({ runId: "r", segments: [{ ...done, status: "pending_approval", content: null }] });
    const buttons = () => [...document.querySelectorAll<HTMLButtonElement>(".approve button")];
    const allow = () => buttons()[0]!;
    allow().click();
    allow().click();
    expect(approve).toHaveBeenCalledTimes(1);
    flushSync();
    expect(allow().disabled).toBe(true);
    await vi.waitFor(() => expect(allow().disabled).toBe(false));
    allow().click();
    flushSync();
    expect(buttons().map((b) => b.disabled)).toEqual([true, true, true]);
    buttons()[2]!.click();
    expect(approve).toHaveBeenCalledTimes(2);
    expect(approve).toHaveBeenLastCalledWith("r", "c1", "allow_once");
    approve.mockRestore();
  });

  it("shows neither once the reply has ended", () => {
    show({ phase: "cancelled", segments: [...plan, done], writing });
    expect(status()).toBeNull();
    expect(dots()).toBe(false);
  });
});
