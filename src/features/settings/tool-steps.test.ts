import { describe, expect, it } from "vitest";
import { MAX_TOOL_STEPS, parseToolSteps } from "./tool-steps";

describe("parseToolSteps", () => {
  it("accepts whole numbers within the limit", () => {
    expect(parseToolSteps(1)).toBe(1);
    expect(parseToolSteps("40")).toBe(40);
    expect(parseToolSteps(MAX_TOOL_STEPS)).toBe(MAX_TOOL_STEPS);
  });

  it("rejects anything else", () => {
    for (const bad of [0, -1, 2.5, MAX_TOOL_STEPS + 1, "", "ten", null, undefined, NaN]) {
      expect(parseToolSteps(bad)).toBeNull();
    }
  });
});
