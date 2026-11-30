// Turns a stored chart spec into what the SVG draws: one ordered list of x keys shared by
// every series (numbers ascending, or categories in order of first appearance), each
// series' values per key, and the y extent.
import type { ChartSpec, ChartType } from "$lib/ipc/commands";
import { full } from "./format";

export type XKind = "number" | "category";

export type ChartRow = {
  /** The x key as shown (axis, tooltip, table). */
  label: string;
  /** Numeric x (number mode) or the key's index (category mode). */
  x: number;
  /** Per series: every y at this key (scatter series may have several; most have 0 or 1). */
  cells: number[][];
};

export type ChartModel = {
  type: ChartType;
  xKind: XKind;
  /** Draw x as equal bands (bars, category lines and areas, pies) rather than a linear axis. */
  bands: boolean;
  names: string[];
  rows: ChartRow[];
  /** Per series: `[rowIndex, y]` pairs in row order. */
  points: [number, number][][];
  yMin: number;
  yMax: number;
};

export function buildModel(spec: ChartSpec): ChartModel {
  const numeric = spec.series.every((s) => s.points.every((p) => typeof p.x === "number"));
  const xKind: XKind = numeric ? "number" : "category";
  const keys = new Map<string, number>();
  const order: { label: string; x: number }[] = [];
  const keyOf = (x: number | string) => (typeof x === "number" ? `n:${x}` : `s:${x}`);
  for (const s of spec.series) {
    for (const p of s.points) {
      const k = keyOf(p.x);
      if (keys.has(k)) continue;
      keys.set(k, order.length);
      order.push({ label: typeof p.x === "number" ? full(p.x) : p.x, x: typeof p.x === "number" ? p.x : order.length });
    }
  }
  // Number mode: ascending x. Category mode keeps first-appearance order.
  const sorted = order.map((o, i) => ({ ...o, i }));
  if (numeric) sorted.sort((a, b) => a.x - b.x);
  const position = new Map<number, number>();
  sorted.forEach((o, at) => position.set(o.i, at));
  const rows: ChartRow[] = sorted.map((o, at) => ({
    label: o.label,
    x: numeric ? o.x : at,
    cells: spec.series.map(() => []),
  }));
  const points: [number, number][][] = spec.series.map(() => []);
  let yMin = Infinity;
  let yMax = -Infinity;
  spec.series.forEach((s, si) => {
    for (const p of s.points) {
      const row = position.get(keys.get(keyOf(p.x))!)!;
      rows[row]!.cells[si]!.push(p.y);
      points[si]!.push([row, p.y]);
      yMin = Math.min(yMin, p.y);
      yMax = Math.max(yMax, p.y);
    }
    points[si]!.sort((a, b) => a[0] - b[0]);
  });
  if (!Number.isFinite(yMin)) [yMin, yMax] = [0, 1];
  // Bars and areas grow from zero.
  if (spec.type === "bar" || spec.type === "area") {
    yMin = Math.min(0, yMin);
    yMax = Math.max(0, yMax);
  }
  const bands = spec.type === "bar" || spec.type === "pie" || (xKind === "category" && spec.type !== "scatter");
  return { type: spec.type, xKind, bands, names: spec.series.map((s) => s.name), rows, points, yMin, yMax };
}

/** Labels to draw under a band axis: every key when they fit, else an even subset. */
export function visibleLabels(count: number, room: number, minGap = 48): number[] {
  if (count <= 0) return [];
  const fit = Math.max(1, Math.floor(room / minGap));
  if (count <= fit) return [...Array(count).keys()];
  const every = Math.ceil(count / fit);
  const out: number[] = [];
  for (let i = 0; i < count; i += every) out.push(i);
  return out;
}

/** A sentence describing the chart for assistive technology. */
export function describe(spec: ChartSpec, model: ChartModel): string {
  const kind = `${spec.type} chart`;
  const series = model.names.length === 1 ? `1 series (${model.names[0]})` : `${model.names.length} series (${model.names.join(", ")})`;
  const range = model.rows.length ? `, x from ${model.rows[0]!.label} to ${model.rows[model.rows.length - 1]!.label}` : "";
  return `${kind} “${spec.title}”: ${series}, ${model.rows.length} x values${range}. Use “View data” for the values.`;
}
