import { describe, expect, it } from "vitest";
import type { ChartSpec } from "$lib/ipc/commands";
import { band, linear, nearestIndex, niceStep, niceTicks } from "./scale";
import { compact, full, withUnit } from "./format";
import { arcPath, areaPath, linePath, pieSlices } from "./path";
import { buildModel, describe as describeChart, splitRuns, visibleLabels } from "./model";

const spec = (over: Partial<ChartSpec>): ChartSpec => ({
  type: "line",
  title: "T",
  x_label: null,
  y_label: null,
  unit: null,
  series: [],
  source: { kind: "inline" },
  ...over,
});

describe("scales", () => {
  it("maps linearly and centers an empty domain", () => {
    const s = linear([0, 10], [100, 200]);
    expect(s(5)).toBe(150);
    expect(s(-10)).toBe(0);
    expect(linear([3, 3], [0, 10])(3)).toBe(5);
  });

  it("picks 1-2-5 steps", () => {
    expect(niceStep(10, 5)).toBe(2);
    expect(niceStep(1, 4)).toBe(0.5);
    expect(niceStep(870, 5)).toBe(200);
    expect(niceStep(0, 5)).toBe(1);
  });

  it("covers the data with nice, clean ticks", () => {
    expect(niceTicks(0, 9.2, 5)).toEqual({ domain: [0, 10], ticks: [0, 2, 4, 6, 8, 10], step: 2 });
    const t = niceTicks(0.1, 0.7, 6);
    expect(t.ticks).toEqual([0.1, 0.2, 0.3, 0.4, 0.5, 0.6, 0.7]);
    expect(niceTicks(-3, 7, 5).ticks).toEqual([-4, -2, 0, 2, 4, 6, 8]);
    const flat = niceTicks(5, 5);
    expect(flat.domain[0]).toBeLessThan(5);
    expect(flat.domain[1]).toBeGreaterThan(5);
    expect(niceTicks(NaN, 1).ticks).toEqual([0, 1]);
  });

  it("splits bands and finds the nearest x", () => {
    const b = band(4, [0, 100], 0.2);
    expect(b.step).toBe(25);
    expect(b.width).toBe(20);
    expect(b.start(1)).toBe(27.5);
    expect(b.center(3)).toBe(87.5);
    expect(nearestIndex([1, 4, 9], 6)).toBe(1);
    expect(nearestIndex([1, 4, 9], 7)).toBe(2);
    expect(nearestIndex([1, 4, 9], -5)).toBe(0);
    expect(nearestIndex([], 1)).toBe(-1);
  });
});

describe("format", () => {
  it("abbreviates axis labels and keeps tooltip values whole", () => {
    expect(compact(1200)).toBe("1.2k");
    expect(compact(3_000_000)).toBe("3M");
    expect(compact(250_000)).toBe("250k");
    expect(compact(0.25, 0.05)).toBe("0.25");
    expect(compact(2, 0.5)).toBe("2");
    expect(full(1234567.891)).toBe("1,234,567.891");
    expect(full(0)).toBe("0");
    expect(full(-0)).toBe("0");
    expect(full(2.5)).toBe("2.5");
  });

  it("never rounds a small or precise value to zero or to its neighbour", () => {
    expect(full(0.00004)).toBe("0.00004");
    expect(full(0.000123456)).toBe("0.000123456");
    expect(full(1.000049)).toBe("1.00005");
    expect(full(1.00004)).toBe("1.00004");
    expect(full(2 / 3)).toBe("0.666667");
    expect(full(0.1 + 0.2)).toBe("0.3");
    expect(full(12345.67891)).toBe("12,345.6789");
    expect(full(4e-8)).toBe("4e-8");
    expect(full(-1.23456789e-9)).toBe("-1.23457e-9");
    expect(withUnit("3", "%")).toBe("3 %");
    expect(withUnit("3", null)).toBe("3");
  });
});

describe("paths", () => {
  it("draws lines and closed areas", () => {
    expect(linePath([[[0, 1], [2.555, 3]]])).toBe("M0,1L2.56,3");
    expect(linePath([])).toBe("");
    expect(areaPath([[[0, 1], [2, 3]]], 10)).toBe("M0,10L0,1L2,3L2,10Z");
    expect(areaPath([], 10)).toBe("");
  });

  it("draws each run separately, so gaps stay open", () => {
    const runs: [number, number][][] = [[[0, 1], [1, 2]], [[3, 4], [4, 5]]];
    expect(linePath(runs)).toBe("M0,1L1,2M3,4L4,5");
    expect(areaPath(runs, 10)).toBe("M0,10L0,1L1,2L1,10ZM3,10L3,4L4,5L4,10Z");
    expect(linePath([[[2, 2]]])).toBe("M2,2");
  });

  it("splits a pie into clockwise slices", () => {
    const s = pieSlices([1, 3, 0]);
    expect(s.map((x) => x.share)).toEqual([0.25, 0.75, 0]);
    expect(s[1]!.start).toBeCloseTo(Math.PI / 2);
    expect(s[1]!.end).toBeCloseTo(Math.PI * 2);
    expect(pieSlices([0, 0])).toEqual([]);
    expect(arcPath(50, 50, 10, 0, Math.PI / 2)).toBe("M50,50L50,40A10,10 0 0 1 60,50Z");
    expect(arcPath(50, 50, 10, 0, Math.PI * 2)).toContain("A10,10 0 1 1 50,60");
    expect(arcPath(50, 50, 10, 1, 1)).toBe("");
  });
});

