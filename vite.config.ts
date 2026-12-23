import { defineConfig } from "vitest/config";
import type { ServerOptions } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { thirdPartyNotices } from "./scripts/notices/vite-plugin.mjs";
import { fileURLToPath } from "node:url";
import { execFileSync } from "node:child_process";

const host = process.env.TAURI_DEV_HOST;
const debug = !!process.env.TAURI_ENV_DEBUG;

const server: ServerOptions = {
  port: 1420,
  strictPort: true,
  host: host || false,
  watch: { ignored: ["**/src-tauri/**", "**/target/**"] },
};
if (host) server.hmr = { protocol: "ws", host, port: 1421 };

// The commit an unreleased build was made from, shown beside its version (src/lib/version.ts).
// Read once when Vite starts, best effort: empty without git, and in release builds
// (OPENGENT_RELEASE_TAG, set by release.yml), which show their tag instead. Never in agent-core's
// build.rs: watching git there would rebuild it on every commit and checkout.
function buildCommit(): string {
  if (process.env.OPENGENT_RELEASE_TAG) return "";
  try {
    const out = execFileSync("git", ["rev-parse", "--short=8", "HEAD"], {
      cwd: fileURLToPath(new URL(".", import.meta.url)),
      encoding: "utf8",
      stdio: ["ignore", "pipe", "ignore"],
      timeout: 5_000,
    }).trim();
    return /^[0-9a-f]{8,40}$/.test(out) ? out : "";
  } catch {
    return "";
  }
}

// https://v2.tauri.app/start/frontend/vite/
export default defineConfig({
  plugins: [svelte(), thirdPartyNotices({ root: fileURLToPath(new URL(".", import.meta.url)) })],
  resolve: {
    alias: {
      $lib: fileURLToPath(new URL("./src/lib", import.meta.url)),
      $features: fileURLToPath(new URL("./src/features", import.meta.url)),
    },
    // Component tests mount Svelte's client build (jsdom), not its server build.
    ...(process.env.VITEST ? { conditions: ["browser"] } : {}),
  },
  define: { "import.meta.env.VITE_BUILD_COMMIT": JSON.stringify(buildCommit()) },
  clearScreen: false,
  server,
  envPrefix: ["VITE_", "TAURI_ENV_*"],
  build: {
    // WebView2 (Chromium) on Windows, WKWebView on macOS 12+.
    target: process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "safari15",
    minify: !debug,
    sourcemap: debug,
  },
  test: {
    include: ["src/**/*.test.ts", "scripts/**/*.test.mjs"],
    environment: "node",
  },
});
