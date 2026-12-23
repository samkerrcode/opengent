import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";
import { releaseTagError } from "./release-tag.mjs";

const tags = JSON.parse(readFileSync(new URL("./release-tags.json", import.meta.url), "utf8"));

describe("release tag rule", () => {
  it.each(Object.keys(tags.accepted))("accepts %j", (tag) => {
    expect(releaseTagError(tags.version, tag)).toBeNull();
  });

  it.each(tags.rejected)("rejects %j", (tag) => {
    expect(releaseTagError(tags.version, tag)).toMatch(/^tag /);
  });
});
