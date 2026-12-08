// Third-party notices for release builds (#108).
//
// Lists every third-party component compiled into the desktop app and the CLI, with its license
// texts, in one plain-text file that the bundles ship next to OpenGent's own licenses:
//
// - Rust crates: the normal (not build or dev) dependency graph of every workspace binary, from
//   the committed Cargo.lock via `cargo metadata --locked`, for each release target. The texts
//   are the license files each crate ships.
// - Frontend packages: exactly the npm packages whose modules or assets end up in `dist`, taken
//   from the bundle itself by the Vite plugin in `vite-plugin.mjs` (so the Svelte runtime and the
//   bundler's own helpers are covered although they come from devDependencies, and KaTeX's fonts
//   are covered through their package).
// - Other components that no package manifest describes (the Rust standard library, the SQLite
//   amalgamation, Microsoft's WebView2 loader).
//
// Nothing is fetched beyond what the build already downloads. Generation fails, and with it the
// build, if a component's license is not on the ALLOWED list or no license text can be found.
import { execFileSync } from "node:child_process";
import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const TEXTS = join(here, "texts");

/** Output file, relative to the repository root. Gitignored; mapped into `licenses/` by
 * `scripts/product.mjs`'s Tauri overlay. */
export const NOTICES_FILE = "src-tauri/THIRD-PARTY-NOTICES.txt";

/** First line of the placeholder `scripts/product.mjs` writes so `tauri dev` finds the resource.
 * A release build always replaces it (`npm run build`). */
export const PLACEHOLDER_MARK = "Third-party notices placeholder";

/** Release targets (`.github/workflows/release.yml`): universal macOS and Windows x64. */
export const RUST_TARGETS = ["aarch64-apple-darwin", "x86_64-apple-darwin", "x86_64-pc-windows-msvc"];

// Licenses we can ship under. All are permissive except MPL-2.0, which is file-level copyleft:
// using unmodified MPL files in a larger work is allowed as long as recipients are told where
// the source is, which every entry here does ("Source:"). Anything else (GPL, LGPL, AGPL, a
// custom or missing license) fails generation and needs a decision first.
const ALLOWED = [
  "MIT",
  "MIT-0",
  "Apache-2.0",
  "Apache-2.0 WITH LLVM-exception",
  "BSD-2-Clause",
  "BSD-3-Clause",
  "ISC",
  "Zlib",
  "0BSD",
  "Unlicense",
  "CC0-1.0",
  "Unicode-3.0",
  "Unicode-DFS-2016",
  "BSL-1.0",
  "MPL-2.0",
];
const allowedKey = new Map(ALLOWED.map((id) => [id.toLowerCase(), id]));

// Standard texts used when a package declares a license but ships no license file, in order
// of preference. `{{COPYRIGHT}}` is filled from the package's declared authors.
const TEMPLATES = ["MIT", "Apache-2.0", "BSD-3-Clause", "MPL-2.0"];

