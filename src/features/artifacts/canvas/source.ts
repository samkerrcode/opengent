// A canvas's Source tab: the model's HTML as inert, highlighted text, built by the shared
// strict highlighter (`$lib/highlight`) from text nodes and spans only.
import { highlight, renderSource, type SourceNode } from "$lib/highlight";

export { parse, renderSource, SPAN_LIMIT, type SourceNode } from "$lib/highlight";

/** Past this many characters the source is shown plain: highlighting would stall the view.
 *  A typical page makes about one highlighted run per five characters; tag-dense ones, up to
 *  one per two (see `SPAN_LIMIT`). */
export const HIGHLIGHT_LIMIT = 200_000;

/** The source split into highlighted runs; their text, joined, is exactly `source`. */
export function highlightSource(source: string): SourceNode[] {
  return highlight(source, "xml", HIGHLIGHT_LIMIT);
}

/** Svelte attachment: fills a `<code>` with the highlighted source. */
export function sourceView(source: string) {
  return (el: HTMLElement) => {
    el.replaceChildren(renderSource(el.ownerDocument, highlightSource(source)));
  };
}
