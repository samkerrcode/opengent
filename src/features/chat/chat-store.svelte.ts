// Chat state cached from Rust (SQLite is authoritative). Streaming events are applied to the
// in-memory copy of the assistant message; Rust persists them independently via RunRecorder.
import { listen } from "@tauri-apps/api/event";
import {
  commands,
  describeError,
  type Agent,
  type AttachmentMeta,
  type ChatSummary,
  type ImportProgress,
  type PickedAttachments,
  type RunEvent,
  type RunStarted,
  type SentForm,
  type StoredMessage,
} from "$lib/ipc/commands";
import { applyRunEvent, emptyTurn, isTerminal, type AssistantTurn, type TurnSegment } from "$lib/state/run-reducer";
import { RunHealth } from "$lib/state/model-health";
import type { ToolCallStatus } from "$lib/ipc/commands";
import { providerStore } from "$features/providers/provider-store.svelte";
import { agentStore } from "$features/agents/agent-store.svelte";
import { artifactStore } from "$features/artifacts/artifact-store.svelte";
import { nav } from "$lib/state/nav.svelte";
import { mcpStore } from "$features/mcp/mcp-store.svelte";
import { canReadFiles, nativeView } from "$features/native/native";
import { blockedReason, mergePending, type FileReading } from "$lib/attachments";
import { isContinuable } from "./cut-off";

export interface UserTurn {
  kind: "user";
  id: string;
  text: string;
  attachments: {
    id: string;
    name: string;
    mime: string;
    char_count: number;
    page_count: number | null;
    pages_rendered: number | null;
    /** How a text file was sent, if not whole; known once the run has started. */
    sent: SentForm | null;
    send_in_full: boolean;
  }[];
}
export interface AssistantTurnItem {
  kind: "assistant";
  id: string;
  model: string;
  turn: AssistantTurn;
}
export type TurnItem = UserTurn | AssistantTurnItem;

/** A file picked for the next message, and whether the user wants it sent itself where it
 * would go as a preview. */
export type PendingAttachment = AttachmentMeta & { send_in_full: boolean };

export interface Chat {
  summary: ChatSummary;
  items: TurnItem[];
  loaded: boolean;
  activeRunId: string | null;
  /** Attachments picked for the next message. */
  pending: PendingAttachment[];
}

const SEND_DEBOUNCE_MS = 120;
/** Sent by Continue on a reply stopped at the tool step limit; same text as Rust's
 * `launcher::CONTINUE_PROMPT` (the CLI suggests it). */
export const CONTINUE_PROMPT = "Continue the task.";

function fromStored(m: StoredMessage): TurnItem {
  if (m.role === "user") {
    const text = m.blocks
      .filter((b): b is Extract<typeof b, { type: "text" }> => b.type === "text")
      .map((b) => b.text)
      .join("\n");
    const attachments = m.blocks
      .filter((b): b is Extract<typeof b, { type: "attachment" }> => b.type === "attachment")
      .map((b) => ({
        id: b.id,
        name: b.name,
        mime: b.mime,
        char_count: b.char_count,
        page_count: b.page_count ?? null,
        pages_rendered: b.pages_rendered ?? null,
        sent: b.sent ?? null,
        send_in_full: b.send_in_full ?? false,
      }));
    return { kind: "user", id: m.id, text, attachments };
  }
  const segments: TurnSegment[] = [];
  for (const b of m.blocks) {
    if (b.type === "text" || b.type === "thinking") {
      const last = segments[segments.length - 1];
      if (last && last.kind === b.type) last.text += b.text;
      else segments.push({ kind: b.type, text: b.text });
    } else if (b.type === "tool_call") {
      segments.push({
        kind: "tool",
        call: { id: b.id, name: b.name, server: b.server ?? null, tool: b.tool ?? b.name, arguments: b.arguments },
        // Filled in when the matching tool_result block arrives.
        status: "completed",
        content: null,
        isError: false,
        asks: [],
      });
    } else if (b.type === "tool_result") {
      const seg = segments.find(
        (s): s is Extract<TurnSegment, { kind: "tool" }> => s.kind === "tool" && s.call.id === b.call_id,
      );
      if (seg) {
        seg.status = (b.status ?? (b.is_error ? "failed" : "completed")) as ToolCallStatus;
        seg.content = b.content;
        seg.isError = b.is_error;
      }
    }
  }
  // Calls that never produced a result (cancelled/interrupted mid-call).
  for (const s of segments) {
    if (s.kind === "tool" && s.content === null) s.status = "cancelled";
  }
  const turn: AssistantTurn = {
    ...emptyTurn(),
    runId: m.run_id,
    segments,
    usage: m.usage,
    error: m.error,
    // Why a completed reply ended (e.g. the tool step limit), so its explanation survives the
    // post-run refresh and reloads.
    stopReason: m.end_reason,
    phase:
      m.status === "complete" ? "completed"
      : m.status === "cancelled" ? "cancelled"
      : m.status === "failed" ? "failed"
      : m.status === "interrupted" ? "failed"
      : "generating",
  };
  if (m.status === "interrupted") turn.error = "Generation was interrupted when the app closed.";
  return { kind: "assistant", id: m.id, model: m.model ?? "", turn };
}

