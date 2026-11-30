// Pure scale and tick math for the SVG charts (no DOM). Kept first-party: the app takes no
// charting dependency.

export type Scale = ((v: number) => number) & { domain: [number, number]; range: [number, number] };

/** A linear map from `domain` to `range`. A zero-width domain maps to the range's middle. */
export function linear(domain: [number, number], range: [number, number]): Scale {
  const [d0, d1] = domain;
  const [r0, r1] = range;
  const span = d1 - d0;
  const f = ((v: number) => (span === 0 ? (r0 + r1) / 2 : r0 + ((v - d0) / span) * (r1 - r0))) as Scale;
  f.domain = domain;
  f.range = range;
  return f;
}

/** A "nice" step (1, 2 or 5 × 10ⁿ) splitting `span` into about `count` intervals. */
export function niceStep(span: number, count: number): number {
  if (!(span > 0) || !Number.isFinite(span)) return 1;
  const raw = span / Math.max(1, count);
  const mag = 10 ** Math.floor(Math.log10(raw));
  const norm = raw / mag;
  const nice = norm <= 1 ? 1 : norm <= 2 ? 2 : norm <= 5 ? 5 : 10;
  return nice * mag;
}

/** Rounds away float noise (0.30000000000000004 → 0.3) at the step's precision. */
function clean(v: number, step: number): number {
  const digits = Math.max(0, -Math.floor(Math.log10(step)) + 1);
  return Number(v.toFixed(Math.min(digits, 15)));
}

export type Ticks = { domain: [number, number]; ticks: number[]; step: number };

/** Ticks covering [min, max] with nice bounds. Equal bounds get a unit of room around them. */
export function niceTicks(min: number, max: number, count = 5): Ticks {
  if (!Number.isFinite(min) || !Number.isFinite(max)) return { domain: [0, 1], ticks: [0, 1], step: 1 };
  if (min > max) [min, max] = [max, min];
  if (min === max) {
    const pad = min === 0 ? 1 : Math.abs(min) * 0.1;
    min -= pad;
    max += pad;
  }
  const step = niceStep(max - min, count);
  const lo = Math.floor(min / step) * step;
  const hi = Math.ceil(max / step) * step;
  const ticks: number[] = [];
  for (let v = lo, i = 0; v <= hi + step / 2 && i < 100; v += step, i++) ticks.push(clean(v, step));
  return { domain: [clean(lo, step), clean(hi, step)], ticks, step };
}

export type Band = { start: (i: number) => number; center: (i: number) => number; width: number; step: number };

/** `n` equal bands across `range`; `padding` (0–1) of each step is left empty. */
export function band(n: number, range: [number, number], padding = 0.2): Band {
  const [r0, r1] = range;
  const step = n > 0 ? (r1 - r0) / n : 0;
  const width = step * (1 - padding);
  return {
    step,
    width,
    start: (i) => r0 + i * step + (step - width) / 2,
    center: (i) => r0 + i * step + step / 2,
  };
}

/** Index of the value in sorted `xs` nearest to `x` (−1 when empty). */
export function nearestIndex(xs: number[], x: number): number {
  if (xs.length === 0) return -1;
  let lo = 0;
  let hi = xs.length - 1;
  while (lo < hi) {
    const mid = (lo + hi) >> 1;
    if (xs[mid]! < x) lo = mid + 1;
    else hi = mid;
  }
  if (lo > 0 && Math.abs(xs[lo - 1]! - x) <= Math.abs(xs[lo]! - x)) return lo - 1;
  return lo;
}
