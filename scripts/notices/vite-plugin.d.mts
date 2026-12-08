import type { Plugin } from "vite";

/** Writes the third-party notices after a production build (see notices.mjs). */
export function thirdPartyNotices(options: { root: string }): Plugin;
