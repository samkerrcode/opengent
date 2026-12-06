// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import { HIGHLIGHT_LIMIT, highlightSource, parse, renderSource, type SourceNode } from "./source";

const hostile = `<!doctype html>
<style>body{background:url(x)}</style>
<p class="x" data-a='q'>a &amp; b &lt;i&gt;</p>
<script>document.title = "<b>owned</b>"; alert('1')</script>
<img src=x onerror="alert(1)"><iframe src="https://example.com"></iframe>
<a href="javascript:alert(1)">link</a>`;

const text = (nodes: SourceNode[]): string =>
  nodes.map((n) => (typeof n === "string" ? n : text(n.children))).join("");

function render(source: string): HTMLElement {
  const code = document.createElement("code");
  code.appendChild(renderSource(document, highlightSource(source)));
  return code;
}

describe("canvas source", () => {
  it("highlights the page without losing or changing a character", () => {
    const nodes = highlightSource(hostile);
    expect(text(nodes)).toBe(hostile);
    expect(nodes.some((n) => typeof n !== "string")).toBe(true);
  });

  it("builds only text and spans: the page's markup stays text", () => {
    const code = render(hostile);
    expect(code.textContent).toBe(hostile);
    const tags = new Set([...code.querySelectorAll("*")].map((el) => el.tagName));
    expect([...tags]).toEqual(["SPAN"]);
    for (const span of code.querySelectorAll("span")) {
      expect(span.getAttributeNames()).toEqual(["class"]);
    }
    expect(code.querySelector(".hljs-tag")).not.toBeNull();
  });

  it("reads only spans and the five escapes from highlighter output", () => {
    expect(parse('<span class="hljs-tag">&lt;b&gt;</span> &amp;&quot;&#x27;')).toEqual([
      { cls: "hljs-tag", children: ["<b>"] },
      " &\"'",
    ]);
    expect(parse("<b>x</b>")).toBeNull();
    expect(parse('<span class="a" onclick="x">x</span>')).toBeNull();
    expect(parse("&nbsp;")).toBeNull();
    expect(parse('<span class="a">x')).toBeNull();
    expect(parse("x</span>")).toBeNull();
  });

  it("gives up past the span limit", () => {
    const two = '<span class="a">x</span><span class="b">y</span>';
    expect(parse(two, 2)).toEqual([
      { cls: "a", children: ["x"] },
      { cls: "b", children: ["y"] },
    ]);
    expect(parse(two, 1)).toBeNull();
  });

  it("shows a tag-dense page under the size limit plain", () => {
    const dense = "<p>x</p>".repeat(HIGHLIGHT_LIMIT / 8 - 1);
    expect(highlightSource(dense)).toEqual([dense]);
  });

  it("shows a very large page plain", () => {
    const big = "<p>x</p>".repeat(HIGHLIGHT_LIMIT / 8 + 1);
    expect(highlightSource(big)).toEqual([big]);
    expect(render(big).children).toHaveLength(0);
  });
});
