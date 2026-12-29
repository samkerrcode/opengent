import { describe, expect, it } from "vitest";
import type { TurnSegment } from "$lib/state/run-reducer";
import type { StopReason } from "$lib/generated/bindings/StopReason";
import { cutOffDetail, isContinuable, isCutOff } from "./cut-off";

const tool: TurnSegment = {
  kind: "tool",
  call: { id: "c1", name: "fs__read", server: null, tool: "read", arguments: {} },
  status: "completed",
  content: [],
  isError: false,
  asks: [],
};
const turn = (stopReason: StopReason | null, segments: TurnSegment[]) => ({ stopReason, segments });

describe("cut-off replies", () => {
  it("counts both token-limit reasons as cut off", () => {
    expect(isCutOff(turn("max_tokens", []))).toBe(true);
    expect(isCutOff(turn("truncated_tool_call", []))).toBe(true);
    expect(isCutOff(turn("end_turn", []))).toBe(false);
    expect(isCutOff(turn("step_limit", []))).toBe(false);
    expect(isCutOff(turn(null, []))).toBe(false);
  });

  it("offers to continue only what a limit of the app stopped", () => {
    expect(isContinuable(turn("step_limit", []))).toBe(true);
    expect(isContinuable(turn("time_limit", []))).toBe(true);
    for (const other of ["end_turn", "max_tokens", "cancelled", null] as const) {
      expect(isContinuable(turn(other, []))).toBe(false);
    }
  });

  it("says a dropped tool call was not run", () => {
    expect(cutOffDetail(turn("truncated_tool_call", [{ kind: "thinking", text: "plan" }]))).toBe(
      "A tool call was cut off and not run.",
    );
  });

  it("says when the last step produced only reasoning", () => {
    const thinking = "The model was still thinking when it was cut off.";
    expect(cutOffDetail(turn("max_tokens", [{ kind: "thinking", text: "plan" }]))).toBe(thinking);
    // Text before the last tool call isn't an answer to what came after it.
    expect(
      cutOffDetail(turn("max_tokens", [{ kind: "text", text: "Let me look." }, tool, { kind: "thinking", text: "hmm" }])),
    ).toBe(thinking);
    expect(cutOffDetail(turn("max_tokens", [{ kind: "thinking", text: "plan" }, { kind: "text", text: "Ans" }]))).toBeNull();
    expect(cutOffDetail(turn("max_tokens", [{ kind: "thinking", text: "plan" }, { kind: "text", text: "  " }]))).toBe(thinking);
    expect(cutOffDetail(turn("max_tokens", []))).toBeNull();
    expect(cutOffDetail(turn("end_turn", [{ kind: "thinking", text: "plan" }]))).toBeNull();
  });
});
