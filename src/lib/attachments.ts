// Attachment helpers for the UI: what a file is, whether the current model can be sent it,
// and memoized `data:` URLs for thumbnails. Blobs are immutable (content-addressed), so a
// fetched URL never goes stale for a given id.
import { commands, type SentForm } from "$lib/ipc/commands";

export type AttachmentKind = "text" | "image" | "pdf";

/** How an attachment reaches the model. Mirrors `AttachmentMeta::kind` in Rust. */
export function attachmentKind(a: { mime: string }): AttachmentKind {
  if (a.mime === "application/pdf") return "pdf";
  return a.mime.startsWith("image/") ? "image" : "text";
}

/** Why the model can't be sent this attachment, or null if it can. Mirrors
 * `AttachmentMeta::unusable_reason` in Rust, which is what actually gates a send; both
 * are pinned to `attachment-reasons.json` by their tests. */
export function blockedReason(a: { mime: string }, caps: { images: boolean }): string | null {
  if (caps.images) return null;
  switch (attachmentKind(a)) {
    case "image":
      return "the selected model does not accept image attachments";
    case "pdf":
      return "the selected model does not accept images, and PDFs are sent as page images";
    default:
      return null;
  }
}

/** What decides how a chat's next message sends its text files. */
export interface FileReading {
  /** The smallest context window among the models that may answer. */
  window: number;
  /** They can read files with tools in this chat. */
  tools: boolean;
}

const DATA_EXTENSIONS = new Set(["csv", "tsv", "tab", "json", "jsonl", "ndjson"]);

/** The longest text file sent whole to a model that could read it with tools instead. Mirrors
 * `attachment_forms::large_limit` in Rust, which is what decides; both are pinned to
 * `attachment-limits.json` by their tests. */
export function largeLimit(name: string, window: number): number {
  const dot = name.lastIndexOf(".");
  const data = dot >= 0 && DATA_EXTENSIONS.has(name.slice(dot + 1).toLowerCase());
  return Math.max(2_200, Math.min(data ? 20_000 : 60_000, Math.floor(window / 4) * 3));
}

/** Whether a file about to be sent is large enough to go as a preview, unless the user wants
 * it in full. Several files that are too much together can become previews too; the sent
 * message shows what happened (`sentLabel`). */
export function goesAsPreview(a: { name: string; mime: string; char_count: number }, reading: FileReading): boolean {
  return reading.tools && attachmentKind(a) === "text" && a.char_count > largeLimit(a.name, reading.window);
}

/** A number of characters, short: `850 chars`, `4.2k chars`, `120k chars`. */
export function charsLabel(n: number): string {
  return n >= 1000 ? `${(n / 1000).toFixed(n >= 10000 ? 0 : 1)}k chars` : `${n} chars`;
}

/** Chip text and tooltip for a text file that wasn't sent whole, or null if it was. */
export function sentLabel(a: { char_count: number; sent: SentForm | null }): { label: string; hint: string } | null {
  if (!a.sent) return null;
  const total = a.char_count.toLocaleString("en-US");
  if (a.sent.form === "preview") {
    return {
      label: "preview",
      hint: `The model was sent a preview of this file (${total} characters) and can read the rest with its tools.`,
    };
  }
  const chars = a.sent.chars.toLocaleString("en-US");
  return {
    label: `first ${charsLabel(a.sent.chars)}`,
    hint: `Only the first ${chars} of ${total} characters were sent: the rest didn't fit.`,
  };
}

/** Chip label for a PDF: `PDF · 12 pages`, or `PDF · pages 1–20 of 57` when only the
 * leading `shown` pages are sent. `shown` of 0 means "not known" (e.g. a message sent
 * before the count was recorded). */
export function pdfLabel(pageCount: number | null | undefined, shown: number | null = 0): string {
  if (!pageCount) return "PDF";
  if (shown && shown < pageCount) return `PDF · pages 1–${shown} of ${pageCount}`;
  return `PDF · ${pageCount} ${pageCount === 1 ? "page" : "pages"}`;
}

/** Short chip text for a PDF whose rendered pages came out (almost) all white, or null if
 * none did: such a page is empty, or the PDF renderer could not draw it (#69). */
export function blankPagesLabel(blankPages: readonly number[] | undefined): string | null {
  const pages = blankPages ?? [];
  if (pages.length === 0) return null;
  if (pages.length === 1) return `page ${pages[0]} looks blank`;
  const shown = pages.length > 4 ? `${pages.slice(0, 3).join(", ")} and ${pages.length - 3} more` : pages.join(", ");
  return `pages ${shown} look blank`;
}

/** The full warning behind `blankPagesLabel`: its tooltip, and read out with it. */
export const BLANK_PAGES_HINT =
  "The page may be empty, or the PDF renderer may have failed to draw what is on it. Check the PDF before " +
  "sending; if content is missing, attach a screenshot of the page instead.";

/** Thumbnail URLs by attachment id (`attachmentDataUrl`). */
const cache = new Map<string, Promise<string | null>>();

/** `pending` with `a` added at the end, or in place of the entry with the same id. Rust
 * keeps a PDF's id when it renders the file again (an earlier import cut short, or an app
 * update), so the entry's page count and warnings may have changed, and so may its
 * thumbnail. */
export function mergePending<T extends { id: string }>(pending: readonly T[], a: T): T[] {
  const at = pending.findIndex((p) => p.id === a.id);
  if (at < 0) return [...pending, a];
  cache.delete(a.id);
  return pending.map((p, i) => (i === at ? a : p));
}

/** Thumbnail source for an image attachment, or a small image of a PDF's page 1. */
export function attachmentDataUrl(id: string): Promise<string | null> {
  let p = cache.get(id);
  if (!p) {
    p = commands.attachmentDataUrl(id).catch(() => null);
    cache.set(id, p);
  }
  return p;
}

/** Composer status while picked or dropped PDFs are rendered. */
export function importLabel(p: { name: string | null; done: number; total: number }): string | null {
  if (p.name === null) return null;
  return p.total > 1 ? `Rendering ${p.name} (${p.done + 1} of ${p.total})…` : `Rendering ${p.name}…`;
}
