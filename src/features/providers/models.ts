// What the model picker shows about each model: its context window and whether it can call
// tools. Display only: `ProviderStore::capabilities_for` in Rust decides what a run uses, and
// these mirror it so the picker needs no IPC call per listed model.
import type { DiscoveredModel } from "$lib/generated/bindings/DiscoveredModel";
import type { ProviderConfig } from "$lib/ipc/commands";

type ModelSource = Pick<ProviderConfig, "discovered" | "models" | "context_window" | "model_context_windows">;

/** Discovered metadata for a model. Mirrors `discovered_for`: a listed model has only its own
    entry; an unlisted id whose part before the last `:` was reported on (a Hugging Face router
    `model:provider` pin or `:fastest` policy, an OpenRouter `:online` variant) takes what its
    own entry leaves unset from the base model's. */
export function discoveredFor(p: Pick<ProviderConfig, "discovered" | "models">, model: string): DiscoveredModel {
  const own = p.discovered[model];
  const colon = model.lastIndexOf(":");
  const reported = colon > 0 ? p.discovered[model.slice(0, colon)] : undefined;
  const base = reported && !p.models.includes(model) ? reported : undefined;
  return {
    context_window: own?.context_window ?? base?.context_window ?? null,
    max_output_tokens: own?.max_output_tokens ?? base?.max_output_tokens ?? null,
    vision: own?.vision ?? base?.vision ?? null,
    reasoning: own?.reasoning ?? base?.reasoning ?? null,
    tools: own?.tools ?? base?.tools ?? null,
  };
}

/** What the picker shows for a model, resolved once per row. `contextWindow`: the window runs
    use, per-model value → provider-wide value → discovered; `null` = unknown (runs then
    assume 8K). `callsTools`: false when the provider reported that the model can't call
    tools, so runs offer it none. */
export function modelFacts(p: ModelSource, model: string): { contextWindow: number | null; callsTools: boolean } {
  const d = discoveredFor(p, model);
  return {
    contextWindow: p.model_context_windows[model] ?? p.context_window ?? d.context_window ?? null,
    callsTools: d.tools !== false,
  };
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