class ChatStore {
  chats = $state<Chat[]>([]);
  activeId = $state<string | null>(null);
  query = $state("");
  error = $state<string | null>(null);
  /** PDFs being rendered for a pick or drop, or null; shown in the composer. */
  importing = $state<ImportProgress | null>(null);
  private searchTimer: ReturnType<typeof setTimeout> | null = null;
  private listening = false;

  get active(): Chat | null {
    return this.chats.find((c) => c.summary.id === this.activeId) ?? null;
  }

  /** The agent a chat belongs to (null for plain chats or a deleted agent). */
  agentFor(chat: Chat): Agent | null {
    return agentStore.byId(chat.summary.agent_id);
  }

  /** Whether the model that will answer in this chat accepts images. */
  supportsImages(chat: Chat): boolean {
    const agent = this.agentFor(chat);
    return agent
      ? providerStore.supportsImagesFor(agent.default_model.provider_id, agent.default_model.model)
      : providerStore.supportsImages;
  }

  /** What decides whether the chat's large text files go as previews. Every model that may
   * answer has to take tools; while one isn't known yet, none are predicted. */
  fileReading(chat: Chat): FileReading {
    const agent = this.agentFor(chat);
    const models = agent ? [agent.default_model, agent.fallback_model] : [providerStore.active];
    const caps = models.filter((m) => !!m).map((m) => providerStore.capsFor(m.provider_id, m.model));
    const scope = agent ? { kind: "agent" as const, id: agent.id } : { kind: "chat" as const, id: chat.summary.id };
    return {
      window: Math.min(...caps.map((c) => c?.context_window ?? 8192)),
      tools: caps.length > 0 && caps.every((c) => c?.tools) && canReadFiles(nativeView(mcpStore.scopedFor(scope))),
    };
  }

  /** Scheduled runs stream through app events rather than a per-call channel. */
  async initBackground() {
    if (this.listening) return;
    this.listening = true;
    await listen<RunStarted>("background-run-started", (e) => {
      const started = e.payload;
      const chat = this.upsert(started.chat);
      chat.items = [
        fromStored(started.user_message),
        { kind: "assistant", id: started.assistant_message.id, model: started.assistant_message.model ?? "", turn: emptyTurn() },
      ];
      chat.loaded = true;
      chat.activeRunId = started.run_id;
    });
    await listen<RunEvent>("background-run-event", (e) => {
      const event = e.payload;
      const chat = this.chats.find((c) => c.summary.id === event.chat_id);
      if (!chat || chat.activeRunId !== event.run_id) return;
      const idx = chat.items.length - 1;
      const item = chat.items[idx];
      if (item?.kind !== "assistant") return;
      item.turn = applyRunEvent(item.turn, event);
      if (isTerminal(item.turn.phase)) {
        chat.activeRunId = null;
        chat.summary.updated_at = Date.now();
        void this.refresh(chat);
      }
    });
    // Files dropped on the window arrive already imported by Rust.
    await listen<PickedAttachments>("attachments-dropped", (e) => this.onDropped(e.payload));
    await listen<ImportProgress>("attachments-importing", (e) => {
      this.importing = e.payload.name === null ? null : e.payload;
    });
  }

