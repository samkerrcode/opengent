// SVG path data for lines, areas and pie slices.

export type Pt = [number, number];

const n = (v: number) => (Math.round(v * 100) / 100).toString();

/**
 * A polyline per run (`M x y L x y …`), so a missing value between two runs is a break, not a
 * straight line across it. A one-point run draws nothing (the caller marks it with a dot).
 */
export function linePath(runs: Pt[][]): string {
  return runs.map((pts) => pts.map(([x, y], i) => `${i === 0 ? "M" : "L"}${n(x)},${n(y)}`).join("")).join("");
}

/** A closed area between each run and the horizontal line at `baseY`. */
export function areaPath(runs: Pt[][], baseY: number): string {
  return runs
    .map((pts) => {
      if (pts.length === 0) return "";
      const first = pts[0]!;
      const last = pts[pts.length - 1]!;
      return `M${n(first[0])},${n(baseY)}` + pts.map(([x, y]) => `L${n(x)},${n(y)}`).join("") + `L${n(last[0])},${n(baseY)}Z`;
    })
    .join("");
}

export type Slice = { index: number; value: number; start: number; end: number; share: number };

/** Pie slices (angles in radians, clockwise from 12 o'clock) for non-negative values. */
export function pieSlices(values: number[]): Slice[] {
  const total = values.reduce((a, v) => a + Math.max(0, v), 0);
  if (total <= 0) return [];
  let at = 0;
  return values.map((v, index) => {
    const share = Math.max(0, v) / total;
    const start = at;
    at += share * Math.PI * 2;
    return { index, value: v, start, end: at, share };
  });
}

function polar(cx: number, cy: number, r: number, a: number): Pt {
  return [cx + r * Math.sin(a), cy - r * Math.cos(a)];
}

/** One pie slice as a path. A slice that is the whole circle is drawn as two halves. */
export function arcPath(cx: number, cy: number, r: number, start: number, end: number): string {
  if (end - start <= 0) return "";
  if (end - start >= Math.PI * 2 - 1e-9) {
    const [x0, y0] = polar(cx, cy, r, 0);
    const [x1, y1] = polar(cx, cy, r, Math.PI);
    return `M${n(x0)},${n(y0)}A${n(r)},${n(r)} 0 1 1 ${n(x1)},${n(y1)}A${n(r)},${n(r)} 0 1 1 ${n(x0)},${n(y0)}Z`;
  }
  const [x0, y0] = polar(cx, cy, r, start);
  const [x1, y1] = polar(cx, cy, r, end);
  const large = end - start > Math.PI ? 1 : 0;
  return `M${n(cx)},${n(cy)}L${n(x0)},${n(y0)}A${n(r)},${n(r)} 0 ${large} 1 ${n(x1)},${n(y1)}Z`;
}
