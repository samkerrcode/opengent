// @vitest-environment jsdom
import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it } from "vitest";
import { emptyTurn, type AssistantTurn as Turn, type ToolSegment } from "$lib/state/run-reducer";
import AssistantTurn from "./AssistantTurn.svelte";

let app: ReturnType<typeof mount> | undefined;
function show(patch: Partial<Turn>) {
  const turn: Turn = { ...emptyTurn(), phase: "generating", ...patch };
  app = mount(AssistantTurn, { target: document.body, props: { turn, chatId: "c", model: "m", onretry: () => {} } });
  flushSync();
}
afterEach(async () => {
  if (app) await unmount(app);
  app = undefined;
});

const status = () => document.querySelector(".writing")?.textContent?.trim() ?? null;
const thinking = () => document.querySelector<HTMLDetailsElement>("details.thinking-block")!;
const dots = () => document.querySelector(".thinking") !== null;
const plan: Turn["segments"] = [{ kind: "thinking", text: "Plan" }];
const writing = { name: "fs__read", server: "fs", tool: "read" };
const done: ToolSegment = {
  kind: "tool",
  call: { id: "c1", ...writing, arguments: {} },
  status: "completed",
  content: [],
  isError: false,
  asks: [],
};

describe("AssistantTurn", () => {
  it("keeps the thinking block open while the model reasons", () => {
    show({ segments: plan });
    expect(thinking().open).toBe(true);
    expect(thinking().querySelector("summary")?.textContent).toBe("Thinking…");
    expect(status()).toBeNull();
  });

  it("closes it and names the tool while a call is written", () => {
    show({ segments: plan, writing });
    expect(thinking().open).toBe(false);
    expect(thinking().querySelector("summary")?.textContent).toBe("Thoughts");
    expect(status()).toBe("Preparing fs · read…");
    expect(document.querySelector(".stream-cursor")).toBeNull();
    expect(dots()).toBe(false);
  });

  it("shows it is waiting after a tool's result, below the card", () => {
    show({ segments: [{ kind: "text", text: "Reading." }, done] });
    expect(dots()).toBe(true);
    const card = document.querySelector(".tool-card")!;
    expect(card.compareDocumentPosition(document.querySelector(".thinking")!)).toBe(Node.DOCUMENT_POSITION_FOLLOWING);
  });

  it("shows neither once the reply has ended", () => {
    show({ phase: "cancelled", segments: [...plan, done], writing });
    expect(status()).toBeNull();
    expect(dots()).toBe(false);
  });
});
