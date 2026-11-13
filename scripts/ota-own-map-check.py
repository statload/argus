"""Every handled JS error of the OTA run resolves through the map of the bundle that threw it:
the line expected for an event is the line of its OWN artifact set (expected.tsv), whatever order
expo-updates applied the updates in. Native/Java crashes during an OTA are listed with their set."""
import json, os, sys, urllib.request
BASE = os.environ["ARGUS_URL"]; KEY = os.environ["ARGUS_API_KEY"]; PROJECT = os.environ.get("ARGUS_PROJECT", "demo")
def get(path):
    req = urllib.request.Request(f"{BASE}/api/v1/projects/{PROJECT}{path}", headers={"authorization": f"Bearer {KEY}"})
    return json.load(urllib.request.urlopen(req))
expected = {}
for l in open(sys.argv[1]):
    step, set_id, line, _ = (l.rstrip("\n").split("\t") + [""])[:4]
    expected.setdefault(set_id, (step, int(line)))
rows, bad = [], 0
for i in get("/issues?limit=100")["data"]:
    for o in get(f"/issues/{i['id']}/events?limit=100")["data"]:
        e = get(f"/events/{o['event_id']}")["data"]
        s = e["raw"].get("artifact_set_id")
        if s not in expected:
            continue
        d = e.get("derived") or {}
        fr = [f for x in d.get("exceptions", []) for f in x.get("frames", []) if f.get("in_app")]
        top = fr[0] if fr else {}
        app = e["raw"].get("contexts", {}).get("app") or e["raw"].get("app") or {}
        if "JSON Parse error" in i["title"]:
            step, want = expected[s]
            ok = top.get("file", "").endswith("App.tsx") and top.get("line") == want and top.get("status") == "symbolicated"
            bad += 0 if ok else 1
            rows.append(f"{'ok ' if ok else 'BAD'} handled  {step:9} set …{s[-12:]}  → {top.get('file')}:{top.get('line')} (own map says {want})  update={app.get('update_id', '-')} embedded={app.get('is_embedded')}")
        else:
            rows.append(f"    {i['title'][:40]:40} set …{s[-12:]} ({expected[s][0]}) → {top.get('function')} {str(top.get('file')).split('/')[-1]}:{top.get('line')} [{d.get('status')}]")
print("\n".join(sorted(rows)))
print("PASS" if bad == 0 else f"FAIL ({bad})")
sys.exit(1 if bad else 0)
