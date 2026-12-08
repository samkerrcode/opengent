import { describe, expect, it } from "vitest";
import {
  allowedAlternatives,
  bundledPackageDirs,
  cleanText,
  holders,
  parseLicense,
  render,
  repositoryUrl,
} from "./notices.mjs";

describe("parseLicense", () => {
  it("expands AND over OR into alternatives", () => {
    expect(parseLicense("(MIT OR Apache-2.0) AND Unicode-3.0")).toEqual([
      ["MIT", "Unicode-3.0"],
      ["Apache-2.0", "Unicode-3.0"],
    ]);
  });

  it("reads Cargo's legacy slash as OR", () => {
    expect(parseLicense("MIT/Apache-2.0")).toEqual([["MIT"], ["Apache-2.0"]]);
  });

  it("keeps WITH exceptions on their license", () => {
    expect(parseLicense("Apache-2.0 WITH LLVM-exception OR MIT")).toEqual([
      ["Apache-2.0 WITH LLVM-exception"],
      ["MIT"],
    ]);
  });

  it("rejects malformed expressions", () => {
    expect(() => parseLicense("(MIT OR")).toThrow(/invalid license expression/);
    expect(() => parseLicense("MIT AND")).toThrow(/invalid license expression/);
    expect(() => parseLicense("MIT Apache-2.0")).toThrow(/invalid license expression/);
  });
});

describe("allowedAlternatives", () => {
  it("accepts an expression with one allowed alternative", () => {
    expect(allowedAlternatives("MIT OR Apache-2.0 OR LGPL-2.1-or-later")).toEqual([["MIT"], ["Apache-2.0"]]);
  });

  it("normalises the case of ids", () => {
    expect(allowedAlternatives("mit")).toEqual([["MIT"]]);
  });

  it("rejects copyleft and unknown licenses", () => {
    expect(allowedAlternatives("GPL-3.0-only")).toEqual([]);
    expect(allowedAlternatives("MIT AND LGPL-2.1-only")).toEqual([]);
    expect(allowedAlternatives("SEE LICENSE IN EULA.txt".replace(/ /g, "-"))).toEqual([]);
  });
});

describe("bundledPackageDirs", () => {
  const root = "/repo";

  it("maps modules and assets to their packages", () => {
    const { dirs, problems } = bundledPackageDirs(
      [
        "/repo/node_modules/svelte/src/internal/client/index.js",
        "/repo/node_modules/@tauri-apps/api/core.js",
        "/repo/node_modules/katex/dist/katex.min.css",
        "node_modules/katex/dist/fonts/KaTeX_Main-Regular.woff2",
        "/repo/node_modules/a/node_modules/b/index.js",
        "/repo/src/App.svelte?svelte&type=style&lang.css",
        "index.html",
      ],
      root,
    );
    expect(problems).toEqual([]);
    expect(dirs).toEqual([
      "/repo/node_modules/@tauri-apps/api",
      "/repo/node_modules/a/node_modules/b",
      "/repo/node_modules/katex",
      "/repo/node_modules/svelte",
    ]);
  });

  it("handles Windows paths", () => {
    const { dirs, problems } = bundledPackageDirs(["C:\\repo\\node_modules\\dompurify\\dist\\purify.es.mjs"], "C:\\repo");
    expect(problems).toEqual([]);
    expect(dirs).toEqual(["C:/repo/node_modules/dompurify"]);
  });

  it("maps known bundler modules and refuses unknown ones", () => {
    const { dirs, problems } = bundledPackageDirs(
      ["\0rolldown/runtime.js", "\0vite/modulepreload-polyfill.js", "\0@oxc-project+runtime@0.156.0/helpers/esm/typeof.js", "\0mystery"],
      root,
    );
    expect(dirs).toEqual(["/repo/node_modules/rolldown", "/repo/node_modules/vite"]);
    expect(problems).toHaveLength(1);
    expect(problems[0]).toMatch(/mystery/);
  });

  it("refuses files outside the repository", () => {
    const { problems } = bundledPackageDirs(["/elsewhere/lib.js"], root);
    expect(problems).toHaveLength(1);
  });
});

describe("metadata helpers", () => {
  it("drops e-mail addresses from authors", () => {
    expect(holders(["Ada <ada@example.com>", { name: "Bob (https://bob.example)" }], "x")).toBe("Ada, Bob");
    expect(holders([], "x")).toBe("the x authors");
  });

  it("turns repository shorthands into URLs", () => {
    expect(repositoryUrl("lukeed/clsx")).toBe("https://github.com/lukeed/clsx");
    expect(repositoryUrl("github:a/b")).toBe("https://github.com/a/b");
    expect(repositoryUrl("git+https://github.com/a/b.git")).toBe("https://github.com/a/b");
    expect(repositoryUrl("git://github.com/a/b.git")).toBe("https://github.com/a/b");
    expect(repositoryUrl("git+ssh://git@github.com/a/b.git")).toBe("https://github.com/a/b");
  });

  it("normalises line endings, BOM and trailing space", () => {
    expect(cleanText("\uFEFF\r\nA  \r\nB\n\n")).toBe("A\nB");
  });
});

describe("render", () => {
  const product = { displayName: "App", slug: "app", version: "1.0.0" };
  const component = (name, text) => ({
    name,
    version: "1.0.0",
    license: "MIT",
    source: [`https://example.com/${name}`],
    texts: [{ label: "LICENSE", text }],
  });

  it("prints a text used twice once, even if it is wrapped differently", () => {
    const out = render(product, [
      {
        title: "Things",
        components: [component("b", "Same\ntext here"), component("a", "Same text\nhere"), component("c", "Own text")],
      },
    ]);
    expect(out).toContain("[LICENSE] See shared license text 1 below");
    expect(out.match(/Same/g)).toHaveLength(3); // two references + one copy
    expect(out).toContain("Own text");
    expect(out.indexOf("\na 1.0.0")).toBeLessThan(out.indexOf("\nb 1.0.0"));
  });

  it("is deterministic", () => {
    const sections = [{ title: "Things", components: [component("x", "X"), component("y", "Y")] }];
    expect(render(product, sections)).toBe(render(product, sections));
  });
});