describe("model", () => {
  it("sorts numeric x and shares keys across series", () => {
    const m = buildModel(
      spec({
        series: [
          { name: "a", points: [{ x: 3, y: 1 }, { x: 1, y: 2 }] },
          { name: "b", points: [{ x: 2, y: -1 }] },
        ],
      }),
    );
    expect(m.xKind).toBe("number");
    expect(m.bands).toBe(false);
    expect(m.rows.map((r) => r.x)).toEqual([1, 2, 3]);
    expect(m.rows[1]!.cells).toEqual([[], [-1]]);
    expect(m.points[0]).toEqual([[0, 2], [2, 1]]);
    expect([m.yMin, m.yMax]).toEqual([-1, 2]);
  });

  it("keeps category order and grows bars from zero", () => {
    const m = buildModel(
      spec({ type: "bar", series: [{ name: "s", points: [{ x: "Q2", y: 5 }, { x: "Q1", y: 3 }] }] }),
    );
    expect(m.xKind).toBe("category");
    expect(m.bands).toBe(true);
    expect(m.rows.map((r) => r.label)).toEqual(["Q2", "Q1"]);
    expect([m.yMin, m.yMax]).toEqual([0, 5]);
    expect(describeChart(spec({ type: "bar", title: "Sales" }), m)).toContain("bar chart “Sales”: 1 series (s), 2 x values, x from Q2 to Q1");
  });

  it("keeps every scatter point at a shared x", () => {
    const m = buildModel(spec({ type: "scatter", series: [{ name: "s", points: [{ x: 1, y: 1 }, { x: 1, y: 4 }] }] }));
    expect(m.rows).toHaveLength(1);
    expect(m.rows[0]!.cells[0]).toEqual([1, 4]);
    expect(m.points[0]).toHaveLength(2);
  });

  it("splits a series into runs at missing values", () => {
    const m = buildModel(
      spec({
        series: [
          { name: "a", points: [{ x: 1, y: 1 }, { x: 2, y: null }, { x: 3, y: 3 }, { x: 4, y: 4 }] },
          { name: "b", points: [{ x: 1, y: 5 }, { x: 3, y: 6 }] },
        ],
      }),
    );
    expect(m.rows.map((r) => r.x)).toEqual([1, 2, 3, 4]);
    expect(m.rows[1]!.missing).toEqual([true, false]);
    expect(m.missingCount).toBe(1);
    expect(m.points[0]).toEqual([[0, 1], [2, 3], [3, 4]]);
    expect(m.runs[0]).toEqual([[[0, 1]], [[2, 3], [3, 4]]]);
    // A series that just has no point at an x (not a missing cell) isn't broken.
    expect(m.runs[1]).toEqual([[[0, 5], [2, 6]]]);
    expect([m.yMin, m.yMax]).toEqual([1, 6]);
    expect(describeChart(spec({}), m)).toContain("1 missing value, shown as breaks in the line.");
  });

  it("keeps a missing category in file order", () => {
    const m = buildModel(
      spec({ series: [{ name: "s", points: [{ x: "W1", y: 1 }, { x: "W2", y: null }, { x: "W3", y: 3 }] }] }),
    );
    expect(m.rows.map((r) => r.label)).toEqual(["W1", "W2", "W3"]);
    expect(m.runs[0]).toEqual([[[0, 1]], [[2, 3]]]);
  });

  it("doesn't break at a repeated x that also has a value", () => {
    const m = buildModel(spec({ series: [{ name: "s", points: [{ x: 1, y: 1 }, { x: 2, y: null }, { x: 2, y: 2 }, { x: 3, y: 3 }] }] }));
    expect(m.missingCount).toBe(0);
    expect(m.runs[0]).toHaveLength(1);
    expect(splitRuns([], () => true)).toEqual([]);
  });

  it("thins band labels that don't fit", () => {
    expect(visibleLabels(5, 1000)).toEqual([0, 1, 2, 3, 4]);
    expect(visibleLabels(100, 480, 48)).toEqual([0, 10, 20, 30, 40, 50, 60, 70, 80, 90]);
    expect(visibleLabels(0, 100)).toEqual([]);
  });
});
