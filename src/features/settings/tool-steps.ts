// Tool-step limits per reply. The authority is Rust (`settings::MAX_TOOL_STEPS`,
// `settings::UNATTENDED_TOOL_STEPS`, `settings::resolve_tool_steps`); these mirror it for
// input bounds and help text only.
export const MAX_TOOL_STEPS = 100;
export const UNATTENDED_TOOL_STEPS = 8;

// Time limit for scheduled runs in minutes, 0 = none (`settings::MAX_SCHEDULED_RUN_MINUTES`).
export const MAX_SCHEDULED_RUN_MINUTES = 1440;

/** A whole number in 0..=MAX_SCHEDULED_RUN_MINUTES, or null when the input isn't one. */
export function parseScheduledRunMinutes(value: string): number | null {
  const text = value.trim();
  const n = Number(text);
  return text !== "" && Number.isInteger(n) && n >= 0 && n <= MAX_SCHEDULED_RUN_MINUTES ? n : null;
}

/** A whole number in 1..=MAX_TOOL_STEPS, or null when the input isn't one. */
export function parseToolSteps(value: unknown): number | null {
  const n = typeof value === "number" ? value : Number(String(value ?? "").trim());
  return Number.isInteger(n) && n >= 1 && n <= MAX_TOOL_STEPS ? n : null;
}
