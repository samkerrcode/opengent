import { describe, expect, it } from "vitest";
import { artifactRefs, canRender, isKnownCanvas } from "./artifacts";

describe("artifactRefs", () => {
  it("picks well-formed artifact parts out of a tool result", () => {
    const refs = artifactRefs([
      { type: "text", text: "Created a chart" },
      { type: "artifact", id: "a1", kind: "chart", version: 1, title: "Sales" },
      { type: "artifact", kind: "chart" },
      { type: "artifact", id: 5, kind: "chart" },
      null,
      "x",
    ]);
    expect(refs).toEqual([{ id: "a1", kind: "chart", version: 1, title: "Sales" }]);
  });

  it("handles results that aren't part arrays", () => {
    expect(artifactRefs(null)).toEqual([]);
    expect(artifactRefs("text")).toEqual([]);
    expect(artifactRefs({ type: "artifact", id: "a" })).toEqual([]);
  });

  it("knows which kinds and versions it can draw", () => {
    expect(canRender({ kind: "chart", version: 1 })).toBe(true);
    expect(canRender({ kind: "chart", version: 2 })).toBe(false);
    expect(canRender({ kind: "html", version: 1 })).toBe(false);
    expect(canRender({ kind: "canvas", version: 1 })).toBe(false);
  });

  it("tells a known canvas from one made by a newer version", () => {
    expect(isKnownCanvas({ kind: "canvas", version: 1 })).toBe(true);
    expect(isKnownCanvas({ kind: "canvas", version: 2 })).toBe(false);
    expect(isKnownCanvas({ kind: "chart", version: 1 })).toBe(false);
  });
});
