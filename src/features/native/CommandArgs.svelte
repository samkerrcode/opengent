<script lang="ts">
  // A `run_command` call's arguments, formatted: the exact command (highlighted, hidden
  // characters marked, a line gutter for scripts) and where and how long it runs.
  import { isWindows } from "$lib/platform";
  import { commandView, lineCount, type CommandArgs } from "./command-view";

  let { args }: { args: CommandArgs } = $props();

  // What runs the command here: PowerShell on Windows, bash elsewhere (`sandbox::shell_launch`).
  const language = isWindows ? "powershell" : "bash";
  const lines = $derived(lineCount(args.command));
  const gutter = $derived(Array.from({ length: lines }, (_, i) => i + 1).join("\n"));
</script>

<div class="command">
  <!-- Focusable so a long line or script can be scrolled from the keyboard. -->
  <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
  <div class="scroll" role="region" aria-label="Command" tabindex="0">
    {#if lines > 1}<pre class="gutter" aria-hidden="true">{gutter}</pre>{/if}
    <pre class="code"><code class="hljs" {@attach commandView(args.command, language)}></code></pre>
  </div>
  <dl class="fields">
    <dt>Working directory</dt>
    <dd>
      {#if args.invalidWorkdir !== null}
        Invalid: {args.invalidWorkdir} (the call will fail)
      {:else if args.workdir === null}
        Chat workspace
      {:else}
        <code class="path" {@attach commandView(args.workdir, null)}></code>
      {/if}
    </dd>
    <dt>Timeout</dt>
    <dd>{args.timeout}</dd>
  </dl>
</div>

<style>
  .command {
    display: grid;
    gap: 6px;
    min-width: 0;
  }
  .scroll {
    display: flex;
    min-width: 0;
    max-height: 240px;
    overflow: auto;
    border: 1px solid var(--border);
    border-radius: var(--radius-sm);
    background: var(--code-bg);
    font-family: var(--font-mono);
    font-size: 12px;
    line-height: 1.5;
  }
  pre {
    margin: 0;
    padding: 6px 8px;
    white-space: pre;
    font: inherit;
  }
  .gutter {
    position: sticky;
    left: 0;
    flex: none;
    text-align: right;
    color: var(--fg-faint);
    background: var(--code-bg);
    border-right: 1px solid var(--border);
    user-select: none;
    -webkit-user-select: none;
  }
  .code {
    flex: 1 0 auto;
  }
  /* Every character in the order it runs: right-to-left text can't reorder what's shown. */
  .code,
  .path {
    direction: ltr;
    unicode-bidi: bidi-override;
  }
  .command :global(.mark) {
    display: inline-block;
    margin: 0 1px;
    padding: 0 2px;
    border: 1px solid var(--warning);
    border-radius: 3px;
    color: var(--warning);
    font-size: 10.5px;
    line-height: 1.3;
    font-style: normal;
    font-weight: 500;
  }
  /* A letter that may pass for an ASCII one: its own glyph, underlined. */
  .command :global(.mixed) {
    text-decoration: underline wavy var(--warning);
    text-decoration-skip-ink: none;
    text-underline-offset: 2px;
  }
  .fields {
    display: grid;
    grid-template-columns: max-content 1fr;
    gap: 2px var(--space-2);
    margin: 0;
    font-size: 12px;
  }
  dt {
    color: var(--fg-faint);
  }
  dd {
    margin: 0;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .path {
    font-family: var(--font-mono);
    font-size: 12px;
  }
</style>
