import type { AssistantTurn } from "$lib/state/run-reducer";

/** Whether a token limit (the output limit or, on many local servers, the context window) ended the reply. */
export function isCutOff(turn: Pick<AssistantTurn, "stopReason">): boolean {
  return turn.stopReason === "max_tokens" || turn.stopReason === "truncated_tool_call";
}

/** Whether a limit of the app stopped the reply, so that it can be continued. */
export function isContinuable(turn: Pick<AssistantTurn, "stopReason">): boolean {
  return turn.stopReason === "step_limit" || turn.stopReason === "time_limit";
}

/**
 * What a cut-off reply lost, as one short sentence, or null when the headline says enough:
 * a dropped tool call, or a last step that produced only reasoning. Text from a step before
 * the last tool call doesn't count — it isn't the answer to what came after.
 */
export function cutOffDetail(turn: Pick<AssistantTurn, "stopReason" | "segments">): string | null {
  if (turn.stopReason === "truncated_tool_call") return "A tool call was cut off and not run.";
  if (!isCutOff(turn)) return null;
  let thinking = false;
  for (const s of [...turn.segments].reverse()) {
    if (s.kind === "tool") break;
    if (!s.text.trim()) continue;
    if (s.kind === "text") return null;
    thinking = true;
  }
  return thinking ? "The model was still thinking when it was cut off." : null;
}
