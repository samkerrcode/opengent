import { describe, expect, it } from "vitest";
import { MAX_SCHEDULED_RUN_MINUTES, MAX_TOOL_STEPS, parseScheduledRunMinutes, parseToolSteps } from "./tool-steps";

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

describe("parseScheduledRunMinutes", () => {
  it("accepts 0 (no limit) up to a day", () => {
    expect(parseScheduledRunMinutes("0")).toBe(0);
    expect(parseScheduledRunMinutes(" 90 ")).toBe(90);
    expect(parseScheduledRunMinutes(String(MAX_SCHEDULED_RUN_MINUTES))).toBe(MAX_SCHEDULED_RUN_MINUTES);
  });

  it("rejects an empty field, which must not turn the limit off", () => {
    for (const bad of ["", "  ", "-1", "1.5", "ten", String(MAX_SCHEDULED_RUN_MINUTES + 1)]) {
      expect(parseScheduledRunMinutes(bad)).toBeNull();
    }
  });
});
