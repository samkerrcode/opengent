/// <reference types="svelte" />
/// <reference types="vite/client" />

interface ImportMetaEnv {
  /** "1" only in canvas isolation harness builds (scripts/dev/isolation-harness). */
  readonly VITE_ISOLATION_HARNESS?: string;
}
