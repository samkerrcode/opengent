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
});
