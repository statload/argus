#!/usr/bin/env python3
"""Asserts scripts/ota-test.sh (Android or iOS): each bundle's error resolves through ITS OWN source map.

expected.tsv rows: step, artifact_set_id, expected App.tsx line, update id announced by the server.
"""
import json, os, sys, urllib.request

BASE, KEY, PROJECT = os.environ["ARGUS_URL"], os.environ["ARGUS_API_KEY"], os.environ["ARGUS_PROJECT"]


def get(path):
    req = urllib.request.Request(f"{BASE}/api/v1/projects/{PROJECT}{path}", headers={"authorization": f"Bearer {KEY}"})
    return json.load(urllib.request.urlopen(req))


steps = [l.rstrip("\n").split("\t") for l in open(sys.argv[1]) if l.strip()]
events = []
for i in get("/issues?limit=50")["data"]:
    for o in get(f"/issues/{i['id']}/events?limit=50")["data"]:
        events.append((i, get(f"/events/{o['event_id']}")["data"]))
handled = sorted([(i, e) for i, e in events if "JSON Parse error" in i["title"]], key=lambda x: x[1]["received_at"])
failures = []


def check(cond, label, detail):
    if not cond:
        failures.append(f"{label}: {detail}")
    return bool(cond)


check(len(handled) == len(steps), "events", f"expected {len(steps)} handled-error events (one per step), found {len(handled)}")
check(len({i["id"] for i, _ in handled}) == 1, "grouping", f"the same error in {len(steps)} bundles must stay ONE issue, got {len({i['id'] for i, _ in handled})}")
lines = set()
for (step, set_id, line, update), (_, ev) in zip(steps, handled):
    raw = ev["raw"]
    top = next((f for e in ev["derived"]["exceptions"] for f in e["frames"] if f.get("in_app")), {})
    app = raw.get("app") or {}
    check(raw.get("artifact_set_id") == set_id, step, f"artifact_set_id {raw.get('artifact_set_id')} != {set_id}")
    check(ev["symbolication_status"] == "symbolicated", step, f"status {ev['symbolication_status']} ({ev['derived'].get('detail')}; {ev['derived'].get('artifacts')})")
    check((top.get("file") or "").endswith("App.tsx") and top.get("line") == int(line), step, f"resolved to {top.get('file')}:{top.get('line')}, this bundle has the statement on line {line}")
    if step == "embedded":
        check(app.get("is_embedded") is True, step, f"app info {app}")
    else:
        check(app.get("is_embedded") is False and app.get("update_id") == update, step, f"app info {app}, expected update {update}")
    lines.add(int(line))
    print(f"  {step:<9} set={set_id[-12:]} update={(update or '-')[:8]:<8} → {top.get('file')}:{top.get('line')} (expected {line}) is_embedded={app.get('is_embedded')}")
check(len(lines) == 3, "fixture", f"embedded / OTA 1 / OTA 2 must put the statement on three different lines, got {sorted(lines)}")

# A native crash while an OTA bundle runs: the event carries the OTA's set. Android finds the R8
# mapping in the native build's set through the parent link; iOS finds the dSYM by image UUID.
native = [e for i, e in events if "RuntimeException" in i["title"] or "EXC_BAD_ACCESS" in i["title"]]
if check(len(native) == 1, "crash during OTA", f"expected one native crash, found {len(native)}"):
    ev = native[0]
    top = ev["derived"]["exceptions"][0]["frames"][0]
    ota1 = steps[1][1]
    check(ev["raw"].get("artifact_set_id") == ota1, "crash during OTA", f"crash carries set {ev['raw'].get('artifact_set_id')}, expected OTA 1's {ota1}")
    check(ev["symbolication_status"] == "symbolicated" and str(top.get("file", "")).split("/")[-1] in ("CrashLabModule.kt", "CrashLabModule.swift"), "crash during OTA",
          f"status {ev['symbolication_status']}, top {top.get('module')} {top.get('file')}:{top.get('line')}")
    print(f"  crash during OTA 1 → {str(top.get('file')).split('/')[-1]}:{top.get('line')} (event set …{ev['raw'].get('artifact_set_id', '')[-12:]})")

if failures:
    print(f"\nFAILED ({len(failures)}):")
    for f in failures:
        print("  -", f)
    sys.exit(1)
print("OK: every bundle resolved through its own map; the rollback used the old map again")
