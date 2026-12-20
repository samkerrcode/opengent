import { describe, expect, it } from "vitest";
import { callsTools, contextWindowFor, discoveredFor, formatTokens } from "./models";

const provider = (over: Partial<Parameters<typeof contextWindowFor>[0]> = {}) => ({
  context_window: null,
  model_context_windows: {},
  discovered: {
    "org/m": { context_window: 64000, vision: true, tools: true },
    "org/m:slow": { context_window: 16384, tools: false },
    plain: { tools: false },
    "llama3.1:8b": { context_window: 8192 },
  },
  ...over,
});

describe("discoveredFor", () => {
  it("lets a routed id inherit what its own entry leaves unset", () => {
    const p = provider();
    expect(discoveredFor(p, "org/m:slow")).toMatchObject({ context_window: 16384, tools: false, vision: true });
    expect(discoveredFor(p, "org/m:fastest")).toMatchObject({ context_window: 64000, tools: true, vision: true });
    expect(discoveredFor(p, "llama3.1:70b").context_window).toBeNull();
    expect(discoveredFor(p, ":odd").context_window).toBeNull();
  });
});

describe("contextWindowFor", () => {
  it("prefers the per-model value, then the provider's, then the discovered one", () => {
    expect(contextWindowFor(provider(), "org/m")).toBe(64000);
    expect(contextWindowFor(provider(), "unlisted")).toBeNull();
    expect(contextWindowFor(provider({ context_window: 32768 }), "org/m")).toBe(32768);
    expect(contextWindowFor(provider({ context_window: 32768, model_context_windows: { "org/m": 8192 } }), "org/m")).toBe(8192);
  });
});

describe("callsTools", () => {
  it("is false only when the provider reported no tools", () => {
    const p = provider();
    expect(callsTools(p, "org/m")).toBe(true);
    expect(callsTools(p, "org/m:slow")).toBe(false);
    expect(callsTools(p, "plain")).toBe(false);
    expect(callsTools(p, "unlisted")).toBe(true);
  });
});

describe("formatTokens", () => {
  it("uses the unit the number is round in", () => {
    expect(formatTokens(128000)).toBe("128K");
    expect(formatTokens(131072)).toBe("128K");
    expect(formatTokens(163840)).toBe("160K");
    expect(formatTokens(200000)).toBe("200K");
    expect(formatTokens(32768)).toBe("32K");
    expect(formatTokens(4096)).toBe("4K");
    expect(formatTokens(1536)).toBe("1.5K");
    expect(formatTokens(1048576)).toBe("1M");
    expect(formatTokens(1000000)).toBe("1M");
    expect(formatTokens(1047576)).toBe("1M");
    expect(formatTokens(2097152)).toBe("2M");
    expect(formatTokens(900)).toBe("900");
  });
});
