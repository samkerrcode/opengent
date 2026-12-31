// @vitest-environment jsdom
import { flushSync, mount, unmount } from "svelte";
import { afterEach, describe, expect, it } from "vitest";
import type { ToolSegment } from "$lib/state/run-reducer";
import ToolCallCard from "./ToolCallCard.svelte";

let app: ReturnType<typeof mount> | undefined;
function show(patch: Partial<ToolSegment>) {
  const segment: ToolSegment = {
    kind: "tool",
    call: { id: "c1", name: "show_chart", server: "Artifacts", tool: "show_chart", arguments: {} },
    status: "pending_approval",
    content: null,
    isError: false,
    asks: [],
    ...patch,
  };
  app = mount(ToolCallCard, { target: document.body, props: { segment, runId: "r", chatId: "c" } });
  flushSync();
}
afterEach(async () => {
  if (app) await unmount(app);
  app = undefined;
});

const question = () => document.querySelector(".approve .q")?.textContent?.replace(/\s+/g, " ").trim();
const buttons = () => [...document.querySelectorAll(".approve button")].map((b) => b.textContent);

describe("ToolCallCard approval", () => {
  it("asks about the call alone when only its own tool is involved", () => {
    show({});
    expect(question()).toBe("Allow this call?");
    expect(buttons()).toEqual(["Allow", "Always allow in this chat", "Deny"]);
  });

  it("names the file a chart reads and the tool the answer is saved to", () => {
    show({ approval: { reads: "@reports/sales.csv", tools: ["preview_data"] } });
    expect(question()).toBe("Create a chart from @reports/sales.csv?");
    expect(buttons()[1]).toBe("Always allow preview_data in this chat");
  });

  it("names both tools when both ask", () => {
    show({ approval: { reads: "d.csv", tools: ["show_chart", "preview_data"] } });
    expect(buttons()[1]).toBe("Always allow show_chart and preview_data in this chat");
  });

  it("marks characters that would disguise the path", () => {
    show({ approval: { reads: `a${String.fromCharCode(0x202e)}vsc.csv<b>`, tools: ["preview_data"] } });
    expect(document.querySelector<HTMLElement>(".file .mark")?.dataset.cp).toBe("202E");
    expect(document.querySelector(".file b")).toBeNull();
  });

  it("asks nothing once answered", () => {
    show({ status: "running", approval: { reads: "d.csv", tools: ["preview_data"] } });
    expect(document.querySelector(".approve")).toBeNull();
  });
});
