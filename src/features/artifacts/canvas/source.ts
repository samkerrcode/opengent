// A canvas's Source tab: the model's HTML as inert, highlighted text. The document is never
// handed to an HTML parser: highlight.js's output (escaped text inside `<span class>`) is
// read by a strict tokenizer here, and the view is built from text nodes and spans only.
// Anything the tokenizer doesn't expect falls back to the plain source.
import hljs from "$lib/hljs";

/** Text, or a highlighted run (`cls` is highlight.js's class list). */
export type SourceNode = string | { cls: string; children: SourceNode[] };

/** Past this many characters the source is shown plain: highlighting would stall the view. */
export const HIGHLIGHT_LIMIT = 200_000;

const ENTITIES: Record<string, string> = { amp: "&", lt: "<", gt: ">", quot: '"', "#x27": "'" };
const TOKEN = /<span class="([a-z0-9_\- ]+)">|<\/span>|&(amp|lt|gt|quot|#x27);|[^<&]+/y;

/** The source split into highlighted runs; their text, joined, is exactly `source`. */
export function highlightSource(source: string): SourceNode[] {
  if (source.length > HIGHLIGHT_LIMIT) return [source];
  let markup: string;
  try {
    markup = hljs.highlight(source, { language: "xml", ignoreIllegals: true }).value;
  } catch {
    return [source];
  }
  const nodes = parse(markup);
  return nodes && textOf(nodes) === source ? nodes : [source];
}

/** highlight.js output → nodes, or null if it holds anything but spans and the five escapes. */
export function parse(markup: string): SourceNode[] | null {
  const root: SourceNode[] = [];
  const open: SourceNode[][] = [];
  let top = root;
  TOKEN.lastIndex = 0;
  while (TOKEN.lastIndex < markup.length) {
    const m = TOKEN.exec(markup);
    if (!m) return null;
    if (m[1] !== undefined) {
      const children: SourceNode[] = [];
      top.push({ cls: m[1], children });
      open.push(top);
      top = children;
    } else if (m[0] === "</span>") {
      const parent = open.pop();
      if (!parent) return null;
      top = parent;
    } else {
      const text = m[2] !== undefined ? (ENTITIES[m[2]] ?? "") : m[0];
      const last = top[top.length - 1];
      if (typeof last === "string") top[top.length - 1] = last + text;
      else top.push(text);
    }
  }
  return open.length === 0 ? root : null;
}

function textOf(nodes: SourceNode[]): string {
  return nodes.map((n) => (typeof n === "string" ? n : textOf(n.children))).join("");
}

/** Builds the nodes as DOM: text nodes and `<span>`s with a class, nothing else. */
export function renderSource(doc: Document, nodes: SourceNode[]): DocumentFragment {
  const fragment = doc.createDocumentFragment();
  const append = (parent: Node, list: SourceNode[]) => {
    for (const n of list) {
      if (typeof n === "string") {
        parent.appendChild(doc.createTextNode(n));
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

/** Svelte attachment: fills a `<code>` with the highlighted source. */
export function sourceView(source: string) {
  return (el: HTMLElement) => {
    el.replaceChildren(renderSource(el.ownerDocument, highlightSource(source)));
  };
}
