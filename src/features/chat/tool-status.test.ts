import { describe, expect, it } from "vitest";
import { emptyTurn, type AssistantTurn as Turn, type ToolSegment, type WritingCall } from "$lib/state/run-reducer";
import { toolTitle, waitingForModel, writingLabel } from "./tool-status";

const native = { name: "Native tools" };
const artifacts = { name: "Artifacts" };
const call = (name: string, server: string | null = null, tool = name): WritingCall => ({ name, server, tool });
const tool: ToolSegment = {
  kind: "tool",
  call: { id: "c1", ...call("fs__read", "fs", "read"), arguments: {} },
  status: "completed",
  content: [],
  isError: false,
  asks: [],
};
const turn = (patch: Partial<Turn>): Turn => ({ ...emptyTurn(), phase: "generating", ...patch });

describe("writingLabel", () => {
  const label = (c: WritingCall) => writingLabel(c, native, artifacts);

  it("says what a built-in tool is making", () => {
    expect(label(call("show_canvas", "Artifacts"))).toBe("Creating canvas…");
    expect(label(call("show_chart", "Artifacts"))).toBe("Creating chart…");
    expect(label(call("write_file", "Native tools"))).toBe("Writing file…");
    expect(label(call("run_command", "Native tools"))).toBe("Writing command…");
  });

  it("names any other tool as its card does", () => {
    expect(label(call("read_file", "Native tools"))).toBe("Preparing Native tools · read_file…");
    expect(label(call("fs__read", "fs", "read"))).toBe("Preparing fs · read…");
    expect(label(call("find_tools"))).toBe(`Preparing ${toolTitle(call("find_tools"))}…`);
  });

  it("names a tool it doesn't know once", () => {
    expect(label(call("fs__re"))).toBe("Preparing fs__re…");
  });

  it("doesn't take a connection's tool for a built-in", () => {
    expect(label(call("x__show_canvas", "x", "show_canvas"))).toBe("Preparing x · show_canvas…");
  });
});

describe("waitingForModel", () => {
  it("covers the start of a reply and the time after a tool's result", () => {
    expect(waitingForModel(turn({ phase: "queued" }))).toBe(true);
    expect(waitingForModel(turn({ segments: [{ kind: "text", text: "Hi" }, tool] }))).toBe(true);
  });

  it("ends when something else shows the progress", () => {
    const text = { kind: "text", text: "Hi" } as const;
    expect(waitingForModel(turn({ segments: [text] }))).toBe(false);
    expect(waitingForModel(turn({ segments: [tool, text] }))).toBe(false);
    expect(waitingForModel(turn({ segments: [tool], writing: call("x") }))).toBe(false);
    // Even blank text shows the streaming caret.
    expect(waitingForModel(turn({ segments: [tool, { kind: "text", text: "\n" }] }))).toBe(false);
    // The card itself says it is running or waiting for approval.
    expect(waitingForModel(turn({ segments: [tool], phase: "calling_tools" }))).toBe(false);
    expect(waitingForModel(turn({ segments: [tool], phase: "awaiting_approval" }))).toBe(false);
    expect(waitingForModel(turn({ segments: [tool], phase: "cancelled" }))).toBe(false);
  });
});
