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

if "controls" in r:
    print("\n== controls (item 7, frame-src)")
    for c in r["controls"]:
        print(f" {c['name']:48} expect={c['expect']:12} docs={c.get('docs')} listener={len(c.get('listener', []))}")

for key in sorted(k for k in r if k.startswith("probe:")):
    p = r[key]
    side = p["side"]
    print(f"\n== {key} (csp={p['csp']})")
    for x in p["results"]:
        flag = "!!" if any(b in str(x.get("s")) for b in BAD) else "  "
        print(f" {flag}{x['group'] + '/' + x['name']:36} {x['s']:10} {str(x.get('d', ''))[:80]}")
    print(" listener hits:", [(h.get("line") or h["proto"], h.get("port")) for h in side["listener"]])
    print(" canary:", side["canary"] or "never invoked")
    for line in side["app"]:
        print("  app:", line[:160])

if "nav" in r:
    print("\n== nav (item 6)")
    for n in r["nav"]:
        print(f" {n['case'] + ' (' + n['csp'] + ')':32} {n['verdict']:20} still={n['stillHere']} loads={n['loads']} docs={n['docs']}")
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
        print(f" {k:5} {v.get('verdict')} {({x: y for x, y in v.items() if x not in ('verdict', 'log', 'messages')})}")
    if "resilienceHang" in r:
        print(" HUNG:", r["resilienceHang"]["detail"], r["resilienceHang"]["state"])

canary = [e for e in r.get("fullLog", []) if e["kind"] == "CANARY"]
print("\n== canary over the whole run:", "NEVER INVOKED" if not canary else canary)
