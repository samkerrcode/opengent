// Synchronous platform check for shortcut handling and hints, before `get_app_info` returns.
export const isMac = typeof navigator !== "undefined" && /Mac/.test(navigator.userAgent);

/** Prefix for shortcut hints: `⌘N` on macOS, `Ctrl+N` elsewhere. */
export const modKey = isMac ? "⌘" : "Ctrl+";

/** Windows: `run_command` runs PowerShell there, bash elsewhere. */
export const isWindows = typeof navigator !== "undefined" && /Windows/.test(navigator.userAgent);
