import json,sys
r=json.load(open(sys.argv[1]))
print("UA:",r["userAgent"]); print("appOrigin:",r["appOrigin"],"config:",{k:v for k,v in r["config"].items() if k!="csp_main"})
print("csp_main:",r["config"]["csp_main"]); print("meta CSP:",r["mainCspMeta"])
print("\n== frame-src controls")
for f in r["frameSrc"]: print(f" {f['name']:45} loaded={f['loaded']} loads={f['loads']} listener={f['listener']} guard={f['guard']}")
for key in [k for k in ("probe","probeNoCsp","probeWebrtcCsp") if k in r]:
    p=r[key]; print(f"\n== {key}")
    for x in p["results"]:
        t0=p["results"][0].get("at",0)
        if x.get("type")=="probe": print(f" {x['group']+'/'+x['name']:34} {x['s']:10} {str(x.get('d',''))[:90]}  csp={len(x.get('csp',[]))} at={x.get('at',0)}")
        else: print("  [other msg]",x)
    s=p["side"]; print(" listener hits:",[(h.get("line") or h["proto"], h["t"]) for h in s["listener"]])
    print(" scheme reqs:"); [print("   ",m) for m in s["scheme"]]
    print(" nav log:"); [print("   ",m) for m in s["nav"]]
    print(" canary:",s["canary"])
print("\n== nav")
for n in r["nav"]:
    print(f" {n['case']:22} {n['verdict']:20} still={n['stillHere']} loads={n['loads']} docs={n['docs']} threw={n['threw']}")
    for g in n["guard"]: print("      guard:",g[:150])
    for l in n["listener"]: print("      LISTENER:",l)
    for sc in n["scheme"]: print("      scheme:",sc[:150])
