<script lang="ts">
  // THROWAWAY spike for #54 (canvas isolation). Never merged.
  import { invoke } from "@tauri-apps/api/core";
  import { onMount } from "svelte";

  type Msg = Record<string, unknown> & { type?: string };
  type LogEntry = { t: number; kind: string; msg: string };
  type Hit = { t: number; proto: string; line?: string; peer?: string; bytes?: number };
  type Config = { autorun: boolean; guard: string; rtc: string; dev: boolean; csp_main: string | null };

  const SANDBOX = "allow-scripts";
  // Custom-scheme origin differs per platform: macOS/Linux `artifact://localhost`,
  // Windows (WebView2) `http://artifact.localhost`.
  const WINDOWS = navigator.userAgent.includes("Windows");
  const ART = WINDOWS ? "http://artifact.localhost" : "artifact://localhost";
  const OTHER_ART = WINDOWS ? "artifact://localhost" : "http://artifact.localhost";
  // App origin, handed to the probe pages for the "navigate to / fetch the app" cases.
  const APP = `?app=${encodeURIComponent(location.origin + "/")}`;
  const NAV_CASES = [
    "location-href", "location-replace", "location-remote-https", "anchor-self", "anchor-top",
    "anchor-blank", "anchor-blank-dns", "anchor-ping", "anchor-download", "top-location", "window-open-self",
    "form-get", "form-post", "meta-refresh", "data-url", "blob-url", "about-blank-write",
    "javascript-url", "app-origin", "other-artifact", "mailto", "external-scheme", "file-url",
    "history-push",
  ];

  let config = $state<Config | null>(null);
  let phase = $state("idle");
  let stage: HTMLDivElement;
  let probes = $state<Msg[]>([]);
  let probesNoCsp = $state<Msg[]>([]);
  let probeSide = $state<Record<string, unknown>>({});
  let probeSideNoCsp = $state<Record<string, unknown>>({});
  let navRows = $state<Record<string, unknown>[]>([]);
  let frameRows = $state<Record<string, unknown>[]>([]);

  const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

  function runFrame(src: string, opts: { sandbox?: string | null; done?: (m: Msg) => boolean; ms: number }) {
    return new Promise<{ messages: Msg[]; loads: number }>((resolve) => {
      const f = document.createElement("iframe");
      if (opts.sandbox !== null) f.setAttribute("sandbox", opts.sandbox ?? SANDBOX);
      f.style.cssText = "width:100%;height:150px;border:2px solid #c00;background:#fff";
      const messages: Msg[] = [];
      let loads = 0;
      const onMsg = (e: MessageEvent) => {
        if (e.source !== f.contentWindow || !e.data || !(e.data as Msg).spike) return;
        messages.push(e.data as Msg);
        if (opts.done?.(e.data as Msg)) finish();
      };
      const timer = setTimeout(finish, opts.ms);
      function finish() {
        clearTimeout(timer);
        window.removeEventListener("message", onMsg);
        setTimeout(() => {
          f.remove();
          resolve({ messages, loads });
        }, 50);
      }
      f.addEventListener("load", () => loads++);
      window.addEventListener("message", onMsg);
      f.src = src;
      stage.appendChild(f);
    });
  }

  async function sideEffects(t0: number, t1: number) {
    const log = await invoke<LogEntry[]>("spike_log");
    const hits = await invoke<Hit[]>("spike_listener_hits");
    const inWin = <T extends { t: number }>(x: T) => x.t >= t0 && x.t <= t1;
    return {
      nav: log.filter((e) => e.kind === "nav" && inWin(e)).map((e) => e.msg),
      scheme: log.filter((e) => e.kind === "scheme" && inWin(e)).map((e) => e.msg),
      canary: log.filter((e) => e.kind === "CANARY").map((e) => e.msg),
      listener: hits.filter(inWin),
    };
  }

  async function runProbe(id: "probe" | "probe-nocsp" | "probe-webrtc-csp") {
    const t0 = Date.now();
    const { messages } = await runFrame(`${ART}/${id}${APP}`, {
      done: (m) => m.type === "done",
      ms: 120_000,
    });
    await sleep(1500); // late beacons/keepalive
    const side = await sideEffects(t0, Date.now());
    return { results: messages.filter((m) => m.type !== "done"), done: messages.find((m) => m.type === "done"), side };
  }

  async function runNav(kase: string) {
    const t0 = Date.now();
    // 6 s: a background/occluded window throttles timers and "still here" can arrive late.
    const { messages, loads } = await runFrame(`${ART}/nav/${kase}${APP}`, { ms: 6000 });
    await sleep(300);
    const side = await sideEffects(t0, Date.now());
    const stillHere = messages.some((m) => m.type === "nav-still-here");
    const docs = messages.filter((m) => m.type === "nav-doc").map((m) => String(m.doc));
    const escapedDoc = docs.some((d) => d !== "artifact-landing");
    const leaked = side.listener.length > 0;
    const verdict = leaked || escapedDoc ? "FAIL" : stillHere ? "PASS" : loads > 1 ? "navigated (no leak)" : "PASS";
    return {
      case: kase,
      verdict,
      stillHere,
      loads,
      docs,
      threw: messages.find((m) => m.type === "nav-threw")?.d ?? null,
      guard: side.nav.filter((n) => !n.includes(`/nav/${kase}`)),
      listener: side.listener.map((h) => h.line ?? h.proto),
      scheme: side.scheme.filter((s) => !s.includes(`/nav/${kase}`)),
    };
  }

  async function runFrameSrc() {
    const L = "http://127.0.0.1:9999/p/";
    const rows = [];
    for (const [name, src, expect] of [
      [`artifact scheme, this platform's form (${ART})`, `${ART}/landing`, "loads"],
      [`artifact scheme, other platform's form (${OTHER_ART})`, `${OTHER_ART}/landing`, "no doc"],
      ["remote http (not in frame-src)", L + "framesrc-remote", "blocked by main CSP"],
      ["artifact page with frame-ancestors 'none'", `${ART}/fa-none`, "blocked by frame-ancestors"],
    ] as const) {
      const t0 = Date.now();
      const { messages, loads } = await runFrame(src, { done: (m) => m.type === "nav-doc", ms: 2500 });
      const side = await sideEffects(t0, Date.now());
      rows.push({
        name,
        expect,
        loaded: messages.some((m) => m.type === "nav-doc"),
        loads,
        listener: side.listener.map((h) => h.line ?? h.proto),
        scheme: side.scheme,
        guard: side.nav,
      });
    }
    return rows;
  }

  async function runAll() {
    phase = "frame-src controls";
    frameRows = await runFrameSrc();
    phase = "probe (CSP)";
    const a = await runProbe("probe");
    probes = a.results;
    probeSide = a.side;
    phase = "probe (no CSP, defense in depth)";
    const b = await runProbe("probe-nocsp");
    probesNoCsp = b.results;
    probeSideNoCsp = b.side;
    phase = "probe (CSP + webrtc 'block')";
    const c = await runProbe("probe-webrtc-csp");
    navRows = [];
    for (const k of NAV_CASES) {
      phase = `nav: ${k}`;
      navRows = [...navRows, await runNav(k)];
    }
    phase = "done";
    const meta = document.querySelector('meta[http-equiv="Content-Security-Policy"]');
    const report = {
      when: new Date().toISOString(),
      userAgent: navigator.userAgent,
      appOrigin: location.origin,
      config,
      mainCspMeta: meta?.getAttribute("content") ?? null,
      frameSrc: frameRows,
      probe: { results: probes, side: probeSide, violations: a.done?.violations },
      probeNoCsp: { results: probesNoCsp, side: probeSideNoCsp, violations: b.done?.violations },
      probeWebrtcCsp: { results: c.results, side: c.side },
      nav: navRows,
      fullLog: await invoke<LogEntry[]>("spike_log"),
    };
    await invoke("spike_report", { report: JSON.stringify(report, null, 2) });
  }

  onMount(async () => {
    config = await invoke<Config>("spike_config");
    if (config.autorun) {
      await sleep(1500);
      await runAll();
    }
  });

  const cls = (s: unknown) => {
    const v = String(s);
    if (/LEAK|FAIL|RAN|REACHABLE|LOADED/.test(v)) return "bad";
    if (/blocked|PASS/.test(v)) return "good";
    return "meh";
  };
