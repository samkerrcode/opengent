// Number labels for axes, tooltips and the data table.

const UNITS: [number, string][] = [
  [1e12, "T"],
  [1e9, "B"],
  [1e6, "M"],
  [1e3, "k"],
];

/** A short axis label: 1200 → "1.2k", 0.25 → "0.25". `step` (the tick step) bounds decimals. */
export function compact(v: number, step?: number): string {
  if (!Number.isFinite(v)) return "";
  const abs = Math.abs(v);
  for (const [n, suffix] of UNITS) {
    if (abs >= n) return trim((v / n).toFixed(abs / n >= 100 ? 0 : 1)) + suffix;
  }
  const decimals = step !== undefined && step > 0 ? Math.min(6, Math.max(0, -Math.floor(Math.log10(step)))) : 2;
  return trim(v.toFixed(decimals));
}

/** Below this magnitude a full value is written in scientific notation. */
const SCIENTIFIC_BELOW = 1e-6;

/**
 * A full value for tooltips and the table: grouped digits, at least 4 decimals and at least 6
 * significant digits, so a small or high-precision value never rounds to 0 or to its
 * neighbour; below 1e-6, scientific notation. The model's summary (Rust `chart::number`)
 * uses the same digits.
 */
export function full(v: number): string {
  if (!Number.isFinite(v)) return "";
  const abs = Math.abs(v);
  if (abs === 0) return "0";
  if (abs < SCIENTIFIC_BELOW) {
    const [mantissa, exp] = v.toExponential(5).split("e");
    return `${trim(mantissa!)}e${Number(exp)}`;
  }
  const decimals = Math.min(12, Math.max(4, 5 - Math.floor(Math.log10(abs))));
  return v.toLocaleString("en-US", { maximumFractionDigits: decimals });
}

/** A value with its unit (`12 %`, `3.5 USD`). */
export function withUnit(text: string, unit: string | null | undefined): string {
  return unit ? `${text} ${unit}` : text;
}

function trim(s: string): string {
  return s.includes(".") ? s.replace(/\.?0+$/, "") : s;
}
