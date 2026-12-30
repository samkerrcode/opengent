import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import {
  attachmentKind,
  blankPagesLabel,
  blockedReason,
  charsLabel,
  goesAsPreview,
  importLabel,
  largeLimit,
  mergePending,
  pdfLabel,
  sentLabel,
} from "./attachments";

// Shared with the Rust test `reasons_match_the_ui`, so the two gates can't drift apart.
const reasons = JSON.parse(readFileSync(new URL("./attachment-reasons.json", import.meta.url), "utf8")) as Record<
  string,
  string
>;

const png = { mime: "image/png" };
const pdf = { mime: "application/pdf" };
const source = { mime: "text/x-source" };
const json = { mime: "application/json" };

describe("attachmentKind", () => {
  it("classifies by mime", () => {
    expect(attachmentKind(png)).toBe("image");
    expect(attachmentKind({ mime: "image/webp" })).toBe("image");
    expect(attachmentKind(pdf)).toBe("pdf");
    expect(attachmentKind(source)).toBe("text");
    expect(attachmentKind(json)).toBe("text");
  });
});

describe("blockedReason", () => {
  it("allows everything on a vision model", () => {
    for (const a of [png, pdf, source, json]) expect(blockedReason(a, { images: true })).toBeNull();
  });

  it("blocks images and PDFs, but not text, on a text-only model", () => {
    expect(blockedReason(source, { images: false })).toBeNull();
    expect(blockedReason(json, { images: false })).toBeNull();
    expect(blockedReason(png, { images: false })).toBe(reasons.image);
    expect(blockedReason(pdf, { images: false })).toBe(reasons.pdf);
    expect(Object.keys(reasons).sort()).toEqual(["image", "pdf"]);
  });
});

describe("large text files", () => {
  // Shared with the Rust test `limits_match_the_ui`.
  const cases = JSON.parse(readFileSync(new URL("./attachment-limits.json", import.meta.url), "utf8")) as {
    name: string;
    window: number;
    limit: number;
  }[];

  it("uses the same limits as Rust", () => {
    expect(cases.length).toBeGreaterThan(5);
    for (const c of cases) expect(largeLimit(c.name, c.window), `${c.name} at ${c.window}`).toBe(c.limit);
  });

  it("previews only text over the limit, where the model has tools to read it", () => {
    const file = { name: "a.txt", mime: "text/plain", char_count: 60_001 };
    const reading = { window: 200_000, tools: true };
    expect(goesAsPreview(file, reading)).toBe(true);
    expect(goesAsPreview({ ...file, char_count: 60_000 }, reading)).toBe(false);
    expect(goesAsPreview(file, { ...reading, tools: false })).toBe(false);
    expect(goesAsPreview({ ...file, mime: "application/pdf" }, reading)).toBe(false);
  });

  it("says how a file was sent when that wasn't whole", () => {
    expect(sentLabel({ char_count: 90_000, sent: null })).toBeNull();
    const preview = { form: "preview", path: "inputs/a.txt", lines: 3, text: "a" } as const;
    expect(sentLabel({ char_count: 90_000, sent: preview })?.label).toBe("preview");
    const cut = sentLabel({ char_count: 90_000, sent: { form: "start", chars: 12_345 } });
    expect(cut?.label).toBe("first 12k chars");
    expect(cut?.hint).toContain("12,345 of 90,000");
  });

  it("shortens character counts", () => {
    expect([850, 4_200, 120_000].map(charsLabel)).toEqual(["850 chars", "4.2k chars", "120k chars"]);
  });
});

describe("pdfLabel", () => {
  it("shows the page count", () => {
    expect(pdfLabel(12, 12)).toBe("PDF · 12 pages");
    expect(pdfLabel(1, 1)).toBe("PDF · 1 page");
  });

  it("discloses when only the leading pages are sent", () => {
    expect(pdfLabel(57, 20)).toBe("PDF · pages 1–20 of 57");
  });

  it("falls back when counts are unknown", () => {
    expect(pdfLabel(57)).toBe("PDF · 57 pages");
    expect(pdfLabel(null)).toBe("PDF");
    expect(pdfLabel(undefined, 3)).toBe("PDF");
    expect(pdfLabel(57, null)).toBe("PDF · 57 pages");
  });
});

describe("importLabel", () => {
  it("names the file being rendered and clears when done", () => {
    expect(importLabel({ name: "a.pdf", done: 0, total: 1 })).toBe("Rendering a.pdf…");
    expect(importLabel({ name: "b.pdf", done: 1, total: 3 })).toBe("Rendering b.pdf (2 of 3)…");
    expect(importLabel({ name: null, done: 3, total: 3 })).toBeNull();
  });
});

describe("blankPagesLabel", () => {
  it("is null when no page looks blank", () => {
    expect(blankPagesLabel([])).toBeNull();
    expect(blankPagesLabel(undefined)).toBeNull();
  });

  it("names the blank pages, and shortens long lists", () => {
    expect(blankPagesLabel([1])).toBe("page 1 looks blank");
    expect(blankPagesLabel([2, 5])).toBe("pages 2, 5 look blank");
    expect(blankPagesLabel([1, 2, 3, 4])).toBe("pages 1, 2, 3, 4 look blank");
    expect(blankPagesLabel([1, 2, 3, 4, 9, 12])).toBe("pages 1, 2, 3 and 3 more look blank");
  });
});

describe("mergePending", () => {
  const a = { id: "a", pages: 3 };
  const b = { id: "b", pages: 1 };

  it("adds a new file at the end", () => {
    expect(mergePending([a], b)).toEqual([a, b]);
  });

  it("replaces a file attached again in place, with what Rust returned this time", () => {
    const rerendered = { id: "a", pages: 10 };
    const merged = mergePending([a, b], rerendered);
    expect(merged).toEqual([rerendered, b]);
    expect(merged[0]).toBe(rerendered);
  });
});
