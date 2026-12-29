<script lang="ts">
  import { mcpStore } from "./mcp-store.svelte";
  import ToolAccessBadge from "./ToolAccessBadge.svelte";
  import ToolPolicySelect from "./ToolPolicySelect.svelte";
  import Switch from "$lib/components/Switch.svelte";
  import { trapFocus } from "$lib/focus-trap";
  import ServerIconView from "./ServerIconView.svelte";
  import { authForm, authInput, blankAuth, elapsed, redirectUri, statusText, type AuthForm } from "./connection";
  import {
    describeError,
    type KeyValueInput,
    type McpServerInput,
    type McpServerView,
    type McpTransport,
    type ToolLoading,
    type ToolPolicy,
  } from "$lib/ipc/commands";

  let { onclose }: { onclose: () => void } = $props();

  type Form = {
    id: string | null;
    name: string;
    transport: McpTransport;
    command: string;
    cwd: string;
    env: KeyValueInput[];
    url: string;
    headers: KeyValueInput[];
    auth: AuthForm;
    default_policy: ToolPolicy;
    call_timeout_secs: string;
  };

  const policies: { value: ToolPolicy; label: string }[] = [
    { value: "always_allow", label: "Always allow — tools run without asking" },
    { value: "ask", label: "Ask — approve each call in the chat" },
    { value: "block", label: "Disable — tools are hidden from the model" },
  ];

  let editing = $state<Form | null>(null);
  let busy = $state(false);
  let testing = $state(false);
  let notice = $state<{ ok: boolean; text: string } | null>(null);
  let dialog = $state<HTMLElement | null>(null);
  let jsonImport = $state("");
  let showImport = $state(false);

  function blankForm(): Form {
    return { id: null, name: "", transport: "stdio", command: "", cwd: "", env: [], url: "", headers: [], auth: blankAuth(), default_policy: "ask", call_timeout_secs: "120" };
  }

  // Leaving a form doesn't stop its connect, but the next form isn't held up by it.
  function openForm(form: Form) {
    editing = form;
    busy = false;
    testing = false;
  }

  function startNew() {
    openForm(blankForm());
    notice = null;
  }

  function joinCommand(s: McpServerView) {
    return [s.command, ...s.args].join(" ");
  }

  function startEdit(s: McpServerView) {
    openForm({
      id: s.id,
      name: s.name,
      transport: s.transport,
      command: s.transport === "stdio" ? joinCommand(s) : "",
      cwd: s.cwd ?? "",
      env: s.env.map((e) => ({ name: e.name, value: e.secret ? "" : e.value, secret: e.secret })),
      url: s.url,
      headers: s.headers.map((e) => ({ name: e.name, value: e.secret ? "" : e.value, secret: e.secret })),
      auth: authForm(s.auth),
      default_policy: s.default_policy,
      call_timeout_secs: String(s.call_timeout_secs),
    });
    notice = null;
    showImport = false;
    jsonImport = "";
  }

  function toInput(f: Form): McpServerInput {
    const timeout = Number.parseInt(f.call_timeout_secs, 10);
    return {
      id: f.id,
      name: f.name,
      transport: f.transport,
      command: f.transport === "stdio" ? f.command : "",
      env: f.transport === "stdio" ? f.env.filter((e) => e.name.trim()) : [],
      cwd: f.transport === "stdio" ? f.cwd.trim() || null : null,
      url: f.transport === "streamable_http" ? f.url : "",
      headers: f.transport === "streamable_http" ? f.headers.filter((e) => e.name.trim()) : [],
      auth: f.transport === "streamable_http" ? authInput(f.auth) : { kind: "none" },
      default_policy: f.default_policy,
      call_timeout_secs: Number.isFinite(timeout) && timeout > 0 ? timeout : 120,
    };
  }

  // Heuristic for marking imported env/header values as keychain secrets.
  const SECRETISH = /key|token|secret|auth|pass|credential|cookie/i;

  // Quotes a value so Rust's split_command parses it back as one arg (round-trips
  // spaces, quotes and backslashes).
  const shellQuote = (s: string) => (/[\s"'\\]/.test(s) ? '"' + s.replace(/["\\]/g, "\\$1") + '"' : s);

  // Accepts the standard {"mcpServers": {name: {command,args,env} | {url,headers}}} shape.
  function applyImport() {
    if (!editing) return;
    try {
      const parsed = JSON.parse(jsonImport);
      const servers = parsed.mcpServers ?? parsed;
      const first = Object.entries(servers)[0];
      if (!first) throw new Error("no servers found");
      const [name, cfg] = first as [string, Record<string, unknown>];
      if (typeof cfg.url === "string" && cfg.url) {
        editing.transport = "streamable_http";
        editing.url = cfg.url;
        editing.headers = Object.entries((cfg.headers as Record<string, string>) ?? {}).map(([n, v]) => ({ name: n, value: v, secret: SECRETISH.test(n) }));
      } else {
        editing.transport = "stdio";
        const cmd = [cfg.command, ...((cfg.args as string[]) ?? [])].filter(Boolean).map((a) => shellQuote(String(a))).join(" ");
        editing.command = cmd;
        editing.env = Object.entries((cfg.env as Record<string, string>) ?? {}).map(([n, v]) => ({ name: n, value: v, secret: SECRETISH.test(n) }));
      }
      if (!editing.name) editing.name = name;
      showImport = false;
      notice = { ok: true, text: `Imported "${name}" — review and save.` };
    } catch (e) {
      notice = { ok: false, text: `Could not parse JSON: ${describeError(e)}` };
    }
  }

  // Saves the form and connects, waiting for the outcome. A new server's id goes into the
  // form in between, so its progress and Cancel appear while it starts.
  async function saveAndConnect(form: Form): Promise<McpServerView | undefined> {
    const id = await mcpStore.save(toInput(form), true);
    form.id ??= id;
    const find = () => mcpStore.servers.find((s) => s.id === id);
    if (find()?.enabled) await mcpStore.reconnect(id);
    return find();
  }

  // "Save & test" reports what happened, if its form is still open by then.
  async function save(test: boolean) {
    const form = editing;
    if (!form) return;
    busy = true;
    testing = test;
    notice = null;
    try {
      if (!test) {
        const id = await mcpStore.save(toInput(form), false);
        if (editing !== form) return;
        const s = mcpStore.servers.find((x) => x.id === id);
        // A plain save is done with the form: return to the start screen.
        editing = null;
        const name = s?.name ?? "Connection";
        notice = { ok: true, text: s && !s.enabled ? `Saved "${name}". It is disabled — turn it on to connect.` : `Saved "${name}".` };
        return;
      }
      const s = await saveAndConnect(form);
      if (editing !== form || !s) return;
      if (!s.enabled) {
        notice = { ok: true, text: "Saved. This connection is disabled — turn it on to connect." };
      } else if (s.status.kind === "connected") {
        const n = s.tools.length;
        notice = { ok: true, text: `Saved and connected · ${n} tool${n === 1 ? "" : "s"} discovered${n ? " — set their permissions below." : "."}` };
      } else if (s.status.kind === "needs_auth") {
        notice = { ok: true, text: "Saved. Sign in to connect." };
      } else if (s.status.kind === "failed") {
        notice = { ok: false, text: "Saved, but the connection failed — see the error above." };
      } else {
        notice = { ok: true, text: "Saved. Connecting was cancelled." };
      }
    } catch (e) {
      if (editing === form) notice = { ok: false, text: describeError(e) };
    } finally {
      if (editing === form || !editing) {
        busy = false;
        testing = false;
      }
    }
  }

  // Sign-in and Reconnect act on the saved config, so save the form first —
  // a just-typed client ID or secret must be in effect. The save connects and waits for
  // the outcome (Reconnect needs nothing more; Sign in can't race a background connect).
  async function saveAnd(action?: (id: string) => Promise<unknown>) {
    const form = editing;
    if (!form) return;
    busy = true;
    notice = null;
    try {
      const s = await saveAndConnect(form);
      // Idle: cancelled meanwhile.
      if (s && s.enabled && s.status.kind !== "idle") await action?.(s.id);
    } catch (e) {
      if (editing === form) notice = { ok: false, text: describeError(e) };
    } finally {
      if (editing === form || !editing) busy = false;
    }
  }

  async function setEnabled(s: McpServerView, enabled: boolean) {
    notice = null;
    try {
      await mcpStore.setEnabled(s.id, enabled);
    } catch (e) {
      notice = { ok: false, text: describeError(e) };
    }
  }

  async function act(p: Promise<unknown>) {
    try {
      await p;
    } catch (e) {
      notice = { ok: false, text: describeError(e) };
    }
  }

  function setDefault(s: McpServerView, policy: ToolPolicy) {
    if (editing) editing.default_policy = policy;
    void act(mcpStore.setDefaultPolicy(s.id, policy));
  }

  async function remove(s: McpServerView) {
    if (!confirm(`Remove "${s.name}"? Its secrets will be deleted from the keychain.`)) return;
    busy = true;
    try {
      await mcpStore.remove(s.id);
      if (editing?.id === s.id) editing = null;
    } catch (e) {
      notice = { ok: false, text: describeError(e) };
    } finally {
      busy = false;
    }
  }

  function onKeydown(e: KeyboardEvent) {
    if (e.key === "Escape") onclose();
  }

  const current = $derived(editing?.id ? mcpStore.servers.find((s) => s.id === editing?.id) : undefined);
  const connecting = $derived(!!current?.enabled && current.status.kind === "connecting");

  // Elapsed time and output of a start in progress.
  $effect(() => {
    if (!connecting) return;
    const timer = setInterval(() => void mcpStore.refreshServers(), 1000);
    return () => clearInterval(timer);
  });
  const overrideCount = $derived(current ? Object.keys(current.tool_policies).length : 0);

  $effect(() => {
    dialog?.focus();
  });
</script>

<div class="backdrop" role="presentation" onclick={(e) => e.target === e.currentTarget && onclose()}>
  <div class="dialog" role="dialog" aria-modal="true" aria-labelledby="conn-title" tabindex="-1" bind:this={dialog} use:trapFocus onkeydown={onKeydown}>
    <header class="head">
      <h2 id="conn-title">Connections</h2>
      <button class="btn-ghost" onclick={onclose} aria-label="Close">✕</button>
    </header>

    <div class="body">
      <aside class="list">
        {#each mcpStore.servers as s (s.id)}
          <button class="item" class:active={editing?.id === s.id} onclick={() => startEdit(s)}>
            <span class="item-name"><ServerIconView icon={s.icon} name={s.name} /> <span class="item-label">{s.name}</span></span>
            <span class="item-sub">{s.transport === "stdio" ? "local" : "remote"} · {statusText(s)}</span>
          </button>
        {/each}
        <button class="btn-outline add" onclick={startNew}>+ Add connection</button>
        <div class="global">
          <span class="glabel">Tool loading</span>
          <select value={mcpStore.settings.loading} onchange={(e) => mcpStore.setLoading(e.currentTarget.value as ToolLoading)}>
            <option value="auto">Auto</option>
            <option value="all">Always load all</option>
            <option value="on_demand">On-demand search</option>
          </select>
          <p class="ghint">On-demand sends a small `find_tools` search instead of every definition — the model loads what it needs, keeping prompts small when many servers are connected.</p>
        </div>
      </aside>

      <div class="form">
        {#if editing}
          {#if current}
            <div class="enabled-bar" class:off={!current.enabled}>
              <Switch checked={current.enabled} disabled={busy && !connecting} onchange={(v) => setEnabled(current, v)}>
                <span class="swlabel">{current.enabled ? "Enabled" : "Disabled"}</span>
              </Switch>
              <span class="estatus">
                {#if current.enabled}
                  {statusText(current)}{connecting && current.connecting_secs != null ? ` ${elapsed(current.connecting_secs)}` : ""}{current.server_info ? ` · ${current.server_info}` : ""}
                {:else}
                  Not connected and not offered to any chat or agent.
                {/if}
              </span>
              {#if current.enabled && current.auth.kind === "oauth_user"}
                {#if current.status.kind === "authorizing"}
                  <button class="btn-ghost btn-sm" onclick={() => act(mcpStore.cancelSignIn(current.id))}>Cancel sign-in</button>
                {:else if current.signed_in}
                  <span class="signed" title="Tokens are stored in the system credential store">Signed in</span>
                  <button class="btn-ghost btn-sm" onclick={() => act(mcpStore.signOut(current.id))} disabled={busy}>Sign out</button>
                {:else}
                  <button class="btn-outline btn-sm" onclick={() => void saveAnd((id) => mcpStore.signIn(id))} disabled={busy}>Sign in</button>
                {/if}
              {/if}
              {#if connecting}
                <button class="btn-ghost btn-sm" onclick={() => act(mcpStore.cancelConnect(current.id))}>Cancel</button>
              {:else if current.enabled && current.status.kind !== "authorizing"}
                <button class="btn-ghost btn-sm" onclick={() => void saveAnd()} disabled={busy}>Reconnect</button>
              {/if}
            </div>
            {#if connecting && current.transport === "stdio" && (current.connecting_secs ?? 0) >= 3}
              <p class="phint">The first start can take a few minutes while the command downloads what it needs.</p>
              {#if current.stderr_tail.length}
                <pre class="stderr selectable">{current.stderr_tail.slice(-8).join("\n")}</pre>
              {/if}
            {:else if current.enabled && current.status.kind === "failed"}
              <p class="result bad" role="status">{current.status.error}</p>
              {#if current.stderr_tail.length}
                <pre class="stderr selectable">{current.stderr_tail.slice(-8).join("\n")}</pre>
              {/if}
            {:else if current.enabled && current.status.kind === "needs_auth"}
              <div class="result info" role="status">
                <span>{current.status.reason ?? "Sign in with your browser to connect."}</span>
              </div>
            {:else if current.enabled && current.status.kind === "authorizing"}
              <p class="result ok" role="status">Finish signing in in your browser. This page updates when you're done.</p>
            {/if}
          {/if}

          <div class="row2">
            <label>
              <span>Transport</span>
              <select bind:value={editing.transport}>
                <option value="stdio">Local command (stdio)</option>
                <option value="streamable_http">Remote server (HTTP)</option>
              </select>
            </label>
            <label>
              <span>Name</span>
              <input type="text" bind:value={editing.name} placeholder="filesystem" maxlength="64" />
            </label>
          </div>

          {#if editing.transport === "stdio"}
            <label>
              <span>Command <small>(e.g. npx -y @modelcontextprotocol/server-everything)</small></span>
              <input type="text" bind:value={editing.command} spellcheck="false" placeholder="npx -y some-mcp-server --flag" />
            </label>
            <label>
              <span>Working directory <small>(optional)</small></span>
              <input type="text" bind:value={editing.cwd} placeholder="~/project" />
            </label>
            <fieldset class="kvs">
              <legend>Environment <small>(secret values go to the keychain; leave a saved secret blank to keep it)</small></legend>
              {#each editing.env as e, i (i)}
                <div class="kvrow">
                  <input type="text" bind:value={e.name} placeholder="NAME" spellcheck="false" />
                  <input type={e.secret ? "password" : "text"} bind:value={e.value} placeholder={e.secret ? "saved — blank keeps it" : "value"} autocomplete="off" />
                  <label class="sec"><input type="checkbox" bind:checked={e.secret} /> secret</label>
                  <button class="btn-ghost btn-sm" onclick={() => editing && (editing.env = editing.env.filter((_, j) => j !== i))} aria-label="Remove">✕</button>
                </div>
              {/each}
              <button class="btn-ghost btn-sm" onclick={() => editing && editing.env.push({ name: "", value: "", secret: false })}>+ Variable</button>
            </fieldset>
          {:else}
            <label>
              <span>URL <small>(Streamable HTTP endpoint, e.g. https://host/mcp)</small></span>
              <input type="url" bind:value={editing.url} placeholder="https://example.com/mcp" />
            </label>
            <fieldset class="kvs">
              <legend>Authentication</legend>
              <select bind:value={editing.auth.kind} aria-label="Authentication method">
                <option value="none">None — or credentials in headers below</option>
                <option value="oauth_user">OAuth — sign in with browser</option>
                <option value="oauth_client_credentials">OAuth — client credentials (no browser)</option>
              </select>
              {#if editing.auth.kind !== "none"}
                {@const cc = editing.auth.kind === "oauth_client_credentials"}
                <div class="row2">
                  <label>
                    <span>Client ID <small>{cc ? "(required)" : "(optional — registers automatically if blank)"}</small></span>
                    <input type="text" bind:value={editing.auth.client_id} spellcheck="false" autocomplete="off" />
                  </label>
                  <label>
                    <span>Client secret <small>{cc ? "(required)" : "(optional)"}</small></span>
                    <input type="password" bind:value={editing.auth.client_secret} autocomplete="off" placeholder={editing.auth.has_client_secret ? "saved — blank keeps it" : ""} />
                  </label>
                </div>
                <div class="row2">
                  <label>
                    <span>Scopes <small>(space-separated, optional)</small></span>
                    <input type="text" bind:value={editing.auth.scopes} spellcheck="false" placeholder={cc ? "" : "server default"} />
                  </label>
                  {#if !cc}
                    <label>
                      <span>Callback port <small>(optional)</small></span>
                      <input type="text" inputmode="numeric" bind:value={editing.auth.redirect_port} placeholder="any free port" />
                    </label>
                  {/if}
                </div>
                <p class="phint">
                  {#if cc}
                    The client ID and secret are exchanged for a token directly; the secret is kept in the system credential store.
                  {:else}
                    Redirect URI: <code class="selectable">{redirectUri(editing.auth.redirect_port)}</code> — set a fixed port if your
                    authorization server needs the exact URI registered. Tokens are kept in the system credential store.
                  {/if}
                </p>
              {/if}
            </fieldset>
            <fieldset class="kvs">
              <legend>Headers <small>(mark secrets like tokens — stored in the keychain)</small></legend>
              {#each editing.headers as e, i (i)}
                <div class="kvrow">
                  <input type="text" bind:value={e.name} placeholder="Authorization" spellcheck="false" />
                  <input type={e.secret ? "password" : "text"} bind:value={e.value} placeholder={e.secret ? "saved — blank keeps it" : "value"} autocomplete="off" />
                  <label class="sec"><input type="checkbox" bind:checked={e.secret} /> secret</label>
                  <button class="btn-ghost btn-sm" onclick={() => editing && (editing.headers = editing.headers.filter((_, j) => j !== i))} aria-label="Remove">✕</button>
                </div>
              {/each}
              <button class="btn-ghost btn-sm" onclick={() => editing && editing.headers.push({ name: "", value: "", secret: true })}>+ Header</button>
            </fieldset>
          {/if}

          <div class="row2">
            {#if !current}
              <label>
                <span>Default for new tools</span>
                <select bind:value={editing.default_policy}>
                  {#each policies as p (p.value)}<option value={p.value}>{p.label}</option>{/each}
                </select>
              </label>
            {/if}
            <label>
              <span>Tool call timeout <small>(seconds)</small></span>
              <input type="text" inputmode="numeric" bind:value={editing.call_timeout_secs} placeholder="120" />
            </label>
          </div>

          {#if testing}
            <p class="result ok" role="status">Saved; testing the connection…</p>
          {:else if notice}
            <p class="result" class:ok={notice.ok} class:bad={!notice.ok} role="status">{notice.text}</p>
          {/if}

          {#if current}
            <fieldset class="perms">
              <legend>Tool permissions <small>(saved automatically · defaults for every chat)</small></legend>
              <div class="defrow">
                <span>Default for new tools</span>
                <ToolPolicySelect value={current.default_policy} label="Default permission for new tools" onchange={(p) => setDefault(current, p)} />
                {#if overrideCount}
                  <button class="btn-ghost btn-sm" onclick={() => act(mcpStore.resetToolPolicies(current.id))} title="Clear per-tool choices so every tool follows the default">Reset all to default</button>
                {/if}
              </div>
              {#if current.tools.length}
                {#if current.tools_cached}
                  <p class="phint">Last seen tool list — the server isn't connected. Changes apply when it reconnects.</p>
                {/if}
                <ul class="tools">
                  {#each current.tools as t (t.name)}
                    <li class="tool" class:off={t.policy === "block"}>
                      <span class="tname" title={t.description ?? t.name}>
                        {t.title ?? t.name}{#if t.title && t.title !== t.name}<small> {t.name}</small>{/if}
                      </span>
                      <ToolAccessBadge access={t.access} />
                      {#if t.changed}
                        <span class="warn" title="This tool's definition changed since it was allowed — it will ask for approval again">changed</span>
                      {/if}
                      <ToolPolicySelect value={t.policy} label="Permission for {t.name}" onchange={(p) => act(mcpStore.setToolPolicy(current.id, t.name, p))} />
                    </li>
                  {/each}
                </ul>
                <p class="phint">
                  Badges come from the server's own hints and aren't verified. <strong>Unannotated</strong> tools gave no hint —
                  the MCP spec treats them as potentially destructive, so <em>Ask</em> is the safe choice.
                </p>
              {:else}
                <p class="phint">
                  {current.enabled
                    ? "No tools discovered yet. Use Save & test (or Reconnect) to list this server's tools and set a permission for each."
                    : "Turn the connection on and test it to discover its tools."}
                </p>
              {/if}
            </fieldset>
            {#if current.instructions}
              {@const ins = current.instructions}
              <fieldset class="instr">
                <legend>Server instructions <small>(written by the server · untrusted)</small></legend>
                <div class="instr-row">
                  <Switch checked={ins.status === "included"} onchange={(v) => act(mcpStore.setInstructions(current.id, v ? ins.text : null))}>
                    Add to the system prompt
                  </Switch>
                  {#if ins.status === "changed"}
                    <span class="warn" title="The server changed its instructions since you accepted them — they are left out until you review and turn them on again">changed</span>
                  {/if}
                </div>
                <pre class="instr-text selectable">{ins.text}</pre>
                <p class="phint">
                  Tips from the server on using its tools, sent to the model as untrusted guidance only for chats that can call this
                  server's tools. They are left out again if the server changes them, until you turn them back on.
                </p>
              </fieldset>
            {/if}
          {/if}

          {#if showImport}
            <label>
              <span>Paste an <code>mcpServers</code> JSON config</span>
              <textarea rows="4" spellcheck="false" bind:value={jsonImport} placeholder={'{"mcpServers": {"fs": {"command": "npx", "args": ["-y", "server"]}}}'}></textarea>
            </label>
            <div class="row2">
              <button class="btn-outline btn-sm" onclick={applyImport}>Import into form</button>
              <button class="btn-ghost btn-sm" onclick={() => (showImport = false)}>Cancel</button>
            </div>
          {:else}
            <button class="btn-ghost btn-sm import" onclick={() => (showImport = true)}>Import JSON config…</button>
          {/if}

          <footer class="actions">
            {#if current}
              <button class="btn-danger btn-sm" onclick={() => remove(current)} disabled={busy && !connecting}>Remove</button>
            {/if}
            <span class="spacer"></span>
            <button
              class="btn-outline"
              onclick={() => save(true)}
              disabled={busy || !editing.name || current?.enabled === false}
              title={current?.enabled === false ? "Turn the connection on to test it" : "Save, connect and list the server's tools"}
            >{testing ? "Testing…" : "Save & test"}</button>
            <button class="btn-primary" onclick={() => save(false)} disabled={busy || !editing.name}>Save</button>
          </footer>
        {:else}
          <div class="placeholder">
            {#if notice}
              <p class="result" class:ok={notice.ok} class:bad={!notice.ok} role="status">{notice.text}</p>
            {/if}
            <p>Connect MCP servers to give the model tools. Local servers run as commands (stdio); remote servers use Streamable HTTP.</p>
            <p class="muted">Each tool can be set to Allow, Ask, or Disable — per tool here once the server is connected, or from the ⚒ Tools menu.</p>
            <button class="btn-primary" onclick={startNew}>Add connection</button>
          </div>
        {/if}
      </div>
    </div>
  </div>
</div>

<style>
  .backdrop { position: fixed; inset: 0; background: rgba(0, 0, 0, 0.45); display: grid; place-items: center; z-index: 50; }
  .dialog { width: min(860px, calc(100vw - 48px)); height: min(620px, calc(100vh - 48px)); background: var(--bg-elevated); border: 1px solid var(--border); border-radius: var(--radius-xl); box-shadow: var(--shadow-2); display: flex; flex-direction: column; overflow: hidden; outline: none; }
  .head { display: flex; align-items: center; justify-content: space-between; padding: var(--space-4) var(--space-5); border-bottom: 1px solid var(--border); }
  h2 { margin: 0; font-size: 16px; font-weight: 600; }
  .body { display: grid; grid-template-columns: 260px minmax(0, 1fr); flex: 1; min-height: 0; }
  .list { border-right: 1px solid var(--border); padding: var(--space-3); display: flex; flex-direction: column; gap: 4px; overflow-y: auto; background: var(--bg); }
  .item { display: flex; flex-direction: column; align-items: flex-start; gap: 2px; padding: 8px 10px; text-align: left; width: 100%; }
  .item:hover { background: var(--bg-hover); }
  .item.active { background: var(--accent-soft); }
  .item-name { font-weight: 500; display: flex; align-items: center; gap: 6px; min-width: 0; max-width: 100%; }
  .item-label { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .instr { border: 1px solid var(--border); border-radius: var(--radius-md); padding: var(--space-2) var(--space-3) var(--space-3); display: grid; grid-template-columns: minmax(0, 1fr); gap: 8px; margin: 0; min-width: 0; }
  .instr legend { font-size: 12px; color: var(--fg-muted); padding: 0 4px; }
  .instr legend small { color: var(--fg-faint); }
  .instr-row { display: flex; align-items: center; gap: var(--space-2); font-size: 12.5px; color: var(--fg-muted); }
  .instr-text { margin: 0; max-height: 160px; overflow-y: auto; padding: 6px 8px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--bg); font-family: var(--font-mono); font-size: 11.5px; color: var(--fg-muted); white-space: pre-wrap; overflow-wrap: anywhere; }
  .item-sub { font-size: 11.5px; color: var(--fg-faint); }
  .add { margin-top: auto; justify-content: center; }
  .global { margin-top: var(--space-3); border-top: 1px solid var(--border); padding-top: var(--space-3); display: grid; gap: 6px; }
  .glabel { font-size: 11px; text-transform: uppercase; letter-spacing: 0.07em; color: var(--fg-faint); }
  .global select { font-size: 12px; padding: 5px 8px; }
  .ghint { margin: 0; font-size: 11.5px; color: var(--fg-faint); line-height: 1.45; }
  .form { padding: var(--space-5); display: flex; flex-direction: column; gap: var(--space-3); overflow-y: auto; min-width: 0; }
  label { display: grid; gap: 6px; font-size: 13px; color: var(--fg-muted); }
  label small, .kvs legend small { color: var(--fg-faint); font-weight: normal; }
  .row2 { display: grid; grid-template-columns: 1fr 1fr; gap: var(--space-3); align-items: end; }
  .kvs { border: 1px solid var(--border); border-radius: var(--radius-md); padding: var(--space-2) var(--space-3) var(--space-3); display: grid; gap: 6px; margin: 0; }
  .kvs legend { font-size: 12px; color: var(--fg-muted); padding: 0 4px; }
  .kvrow { display: grid; grid-template-columns: 140px 1fr auto auto; gap: 6px; align-items: center; }
  .kvrow input { padding: 5px 8px; font-size: 12.5px; }
  .sec { display: inline-flex; grid-template-columns: none; flex-direction: row; align-items: center; gap: 4px; font-size: 11px; color: var(--fg-faint); }
  .enabled-bar { display: flex; align-items: center; gap: var(--space-3); padding: 8px 10px; border: 1px solid var(--border); border-radius: var(--radius-md); background: var(--bg); font-size: 12.5px; color: var(--fg-muted); }
  .enabled-bar.off { border-style: dashed; }
  .estatus { flex: 1; min-width: 0; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .swlabel { font-weight: 500; }
  .perms { border: 1px solid var(--border); border-radius: var(--radius-md); padding: var(--space-2) var(--space-3) var(--space-3); display: grid; grid-template-columns: minmax(0, 1fr); gap: 8px; margin: 0; min-width: 0; }
  .perms legend { font-size: 12px; color: var(--fg-muted); padding: 0 4px; }
  .perms legend small { color: var(--fg-faint); }
  .defrow { display: flex; align-items: center; gap: var(--space-2); font-size: 12.5px; color: var(--fg-muted); }
  .defrow :global(.policy) { font-size: 12px; padding: 3px 8px; }
  .tools { list-style: none; margin: 0; padding: 0; display: grid; grid-template-columns: minmax(0, 1fr); gap: 2px; max-height: 260px; overflow-y: auto; border-top: 1px solid var(--border); padding-top: 6px; }
  .tool { display: flex; align-items: center; gap: 6px; font-size: 12.5px; padding: 3px 2px; border-radius: var(--radius-sm); }
  .tool:hover { background: var(--bg-hover); }
  .tool.off .tname { opacity: 0.5; }
  .tname { flex: 1; min-width: 0; overflow-wrap: anywhere; }
  .tname small { color: var(--fg-faint); font-family: var(--font-mono); font-size: 11px; }
  .warn { flex: none; font-size: 10px; font-weight: 600; text-transform: uppercase; letter-spacing: 0.05em; color: var(--warning); border: 1px solid var(--warning); border-radius: var(--radius-sm); padding: 0 4px; }
  .phint { margin: 0; font-size: 11.5px; color: var(--fg-faint); line-height: 1.45; }
  .result { margin: 0; padding: 8px 10px; border-radius: var(--radius-md); font-size: 13px; overflow-wrap: anywhere; }
  .result.ok { background: var(--accent-soft); }
  .result.bad { background: var(--danger-soft); color: var(--danger); }
  .result.info { display: flex; align-items: center; gap: var(--space-3); background: var(--warning-soft); border: 1px solid var(--warning-border); color: var(--warning); }
  .result.info span { flex: 1; min-width: 0; }
  .signed { flex: none; font-size: 11.5px; color: var(--fg-faint); }
  .phint code { font-size: 11px; overflow-wrap: anywhere; }
  .stderr { margin: 0; font-size: 11px; color: var(--fg-faint); max-height: 100px; overflow-y: auto; white-space: pre-wrap; overflow-wrap: anywhere; }
  .actions { display: flex; gap: var(--space-2); align-items: center; margin-top: auto; padding-top: var(--space-3); }
  .spacer { flex: 1; }
  .placeholder { margin: auto; max-width: 42ch; text-align: center; display: grid; gap: var(--space-3); justify-items: center; }
  .placeholder p { margin: 0; }
  .muted { color: var(--fg-faint); font-size: 13px; }
  .import { justify-self: start; }
  textarea { font-family: var(--font-mono); font-size: 12px; resize: vertical; }
</style>
