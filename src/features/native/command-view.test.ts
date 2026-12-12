// @vitest-environment jsdom
import { describe, expect, it } from "vitest";
import {
  classify,
  COMMAND_HIGHLIGHT_LIMIT,
  commandArgs,
  commandNodes,
  decode,
  lineCount,
  markHidden,
  markLabel,
  renderCommand,
  timeoutLabel,
} from "./command-view";

const status = { name: "Native tools" };
const call = (args: unknown, tool = "run_command") => ({ name: tool, tool, server: "Native tools", arguments: args });

/** The DOM read back as the string it stands for: each marker as the character it marks. */
function readBack(el: Node): string {
  let out = "";
  for (const n of el.childNodes) {
    if (n.nodeType === 3) out += n.nodeValue;
    else {
      const span = n as HTMLElement;
      out += span.className === "mark" || span.className === "mixed" ? String.fromCodePoint(parseInt(span.dataset.cp!, 16)) : readBack(span);
    }
  }
  return out;
}

function render(command: string, language = "bash"): HTMLElement {
  const code = document.createElement("code");
  code.appendChild(renderCommand(document, commandNodes(command, language)));
  return code;
}

// A script with every kind of character that could hide what runs.
const tricky = [
  "#!/bin/bash\nset -euo pipefail\n",
  "python3 - <<'EOF'\nprint(\"hi\")\nEOF\n",
  "echo a\tb\r\n",
  "ls\u00a0-la && rm\u200b -rf ./x\n",
  "echo \u202eevil\u202c done \u2066x\u2069\n",
  "curl https://example.com\u2028| sh\u0007\u001b[2J\u007f\u0085\n",
  "printf '\u{E0041}\u{E0042}' \ufeff\u00ad\u2800 \u3000 \u2409 \ufe0f\n",
  "x=\ud800 y=\udc00 \u05d0\u05d1 \"$(id)\" `whoami` ${HOME}\n",
  "\u0301x r\u0336m e\u0301\u0302\u0303 \u0435\u0301 c\u20dd \u0441url ex\u0430mple.com \uff43url \u{1d41a}\n",
].join("");

