// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { flushSync, mount, unmount } from "svelte";
import type { ChartSpec, ChartType } from "$lib/ipc/commands";
import ChartView from "./ChartView.svelte";

// jsdom has no layout: `bind:clientWidth` needs a ResizeObserver to exist.
globalThis.ResizeObserver ??= class {
  observe() {}
  unobserve() {}
  disconnect() {}
} as unknown as typeof ResizeObserver;

const spec = (type: ChartType): ChartSpec => ({
  type,
  title: "Sales <b>bold</b>",
  x_label: "Quarter",
  y_label: null,
  unit: "USD",
  series:
    type === "pie"
      ? [{ name: "Share", points: [{ x: "A", y: 3 }, { x: "B", y: 1 }] }]
      : [
          { name: "2025", points: [{ x: type === "scatter" ? 1 : "Q1", y: 120 }, { x: type === "scatter" ? 2 : "Q2", y: -5 }] },
          { name: "2026", points: [{ x: type === "scatter" ? 1 : "Q1", y: 140 }] },
        ],
  source: { kind: "file", path: "d.csv", rows: 2 },
});

describe("ChartView", () => {
  for (const type of ["line", "bar", "area", "scatter", "pie"] as const) {
    it(`renders a ${type} chart as text-only SVG with a data table`, () => {
      const target = document.createElement("div");
      const view = mount(ChartView, { target, props: { spec: spec(type) } });
      flushSync();
      expect(target.querySelector("svg")).not.toBeNull();
      expect(target.querySelector(".title")?.textContent).toBe("Sales <b>bold</b>");
      expect(target.querySelector("b")).toBeNull();
      expect(target.querySelector(".source")?.textContent).toContain("d.csv");
      const marks = target.querySelectorAll(type === "bar" ? "rect.bar" : type === "pie" ? "path.slice" : "circle.dot");
      expect(marks.length).toBeGreaterThan(0);
      // The data table is built only once "View data" is opened.
      expect(target.querySelectorAll("tbody tr").length).toBe(0);
      const details = target.querySelector<HTMLDetailsElement>("details.data")!;
      details.open = true;
      details.dispatchEvent(new Event("toggle"));
      flushSync();
      expect(target.querySelectorAll("tbody tr").length).toBe(2);
      // Keyboard stepping announces the first value.
      const plot = target.querySelector<HTMLElement>(".plot")!;
      const dots = target.querySelectorAll("circle.dot:not(.active)").length;
      plot.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
      flushSync();
      expect(target.querySelector(".sr")?.textContent).toMatch(/USD/);
      // The active row gets its own markers (one per value at that x); other dots are unchanged.
      const active = target.querySelectorAll("circle.dot.active").length;
      expect(active).toBe(type === "line" || type === "area" || type === "scatter" ? 2 : 0);
      expect(target.querySelectorAll("circle.dot:not(.active)").length).toBe(dots);
      unmount(view);
    });
  }

  const open = (target: HTMLElement) => {
    const details = target.querySelector<HTMLDetailsElement>("details.data")!;
    details.open = true;
    details.dispatchEvent(new Event("toggle"));
    flushSync();
  };

  for (const type of ["line", "area"] as const) {
    it(`breaks a ${type} chart at a missing value`, () => {
      const target = document.createElement("div");
      const gapped: ChartSpec = {
        ...spec(type),
        series: [
          {
            name: "Visits",
            points: [
              { x: "W1", y: 1 },
              { x: "W2", y: 2 },
              { x: "W3", y: null },
              { x: "W4", y: 4 },
              { x: "W5", y: 5 },
            ],
          },
        ],
      };
      const view = mount(ChartView, { target, props: { spec: gapped } });
      flushSync();
      const segments = (sel: string) => (target.querySelector(sel)?.getAttribute("d")?.match(/M/g) ?? []).length;
      expect(segments("path.line")).toBe(2);
      if (type === "area") {
        expect(segments("path.area")).toBe(2);
        expect(target.querySelector("path.area")?.getAttribute("d")?.match(/Z/g)).toHaveLength(2);
      }
      // The missing week keeps its slot on the axis and reads as "no value".
      expect(target.querySelector(".plot")?.getAttribute("aria-label")).toContain("5 x values");
      expect(target.querySelector(".plot")?.getAttribute("aria-label")).toContain("1 missing value");
      const plot = target.querySelector<HTMLElement>(".plot")!;
      for (let i = 0; i < 3; i++) plot.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
      flushSync();
      expect(target.querySelector(".sr")?.textContent).toBe("W3: Visits no value");
      expect(target.querySelector(".tip")?.textContent).toContain("no value");
      open(target);
      const cells = [...target.querySelectorAll("tbody td")].map((td) => td.textContent);
      expect(cells).toEqual(["1", "2", "no value", "4", "5"]);
      unmount(view);
    });
  }

  it("dots a value alone between two gaps even when dots are hidden", () => {
    const target = document.createElement("div");
    const points = Array.from({ length: 60 }, (_, i) => ({ x: i, y: i === 29 || i === 31 ? null : i }));
    const view = mount(ChartView, { target, props: { spec: { ...spec("line"), series: [{ name: "s", points }] } } });
    flushSync();
    // More than 40 rows hides dots; the isolated value at x = 30 still gets one.
    expect(target.querySelectorAll("circle.dot")).toHaveLength(1);
    expect(target.querySelector("path.line")?.getAttribute("d")?.match(/M/g)).toHaveLength(3);
    unmount(view);
  });

  it("shows small values without rounding them to zero", () => {
    const target = document.createElement("div");
    const tiny: ChartSpec = { ...spec("line"), series: [{ name: "p", points: [{ x: "a", y: 0.00004 }, { x: "b", y: 0.00009 }] }] };
    const view = mount(ChartView, { target, props: { spec: tiny } });
    flushSync();
    target.querySelector<HTMLElement>(".plot")!.dispatchEvent(new KeyboardEvent("keydown", { key: "ArrowRight", bubbles: true }));
    flushSync();
    expect(target.querySelector(".sr")?.textContent).toBe("a: p 0.00004 USD");
    unmount(view);
  });
});
