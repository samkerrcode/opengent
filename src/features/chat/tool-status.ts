import type { ArtifactToolsStatus, NativeToolsStatus } from "$lib/ipc/commands";
import { isBuiltinCall } from "$features/native/native";
import { isTerminal, type AssistantTurn, type WritingCall } from "$lib/state/run-reducer";

/** What a tool call's card is headed with. */
export function toolTitle(call: WritingCall): string {
  if (call.name === "find_tools") return "find_tools — search available tools";
  // Not a tool of this run, or a name still arriving in pieces: there is only the one name.
  if (call.server === null && call.name === call.tool) return call.name;
  return `${call.server ?? call.name} · ${call.tool}`;
}

/** Built-in tools whose arguments are the thing being made, so writing them is the work. */
const NATIVE_LABELS: Partial<Record<string, string>> = {
  write_file: "Writing file…",
  edit_file: "Editing file…",
  run_command: "Writing command…",
};
const ARTIFACT_LABELS: Partial<Record<string, string>> = {
  show_canvas: "Creating canvas…",
  show_chart: "Creating chart…",
};

/** The status shown while the model writes `call`. Only the tool is known by then, not what it
 * is called with. A connection's tool never gets a built-in's label, whatever its name. */
export function writingLabel(
  call: WritingCall,
  native: Pick<NativeToolsStatus, "name"> | null,
  artifacts: Pick<ArtifactToolsStatus, "name"> | null,
): string {
  const own =
    isBuiltinCall(call, native) ? NATIVE_LABELS[call.tool]
    : isBuiltinCall(call, artifacts) ? ARTIFACT_LABELS[call.tool]
    : undefined;
  return own ?? `Preparing ${toolTitle(call)}…`;
}

/** Whether the reply shows nothing of what the model is doing, so it needs a waiting sign:
 * before the first answer or tool call, and after a tool's result until the model goes on. */
export function waitingForModel(turn: Pick<AssistantTurn, "phase" | "segments" | "writing">): boolean {
  if (isTerminal(turn.phase) || turn.writing) return false;
  if (turn.phase === "generating" && turn.segments.at(-1)?.kind === "tool") return true;
  return !turn.segments.some((s) => s.kind === "tool" || (s.kind === "text" && s.text !== ""));
}
