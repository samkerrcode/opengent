// Vite plugin: after a production build, writes the third-party notices for exactly what the
// bundle contains (see notices.mjs). Build only; `vite dev` and vitest don't run it.
import { generateNotices } from "./notices.mjs";

/** @param {{ root: string }} options repository root */
export function thirdPartyNotices({ root }) {
  const ids = new Set();
  return {
    name: "opengent:third-party-notices",
    apply: "build",
    generateBundle(_options, bundle) {
      for (const item of Object.values(bundle)) {
        if (item.type === "chunk") {
          for (const id of item.moduleIds ?? Object.keys(item.modules)) ids.add(id);
        } else {
          for (const name of item.originalFileNames ?? []) ids.add(name);
        }
      }
    },
    closeBundle(error) {
      if (error) return; // the build already failed; don't mask its error
      const path = generateNotices({ root, bundleIds: [...ids] });
      this.info?.(`third-party notices written to ${path}`);
    },
  };
}