  private upsert(summary: ChatSummary): Chat {
    let chat = this.chats.find((c) => c.summary.id === summary.id);
    if (chat) {
      chat.summary = summary;
    } else {
      chat = { summary, items: [], loaded: false, activeRunId: null, pending: [] };
      this.chats.unshift(chat);
    }
    return chat;
  }

  async loadList() {
    try {
      const list = this.query.trim() ? await commands.searchChats(this.query) : await commands.listChats();
      const ids = new Set(list.map((s) => s.id));
      // Keep local state for chats still present; drop the rest (except an unsaved active chat).
      const kept = new Map(this.chats.filter((c) => ids.has(c.summary.id)).map((c) => [c.summary.id, c]));
      this.chats = list.map((s) => {
        const existing = kept.get(s.id);
        if (existing) {
          existing.summary = s;
          return existing;
        }
        return { summary: s, items: [], loaded: false, activeRunId: null, pending: [] };
      });
      this.error = null;
    } catch (e) {
      this.error = describeError(e);
    }
  }

  setQuery(q: string) {
    this.query = q;
    if (this.searchTimer) clearTimeout(this.searchTimer);
    this.searchTimer = setTimeout(() => void this.loadList(), SEND_DEBOUNCE_MS);
  }

  async ensureLoaded(chat: Chat) {
    if (chat.loaded || chat.activeRunId) return;
    try {
      const detail = await commands.getChat(chat.summary.id);
      chat.summary = detail.chat;
      chat.items = detail.messages.map(fromStored);
      chat.loaded = true;
    } catch (e) {
      this.error = describeError(e);
    }
  }

  /** Opens an empty chat (reusing the current one if it is empty and of the same kind). */
  async newChat(agentId: string | null = null): Promise<Chat | null> {
    const current = this.active;
    if (current && current.loaded && current.items.length === 0 && (current.summary.agent_id ?? null) === agentId) return current;
    try {
      const summary = await commands.createChat(agentId);
      const chat = this.upsert(summary);
      chat.loaded = true;
      this.activeId = chat.summary.id;
      return chat;
    } catch (e) {
      this.error = describeError(e);
      return null;
    }
  }

  async select(id: string) {
    this.activeId = id;
    const chat = this.active;
    if (chat) await this.ensureLoaded(chat);
    const agent = chat ? this.agentFor(chat) : null;
    for (const m of agent ? [agent.default_model, agent.fallback_model] : []) {
      if (m) void providerStore.ensureCapabilities(m.provider_id, m.model);
    }
  }

  async rename(chat: Chat, title: string) {
    try {
      await commands.renameChat(chat.summary.id, title);
      chat.summary.title = title.trim();
    } catch (e) {
      this.error = describeError(e);
    }
  }

  async remove(id: string) {
    try {
      await commands.deleteChat(id);
    } catch (e) {
      this.error = describeError(e);
      return;
    }
    artifactStore.forgetChat(id);
    this.chats = this.chats.filter((c) => c.summary.id !== id);
    if (this.activeId === id) {
      this.activeId = this.chats[0]?.summary.id ?? null;
      if (this.activeId) await this.select(this.activeId);
      else await this.newChat();
    }
  }

  async pickAttachments(chat: Chat) {
    try {
      this.mergePicked(chat, await commands.pickAttachments(this.supportsImages(chat)));
    } catch (e) {
      this.error = describeError(e);
    }
  }

