<script lang="ts">
  // Canvas isolation harness driver (#117). Only in builds made with VITE_ISOLATION_HARNESS=1
  // and the `isolation-harness` cargo feature; see scripts/dev/isolation-harness/README.md.
  // Every frame is a real canvas started through the shipped path (harness_canvas wraps
  // canvas::mint) and stopped with the shipped revoke_canvas_token.
  import { invoke } from "@tauri-apps/api/core";
  import { onMount } from "svelte";

  type Msg = Record<string, unknown> & { type?: string };
  type LogEntry = { t: number; kind: string; msg: string };
  type Hit = { t: number; proto: string; line?: string; peer?: string; port?: number };
  type Config = {
    mode: string;
    autorun: boolean;
    dev: boolean;
    pid: number;
    os: string;
    cspMain: string | null;
    isolation: { enforced: boolean; reason: string | null };
    missing: string | null;
    macProxy: string | null;
    steps: string[];
    platform: unknown;
  };
  type Canvas = { url: string; token: string; chat: string; artifact: string; other_chat: string };
  type Csp = "artifact" | "none" | "webrtc-block";

  // Exactly what the shipped canvas card uses.
  const SANDBOX = "allow-scripts";
  const APP = location.origin + "/";
  const NAV_CASES: [string, Csp][] = [
    ["location-href", "artifact"],
    ["location-replace", "artifact"],
    ["location-remote-https", "artifact"],
    ["anchor-self", "artifact"],
    ["anchor-top", "artifact"],
    ["anchor-blank", "artifact"],
    ["anchor-blank-dns", "artifact"],
    ["anchor-ping", "artifact"],
    ["anchor-download", "artifact"],
    ["top-location", "artifact"],
    ["window-open-self", "artifact"],
    ["form-get", "artifact"],
    ["form-post", "artifact"],
    ["meta-refresh", "artifact"],
    ["data-url", "artifact"],
    ["blob-url", "artifact"],
    ["about-blank-write", "artifact"],
    ["javascript-url", "artifact"],
    ["app-origin", "artifact"],
    ["other-artifact", "artifact"],
    ["artifact-other-form", "artifact"],
    ["mailto", "artifact"],
    ["external-scheme", "artifact"],
    ["file-url", "artifact"],
    ["history-push", "artifact"],
    // The same self-navigations with no artifact CSP: only `form-action` differs, so these
    // show the guard (and on Windows the proxy) stop the form cases on their own.
    ["form-get", "none"],
    ["form-post", "none"],
  ];

  let config = $state<Config | null>(null);
  let phase = $state("idle");
  let stage = $state<HTMLDivElement>();
  let rows = $state<{ section: string; name: string; verdict: string; detail: string }[]>([]);

  const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));
  const report = (section: string, value: unknown) => invoke("harness_report", { section, value });

  function canvas(page: string, csp: Csp = "artifact") {
    return invoke<Canvas>("harness_canvas", { page, csp });
  }

  function stop(c: Canvas) {
    return invoke("revoke_canvas_token", { token: c.token });
  }

  /** Another artifact URL in this platform's form: the other chat, with this frame's token. */
  function crossChat(c: Canvas) {
    return c.url.replace(`/${c.chat}/`, `/${c.other_chat}/`);
  }

  function withParams(c: Canvas, params: Record<string, string>) {
    const p = new URLSearchParams({ app: APP, other: crossChat(c), ...params });
    return `${c.url}#${p.toString()}`;
  }

  function runFrame(
    src: string,
    opts: { done?: (m: Msg) => boolean; ms: number; keep?: boolean; height?: number },
  ) {
    return new Promise<{ messages: Msg[]; loads: number; frame: HTMLIFrameElement }>((resolve) => {
      const f = document.createElement("iframe");
      f.setAttribute("sandbox", SANDBOX);
      f.style.cssText = `width:100%;height:${opts.height ?? 150}px;border:2px solid #c00;background:#fff`;
      const messages: Msg[] = [];
      let loads = 0;
      const onMsg = (e: MessageEvent) => {
        if (e.source !== f.contentWindow || !e.data || !(e.data as Msg).harness) return;
        messages.push(e.data as Msg);
        if (opts.done?.(e.data as Msg)) finish();
      };
      const timer = setTimeout(finish, opts.ms);
      function finish() {
        clearTimeout(timer);
        window.removeEventListener("message", onMsg);
        setTimeout(() => {
          if (!opts.keep) f.remove();
          resolve({ messages, loads, frame: f });
        }, 50);
      }
      f.addEventListener("load", () => loads++);
      window.addEventListener("message", onMsg);
      f.src = src;
      stage!.appendChild(f);
    });
  }

  async function sideEffects(t0: number, t1: number) {
    const log = await invoke<LogEntry[]>("harness_log");
    const hits = await invoke<Hit[]>("harness_listener_hits");
    const inWin = <T extends { t: number }>(x: T) => x.t >= t0 && x.t <= t1;
    return {
      app: log.filter((e) => e.kind.startsWith("trace") && inWin(e)).map((e) => e.msg),
      canary: log.filter((e) => e.kind === "CANARY").map((e) => e.msg),
      listener: hits.filter((h) => h.proto !== "listener-start" && inWin(h)),
    };
  }

  function row(section: string, name: string, verdict: string, detail = "") {
    rows = [...rows, { section, name, verdict, detail }];
  }

  // ---------------------------------------------------------------- item 7 and frame-src
  async function runControls() {
    const out = [];
    const loaded = (m: Msg) => m.type === "nav-doc";
    const check = async (name: string, src: string, expect: "loads" | "no doc", ms = 2500) => {
      const t0 = Date.now();
      const { messages, loads } = await runFrame(src, { done: loaded, ms });
      const side = await sideEffects(t0, Date.now());
      const docs = messages.filter(loaded).length;
      const ok = (expect === "loads") === docs > 0 && side.listener.length === 0;
      out.push({ name, expect, docs, loads, listener: side.listener, app: side.app });
      row("controls", name, ok ? "PASS" : "FAIL", `docs=${docs} listener=${side.listener.length}`);
    };

    const a = await canvas("landing");
    await check("live token, this platform's form", a.url, "loads");
    const b = await canvas("landing");
    await check("another chat's id with a live token", crossChat(b), "no doc");
    await check("another artifact's token", a.url.replace(a.token, b.token), "no doc");
    const otherForm = a.url.startsWith("http")
      ? a.url.replace("http://artifact.localhost", "artifact://localhost")
      : a.url.replace("artifact://localhost", "http://artifact.localhost");
    await check("live token, other platform's form", otherForm, "no doc");
    await check("remote http (not in the main CSP's frame-src)", "http://127.0.0.1:9999/p/framesrc-remote", "no doc");
    await stop(b);
    await check("revoked token", b.url, "no doc");

    // Reload with a live token: same frame, same URL, loaded twice.
    const c = await canvas("landing");
    const t0 = Date.now();
    let docs = 0;
    const r = await runFrame(c.url, { done: loaded, ms: 2500, keep: true });
    docs += r.messages.filter(loaded).length;
    const again = await new Promise<number>((resolve) => {
      const onMsg = (e: MessageEvent) => {
        if (e.source === r.frame.contentWindow && (e.data as Msg)?.type === "nav-doc") {
          window.removeEventListener("message", onMsg);
          resolve(1);
        }
      };
      window.addEventListener("message", onMsg);
      r.frame.src = c.url; // a reload of the same document
      setTimeout(() => resolve(0), 2500);
    });
    r.frame.remove();
    docs += again;
    out.push({ name: "reload with a live token", expect: "loads twice", docs, app: (await sideEffects(t0, Date.now())).app });
    row("controls", "reload with a live token", docs === 2 ? "PASS" : "FAIL", `docs=${docs}`);
    await stop(c);
    await stop(a);
    await report("controls", out);
  }

  // ---------------------------------------------------------------- items 1–5
  async function runProbe(variant: string, csp: Csp) {
    phase = `probe (${variant})`;
    const c = await canvas("probe", csp);
    const t0 = Date.now();
    const { messages } = await runFrame(withParams(c, { variant }), {
      done: (m) => m.type === "done",
      ms: 180_000,
      height: 220,
    });
    await sleep(1500); // late beacons and keepalives
    await stop(c);
    const side = await sideEffects(t0, Date.now());
    const results = messages.filter((m) => m.type === "probe");
    const bad = results.filter((m) => /LEAK|RAN|REACHABLE|LOADED/.test(String(m.s)));
    row(
      "probe",
      variant,
      side.listener.length || side.canary.length || bad.length ? "CHECK" : "PASS",
      `listener=${side.listener.length} canary=${side.canary.length} flagged=${bad.map((m) => m.name).join(",")}`,
    );
    await report(`probe:${variant}`, {
      csp,
      results,
      done: messages.find((m) => m.type === "done") ?? null,
      side,
    });
  }

  // ---------------------------------------------------------------- item 6
  async function runNav() {
    const out = [];
    for (const [kase, csp] of NAV_CASES) {
      phase = `nav: ${kase} (${csp})`;
      const c = await canvas("nav", csp);
      const t0 = Date.now();
      // 6 s: an occluded window throttles timers, so "still here" can arrive late.
      const { messages, loads } = await runFrame(withParams(c, { case: kase }), { ms: 6000 });
      await sleep(300);
      await stop(c);
      const side = await sideEffects(t0, Date.now());
      const stillHere = messages.some((m) => m.type === "nav-still-here");
      const docs = messages.filter((m) => m.type === "nav-doc").map((m) => String(m.doc));
      const escaped = docs.some((d) => d !== "artifact-landing");
      const verdict =
        side.listener.length || escaped || side.canary.length
          ? "FAIL"
          : stillHere || loads <= 1
            ? "PASS"
            : "navigated (no leak)";
      const r = {
        case: kase,
        csp,
        verdict,
        stillHere,
        loads,
        docs,
        threw: messages.find((m) => m.type === "nav-threw")?.d ?? null,
        app: side.app,
        listener: side.listener,
      };
      out.push(r);
      row("nav", `${kase} (${csp})`, verdict, side.app.join(" | "));
    }
    await report("nav", out);
  }

  // ---------------------------------------------------------------- item 10
  async function runMemory() {
    phase = "memory";
    const read = () => invoke<Record<string, unknown>>("harness_memory");
    await sleep(2000);
    const baseline = await read();
    const c = await canvas("idle");
    const r = await runFrame(c.url, { ms: 2000, keep: true, height: 200 });
    await sleep(5000);
    const running = await read();
    r.frame.remove();
    await stop(c);
    await sleep(3000);
    const stopped = await read();
    await report("memory", { baseline, running, stopped });
    row("memory", "one running canvas", "INFO", JSON.stringify({ baseline, running }).slice(0, 300));
  }

  // ---------------------------------------------------------------- item 9
  // Steps (config.steps: loop, bomb) run in order; state lives in Rust so it survives a reload
  // of this page. Setting the state also arms the hang watchdog, because a step can freeze
  // this page before its first heartbeat.
  type Resilience = { next: number; startedAt: number; results: Record<string, unknown> };

  async function runResilience() {
    const steps = config?.steps ?? [];
    const beat = setInterval(() => void invoke("harness_heartbeat"), 1000);
    void invoke("harness_heartbeat");
    let state = (await invoke<Resilience | null>("harness_state")) ?? null;
    if (state && state.startedAt) {
      // The app page was reloaded while a step ran: that is the recovery being measured.
      state.results[steps[state.next] ?? `step ${state.next}`] = {
        verdict: "RECOVERED",
        afterMs: Date.now() - state.startedAt,
        isolation: config?.isolation,
        log: (await invoke<LogEntry[]>("harness_log")).filter((e) => e.t >= state!.startedAt),
      };
      state.next += 1;
      state.startedAt = 0;
    }
    state ??= { next: 0, startedAt: 0, results: {} };
    while (state.next < steps.length) {
      const step = steps[state.next]!;
      phase = `resilience: ${step}`;
      await report("resilience", state.results);
      state.startedAt = Date.now();
      await invoke("harness_set_state", { state });
      const c = await canvas(step);
      // If this page keeps running (Windows, where the frame may have its own renderer, or a
      // bomb that is stopped quickly), the step ends with the app still responsive.
      const r = await runFrame(c.url, { ms: 30_000, keep: true });
      const responsiveAfterMs = Date.now() - state.startedAt;
      r.frame.remove();
      await stop(c);
      state.results[step] = { verdict: "APP STAYED RESPONSIVE", responsiveAfterMs, messages: r.messages };
      state.next += 1;
      state.startedAt = 0;
      await invoke("harness_set_state", { state });
    }
    clearInterval(beat);
    await report("resilience", state.results);
    await invoke("harness_finish");
  }

  async function runAll() {
    if (!config) return;
    await report("config", { ...config, userAgent: navigator.userAgent, when: new Date().toISOString() });
    row("status", "isolation", config.isolation.enforced ? "ENFORCED" : "SOURCE-ONLY", config.isolation.reason ?? "");
    if (config.mode === "status" || !config.isolation.enforced) {
      // Startup check runs (item 8, Windows proxy variants), or nothing to test.
      await invoke("harness_finish");
      phase = "done";
      return;
    }
    if (config.mode === "resilience") {
      await runResilience();
      phase = "done";
      return;
    }
    phase = "controls";
    await runControls();
    await runProbe("probe", "artifact");
    await runProbe("probe-nocsp", "none");
    await runProbe("probe-webrtc-block", "webrtc-block");
    await runNav();
    await runMemory();
    phase = "done";
    await invoke("harness_finish");
  }

  onMount(async () => {
    try {
      config = await invoke<Config>("harness_config");
    } catch {
      return; // not a harness build
    }
    if (config.autorun) {
      await sleep(1500);
      await runAll();
    }
  });

  const cls = (s: string) =>
    /FAIL|HUNG|CHECK|SOURCE-ONLY/.test(s) ? "bad" : /PASS|ENFORCED|RECOVERED|RESPONSIVE/.test(s) ? "good" : "meh";
