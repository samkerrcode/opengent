// The approval view of a `run_command` call: the command as it will run, highlighted, with
// every character that would not show as itself (controls, bidi and zero-width characters,
// spaces other than U+0020, combining marks that could disguise a character) drawn as a
// visible marker, and letters that could pass for ASCII ones underlined. The view is built from text nodes and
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

/** A flagged character: `hidden` is drawn as a boxed marker (`mark` is its label), `mixed`
 *  keeps its glyph (`mark` is the character) and is underlined as a possible look-alike.
 *  `cp` is the code point it stands for either way. */
export type Mark = { mark: string; cp: number; kind: MarkKind };
export type MarkKind = "hidden" | "mixed";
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

/** Combining marks: shown boxed when they could disguise the character before them. */
const MARKS = /\p{M}+/gu;
/** Runs of letters and digits, where Latin and look-alike letters could be mixed. */
const WORDS = /[\p{L}\p{M}\p{N}_]+/gu;
const ASCII_ALNUM = /[A-Za-z0-9]/;
const NON_ASCII_ALNUM = /^[\p{L}\p{N}]$/u;
/** Look-alikes of ASCII in any word: fullwidth forms and mathematical letters and digits. */
const LOOKALIKE = /^[\uff01-\uff5e\u{1d400}-\u{1d7ff}]$/u;
/** Past this many combining marks on one character, the rest are shown boxed. */
const MAX_MARKS = 2;

/** Which characters of `text` to flag, by UTF-16 offset:
 *  - `hidden`: what wouldn't show as itself (`HIDDEN`, but the newline and plain space), and
 *    a combining mark with no base, on an ASCII base, past `MAX_MARKS` on one base, or
 *    enclosing (it can strike through, overlay or ring the character before it);
 *  - `mixed`: a letter or digit outside ASCII in a word that also has ASCII ones (`cаt` with
 *    a Cyrillic `а`), and fullwidth or mathematical look-alikes of ASCII anywhere. */
export function classify(text: string): Map<number, MarkKind> {
  const kinds = new Map<number, MarkKind>();
  HIDDEN.lastIndex = 0;
  for (let m = HIDDEN.exec(text); m; m = HIDDEN.exec(text)) {
    if (m[0] !== "\n" && m[0] !== " ") kinds.set(m.index, "hidden");
  }
  MARKS.lastIndex = 0;
  for (let m = MARKS.exec(text); m; m = MARKS.exec(text)) {
    const before = previous(text, m.index);
    const weakBase = before === null || before.cp < 0x80 || kinds.get(before.at) === "hidden";
    let i = m.index;
    let k = 0;
    for (const ch of m[0]) {
      if (weakBase || k >= MAX_MARKS || /\p{Me}/u.test(ch)) kinds.set(i, "hidden");
      i += ch.length;
      k++;
    }
  }
  WORDS.lastIndex = 0;
  for (let m = WORDS.exec(text); m; m = WORDS.exec(text)) {
    const mixed = ASCII_ALNUM.test(m[0]);
    let i = m.index;
    for (const ch of m[0]) {
      const cp = ch.codePointAt(0)!;
      if (!kinds.has(i) && cp >= 0x80 && ((mixed && NON_ASCII_ALNUM.test(ch)) || LOOKALIKE.test(ch))) {
        kinds.set(i, "mixed");
      }
      i += ch.length;
    }
  }
  return kinds;
}

/** The code point before UTF-16 offset `at` and where it starts, or null at a line's start. */
function previous(text: string, at: number): { cp: number; at: number } | null {
  if (at === 0) return null;
  let start = at - 1;
  const low = text.charCodeAt(start);
  if (start > 0 && low >= 0xdc00 && low <= 0xdfff) {
    const high = text.charCodeAt(start - 1);
    if (high >= 0xd800 && high <= 0xdbff) start--;
  }
  const cp = text.codePointAt(start)!;
  return cp === 0x0a ? null : { cp, at: start };
}

/** `text` with each flagged character split out as a `Mark`. `kinds` and `offset` place
 *  `text` within the string it was classified as (a highlighted run of the command). */
export function markHidden(text: string, kinds = classify(text), offset = 0): CommandNode[] {
  const out: CommandNode[] = [];
  let from = 0;
  let i = 0;
  for (const ch of text) {
    const kind = kinds.get(offset + i);
    if (kind) {
      if (i > from) out.push(text.slice(from, i));
      const cp = ch.codePointAt(0)!;
      out.push({ mark: kind === "hidden" ? markLabel(cp) : ch, cp, kind });
      from = i + ch.length;
    }
    i += ch.length;
  }
  if (from < text.length) out.push(text.slice(from));
  return out;
}

/** The highlighted runs with flagged characters split out; `kinds` is by offset in the
 *  whole command, which the runs, joined, are. */
function withMarks(nodes: SourceNode[], kinds: Map<number, MarkKind>): CommandNode[] {
  let offset = 0;
  const walk = (list: SourceNode[]): CommandNode[] =>
    list.flatMap((n) => {
      if (typeof n !== "string") return [{ cls: n.cls, children: walk(n.children) }];
      const out = markHidden(n, kinds, offset);
      offset += n.length;
      return out;
    });
  return walk(nodes);
}

/** The command highlighted in `language` (plain past the limit), with characters flagged. */
export function commandNodes(command: string, language: string): CommandNode[] {
  return withMarks(highlight(command, language, COMMAND_HIGHLIGHT_LIMIT), classify(command));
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

/** Builds the nodes as DOM: text nodes and `<span>`s, nothing else. A flagged character is a
 *  `span.mark` (boxed label) or `span.mixed` (its own glyph) whose `data-cp` is the hex code
 *  point it stands for. */
export function renderCommand(doc: Document, nodes: CommandNode[]): DocumentFragment {
  const fragment = doc.createDocumentFragment();
  const append = (parent: Node, list: CommandNode[]) => {
    for (const n of list) {
      if (typeof n === "string") {
        parent.appendChild(doc.createTextNode(n));
      } else if ("mark" in n) {
        const span = doc.createElement("span");
        span.className = n.kind === "hidden" ? "mark" : "mixed";
        const hex = n.cp.toString(16).toUpperCase().padStart(4, "0");
        span.dataset.cp = hex;
        span.title = n.kind === "hidden" ? `U+${hex}` : `U+${hex}: not an ASCII letter or digit`;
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
 *  plain text (`language` null), characters flagged either way. */
export function commandView(text: string, language: string | null) {
  return (el: HTMLElement) => {
    const nodes = language === null ? markHidden(text) : commandNodes(text, language);
    el.replaceChildren(renderCommand(el.ownerDocument, nodes));
  };
}
