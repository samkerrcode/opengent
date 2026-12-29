<script lang="ts">
  import type { AssistantTurn, TurnSegment } from "$lib/state/run-reducer";
  import { isTerminal, turnText } from "$lib/state/run-reducer";
  import { markdownView } from "$lib/markdown-view";
  import { ScrollPin } from "$lib/scroll-pin.svelte";
  import { copyText } from "$lib/clipboard";
  import ToolCallCard from "./ToolCallCard.svelte";
  import ArtifactView from "$features/artifacts/ArtifactView.svelte";
  import { artifactRefs } from "$features/artifacts/artifacts";
  import { artifactStore } from "$features/artifacts/artifact-store.svelte";
  import { nativeStore } from "$features/native/native-store.svelte";
  import { cutOffDetail, isCutOff, isContinuable } from "./cut-off";
  import { waitingForModel, writingLabel } from "./tool-status";

  // `oncontinue` is set only where continuing makes sense (the chat's last reply, no run active).
  let {
    turn,
    chatId,
    model,
    onretry,
    oncontinue,
  }: { turn: AssistantTurn; chatId: string; model: string; onretry: () => void; oncontinue?: (() => void) | undefined } = $props();

  const phaseLabel: Record<AssistantTurn["phase"], string> = {
    queued: "Queued",
    preparing: "Preparing",
    generating: "Generating",
    awaiting_approval: "Awaiting approval",
    calling_tools: "Calling tool",
    completed: "Done",
    cancelled: "Stopped",
    failed: "Failed",
  };

  const live = $derived(!isTerminal(turn.phase));
  const fullText = $derived(turnText(turn));
  // The segment the model is adding to: the last one, until it starts writing a tool call.
  const growing = (i: number) => turn.writing === null && i === turn.segments.length - 1;
  // A thinking segment is done as soon as the model moves on to text or a tool call —
  // collapsing then, instead of at run completion, keeps the response in view while it streams.
  const thinkingLive = (i: number) => live && growing(i);

  // The thinking body is height-capped and scrolls internally. While it streams, follow the
  // tail after each rendered update unless the user scrolled up inside it (returning to its
  // bottom resumes); the pin logic is shared with the chat scroller. A closed body has no
  // layout box (see the CSS), so a scrollTop write then is a no-op and the browser restores
  // the old offset on reopen — reset to the top on toggle instead, so a reopened trace
  // reads from the start.
  let thinkingPin: ScrollPin | null = null;
  function followTail(active: boolean) {
    return (node: HTMLElement) => {
      if (!active) {
        const details = node.parentElement as HTMLDetailsElement | null;
        const onToggle = () => {
          if (details?.open) node.scrollTop = 0;
        };
        details?.addEventListener("toggle", onToggle);
        return () => details?.removeEventListener("toggle", onToggle);
      }
      const pin = new ScrollPin({ threshold: 8 });
      const detach = pin.attach(node);
      thinkingPin = pin;
      pin.scrollToBottom();
      return () => {
        detach();
        if (thinkingPin === pin) thinkingPin = null;
      };
    };
  }
  const followThinking = () => thinkingPin?.follow();
  const truncated = $derived(isCutOff(turn));
  const truncatedDetail = $derived(truncated ? cutOffDetail(turn) : null);
  const limited = $derived(turn.phase === "completed" && isContinuable(turn));
  const timeLimited = $derived(turn.stopReason === "time_limit");
  // The last segment may end mid-formula while streaming, or when the run was stopped,
  // failed or hit the token or time limit; render unclosed math there as pending source. Read it
  // through {@const} in the markup: `turn` is a new object on every delta, and an inline
  // call would re-run every segment's render attachment each time.
  const cutShort = $derived(live || turn.phase === "cancelled" || turn.phase === "failed" || truncated || timeLimited);
  const partialAt = (i: number) => cutShort && growing(i);
  const usageText = $derived.by(() => {
    const u = turn.usage;
    if (!u) return null;
    const parts = [];
    if (u.input_tokens != null) parts.push(`${u.input_tokens} in`);
    if (u.output_tokens != null) parts.push(`${u.output_tokens} out`);
    if (u.cache_read_tokens) parts.push(`${u.cache_read_tokens} cached`);
    return parts.join(" · ");
  });

  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  // Copies the raw markdown source of the response (the streamed text is markdown already).
  async function copyResponse() {
    if (await copyText(fullText)) {
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => (copied = false), 1400);
    }
  }

  // Code-block copy buttons live inside {@html} output, so handle their clicks with one
  // delegated listener on the article (imperative, to avoid an a11y warning on a div).
  function onCopyClick(e: MouseEvent) {
    const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>("button.code-copy");
    if (!btn) return;
    const code = btn.closest(".code-block")?.querySelector("pre code")?.textContent ?? "";
    void copyText(code).then((ok) => {
      if (!ok) return;
      btn.classList.add("copied");
      setTimeout(() => btn.classList.remove("copied"), 1400);
    });
  }

  let articleEl = $state<HTMLElement>();
  $effect(() => {
    const el = articleEl;
    if (!el) return;
    el.addEventListener("click", onCopyClick);
    return () => el.removeEventListener("click", onCopyClick);
  });
