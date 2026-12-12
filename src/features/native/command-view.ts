// The approval view of a `run_command` call: the command as it will run, highlighted, with
// every character that would not show as itself (controls, bidi and zero-width characters,
// spaces other than U+0020) drawn as a visible marker. The view is built from text nodes and
// spans only; joined back (markers as the characters they stand for), it is exactly the
// argument string. Rust (`native/command.rs`) owns the call's validation; this only shows it.
import { highlight, type SourceNode } from "$lib/highlight";
import type { NativeToolsStatus, ToolCallInfo } from "$lib/ipc/commands";
import { isBuiltinCall, RUN_COMMAND } from "./native";

/** Past this many characters a command is shown plain (markers still drawn). */
export const COMMAND_HIGHLIGHT_LIMIT = 20_000;

/** Mirrors `DEFAULT_TIMEOUT_MS` / `MAX_TIMEOUT_MS` in `native/command.rs`. */
const DEFAULT_TIMEOUT_MS = 30_000;
const MAX_TIMEOUT_MS = 600_000;

/** A character shown as a marker: `label` is drawn, `cp` is the code point it stands for. */
export type Mark = { mark: string; cp: number };
export type CommandNode = string | Mark | { cls: string; children: CommandNode[] };

/** A `run_command` call's arguments as the approval view shows them. */
export type CommandArgs = {
  command: string;
  /** The folder it runs in, or null for the chat workspace. */
  workdir: string | null;
  /** An argument the call will be refused for, shown instead of a value. */
  invalidWorkdir: string | null;
  timeout: string;
};

/** The arguments of a built-in `run_command` call with a string command, else null (the
 *  card then shows the raw JSON only). */
export function commandArgs(
  call: Pick<ToolCallInfo, "name" | "tool" | "server" | "arguments">,
  status: Pick<NativeToolsStatus, "name"> | null,
): CommandArgs | null {
  if (!isBuiltinCall(call, status) || call.tool !== RUN_COMMAND) return null;
  const args = call.arguments;
  if (args === null || typeof args !== "object" || Array.isArray(args)) return null;
  const { command, workdir, timeout_ms } = args as Record<string, unknown>;
  if (typeof command !== "string") return null;
  const blank = workdir == null || (typeof workdir === "string" && workdir.trim() === "");
  return {
    command,
    workdir: !blank && typeof workdir === "string" ? workdir : null,
    invalidWorkdir: blank || typeof workdir === "string" ? null : json(workdir),
    timeout: timeoutLabel(timeout_ms),
  };
}

/** The timeout as Rust will apply it (`parse` in `native/command.rs`). */
export function timeoutLabel(value: unknown): string {
  if (value == null) return `${duration(DEFAULT_TIMEOUT_MS)} (default)`;
  if (typeof value === "number" && Number.isInteger(value) && value >= 1 && value <= MAX_TIMEOUT_MS) {
    return duration(value);
  }
  return `Invalid: ${json(value)} (the call will fail)`;
}

function duration(ms: number): string {
  if (ms % 60_000 === 0) return `${ms / 60_000} min`;
  if (ms % 1000 === 0) return `${ms / 1000} s`;
  return `${ms} ms`;
}

function json(v: unknown): string {
  try {
    return JSON.stringify(v) ?? String(v);
  } catch {
    return String(v);
  }
}

/** Characters that don't show as themselves: controls (but the newline), format characters
 *  (bidi controls, zero-width characters, tag characters), every other default-ignorable or
 *  variation selector, spaces other than U+0020, line/paragraph separators, lone surrogates,
 *  the Braille blank, and the control pictures (so one can't pose as a marker). */
const HIDDEN =
  /[\p{Cc}\p{Cf}\p{Cs}\p{Zs}\p{Zl}\p{Zp}\p{Default_Ignorable_Code_Point}\p{Variation_Selector}\u2800\u2400-\u2426]/gu;

/** The marker for `cp`: a control picture for C0 controls and DEL, else its code point. */
export function markLabel(cp: number): string {
  if (cp < 0x20) return String.fromCodePoint(0x2400 + cp);
  if (cp === 0x7f) return "\u2421";
  return `U+${cp.toString(16).toUpperCase().padStart(4, "0")}`;
}

/** `text` with each hidden character split out as a marker. */
export function markHidden(text: string): CommandNode[] {
  const out: CommandNode[] = [];
  let from = 0;
  HIDDEN.lastIndex = 0;
  for (let m = HIDDEN.exec(text); m; m = HIDDEN.exec(text)) {
    const ch = m[0];
    if (ch === "\n" || ch === " ") continue;
    if (m.index > from) out.push(text.slice(from, m.index));
    const cp = ch.codePointAt(0)!;
    out.push({ mark: markLabel(cp), cp });
    from = m.index + ch.length;
  }
  if (from < text.length) out.push(text.slice(from));
  return out;
}

function withMarks(nodes: SourceNode[]): CommandNode[] {
  return nodes.flatMap((n) => (typeof n === "string" ? markHidden(n) : [{ cls: n.cls, children: withMarks(n.children) }]));
}

/** The command highlighted in `language` (plain past the limit), with hidden characters marked. */
export function commandNodes(command: string, language: string): CommandNode[] {
  return withMarks(highlight(command, language, COMMAND_HIGHLIGHT_LIMIT));
}

/** The text the nodes stand for: markers as their characters. */
export function decode(nodes: CommandNode[]): string {
  return nodes
    .map((n) => (typeof n === "string" ? n : "mark" in n ? String.fromCodePoint(n.cp) : decode(n.children)))
    .join("");
}

/** Lines the command runs as (only a newline breaks one; every other break is marked). */
export function lineCount(command: string): number {
  let n = 1;
  for (let i = command.indexOf("\n"); i !== -1; i = command.indexOf("\n", i + 1)) n++;
  return n;
}

/** Builds the nodes as DOM: text nodes and `<span>`s, nothing else. A marker is a
 *  `span.mark` whose `data-cp` is the hex code point it stands for. */
export function renderCommand(doc: Document, nodes: CommandNode[]): DocumentFragment {
  const fragment = doc.createDocumentFragment();
  const append = (parent: Node, list: CommandNode[]) => {
    for (const n of list) {
      if (typeof n === "string") {
        parent.appendChild(doc.createTextNode(n));
      } else if ("mark" in n) {
        const span = doc.createElement("span");
        span.className = "mark";
        const hex = n.cp.toString(16).toUpperCase().padStart(4, "0");
        span.dataset.cp = hex;
        span.title = `U+${hex}`;
        span.textContent = n.mark;
        parent.appendChild(span);
      } else {
        const span = doc.createElement("span");
        span.className = n.cls;
        append(span, n.children);
        parent.appendChild(span);
      }
    }
  };
  append(fragment, nodes);
  return fragment;
}

/** Svelte attachment: fills an element with the command, highlighted in `language`, or with
 *  plain text (`language` null), hidden characters marked either way. */
export function commandView(text: string, language: string | null) {
  return (el: HTMLElement) => {
    const nodes = language === null ? markHidden(text) : commandNodes(text, language);
    el.replaceChildren(renderCommand(el.ownerDocument, nodes));
  };
}
