import { describe, expect, it } from "vitest";
import type { AppInfo } from "$lib/generated/bindings/AppInfo";
import type { ProductInfo } from "$lib/generated/bindings/ProductInfo";
import { aboutVersion, unreleasedTitle, versionText } from "./version";

const base: ProductInfo = {
  display_name: "App",
  slug: "app",
  data_dir_name: ".app",
  identifier: "dev.app",
  version: "0.5.0",
  label: "0.5.0+dev",
  released: false,
  description: "",
  git_email: "app@noreply.invalid",
};
const release: ProductInfo = { ...base, label: "0.5.0", released: true };
const candidate: ProductInfo = { ...base, label: "0.5.1-rc.1", version: "0.5.1", released: true };

function info(product: ProductInfo, debug_build = false): AppInfo {
  return { product, data_root: "/d", secret_backend: "memory", platform: "macos", debug_build };
}

describe("version display", () => {
  it("shows the label in the sidebar", () => {
    expect(versionText(base)).toBe("v0.5.0+dev");
    expect(versionText(release)).toBe("v0.5.0");
    expect(versionText(candidate)).toBe("v0.5.1-rc.1");
  });

  it("marks only unreleased builds, with the commit when known", () => {
    expect(unreleasedTitle(release, "abc12345")).toBeNull();
    expect(unreleasedTitle(candidate, null)).toBeNull();
    expect(unreleasedTitle(base, null)).toBe("Unreleased build (0.5.0+dev)");
    expect(unreleasedTitle(base, "abc12345")).toBe("Unreleased build (0.5.0+dev, commit abc12345)");
  });

  it("shows the label in About and says when it isn't a release", () => {
    expect(aboutVersion(info(base), null)).toBe("0.5.0+dev (Unreleased)");
    expect(aboutVersion(info(base, true), "abc12345")).toBe(
      "0.5.0+dev (Unreleased, commit abc12345, debug build)",
    );
    expect(aboutVersion(info(release), "abc12345")).toBe("0.5.0");
    expect(aboutVersion(info(candidate), null)).toBe("0.5.1-rc.1");
    expect(aboutVersion(info(release, true), null)).toBe("0.5.0 (debug build)");
  });
});
