// Attachment helpers for the UI: what a file is, whether the current model can be sent it,
// and memoized `data:` URLs for thumbnails. Blobs are immutable (content-addressed), so a
// fetched URL never goes stale for a given id.
import { commands } from "$lib/ipc/commands";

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
