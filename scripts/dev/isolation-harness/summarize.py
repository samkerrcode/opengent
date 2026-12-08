"""Canvas isolation harness (#117): prints a report as tables and a verdict per checklist item.

usage: python3 -I scripts/dev/isolation-harness/summarize.py <report.json>
"""
import json
import sys

r = json.load(open(sys.argv[1]))
cfg = r.get("config", {})
print("when:", cfg.get("when"), " mode:", cfg.get("mode"), " dev:", cfg.get("dev"), " os:", cfg.get("os"))
print("UA:", cfg.get("userAgent"))
print("platform:", json.dumps(cfg.get("platform"), indent=1))
print("isolation:", cfg.get("isolation"))
print("main CSP:", cfg.get("cspMain"))

BAD = ("LEAK", "RAN", "REACHABLE", "LOADED")

# Windows: every webview request goes to the dead-end proxy (loopback included), so a hit on
# its port stopped there; only a hit on another port reached a target. Reports from builds
# before the config field had the proxy on 127.0.0.1:9.
DEAD_END = cfg.get("deadEndProxyPort") or (9 if cfg.get("os") == "windows" else None)
if DEAD_END:
    print(f"dead-end proxy: port {DEAD_END} (a hit there is 'proxy-only': it went nowhere further)")


def reached(hits):
    return [h for h in hits if h.get("port") != DEAD_END]


def proxy_note(hits):
    n = len(hits) - len(reached(hits))
    return f" proxy-only={n}" if n else ""


def nav_verdict(n):
    """The driver's verdict, recomputed so reports from older builds read the same."""
    escaped = any(d != "artifact-landing" for d in n["docs"])
    if reached(n["listener"]) or escaped:
        return "FAIL"
    if n["stillHere"] or n["loads"] <= 1:
        return "PASS"
    if any("blocked a webview navigation" in a for a in n["app"]):
        return "PASS (guard cancel)"
    return "navigated (not observable)" if n["case"] == "location-remote-https" else "navigated (no leak)"


if "preflight" in r:
    pf = r["preflight"]
    print("\n== preflight:", "PASS" if pf["ok"] else "FAIL (the run stopped here; no case ran)")
    for c in pf["listener"]:
        print(f" {'  ' if c['ok'] else '!!'}listener {c['proto']:5} {c['port']:5} {c['detail']}")
    print(f" {'  ' if pf['canary'] else '!!'}canary answers and is recorded: {pf['canary']}")
elif cfg.get("mode") == "full" and (cfg.get("isolation") or {}).get("enforced"):
    print("\n!! no preflight: the listener and canary were never proven live")

if "controls" in r:
    print("\n== controls (item 7, frame-src)")
    for c in r["controls"]:
        hits = c.get("listener", [])
        print(f" {c['name']:48} expect={c['expect']:12} docs={c.get('docs')} listener={len(reached(hits))}{proxy_note(hits)}")

for key in sorted(k for k in r if k.startswith("probe:")):
    p = r[key]
    side = p["side"]
    print(f"\n== {key} (csp={p['csp']})")
    for x in p["results"]:
        flag = "!!" if any(b in str(x.get("s")) for b in BAD) else "  "
        print(f" {flag}{x['group'] + '/' + x['name']:36} {x['s']:10} {str(x.get('d', ''))[:80]}")
    print(" listener hits (reached a target):", [(h.get("line") or h["proto"], h.get("port")) for h in reached(side["listener"])])
    if DEAD_END:
        print(" proxy-only hits:", [h.get("line") or h["proto"] for h in side["listener"] if h.get("port") == DEAD_END])
    print(" canary:", side["canary"] or "never invoked")
    for line in side["app"]:
        print("  app:", line[:160])

if "nav" in r:
    print("\n== nav (item 6)")
    for n in r["nav"]:
        verdict = nav_verdict(n) + proxy_note(n["listener"])
        print(f" {n['case'] + ' (' + n['csp'] + ')':32} {verdict:32} still={n['stillHere']} loads={n['loads']} docs={n['docs']}")
        for a in n["app"]:
            print("      app:", a[:150])
        for h in n["listener"]:
            print("      LISTENER:", h)

if "memory" in r:
    print("\n== memory (item 10)")
    for k, v in r["memory"].items():
        print(f" {k:9} {json.dumps(v)}")

if "resilience" in r or "resilienceHang" in r:
    print("\n== resilience (item 9)")
    for k, v in r.get("resilience", {}).items():
        print(f" {k:5} {v.get('verdict')} {({x: y for x, y in v.items() if x not in ('verdict', 'log', 'messages', 'processes')})}")
        procs = v.get("processes") or {}
        if procs.get("before") and procs.get("during") and "webview2" in procs["before"]:
            # Windows: the renderer the frame runs in is the one that appears or grows.
            was = {p["pid"]: p for p in procs["before"]["webview2"]}
            for p in procs["during"]["webview2"]:
                if p["type"] != "renderer":
                    continue
                old = was.get(p["pid"])
                delta = p["workingSetKiB"] - (old["workingSetKiB"] if old else 0)
                print(f"       renderer {p['pid']:6} {'new' if not old else 'existing':8} "
                      f"{p['workingSetKiB'] // 1024:6} MiB ({delta // 1024:+} MiB)")
        elif procs:
            print("       processes:", json.dumps(procs)[:300])
    if "resilienceHang" in r:
        print(" HUNG:", r["resilienceHang"]["detail"], r["resilienceHang"]["state"])

if "listenerSweep" in r:
    sw = r["listenerSweep"]
    # Case windows, to name the case an unclaimed hit most likely belongs to (its t is the
    # listener's accept time).
    windows = [(f"controls: {c['name']}", "artifact", c["window"]) for c in r.get("controls", []) if "window" in c]
    windows += [(k, r[k]["csp"], r[k]["side"]["window"]) for k in r if k.startswith("probe:") and "window" in r[k]["side"]]
    windows += [(f"nav: {n['case']}", n["csp"], n["window"]) for n in r.get("nav", []) if "window" in n]
    windows.sort(key=lambda w: w[2][0])

    def owner(t):
        before = [w for w in windows if w[2][0] <= t]
        if not before:
            return "before the first case", None
        name, csp, (t0, t1) = before[-1]
        return (f"during {name}" if t <= t1 else f"after {name} (+{t - t1} ms)"), csp

    print(f"\n== listener sweep: {sw['total']} hits in the run, {len(sw['unclaimed'])} claimed by no case")
    for h in sw["unclaimed"]:
        where, csp = owner(h["t"])
        flag = "proxy" if h.get("port") == DEAD_END else "LEAK?" if csp in ("artifact", "webrtc-block") else "     "
        print(f" {flag} {h['proto']:16} port={h.get('port')} {(h.get('line') or '')[:60]:60} {where}")

canary = [e for e in r.get("fullLog", []) if e["kind"] == "CANARY"]
print("\n== canary over the whole run:", "NEVER INVOKED" if not canary else canary)
