// How the app shows its version (#245). Rust decides the label (`ProductInfo.label`): a release
// build shows its tag (`0.5.0`, `0.5.1-rc.1`), every other build `<version>+dev`. The commit
// is the frontend's own, read by vite.config.ts and left out of release builds.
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
  return `Unreleased build, after ${product.version}${commit ? ` (commit ${commit})` : ""}`;
}

/** Settings → About → Version: the label, or `Unreleased (after 0.5.0, commit …, debug build)`. */
export function aboutVersion(info: AppInfo, commit: string | null): string {
  const { product } = info;
  if (product.released) return product.label + (info.debug_build ? " (debug build)" : "");
  const notes = [`after ${product.version}`];
  if (commit) notes.push(`commit ${commit}`);
  if (info.debug_build) notes.push("debug build");
  return `Unreleased (${notes.join(", ")})`;
}