</script>

<article class="assistant" aria-label="Assistant" bind:this={articleEl}>
  <div class="avatar" class:live aria-hidden="true"></div>

  <div class="content">
    <header class="rail" aria-live="polite">
      <span class="phase" class:live data-phase={turn.phase}>{phaseLabel[turn.phase]}</span>
      {#if model}<span class="meta">{model}</span>{/if}
      {#if usageText}<span class="meta">{usageText}</span>{/if}
      {#if turn.desynced}<span class="meta warn" title="Some events were missed">desynced</span>{/if}
    </header>

    {#each turn.notices as notice (notice)}
      <p class="notice">{notice}</p>
    {/each}
    {#if truncated}
      <div class="notice" role="status">
        <p>
          Response was cut off: the model reached its output limit or the server's context window.
          {#if truncatedDetail}<strong>{truncatedDetail}</strong>{/if}
        </p>
        <p class="hint">
          If the server serves a smaller context than this provider's <em>Context window</em> setting
          (provider settings → Advanced settings), lower the setting to match.
        </p>
      </div>
    {/if}

    <div class="body selectable">
      {#each turn.segments as seg, i (i)}
        {#if seg.kind === "thinking"}
          {#if seg.text.trim()}
            {@const active = thinkingLive(i)}
            {@const partial = partialAt(i)}
            <details class="thinking-block" open={active}>
              <summary>{active ? "Thinking…" : "Thoughts"}</summary>
              <div
                class="markdown thinking-body"
                {@attach followTail(active)}
                {@attach markdownView(seg.text, { partial, caret: active, deferred: active, onrender: active ? followThinking : undefined })}
              ></div>
            </details>
          {/if}
        {:else if seg.kind === "text"}
          {@const last = live && growing(i)}
          {@const partial = partialAt(i)}
          <div class="markdown" {@attach markdownView(seg.text, { partial, caret: last, deferred: last })}></div>
        {:else if seg.kind === "tool"}
          <ToolCallCard segment={seg} runId={turn.runId} {chatId} />
          {#if !seg.isError}
            {#each artifactRefs(seg.content) as ref (ref.id)}
              <ArtifactView {chatId} {ref} />
            {/each}
          {/if}
        {/if}
      {/each}
      {#if live && turn.writing}
        <div class="writing" role="status">
          <span class="spinner" aria-hidden="true"></span>
          <span class="writing-label">{writingLabel(turn.writing, nativeStore.status, artifactStore.status)}</span>
        </div>
      {:else if waitingForModel(turn)}
        <div class="thinking" aria-hidden="true"><span></span><span></span><span></span></div>
      {/if}
      {#if turn.error}
        <div class="error" role="alert">
          <p>{turn.error}</p>
          <button class="btn-outline btn-sm" onclick={onretry}>Try again</button>
        </div>
      {:else if turn.phase === "cancelled"}
        <div class="stopped">
          <span>Stopped.</span>
          <button class="btn-ghost btn-sm" onclick={onretry}>Regenerate</button>
        </div>
      {:else if limited}
        <div class="step-limit" role="status">
          <p>Stopped at the {timeLimited ? "time limit for scheduled runs" : "tool step limit"} before the model finished. It may have more to do.</p>
          {#if oncontinue}
            <button class="btn-outline btn-sm" onclick={oncontinue} title="Send “Continue the task.” in this chat">Continue</button>
          {/if}
        </div>
      {/if}
    </div>

    {#if fullText}
      <div class="actions">
        <button
          class="icon-btn"
          class:copied
          onclick={copyResponse}
          title={copied ? "Copied" : "Copy response"}
          aria-label="Copy response"
        >
          {#if copied}
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><path d="M2.5 8.5 6 12 13.5 4"/></svg>
          {:else}
            <svg viewBox="0 0 16 16" width="14" height="14" fill="none" stroke="currentColor" stroke-width="1.5" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true"><rect x="5.5" y="5.5" width="8" height="8" rx="1.5"/><path d="M10.5 5.5v-2A1.5 1.5 0 0 0 9 2H3.5A1.5 1.5 0 0 0 2 3.5V9a1.5 1.5 0 0 0 1.5 1.5h2"/></svg>
          {/if}
        </button>
      </div>
    {/if}
  </div>
</article>

<style>
  .assistant {
    display: grid;
    grid-template-columns: 28px minmax(0, 1fr);
    gap: var(--space-3);
    align-items: start;
  }
  .avatar {
    width: 28px;
    height: 28px;
    border-radius: 50%;
    background: conic-gradient(from 200deg, var(--accent), var(--accent-soft) 70%);
    margin-top: 2px;
  }
  .avatar.live {
    animation: spin 2.4s linear infinite;
  }
  .content {
    min-width: 0;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-2);
  }
  .rail {
    display: flex;
    gap: var(--space-2);
    align-items: center;
    font-size: 12px;
    color: var(--fg-faint);
    min-height: 22px;
  }
  .phase {
    display: inline-flex;
    align-items: center;
    gap: 6px;
    padding: 2px 8px;
    border-radius: 999px;
    background: var(--bg-sunken);
    color: var(--fg-muted);
  }
  .phase.live::before {
    content: "";
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--accent);
    animation: pulse 1.2s ease-in-out infinite;
  }
  .phase[data-phase="failed"] {
    color: var(--danger);
    background: var(--danger-soft);
  }
  .phase[data-phase="cancelled"] {
    color: var(--warning);
  }
  .meta::before {
    content: "·";
    margin-right: var(--space-2);
  }
  .warn {
    color: var(--warning);
  }
  .notice {
    margin: 0;
    font-size: 12.5px;
    color: var(--fg-muted);
    padding: 6px 10px;
    border-left: 2px solid var(--warning);
    background: var(--bg-sunken);
    border-radius: 0 var(--radius-sm) var(--radius-sm) 0;
  }
  .notice p {
    margin: 0;
  }
  .notice strong {
    font-weight: 600;
    color: var(--fg);
  }
  .notice .hint {
    margin-top: 2px;
    font-size: 12px;
  }
  .body {
    font-size: 15px;
    line-height: 1.65;
    min-width: 0;
  }
  /* Long unbroken tokens (URLs, identifiers) must wrap instead of overflowing. */
  .markdown {
    overflow-wrap: break-word;
    word-break: break-word;
    min-width: 0;
  }
  /* Streaming cursor: placed by placeStreamCursor at the end of the deepest trailing text, so it
     follows tokens into nested lists, table cells, blockquotes, and code. */
  .markdown :global(.stream-cursor) {
    display: inline-block;
    width: 8px;
    height: 1em;
    background: var(--accent);
    border-radius: 2px;
    animation: pulse 1s ease-in-out infinite;
    vertical-align: -0.12em;
    margin-left: 2px;
  }
  .thinking {
    display: inline-flex;
    gap: 5px;
    padding: 8px 0;
  }
  .thinking span {
    width: 6px;
    height: 6px;
    border-radius: 50%;
    background: var(--fg-faint);
    animation: pulse 1.2s ease-in-out infinite;
  }
  .thinking span:nth-child(2) {
    animation-delay: 0.2s;
  }
  .thinking span:nth-child(3) {
    animation-delay: 0.4s;
  }
  /* Sized like a tool card's header, which takes its place. */
  .writing {
    display: flex;
    align-items: center;
    gap: 8px;
    padding: 7px 10px;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
    color: var(--fg-muted);
    font-size: 12.5px;
    line-height: 1.4;
  }
  .writing-label {
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .spinner {
    flex: none;
    width: 11px;
    height: 11px;
    border: 2px solid var(--border-strong);
    border-top-color: var(--accent);
    border-radius: 50%;
    animation: spin 0.8s linear infinite;
  }
  .error {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: 10px 12px;
    border-radius: var(--radius-md);
    background: var(--danger-soft);
    color: var(--danger);
    font-size: 13.5px;
    margin-top: var(--space-2);
  }
  .error p {
    margin: 0;
    flex: 1;
  }
  .step-limit {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: 8px 12px;
    border-left: 2px solid var(--warning);
    border-radius: 0 var(--radius-md) var(--radius-md) 0;
    background: var(--bg-sunken);
    color: var(--fg-muted);
    font-size: 13.5px;
    margin-top: var(--space-2);
  }
  .step-limit p {
    margin: 0;
    flex: 1;
  }
  .stopped {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    color: var(--fg-faint);
    font-size: 13px;
    margin-top: var(--space-2);
  }
  .thinking-block {
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--bg-sunken);
    font-size: 13px;
    line-height: 1.55;
    min-width: 0;
    max-width: 100%;
    margin: var(--space-2) 0;
  }
  .thinking-block:first-child {
    margin-top: 0;
  }
  .thinking-block > summary {
    padding: 6px 10px;
    color: var(--fg-faint);
    cursor: default;
    user-select: none;
    list-style-position: inside;
  }
  .thinking-body {
    padding: 2px 10px 8px;
    color: var(--fg-muted);
    border-top: 1px solid var(--border);
    max-height: min(320px, 40vh);
    overflow-y: auto;
    /* overflow-y: auto alone computes overflow-x to auto, and the body is re-rendered on every
       delta while mid-stream markdown changes shape — a horizontal scrollbar would flicker in and
       out. Clip it; wide children (tables, display math) keep their own scrollers. The stable
       gutter (ignored before Safari 18.2) stops a classic Windows scrollbar from reflowing the
       text when the body first hits its max-height. */
    overflow-x: hidden;
    scrollbar-gutter: stable;
  }
  /* Reasoning often indents bullets 4+ spaces, which markdown renders as code blocks. Wrap code
     here instead of scrolling it: a per-line scroller that is rebuilt on each delta flickers and
     loses its scroll offset. */
  .markdown.thinking-body :global(pre) {
    white-space: pre-wrap;
    overflow-wrap: anywhere;
    overflow-x: hidden;
  }
  /* Chromium hides a closed <details> body with content-visibility: hidden. In WebView2 a
     Thinking block collapsing that way can freeze the chat scroller's wheel range at its
     pre-collapse size: later growth is reachable only programmatically, and wheel input
     snaps back to the stale maximum (issue #31). Hide the closed body with display: none
     instead. ::details-content is Chromium 131+ / Safari 18.4+; the @supports gate keeps
     older engines (the macOS 12 WebKit) on their native hiding, byte-for-byte unchanged. */
  @supports selector(::details-content) {
    .thinking-block::details-content {
      content-visibility: visible;
    }
    .thinking-block:not([open]) > .thinking-body {
      display: none;
    }
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .avatar.live,
    .phase.live::before,
    .spinner,
    .thinking span {
      animation: none;
    }
    .markdown :global(.stream-cursor) {
      animation: none;
    }
  }

  /* Markdown output (global because the HTML is injected). */
  .markdown :global(> :first-child) {
    margin-top: 0;
  }
  .markdown :global(> :last-child) {
    margin-bottom: 0;
  }
  .markdown :global(p),
  .markdown :global(ul),
  .markdown :global(ol),
  .markdown :global(blockquote) {
    margin: 0 0 0.9em;
  }
  .markdown :global(h1),
  .markdown :global(h2),
  .markdown :global(h3) {
    margin: 1.2em 0 0.5em;
    line-height: 1.3;
    font-weight: 600;
  }
  .markdown :global(h1) {
    font-size: 1.35em;
  }
  .markdown :global(h2) {
    font-size: 1.2em;
  }
  .markdown :global(h3) {
    font-size: 1.05em;
  }
  .markdown :global(a) {
    color: var(--accent);
    text-decoration: underline;
    text-underline-offset: 2px;
  }
  .markdown :global(code) {
    background: var(--code-bg);
    padding: 1px 5px;
    border-radius: 4px;
  }
  .markdown :global(.code-block) {
    position: relative;
    margin: 0.6em 0 1em;
    border: 1px solid var(--border);
    border-radius: var(--radius-md);
    background: var(--code-bg);
    /* Clip the header strip and pre to the block's rounded corners; pre scrolls internally. */
    overflow: hidden;
  }
  .markdown :global(.code-head) {
    display: flex;
    align-items: center;
    justify-content: space-between;
    padding: 3px 6px 3px 12px;
    background: var(--bg-sunken);
    border-bottom: 1px solid var(--border);
    font-size: 11px;
    color: var(--fg-faint);
    font-family: var(--font-mono);
    min-height: 26px;
  }
  /* The icon is a -webkit-mask data-URI on a ::before so the glyph renders in currentColor
     and no SVG markup is needed in sanitized HTML (DOMPurify strips SVG geometry attrs). */
  .markdown :global(.code-copy) {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 22px;
    height: 22px;
    padding: 0;
    border-radius: var(--radius-sm);
    color: var(--fg-faint);
  }
  .markdown :global(.code-copy::before) {
    content: "";
    width: 13px;
    height: 13px;
    background-color: currentColor;
    mask-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16' fill='none' stroke='black' stroke-width='1.5' stroke-linecap='round' stroke-linejoin='round'%3E%3Crect x='5.5' y='5.5' width='8' height='8' rx='1.5'/%3E%3Cpath d='M10.5 5.5v-2A1.5 1.5 0 0 0 9 2H3.5A1.5 1.5 0 0 0 2 3.5V9a1.5 1.5 0 0 0 1.5 1.5h2'/%3E%3C/svg%3E");
    -webkit-mask-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16' fill='none' stroke='black' stroke-width='1.5' stroke-linecap='round' stroke-linejoin='round'%3E%3Crect x='5.5' y='5.5' width='8' height='8' rx='1.5'/%3E%3Cpath d='M10.5 5.5v-2A1.5 1.5 0 0 0 9 2H3.5A1.5 1.5 0 0 0 2 3.5V9a1.5 1.5 0 0 0 1.5 1.5h2'/%3E%3C/svg%3E");
    mask-position: center;
    -webkit-mask-position: center;
    mask-repeat: no-repeat;
    -webkit-mask-repeat: no-repeat;
    mask-size: contain;
    -webkit-mask-size: contain;
  }
  .markdown :global(.code-copy:hover) {
    background: var(--bg-hover);
    color: var(--fg);
  }
  .markdown :global(.code-copy.copied) {
    color: var(--success);
  }
  .markdown :global(.code-copy.copied::before) {
    mask-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16' fill='none' stroke='black' stroke-width='1.8' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M2.5 8.5 6 12 13.5 4'/%3E%3C/svg%3E");
    -webkit-mask-image: url("data:image/svg+xml,%3Csvg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 16 16' fill='none' stroke='black' stroke-width='1.8' stroke-linecap='round' stroke-linejoin='round'%3E%3Cpath d='M2.5 8.5 6 12 13.5 4'/%3E%3C/svg%3E");
  }
  .markdown :global(pre) {
    margin: 0;
    padding: 12px 14px;
    border: none;
    border-radius: 0;
    background: transparent;
    overflow-x: auto;
    font-size: 13px;
    line-height: 1.5;
  }
  .markdown :global(pre code) {
    background: none;
    padding: 0;
  }
  .markdown :global(blockquote) {
    border-left: 3px solid var(--border-strong);
    padding-left: 12px;
    color: var(--fg-muted);
  }
  /* display:block lets a too-wide table scroll inside itself instead of widening the page. */
  .markdown :global(table) {
    display: block;
    overflow-x: auto;
    border-collapse: collapse;
    margin: 0.6em 0 1em;
    font-size: 0.95em;
    max-width: 100%;
  }
  .markdown :global(th),
  .markdown :global(td) {
    border: 1px solid var(--border);
    padding: 5px 10px;
    text-align: left;
  }
  .markdown :global(img) {
    max-width: 100%;
    height: auto;
  }
  .markdown :global(hr) {
    border: none;
    border-top: 1px solid var(--border);
    margin: 1.2em 0;
  }
  .markdown :global(.katex) {
    font-size: 1.06em;
  }
  /* Wide display math scrolls inside itself instead of widening the page (same fix as tables). */
  .markdown :global(.katex-block) {
    overflow-x: auto;
    overflow-y: hidden;
    margin: 0.6em 0 1em;
    padding: 4px 0;
  }
  /* Unfinished math (streaming, stopped or cut off): the source so far, muted monospace inside the
     same .katex-block, so swapping in the rendered formula keeps identical margins. */
  .markdown :global(.katex-pending) {
    font-family: var(--font-mono);
    font-size: 0.85em;
    color: var(--fg-faint);
    white-space: pre-wrap;
    overflow-wrap: anywhere;
  }
  .markdown :global(.katex-error) {
    font-family: var(--font-mono);
    font-size: 0.9em;
    color: var(--danger, #c0392b);
  }
  .actions {
    display: flex;
    gap: 2px;
    margin-top: 2px;
  }
  .icon-btn {
    display: inline-flex;
    align-items: center;
    justify-content: center;
    width: 26px;
    height: 26px;
    padding: 0;
    border-radius: var(--radius-sm);
    color: var(--fg-faint);
  }
  .icon-btn:hover {
    background: var(--bg-hover);
    color: var(--fg-muted);
  }
  .icon-btn.copied {
    color: var(--success);
  }
</style>
