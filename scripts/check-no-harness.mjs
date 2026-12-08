// Fails if any given file (or any file under a given folder) contains the canvas isolation
// harness: its command names are compiled into the binary with the `isolation-harness`
// feature (including by `--all-features`), and into the frontend bundle with
// VITE_ISOLATION_HARNESS=1. Run on release builds; see scripts/dev/isolation-harness/README.md.
//
// usage: node scripts/check-no-harness.mjs <file or folder>...
import { readdirSync, readFileSync, statSync } from "node:fs";
import { join } from "node:path";

const MARKERS = ["harness_canary", "harness_preflight", "harness_config"].map((m) => Buffer.from(m));

const paths = process.argv.slice(2);
if (paths.length === 0) {
  console.error("usage: node scripts/check-no-harness.mjs <file or folder>...");
  process.exit(2);
}

const files = [];
function walk(path) {
  const stat = statSync(path, { throwIfNoEntry: false });
  if (!stat) {
    console.error(`check-no-harness: ${path} does not exist`);
    process.exit(2);
  }
  if (stat.isDirectory()) {
    for (const name of readdirSync(path)) walk(join(path, name));
  } else if (stat.isFile()) {
    files.push(path);
  }
}
paths.forEach(walk);
if (files.length === 0) {
  // Nothing scanned would pass vacuously.
  console.error("check-no-harness: no files to check");
  process.exit(2);
}

const found = [];
for (const file of files) {
  const bytes = readFileSync(file);
  for (const marker of MARKERS) {
    if (bytes.includes(marker)) found.push(`${file}: ${marker}`);
  }
}
if (found.length) {
  console.error("The canvas isolation harness is in this build (it must never ship):\n" + found.join("\n"));
  process.exit(1);
}
console.log(`check-no-harness: ${files.length} files, no harness`);
