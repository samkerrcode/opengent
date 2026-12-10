// Focus handling as Svelte actions/attachments. `trapFocus` is for modal dialogs: Tab and
// Shift+Tab cycle within the dialog, and focus returns to whatever had it before the dialog
// opened once it goes away. `containFocus` is for a panel laid over part of the page (a
// maximized canvas): the same cycling, and focus that lands in the covered part comes back.

// `iframe` so a panel holding a frame can tab into it (dialogs have none).
const FOCUSABLE = "a[href], button, input, select, textarea, summary, iframe, [tabindex]";

function tabbable(el: HTMLElement, root: HTMLElement): boolean {
  if (el.tabIndex < 0 || (el as HTMLButtonElement).disabled) return false;
  if (el.closest("[hidden], [inert], details:not([open]) > :not(summary)")) return false;
  if (getComputedStyle(el).visibility === "hidden") return false;
  for (let n: HTMLElement | null = el; n && n !== root; n = n.parentElement) {
    if (getComputedStyle(n).display === "none") return false;
  }
  return true;
}

/** The first and last tabbable controls, checking from each end only as far as needed. */
function ends(root: HTMLElement): [HTMLElement, HTMLElement] | null {
  const all = root.querySelectorAll<HTMLElement>(FOCUSABLE);
  let i = 0;
  while (i < all.length && !tabbable(all[i]!, root)) i++;
  if (i === all.length) return null;
  let j = all.length - 1;
  while (j > i && !tabbable(all[j]!, root)) j--;
  return [all[i]!, all[j]!];
}

/** Wraps Tab / Shift+Tab around `node`'s ends; from outside it, Tab goes back in. */
function cycleTab(node: HTMLElement, e: KeyboardEvent) {
  if (e.key !== "Tab") return;
  const found = ends(node);
  if (!found) {
    e.preventDefault();
    node.focus();
    return;
  }
  const [first, last] = found;
  const active = document.activeElement;
  const inside = node.contains(active) && active !== node;
  if (e.shiftKey && (!inside || active === first)) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && (!inside || active === last)) {
    e.preventDefault();
    first.focus();
  }
}

export function trapFocus(node: HTMLElement) {
  const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
  if (!node.contains(document.activeElement)) node.focus();

  const onKeydown = (e: KeyboardEvent) => cycleTab(node, e);
  // On the document, not the dialog: focus falls to <body> when the focused control is
  // removed or disabled, and Tab from there must come back in rather than reach the page.
  document.addEventListener("keydown", onKeydown);
  return {
    destroy() {
      document.removeEventListener("keydown", onKeydown);
      // Another dialog may have taken focus already (e.g. Settings → Providers).
      const active = document.activeElement;
      if (previous?.isConnected && (!active || active === document.body || node.contains(active))) previous.focus();
    },
  };
}

/**
 * Keeps keyboard focus out of the part of the page `node` covers (`covered`, which contains
 * it) — a Svelte attachment factory. Tab cycles within `node`, and focus landing elsewhere in
 * `covered` is sent back to its first control: Tab out of the end of an iframe moves focus on
 * without the page seeing a key. Focus outside `covered` (the sidebar, a dialog, a menu) is
 * left alone, and while `paused()` (a dialog is up) Tab is the dialog's. Doesn't move focus
 * on entry or exit; the caller does.
 */
export function containFocus(covered: () => HTMLElement | null, paused: () => boolean = () => false) {
  return (node: HTMLElement) => {
    const onKeydown = (e: KeyboardEvent) => {
      if (!paused()) cycleTab(node, e);
    };
    const onFocusin = (e: FocusEvent) => {
      const target = e.target as Node | null;
      const area = covered();
      if (paused() || !target || !area?.contains(target) || node.contains(target)) return;
      const found = ends(node);
      (found ? found[0] : node).focus();
    };
    document.addEventListener("keydown", onKeydown);
    document.addEventListener("focusin", onFocusin);
    return () => {
      document.removeEventListener("keydown", onKeydown);
      document.removeEventListener("focusin", onFocusin);
    };
  };
}
