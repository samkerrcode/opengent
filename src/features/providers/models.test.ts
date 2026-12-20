import { describe, expect, it } from "vitest";
import { discoveredFor, formatTokens, modelFacts } from "./models";

const provider = (over: Partial<Parameters<typeof modelFacts>[0]> = {}) => ({
  context_window: null,
  model_context_windows: {},
  // As discovery stores them: every listed id, and entries for those it reported on plus
  // routed backends (`org/m:slow`) that differ from their model.
  models: ["example", "example:large", "example:small", "llama3.1:8b", "org/m"],
  discovered: {
    "org/m": { context_window: 64000, vision: true, tools: true },
    "org/m:slow": { context_window: 16384, tools: false },
    plain: { tools: false },
    "llama3.1:8b": { context_window: 8192 },
    example: { context_window: 131072, tools: false },
    "example:large": { context_window: 65536 },
    "example:small": { tools: true },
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

  it("gives a listed variant only its own entry, even beside its base", () => {
    const p = provider();
    expect(discoveredFor(p, "example:large")).toMatchObject({ context_window: 65536, tools: null });
    expect(discoveredFor(p, "example:small")).toMatchObject({ context_window: null, tools: true });
    expect(discoveredFor(p, "example:online")).toMatchObject({ context_window: 131072, tools: false });
  });
});

describe("modelFacts", () => {
  it("prefers the per-model window, then the provider's, then the discovered one", () => {
    expect(modelFacts(provider(), "org/m").contextWindow).toBe(64000);
    expect(modelFacts(provider(), "unlisted").contextWindow).toBeNull();
    expect(modelFacts(provider({ context_window: 32768 }), "org/m").contextWindow).toBe(32768);
    expect(modelFacts(provider({ context_window: 32768, model_context_windows: { "org/m": 8192 } }), "org/m").contextWindow).toBe(8192);
  });

  it("reports no tools only when the provider did", () => {
    const tools = (m: string) => modelFacts(provider(), m).callsTools;
    expect(tools("org/m")).toBe(true);
    expect(tools("org/m:slow")).toBe(false);
    expect(tools("plain")).toBe(false);
    expect(tools("unlisted")).toBe(true);
    expect(tools("example:large")).toBe(true);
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