  /** Adds imported files to the chat's pending list (deduped by id; a file attached again
   * replaces its entry, since Rust may have rendered a PDF again) and reports rejections.
   * Picks are already gated by Rust; drops are not (Rust can't see the visible chat's
   * model), so files the chat's model can't be sent (images and PDFs on a text-only model)
   * join the rejection notice here instead of pending. */
  private mergePicked(chat: Chat, picked: PickedAttachments) {
    const caps = { images: this.supportsImages(chat) };
    const rejected = picked.rejected.map((r) => `${r.name}: ${r.reason}`);
    for (const a of picked.attached) {
      const reason = blockedReason(a, caps);
      if (reason) {
        rejected.push(`${a.name}: ${reason}`);
      } else {
        const before = chat.pending.find((p) => p.id === a.id);
        chat.pending = mergePending(chat.pending, { ...a, send_in_full: before?.send_in_full ?? false });
      }
    }
    if (rejected.length) this.error = rejected.join("\n");
  }

  removePending(chat: Chat, id: string) {
    chat.pending = chat.pending.filter((a) => a.id !== id);
  }

  setSendInFull(chat: Chat, id: string, on: boolean) {
    chat.pending = chat.pending.map((a) => (a.id === id ? { ...a, send_in_full: on } : a));
  }

  /** Native file drop, imported by Rust. Merges into the visible chat's pending list like a
   * picker result; drops elsewhere (agents view, an open dialog) are ignored with a notice. */
  private onDropped(picked: PickedAttachments) {
    const chat = this.active;
    if (!chat || nav.view.kind !== "chat" || nav.modal !== null) {
      this.error = "Files can only be dropped onto an open chat.";
      return;
    }
    this.mergePicked(chat, picked);
  }

  async send(chat: Chat, prompt: string, replaceFrom: string | null = null) {
    const text = prompt.trim();
    if ((!text && chat.pending.length === 0) || chat.activeRunId) return;
    // Agent chats answer with the agent's models (Rust resolves them); plain chats use the picker.
    const agent = this.agentFor(chat);
    const selection = agent ? agent.default_model : providerStore.active;
    const attachmentIds = chat.pending.map((a) => a.id);
    const sendInFull = chat.pending.filter((a) => a.send_in_full).map((a) => a.id);

    // Optimistic local turns; replaced by the stored copies once Rust confirms.
    // IMPORTANT: after push(), mutations must go through chat.items[i] — the $state proxy —
    // not the raw object reference, or the UI will not re-render.
    const idx = chat.items.length;
    chat.items.push(
      {
        kind: "user",
        id: `local-${crypto.randomUUID()}`,
        text,
        attachments: chat.pending.map((a) => ({
          id: a.id,
          name: a.name,
          mime: a.mime,
          char_count: a.char_count,
          page_count: a.page_count,
          pages_rendered: a.page_count === null ? null : a.pages_rendered,
          sent: null,
          send_in_full: a.send_in_full,
        })),
      },
      { kind: "assistant", id: `local-${crypto.randomUUID()}`, model: selection?.model ?? "", turn: emptyTurn() },
    );
    chat.pending = [];
    if (chat.summary.title === "New chat" && text) chat.summary.title = text.length > 60 ? `${text.slice(0, 60)}…` : text;

    const assistantItem = (): AssistantTurnItem | null => {
      const item = chat.items[idx + 1];
      return item?.kind === "assistant" ? item : null;
    };
    const fail = (message: string) => {
      const item = assistantItem();
      if (item) item.turn = { ...item.turn, phase: "failed", error: message };
      chat.activeRunId = null;
    };

    if (!selection) {
      fail(chat.summary.agent_id && !agent ? "This chat's agent was deleted." : "Choose a provider and model first (⌘, / Ctrl+,).");
      return;
    }

    chat.activeRunId = "pending";
    const health = new RunHealth(selection);
    try {
      const started = await commands.startRun(
        chat.summary.id,
        agent ? null : selection.provider_id,
        agent ? null : selection.model,
        text,
        attachmentIds,
        sendInFull,
        replaceFrom,
        (event) => {
          try {
            const item = assistantItem();
            if (!item) return;
            item.turn = applyRunEvent(item.turn, event);
            // The dot turns green as soon as the model starts answering, not when it finishes.
            const seen = health.observe(event);
            if (seen) providerStore.markHealth(seen.providerId, seen.model, seen.ok);
            if (isTerminal(item.turn.phase)) {
              chat.activeRunId = null;
              chat.summary.updated_at = Date.now();
              // The end mark goes to the model that answered (an agent's fallback after a switch).
              // Cancellation adds no mark; any evidence from streamed output stands.
              const end = health.finish(item.turn.phase);
              if (end) providerStore.markHealth(end.providerId, end.model, end.ok);
              // A failed run may mean the server went away too — refresh its dot.
              if (item.turn.phase === "failed") void providerStore.checkHealth(health.answering.provider_id);
              // Rust already persisted the final state; pull it so the view matches the
              // database even if intermediate events were missed.
              void this.refresh(chat);
            }
          } catch (e) {
            console.error("failed to apply run event", e, event);
          }
        },
      );
      const user = chat.items[idx];
      const asst = assistantItem();
      if (user?.kind === "user") {
        user.id = started.user_message.id;
        // How each file went out was decided on the way.
        const stored = fromStored(started.user_message);
        if (stored.kind === "user") user.attachments = stored.attachments;
      }
      if (asst) asst.id = started.assistant_message.id;
      chat.summary = started.chat;
      chat.summary.message_count = chat.items.length;
      if (!isTerminal(asst?.turn.phase ?? "queued")) chat.activeRunId = started.run_id;
    } catch (e) {
      providerStore.markHealth(selection.provider_id, selection.model, false);
      void providerStore.checkHealth(selection.provider_id);
      fail(describeError(e));
    }
  }

