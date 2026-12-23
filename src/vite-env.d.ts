/// <reference types="svelte" />
/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** "1" only in canvas isolation harness builds (scripts/dev/isolation-harness). */
  readonly VITE_ISOLATION_HARNESS?: string;
  /** The short commit of an unreleased build, or empty (set by vite.config.ts). */
  readonly VITE_BUILD_COMMIT: string;
}
