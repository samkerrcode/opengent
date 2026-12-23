// Checks what agent-core's build.rs makes of OPENGENT_RELEASE_TAG, as cargo really runs it:
// unset, empty, a release, a candidate, a tag of another version (the build must fail), then
// unset again, which proves cargo reruns the build script when the variable changes
// (`rerun-if-env-changed`) instead of keeping a release label. `cargo check` of agent-core
// only, so it builds no binaries; it reads the PRODUCT_* values from cargo's
// `build-script-executed` message. The tag rule itself is unit-tested (release-tags.json).
// Usage: node scripts/check-release-label.mjs
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const version = JSON.parse(readFileSync(resolve(root, "product.json"), "utf8")).version;
const [major, minor, patch] = version.split(".").map(Number);
const other = `${major}.${minor}.${patch + 1}`;
const VAR = "OPENGENT_RELEASE_TAG";

/** The build script's PRODUCT_LABEL and PRODUCT_RELEASED with `tag` (undefined = unset). */
function build(tag) {
  const env = { ...process.env };
  delete env[VAR];
  if (tag !== undefined) env[VAR] = tag;
  const run = spawnSync(
    "cargo",
    ["check", "-p", "agent-core", "--locked", "--message-format=json"],
    { cwd: root, env, encoding: "utf8", maxBuffer: 256 * 1024 * 1024 },
  );
  if (run.error) throw run.error;
  let out = null;
  for (const line of run.stdout.split("\n")) {
    if (!line.startsWith("{")) continue;
    const message = JSON.parse(line);
    // `path+file:///…/crates/agent-core#0.5.0` (older cargo: `agent-core 0.5.0 (path+file://…)`).
    if (message.reason !== "build-script-executed") continue;
    if (!/(^|\/)agent-core([#@ ]|$)/.test(message.package_id)) continue;
    const vars = Object.fromEntries(message.env);
    out = { label: vars.PRODUCT_LABEL, released: vars.PRODUCT_RELEASED === "1" };
  }
  return { ok: run.status === 0, out, stderr: run.stderr };
}

const cases = [
  ["unset", undefined, { label: `${version}+dev`, released: false }],
  ["empty", "", { label: `${version}+dev`, released: false }],
  [`v${version}`, `v${version}`, { label: version, released: true }],
  [`v${version}-rc.1`, `v${version}-rc.1`, { label: `${version}-rc.1`, released: true }],
  [`v${other} (another version)`, `v${other}`, "does not match product.json version"],
  ["unset again", undefined, { label: `${version}+dev`, released: false }],
];

let failed = false;
for (const [name, tag, want] of cases) {
  const got = build(tag);
  let problem = null;
  if (typeof want === "string") {
    if (got.ok) problem = "the build passed; it must fail";
    else if (!got.stderr.includes(want)) problem = `failed without "${want}":\n${got.stderr}`;
  } else if (!got.ok) {
    problem = `the build failed:\n${got.stderr}`;
  } else if (JSON.stringify(got.out) !== JSON.stringify(want)) {
    problem = `got ${JSON.stringify(got.out)}, want ${JSON.stringify(want)}`;
  }
  if (problem) {
    failed = true;
    console.error(`::error::${VAR} ${name}: ${problem}`);
  } else {
    console.log(`ok   ${VAR} ${name}`);
  }
}
process.exit(failed ? 1 : 0);