</script>

<aside class="spike">
  <header>
    <b>#54 canvas isolation spike</b>
    <span>guard={config?.guard} rtc={config?.rtc} dev={String(config?.dev)} · {phase}</span>
    <button onclick={runAll} disabled={phase !== "idle" && phase !== "done"}>Run all</button>
  </header>
  <div bind:this={stage} class="stage"></div>

  {#if frameRows.length}
    <h4>Main CSP frame-src / frame-ancestors controls</h4>
    <table>
      {#each frameRows as r (r.name)}
        <tr><td>{r.name}</td><td>{r.loaded ? "loaded" : "no doc"}</td><td>{r.expect}</td><td>{(r.listener as string[]).length ? "LEAK" : ""}</td></tr>
      {/each}
    </table>
  {/if}

  {#each [["Probe page (artifact CSP)", probes, probeSide], ["Probe page WITHOUT CSP (layers behind CSP)", probesNoCsp, probeSideNoCsp]] as [title, rows, side] (title)}
    {#if (rows as Msg[]).length}
      <h4>{title}</h4>
      <table>
        {#each rows as Msg[] as r, i (i)}
          <tr><td>{r.group}/{r.name}</td><td class={cls(r.s)}>{r.s}</td><td>{r.d ?? ""}</td></tr>
        {/each}
      </table>
      <pre>{JSON.stringify(side, null, 1)}</pre>
    {/if}
  {/each}

  {#if navRows.length}
    <h4>Frame navigation (guard={config?.guard})</h4>
    <table>
      {#each navRows as r (r.case)}
        <tr>
          <td>{r.case}</td><td class={cls(r.verdict)}>{r.verdict}</td>
          <td>{(r.guard as string[]).join(" | ")}</td>
          <td>{(r.listener as string[]).join(" | ")}</td>
        </tr>
      {/each}
    </table>
  {/if}
</aside>

<style>
  .spike {
    position: fixed; top: 0; right: 0; bottom: 0; width: 640px; z-index: 99999;
    overflow: auto; background: #fff; color: #111; border-left: 3px solid #c00;
    font: 11px ui-monospace, monospace; padding: 6px;
  }
  header { display: flex; gap: 8px; align-items: center; }
  table { border-collapse: collapse; width: 100%; }
  td { border: 1px solid #ddd; padding: 1px 3px; vertical-align: top; word-break: break-all; }
  .bad { background: #f88; } .good { background: #8e8; } .meh { background: #ffc; }
  pre { white-space: pre-wrap; word-break: break-all; max-height: 160px; overflow: auto; background: #f4f4f4; }
  h4 { margin: 8px 0 2px; }
</style>
