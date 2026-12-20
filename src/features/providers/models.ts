// What the model picker shows about each model: its context window and whether it can call
// tools. Display only: `ProviderStore::capabilities_for` in Rust decides what a run uses, and
// these mirror it so the picker needs no IPC call per listed model.
import type { DiscoveredModel } from "$lib/generated/bindings/DiscoveredModel";
import type { ProviderConfig } from "$lib/ipc/commands";

type ModelSource = Pick<ProviderConfig, "discovered" | "context_window" | "model_context_windows">;

/** Discovered metadata for a model. Mirrors `discovered_for`: an id with a suffix after its
    last `:` (a Hugging Face router `model:provider` pin or `:fastest` policy) takes what its
    own entry leaves unset from the base id's. */
export function discoveredFor(p: Pick<ProviderConfig, "discovered">, model: string): DiscoveredModel {
  const own = p.discovered[model];
  const colon = model.lastIndexOf(":");
  const base = colon > 0 ? p.discovered[model.slice(0, colon)] : undefined;
  return {
    context_window: own?.context_window ?? base?.context_window ?? null,
    max_output_tokens: own?.max_output_tokens ?? base?.max_output_tokens ?? null,
    vision: own?.vision ?? base?.vision ?? null,
    reasoning: own?.reasoning ?? base?.reasoning ?? null,
    tools: own?.tools ?? base?.tools ?? null,
  };
}

/** The context window runs use: per-model value → provider-wide value → discovered. `null`
    = unknown (runs then assume 8K). */
export function contextWindowFor(p: ModelSource, model: string): number | null {
  return p.model_context_windows[model] ?? p.context_window ?? discoveredFor(p, model).context_window ?? null;
}

/** False when the provider reported that the model can't call tools, so runs offer it none. */
export function callsTools(p: Pick<ProviderConfig, "discovered">, model: string): boolean {
  return discoveredFor(p, model).tools !== false;
}

/** Short token count: `128K`, `1M`. Round decimal values read in decimal units (128000 →
    128K), round binary ones in binary units (131072 → 128K), anything else in decimal. */
export function formatTokens(n: number): string {
  const scaled = (step: number, binary: number) => (n % step !== 0 && n % binary === 0 ? n / binary : n / step);
  const short = (v: number) => String(v >= 10 ? Math.round(v) : Math.round(v * 10) / 10);
  if (n >= 1_000_000) return `${short(scaled(1_000_000, 1_048_576))}M`;
  if (n >= 1000) return `${short(scaled(1000, 1024))}K`;
  return String(n);
}