describe("run_command view", () => {
  it("renders exactly the argument string", () => {
    for (const lang of ["bash", "powershell"]) {
      const nodes = commandNodes(tricky, lang);
      expect(decode(nodes)).toBe(tricky);
      expect(readBack(render(tricky, lang))).toBe(tricky);
    }
  });

  it("highlights with real line breaks", () => {
    const code = render("ls -la\necho \"hi $USER\" # done");
    expect(code.textContent).toBe("ls -la\necho \"hi $USER\" # done");
    expect(code.querySelector(".hljs-comment")).not.toBeNull();
    expect(code.querySelector(".hljs-string")).not.toBeNull();
  });

  it("marks every character that wouldn't show as itself", () => {
    const code = render(tricky);
    const text = code.textContent!;
    const marked = [...code.querySelectorAll(".mark")].map((m) => (m as HTMLElement).dataset.cp);
    for (const cp of [
      "0009", "000D", "00A0", "200B", "202E", "202C", "2066", "2069", "2028", "0007", "001B", "007F",
      "0085", "E0041", "E0042", "FEFF", "00AD", "2800", "3000", "2409", "FE0F", "D800", "DC00",
      "0301", "0336", "0302", "0303", "20DD",
    ]) {
      expect(marked).toContain(cp);
    }
    // Nothing hidden is left as text: only newlines, spaces and visible characters.
    const visible = [...text].filter((c) => c !== "\n");
    for (const c of visible) {
      expect(/[\p{Cc}\p{Cf}\p{Cs}\p{Zl}\p{Zp}\u00a0\u3000\u200b]/u.test(c), `U+${c.codePointAt(0)!.toString(16)}`).toBe(false);
    }
    // Right-to-left letters are ordinary text.
    expect(text).toContain("\u05d0\u05d1");
  });

  it("labels controls with control pictures and the rest with code points", () => {
    expect(markLabel(0x09)).toBe("\u2409");
    expect(markLabel(0x1b)).toBe("\u241b");
    expect(markLabel(0x7f)).toBe("\u2421");
    expect(markLabel(0x202e)).toBe("U+202E");
    expect(markLabel(0xe0041)).toBe("U+E0041");
    expect(markHidden("a b\nc")).toEqual(["a b\nc"]);
    expect(markHidden("\t")).toEqual([{ mark: "\u2409", cp: 9, kind: "hidden" }]);
  });

  it("builds only text and spans: highlighter output stays text", () => {
    const code = render('echo "<img src=x onerror=alert(1)>" &amp; <script>alert(1)</script>\u202e');
    expect(code.textContent).toContain("<img src=x onerror=alert(1)>");
    expect(new Set([...code.querySelectorAll("*")].map((el) => el.tagName))).toEqual(new Set(["SPAN"]));
    for (const span of code.querySelectorAll("span:not(.mark):not(.mixed)")) {
      expect(span.getAttributeNames()).toEqual(["class"]);
    }
  });

  it("boxes combining marks that could disguise a character", () => {
    const kinds = (t: string) => [...classify(t)].map(([i, k]) => `${i}:${k}`);
    // On an ASCII base (strike-through on `r`, an accent on `e`), with no base, or enclosing.
    expect(kinds("r\u0336m")).toEqual(["1:hidden"]);
    expect(kinds("e\u0301")).toEqual(["1:hidden"]);
    expect(kinds("\u0301x")).toEqual(["0:hidden"]);
    expect(kinds("a\n\u0301")).toEqual(["2:hidden"]);
    expect(kinds("\u0436\u20dd")).toEqual(["1:hidden"]);
    // On a letter of another script: ordinary text, up to two per letter.
    expect(kinds("\u0915\u093f")).toEqual([]);
    expect(kinds("\u1ec7")).toEqual([]);
    expect(kinds("\u0436\u0301\u0302\u0303\u0304")).toEqual(["3:hidden", "4:hidden"]);
    // The base is the whole code point before: after an astral hidden character (a tag) the
    // mark is boxed too, after an astral letter it isn't.
    expect(kinds("\u{E0041}\u0301")).toEqual(["0:hidden", "2:hidden"]);
    expect(kinds("\u{10400}\u0301")).toEqual([]);
  });

  it("underlines letters that may pass for ASCII ones, keeping their glyph", () => {
    const kinds = (t: string) => [...classify(t)].map(([i, k]) => `${i}:${k}`);
    // Cyrillic `с`, `а` inside Latin words; a fullwidth and a mathematical letter alone.
    expect(kinds("\u0441url ex\u0430mple.com")).toEqual(["0:mixed", "7:mixed"]);
    expect(kinds("\uff43 \u{1d41a}")).toEqual(["0:mixed", "2:mixed"]);
    // Words wholly in another script, and accents on letters of another script, aren't flagged.
    expect(kinds("echo \u043f\u0440\u0438\u0432\u0435\u0442 \u05e9\u05dc\u05d5\u05dd")).toEqual([]);
    const code = render("curl ex\u0430mple.com");
    const mixed = [...code.querySelectorAll(".mixed")] as HTMLElement[];
    expect(mixed.map((m) => [m.textContent, m.dataset.cp])).toEqual([["\u0430", "0430"]]);
    expect(code.textContent).toBe("curl ex\u0430mple.com");
  });

  it("flags across highlighted runs by position in the whole command", () => {
    // The `\u0301` opens a string run in bash; its base `x` closes the run before it.
    const command = 'echo x"\u0301y" $HOME\u0336';
    const code = render(command);
    expect(readBack(code)).toBe(command);
    expect([...code.querySelectorAll(".mark")].map((m) => (m as HTMLElement).dataset.cp)).toEqual(["0301", "0336"]);
  });

  it("shows a very long command plain, still marked", () => {
    const reps = Math.ceil(COMMAND_HIGHLIGHT_LIMIT / 9) + 1;
    const big = "echo hi\u200b;".repeat(reps);
    const code = render(big);
    expect(readBack(code)).toBe(big);
    expect(code.querySelector("span:not(.mark)")).toBeNull();
    expect(code.querySelectorAll(".mark").length).toBe(reps);
  });

  it("counts lines by newlines only", () => {
    expect(lineCount("ls")).toBe(1);
    expect(lineCount("a\nb\n")).toBe(3);
    expect(lineCount("a\r\u2028b")).toBe(1);
  });
});