// Modules the bundler generates itself (`\0`-prefixed ids), and the package that ships them.
const VIRTUAL = [
  [/^\0rolldown\/runtime/, "rolldown"],
  [/^\0vite\//, "vite"],
  // Babel-style helpers from oxc, embedded in rolldown's native binding.
  [/^\0@oxc-project\+runtime@/, "rolldown"],
];

const LICENSE_FILE = /^(licen[cs]e|copying|copyright|notice|unlicense)([-._ ].*)?$/i;

// ---------------------------------------------------------------------------------------------
// SPDX expressions

/**
 * Parses an SPDX license expression into disjunctive normal form: a list of alternatives, each
 * a list of license ids that all apply. Cargo's legacy `/` separator counts as OR.
 * @param {string} expr
 * @returns {string[][]}
 */
export function parseLicense(expr) {
  const tokens = expr
    .replace(/\//g, " OR ")
    .replace(/([()])/g, " $1 ")
    .split(/\s+/)
    .filter(Boolean);
  let pos = 0;
  const peek = () => tokens[pos]?.toUpperCase();
  const fail = (why) => {
    throw new Error(`invalid license expression ${JSON.stringify(expr)}: ${why}`);
  };
  const or = () => {
    let alts = and();
    while (peek() === "OR") {
      pos++;
      alts = alts.concat(and());
    }
    return alts;
  };
  const and = () => {
    let alts = atom();
    while (peek() === "AND") {
      pos++;
      const right = atom();
      alts = alts.flatMap((a) => right.map((b) => [...a, ...b]));
    }
    return alts;
  };
  const atom = () => {
    const token = tokens[pos++];
    if (token === undefined) fail("unexpected end");
    if (token === "(") {
      const alts = or();
      if (tokens[pos++] !== ")") fail("missing )");
      return alts;
    }
    if (token === ")" || ["AND", "OR", "WITH"].includes(token.toUpperCase())) fail(`unexpected ${token}`);
    if (peek() === "WITH") {
      pos++;
      const exception = tokens[pos++];
      if (exception === undefined) fail("missing exception after WITH");
      return [[`${token} WITH ${exception}`]];
    }
    return [[token]];
  };
  const alts = or();
  if (pos !== tokens.length) fail(`unexpected ${tokens[pos]}`);
  return alts.map((alt) => [...new Set(alt)]);
}

/**
 * The alternatives of `expr` whose licenses are all on the ALLOWED list (ids normalised to
 * their canonical spelling); empty if none is.
 * @param {string} expr
 * @returns {string[][]}
 */
export function allowedAlternatives(expr) {
  return parseLicense(expr)
    .map((alt) => alt.map((id) => allowedKey.get(id.toLowerCase())))
    .filter((alt) => alt.every(Boolean));
}

// ---------------------------------------------------------------------------------------------
// License texts

/** Normalises a license text for output and comparison. */
export function cleanText(text) {
  return text
    .replace(/^﻿/, "")
    .replace(/\r\n?/g, "\n")
    .split("\n")
    .map((line) => line.replace(/\s+$/, ""))
    .join("\n")
    .replace(/^\n+|\n+$/g, "");
}

function readText(path, problems, who) {
  const bytes = readFileSync(path);
  if (bytes.includes(0)) {
    problems.push(`${who}: license file ${path} is not text`);
    return null;
  }
  return cleanText(bytes.toString("utf8"));
}

/** License files shipped in a package directory (a `LICENSES/` folder counts file by file). */
function licenseFiles(dir, extra = []) {
  const found = new Set(extra.map((p) => resolve(dir, p)));
  for (const name of readdirSync(dir)) {
    if (!LICENSE_FILE.test(name) || /\.spdx$/i.test(name)) continue; // SPDX documents are metadata
    const path = join(dir, name);
    if (statSync(path).isDirectory()) {
      for (const inner of readdirSync(path)) {
        if (statSync(join(path, inner)).isFile()) found.add(join(path, inner));
      }
    } else {
      found.add(path);
    }
  }
  return [...found].sort();
}

function template(id) {
  const file = id === "Apache-2.0" ? resolve(here, "../../LICENSE-APACHE") : join(TEXTS, `${id}.txt`);
  return cleanText(readFileSync(file, "utf8"));
}

/** Copyright holders from package metadata, without e-mail addresses. */
export function holders(authors, name) {
  const names = authors
    .map((a) => (typeof a === "string" ? a : a?.name ?? ""))
    .map((a) => a.replace(/<[^>]*>|\([^)]*\)/g, "").trim())
    .filter(Boolean);
  return names.length ? names.join(", ") : `the ${name} authors`;
}

/**
 * Fills in `component.texts` from the package's license files, or from the standard text of
 * one allowed alternative when the package ships none.
 */
function attachTexts(component, dir, alternatives, authors, problems, extraFiles = []) {
  const who = `${component.name} ${component.version}`;
  for (const path of licenseFiles(dir, extraFiles)) {
    if (!existsSync(path)) {
      problems.push(`${who}: declared license file ${path} is missing`);
      continue;
    }
    const text = readText(path, problems, who);
    if (text) component.texts.push({ label: relative(dir, path).split(sep).join("/"), text });
  }
  if (component.texts.length) return;
  const alt = alternatives.find((a) => a.every((id) => TEMPLATES.includes(id)));
  if (!alt) {
    problems.push(`${who}: ships no license file and has no standard text for ${component.license}`);
    return;
  }
  const copyright = `Copyright (c) ${holders(authors, component.name)}`;
  component.note =
    `The package ships no license file; this is the standard text of the license it declares, ` +
    `with the copyright holders it declares.`;
  for (const id of alt) {
    let text = template(id);
    text = text.includes("{{COPYRIGHT}}") ? text.replace("{{COPYRIGHT}}", copyright) : `${copyright}\n\n${text}`;
    component.texts.push({ label: id, text });
  }
}

// ---------------------------------------------------------------------------------------------
// Rust crates

function cargoMetadata(root, target) {
  const out = execFileSync(
    "cargo",
    ["metadata", "--format-version", "1", "--locked", "--filter-platform", target],
    { cwd: root, encoding: "utf8", maxBuffer: 256 * 1024 * 1024, stdio: ["ignore", "pipe", "inherit"] },
  );
  return JSON.parse(out);
}

/**
 * Third-party crates linked into the workspace's binaries on any release target.
 * @returns {{ crates: Map<string, any>, perTarget: Map<string, Set<string>> }}
 */
function rustCrates(root, targets) {
  const crates = new Map();
  const names = new Map();
  for (const target of targets) {
    const meta = cargoMetadata(root, target);
    const packages = new Map(meta.packages.map((p) => [p.id, p]));
    const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
    const members = new Set(meta.workspace_members);
    const roots = meta.workspace_members.filter((id) =>
      packages.get(id).targets.some((t) => t.kind.includes("bin")),
    );
    const seen = new Set();
    const queue = [...roots];
    while (queue.length) {
      const id = queue.pop();
      if (seen.has(id)) continue;
      seen.add(id);
      for (const dep of nodes.get(id).deps) {
        if (dep.dep_kinds.some((k) => k.kind === null)) queue.push(dep.pkg);
      }
    }
    const inTarget = new Set();
    for (const id of seen) {
      if (members.has(id)) continue;
      crates.set(id, packages.get(id));
      inTarget.add(packages.get(id).name);
    }
    names.set(target, inTarget);
  }
  return { crates, perTarget: names };
}

function rustComponents(crates, problems) {
  const out = [];
  for (const pkg of crates.values()) {
    const who = `${pkg.name} ${pkg.version}`;
    const component = {
      name: pkg.name,
      version: pkg.version,
      license: pkg.license ?? "",
      source: [`https://crates.io/crates/${pkg.name}/${pkg.version}`, pkg.repository].filter(Boolean),
      texts: [],
    };
    if (!pkg.license) {
      problems.push(`${who}: no SPDX license in Cargo.toml (license-file only); review it and add it to the allow list`);
      continue;
    }
    let alternatives;
    try {
      alternatives = allowedAlternatives(pkg.license);
    } catch (e) {
      problems.push(`${who}: ${e.message}`);
      continue;
    }
    if (!alternatives.length) {
      problems.push(`${who}: license ${pkg.license} is not on the allow list`);
      continue;
    }
    const extra = pkg.license_file ? [pkg.license_file] : [];
    attachTexts(component, dirname(pkg.manifest_path), alternatives, pkg.authors ?? [], problems, extra);
    out.push(component);
  }
  return out;
}

// ---------------------------------------------------------------------------------------------
// Frontend packages

/**
 * Maps the bundle's module ids and asset source paths to the npm package directories they come
 * from. Files of the repository itself are first-party; anything else fails.
 * @param {string[]} ids module ids and asset `originalFileNames` (absolute or root-relative)
 * @param {string} root repository root
 * @returns {{ dirs: string[], problems: string[] }}
 */
export function bundledPackageDirs(ids, root) {
  const dirs = new Set();
  const problems = [];
  const rootPath = root.split(sep).join("/").replace(/\/$/, "");
  for (const raw of ids) {
    if (raw.startsWith("\0")) {
      const hit = VIRTUAL.find(([pattern]) => pattern.test(raw));
      if (hit) dirs.add(`${rootPath}/node_modules/${hit[1]}`);
      else problems.push(`bundled virtual module ${JSON.stringify(raw.slice(1))} has no known package (scripts/notices/notices.mjs VIRTUAL)`);
      continue;
    }
    let path = raw.split("?")[0].replace(/\\/g, "/");
    if (!/^([a-zA-Z]:)?\//.test(path)) path = `${rootPath}/${path}`;
    const at = path.lastIndexOf("/node_modules/");
    if (at >= 0) {
      const parts = path.slice(at + "/node_modules/".length).split("/");
      const name = parts[0].startsWith("@") ? `${parts[0]}/${parts[1]}` : parts[0];
      dirs.add(`${path.slice(0, at)}/node_modules/${name}`);
    } else if (!path.startsWith(`${rootPath}/`)) {
      problems.push(`bundled file ${path} is outside the repository and node_modules`);
    }
  }
  return { dirs: [...dirs].sort(), problems };
}

/** An npm `repository` value as a browsable URL (`user/repo` and `github:` shorthands included). */
export function repositoryUrl(repository) {
  const url = repository
    .replace(/^(github:)?([\w.-]+\/[\w.-]+)$/, "https://github.com/$2")
    .replace(/^git\+/, "")
    .replace(/^(git|ssh):\/\/(git@)?/, "https://")
    .replace(/\.git$/, "");
  return url;
}

function frontendComponents(dirs, problems) {
  const out = [];
  for (const dir of dirs) {
    const manifest = join(dir, "package.json");
    if (!existsSync(manifest)) {
      problems.push(`${dir}: no package.json`);
      continue;
    }
    const pkg = JSON.parse(readFileSync(manifest, "utf8"));
    const who = `${pkg.name} ${pkg.version}`;
    const license = typeof pkg.license === "string" ? pkg.license : pkg.license?.type ?? "";
    const repository = typeof pkg.repository === "string" ? pkg.repository : pkg.repository?.url;
    const component = {
      name: pkg.name,
      version: pkg.version,
      license,
      source: [
        `https://www.npmjs.com/package/${pkg.name}/v/${pkg.version}`,
        repository && repositoryUrl(repository),
      ].filter(Boolean),
      texts: [],
    };
    let alternatives = [];
    try {
      alternatives = license ? allowedAlternatives(license) : [];
    } catch (e) {
      problems.push(`${who}: ${e.message}`);
      continue;
    }
    if (!alternatives.length) {
      problems.push(`${who}: license ${JSON.stringify(license)} is missing or not on the allow list`);
      continue;
    }
    const authors = [pkg.author, ...(pkg.contributors ?? [])].filter(Boolean);
    attachTexts(component, dir, alternatives, authors, problems);
    out.push(component);
  }
  return out;
}

// ---------------------------------------------------------------------------------------------
// Components no manifest describes

function otherComponents(root, crates, perTarget) {
  const out = [];
  const toolchain = readFileSync(join(root, "rust-toolchain.toml"), "utf8").match(/channel\s*=\s*"([^"]+)"/)?.[1];
  out.push({
    name: "Rust standard library",
    version: toolchain ?? "",
    license: "MIT OR Apache-2.0",
    source: ["https://github.com/rust-lang/rust"],
    note: "Statically linked into every Rust binary. Its own third-party parts are listed in the COPYRIGHT file of the Rust repository.",
    texts: [
      { label: "MIT", text: template("MIT").replace("{{COPYRIGHT}}", "Copyright (c) The Rust Project Contributors") },
      { label: "Apache-2.0", text: template("Apache-2.0") },
    ],
  });
  const sqlite = [...crates.values()].find((p) => p.name === "libsqlite3-sys");
  if (sqlite) {
    const header = join(dirname(sqlite.manifest_path), "sqlite3", "sqlite3.h");
    const version = existsSync(header)
      ? readFileSync(header, "utf8").match(/#define SQLITE_VERSION\s+"([^"]+)"/)?.[1] ?? ""
      : "";
    out.push({
      name: "SQLite",
      version,
      license: "Public domain",
      source: ["https://sqlite.org/", `bundled by libsqlite3-sys ${sqlite.version}`],
      note: "Compiled from the amalgamation that libsqlite3-sys bundles.",
      texts: [
        {
          label: "Notice",
          text:
            "The author disclaims copyright to this source code. In place of a legal notice, here is a blessing:\n\n" +
            "    May you do good and not evil.\n" +
            "    May you find forgiveness for yourself and forgive others.\n" +
            "    May you share freely, never taking more than you give.",
        },
      ],
    });
  }
  const webview2 = [...crates.values()].find((p) => p.name === "webview2-com-sys");
  if (webview2 && perTarget.get("x86_64-pc-windows-msvc")?.has("webview2-com-sys")) {
    out.push({
      name: "Microsoft Edge WebView2 SDK loader (WebView2LoaderStatic.lib)",
      version: "",
      license: "BSD-3-Clause-style (Microsoft.Web.WebView2 NuGet package license)",
      source: ["https://www.nuget.org/packages/Microsoft.Web.WebView2", `bundled by webview2-com-sys ${webview2.version}`],
      note: "Statically linked into the Windows app.",
      texts: [{ label: "LICENSE", text: cleanText(readFileSync(join(TEXTS, "WebView2-SDK.txt"), "utf8")) }],
    });
  }
  return out;
}

// ---------------------------------------------------------------------------------------------
// Output

const RULE = "-".repeat(80);
const BANNER = "#".repeat(80);

function byName(a, b) {
  return a.name.localeCompare(b.name, "en") || a.version.localeCompare(b.version, "en", { numeric: true });
}

/**
 * Renders the notices file. Texts used by more than one component are printed once at the end
 * and referenced by number.
 */
export function render(product, sections) {
  // Texts that differ only in whitespace (line wrapping, indentation) are the same text.
  const key = (text) => text.replace(/\s+/g, " ");
  const counts = new Map();
  for (const { components } of sections) {
    for (const c of components) for (const t of c.texts) counts.set(key(t.text), (counts.get(key(t.text)) ?? 0) + 1);
  }
  /** @type {Map<string, { n: number, text: string }>} */
  const shared = new Map();
  const lines = [];
  const title = `${product.displayName} ${product.version} - third-party notices`;
  lines.push(title, "=".repeat(title.length), "");
  lines.push(
    `${product.displayName} (the desktop app and the ${product.slug} command-line tool) includes the`,
    "third-party software listed below, used under the licenses that follow. The source code of",
    "each component is available from the locations given for it. OpenGent's own licenses and",
    "notice are in LICENSE-MIT, LICENSE-APACHE and NOTICE next to this file.",
    "",
    "Generated from Cargo.lock and package-lock.json by scripts/notices; do not edit.",
    "",
  );
  for (const { title: heading, components } of sections) lines.push(`  ${heading}: ${components.length}`);
  for (const { title: heading, components } of sections) {
    lines.push("", BANNER, heading.toUpperCase(), BANNER);
    for (const c of [...components].sort(byName)) {
      lines.push("", RULE, c.version ? `${c.name} ${c.version}` : c.name, `License: ${c.license}`);
      c.source.forEach((s, i) => lines.push(`${i ? "         " : "Source:  "}${s}`));
      if (c.note) lines.push(`Note:    ${c.note}`);
      for (const t of c.texts) {
        const k = key(t.text);
        if ((counts.get(k) ?? 0) > 1) {
          if (!shared.has(k)) shared.set(k, { n: shared.size + 1, text: t.text });
          const first = t.text.split("\n").find((l) => l.trim())?.trim() ?? "";
          lines.push("", `[${t.label}] See shared license text ${shared.get(k)?.n} below (${first.slice(0, 60)}).`);
        } else {
          lines.push("", `[${t.label}]`, "", t.text);
        }
      }
    }
  }
  if (shared.size) {
    lines.push("", BANNER, "SHARED LICENSE TEXTS", BANNER);
    for (const { n, text } of shared.values()) lines.push("", RULE, `Shared license text ${n}`, RULE, "", text);
  }
  return lines.join("\n") + "\n";
}

/**
 * Generates the notices file for a frontend bundle.
 * @param {{ root: string, bundleIds: string[], targets?: string[], out?: string }} options
 * @returns {string} the path written
 */
export function generateNotices({ root, bundleIds, targets = RUST_TARGETS, out = NOTICES_FILE }) {
  const product = JSON.parse(readFileSync(join(root, "product.json"), "utf8"));
  const problems = [];
  const { crates, perTarget } = rustCrates(root, targets);
  const rust = rustComponents(crates, problems);
  const bundled = bundledPackageDirs(bundleIds, root);
  problems.push(...bundled.problems);
  const frontend = frontendComponents(bundled.dirs, problems);
  if (!frontend.length) problems.push("the frontend bundle contains no npm packages; the bundle ids were not collected");
  if (problems.length) {
    throw new Error(`third-party notices:\n  - ${problems.join("\n  - ")}`);
  }
  const text = render(product, [
    { title: "Rust crates", components: rust },
    { title: "Frontend packages", components: frontend },
    { title: "Other components", components: otherComponents(root, crates, perTarget) },
  ]);
  const path = join(root, out);
  writeFileSync(path, text);
  return path;
}
