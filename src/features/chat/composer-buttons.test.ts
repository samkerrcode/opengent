import { existsSync, readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";

const src = resolve(dirname(fileURLToPath(import.meta.url)), "../..");
const aliases: Record<string, string> = { $features: "features", $lib: "lib" };

/** The Svelte files a component imports, resolved through the `$features`/`$lib` aliases. */
function svelteImports(file: string): string[] {
  const text = readFileSync(file, "utf8");
  return [...text.matchAll(/from\s+["']([^"']+\.svelte)["']/g)].map((m) => {
    const spec = m[1] ?? "";
    const [head = "", ...rest] = spec.split("/");
    const alias = aliases[head];
    return alias ? resolve(src, alias, ...rest) : resolve(dirname(file), spec);
  });
}

/** `Composer.svelte` and every Svelte component it renders, directly or not. */
function composerTree(): string[] {
  const seen = new Set<string>();
  const queue = [resolve(src, "features/chat/Composer.svelte")];
  while (queue.length) {
    const file = queue.pop()!;
    if (seen.has(file) || !existsSync(file)) continue;
    seen.add(file);
    queue.push(...svelteImports(file));
  }
  return [...seen];
}

describe("composer form", () => {
  // Everything here renders inside the composer's <form>, where a <button> without a type
  // is a submit button: clicking it would send the drafted message.
  it("gives every button inside it an explicit type", () => {
    const files = composerTree();
    expect(files.some((f) => f.endsWith("ToolsMenu.svelte"))).toBe(true);
    const untyped = files.flatMap((file) =>
      [...readFileSync(file, "utf8").matchAll(/<button\b(?:=>|[^>])*>/g)]
        .filter(([tag]) => !/\btype=/.test(tag))
        .map(([tag]) => `${file.slice(src.length + 1)}: ${tag.replace(/\s+/g, " ").slice(0, 80)}`),
    );
    expect(untyped).toEqual([]);
  });
});