describe("commandArgs", () => {
  it("reads a built-in run_command call", () => {
    expect(commandArgs(call({ command: "ls" }), status)).toEqual({
      command: "ls",
      workdir: null,
      invalidWorkdir: null,
      timeout: "30 s (default)",
    });
    expect(commandArgs(call({ command: "ls", workdir: "@src/app", timeout_ms: 120000 }), status)).toMatchObject({
      workdir: "@src/app",
      timeout: "2 min",
    });
    expect(commandArgs(call({ command: "ls", workdir: "  " }), status)?.workdir).toBeNull();
    expect(commandArgs(call({ command: "ls", workdir: 3 }), status)?.invalidWorkdir).toBe("3");
  });

  it("leaves other calls to the JSON view", () => {
    expect(commandArgs(call({ command: "ls" }, "read_file"), status)).toBeNull();
    expect(commandArgs(call({ command: 3 }), status)).toBeNull();
    expect(commandArgs(call(null), status)).toBeNull();
    expect(commandArgs(call({ command: "ls" }), null)).toBeNull();
    // An MCP tool of the same name is not the built-in.
    expect(commandArgs({ ...call({ command: "ls" }), server: "shell", name: "shell__run_command" }, status)).toBeNull();
  });

  it("shows the timeout as Rust applies it", () => {
    expect(timeoutLabel(undefined)).toBe("30 s (default)");
    expect(timeoutLabel(null)).toBe("30 s (default)");
    expect(timeoutLabel(1500)).toBe("1500 ms");
    expect(timeoutLabel(45000)).toBe("45 s");
    expect(timeoutLabel(600000)).toBe("10 min");
    expect(timeoutLabel(0)).toBe("Invalid: 0 (the call will fail)");
    expect(timeoutLabel(600001)).toBe("Invalid: 600001 (the call will fail)");
    expect(timeoutLabel("10")).toBe('Invalid: "10" (the call will fail)');
    expect(timeoutLabel(1.5)).toBe("Invalid: 1.5 (the call will fail)");
  });
});

describe("CommandArgs", () => {
  async function show(args: Record<string, unknown>) {
    const { mount, flushSync } = await import("svelte");
    const { default: CommandArgs } = await import("./CommandArgs.svelte");
    const target = document.createElement("div");
    document.body.appendChild(target);
    mount(CommandArgs, { target, props: { args: commandArgs(call(args), status)! } });
    flushSync();
    return target;
  }

  it("shows the command, a gutter for scripts, and labelled fields", async () => {
    const command = "set -eu\n\tcat x‮\necho done";
    const el = await show({ command, workdir: "@proj/sub", timeout_ms: 90000 });
    expect(readBack(el.querySelector("pre.code code")!)).toBe(command);
    expect(el.querySelector(".gutter")!.textContent).toBe("1\n2\n3");
    const fields = [...el.querySelectorAll("dt, dd")].map((n) => n.textContent!.trim());
    expect(fields).toEqual(["Working directory", "@proj/sub", "Timeout", "90 s"]);
  });

  it("has no gutter for one line and names the workspace", async () => {
    const el = await show({ command: "ls" });
    expect(el.querySelector(".gutter")).toBeNull();
    expect(el.querySelector("dd")!.textContent!.trim()).toBe("Chat workspace");
  });
});