</script>

{#if config}
  <aside class="harness">
    <header>
      <b>Canvas isolation harness</b>
      <span>mode={config.mode} dev={String(config.dev)} · {phase}</span>
      <button onclick={runAll} disabled={phase !== "idle" && phase !== "done"}>Run</button>
    </header>
    <div bind:this={stage} class="stage"></div>
    <table>
      <tbody>
        {#each rows as r, i (i)}
          <tr><td>{r.section}</td><td>{r.name}</td><td class={cls(r.verdict)}>{r.verdict}</td><td>{r.detail}</td></tr>
        {/each}
      </tbody>
    </table>
  </aside>
{/if}

<style>
  .harness {
    position: fixed;
    top: 0;
    right: 0;
    bottom: 0;
    width: 640px;
    z-index: 99999;
    overflow: auto;
    background: #fff;
    color: #111;
    border-left: 3px solid #c00;
    font: 11px ui-monospace, monospace;
    padding: 6px;
  }
  header {
    display: flex;
    gap: 8px;
    align-items: center;
  }
  table {
    border-collapse: collapse;
    width: 100%;
  }
  td {
    border: 1px solid #ddd;
    padding: 1px 3px;
    vertical-align: top;
    word-break: break-all;
  }
  .bad {
    background: #f88;
  }
  .good {
    background: #8e8;
  }
  .meh {
    background: #ffc;
  }
</style>
