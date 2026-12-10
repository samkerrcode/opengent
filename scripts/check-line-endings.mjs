// Fails if a tracked file isn't stored as LF text, unless .gitattributes marks it binary.
// Catches what `* text=auto eol=lf` can't fix by itself: a text file Git takes for binary
// (a literal NUL byte, say) is never normalized and diffs as "Binary files differ".
import { execFileSync } from "node:child_process";

const out = execFileSync("git", ["ls-files", "--eol", "-z"], {
  encoding: "utf8",
  maxBuffer: 16 * 1024 * 1024,
});

const bad = [];
for (const entry of out.split("\0")) {
  if (!entry) continue;
  // "i/<index> w/<worktree> attr/<attrs> \t<path>"
  const tab = entry.indexOf("\t");
  const [index] = entry.slice(0, tab).split(/\s+/);
  const attr = entry.slice(0, tab).match(/attr\/(\S*)/)?.[1] ?? "";
  const path = entry.slice(tab + 1);
  if (index === "i/lf" || index === "i/none" || index === "i/") continue;
  if (index === "i/-text" && attr === "-text") continue; // declared binary
  bad.push(`${index.padEnd(10)} ${path}`);
}

if (bad.length) {
  console.error(
    "These files aren't stored as LF text:\n" +
      bad.map((l) => "  " + l).join("\n") +
      "\n\ni/crlf or i/mixed: run `git add --renormalize <file>` and commit.\n" +
      "i/-text: Git sees binary content (often a literal NUL byte). If the file is text, " +
      "remove it (e.g. write `\\u0000`); if it's a real binary, add a `binary` rule to .gitattributes."
  );
  process.exit(1);
}
console.log("line endings: all text files are LF");
