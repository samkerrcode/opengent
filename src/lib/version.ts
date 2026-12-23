// How the app shows its version (#245). Rust decides the label (`ProductInfo.label`): a release
// build shows its tag (`0.5.0`, `0.5.1-rc.1`), every other build `<version>+dev`. The label is
// shown as is everywhere, so it can be copied into a report, and nothing here says how the
// build relates to a release: `<version>` is usually the last one, but after `release:prep` it
// is one not yet published. The commit is the frontend's own, read by vite.config.ts and left
// out of release builds.
import type { AppInfo } from "$lib/generated/bindings/AppInfo";
import type { ProductInfo } from "$lib/generated/bindings/ProductInfo";

/** The short commit this frontend was built from, or null. */
export const BUILD_COMMIT: string | null = import.meta.env.VITE_BUILD_COMMIT || null;

/** The sidebar's version text: `v0.5.0`, `v0.5.1-rc.1` or `v0.5.0+dev`. */
export function versionText(product: ProductInfo): string {
  return `v${product.label}`;
}

/** The tooltip of the sidebar's *Unreleased* marker, or null for a release. */
export function unreleasedTitle(product: ProductInfo, commit: string | null): string | null {
  if (product.released) return null;
  return `Unreleased build (${product.label}${commit ? `, commit ${commit}` : ""})`;
}

/** Settings → About → Version: `0.5.0`, or `0.5.0+dev (Unreleased, commit …, debug build)`. */
export function aboutVersion(info: AppInfo, commit: string | null): string {
  const { product } = info;
  const notes: string[] = [];
  if (!product.released) {
    notes.push("Unreleased");
    if (commit) notes.push(`commit ${commit}`);
  }
  if (info.debug_build) notes.push("debug build");
  return notes.length ? `${product.label} (${notes.join(", ")})` : product.label;
}