  /** Re-reads a chat from SQLite, preserving any optimistic (unsent) tail items. */
  private async refresh(chat: Chat) {
    try {
      const detail = await commands.getChat(chat.summary.id);
      chat.summary = detail.chat;
      const optimistic = chat.items.filter((i) => i.id.startsWith("local-"));
      chat.items = [...detail.messages.map(fromStored), ...optimistic];
      chat.loaded = true;
    } catch {
      // Keep the streamed state if the refetch fails.
    }
  }

  /** Re-runs the last user prompt as a fresh attempt; Rust removes the old pair first. */
  async retry(chat: Chat) {
    const last = chat.items.at(-1);
    const prev = chat.items.at(-2);
    if (!last || last.kind !== "assistant" || !prev || prev.kind !== "user" || chat.activeRunId) return;
    const replaceFrom = prev.id.startsWith("local-") ? null : prev.id;
    chat.items.splice(-2, 2);
    chat.pending = prev.attachments.map((a) => ({
      id: a.id,
      name: a.name,
      char_count: a.char_count,
      sha256: "",
      mime: a.mime,
      size_bytes: 0,
      page_count: a.page_count,
      pages_rendered: a.pages_rendered ?? 0,
      // Already sent once; the chip's warning was shown then.
      blank_pages: [],
      send_in_full: a.send_in_full,
    }));
    await this.send(chat, prev.text, replaceFrom);
  }

  /** Continues a reply that stopped at the tool step or time limit: a short new turn in the same
   * chat, so the model picks up from its history instead of starting over. */
  async continueTurn(chat: Chat) {
    const last = chat.items.at(-1);
    if (!last || last.kind !== "assistant" || !isContinuable(last.turn) || chat.activeRunId) return;
    // Files staged in the composer belong to the user's next message, not to Continue:
    // `send` reads them before its first await, so set them aside just for that part.
    const staged = chat.pending;
    chat.pending = [];
    const sent = this.send(chat, CONTINUE_PROMPT);
    chat.pending = staged;
    await sent;
  }

  async stop(chat: Chat) {
    if (chat.activeRunId && chat.activeRunId !== "pending") await commands.cancelRun(chat.activeRunId);
  }
}

export const chatStore = new ChatStore();
