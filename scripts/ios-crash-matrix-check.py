#!/usr/bin/env python3
"""Asserts the result of scripts/ios-crash-matrix.sh (RFC §23 P0-B, iOS rows).

Env: ARGUS_URL, ARGUS_API_KEY (read key), ARGUS_PROJECT, optional ARGUS_ARTIFACT_SET_ID_IOS
(restricts the check to one build). Expected JS lines are located in the
example's sources, so they follow edits to App.tsx.
"""
import json, os, pathlib, sys, urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
APP = ROOT / "examples" / "rn-expo"
BASE, KEY, PROJECT = os.environ["ARGUS_URL"], os.environ["ARGUS_API_KEY"], os.environ["ARGUS_PROJECT"]
SET = os.environ.get("ARGUS_ARTIFACT_SET_ID_IOS")


def get(path):
    req = urllib.request.Request(f"{BASE}/api/v1/projects/{PROJECT}{path}", headers={"authorization": f"Bearer {KEY}"})
    return json.load(urllib.request.urlopen(req))


def line_of(rel, needle, nth=1):
    hits = [n for n, l in enumerate((APP / rel).read_text().splitlines(), 1) if needle in l]
    if len(hits) < nth:
        raise SystemExit(f"example changed: {needle!r} not found {nth}x in {rel}")
    return hits[nth - 1]


failures = []


def check(cond, label, detail=""):
    if not cond:
        failures.append(f"{label}: {detail}")
    return bool(cond)


issues = get("/issues?limit=50")["data"]
events = {}
for i in issues:
    d = get(f"/issues/{i['id']}")["data"]
    occ = get(f"/issues/{i['id']}/events?limit=50")["data"]
    events[i["id"]] = [get(f"/events/{o['event_id']}")["data"] for o in occ]
    if SET:
        # Only the build under test: earlier builds in the same project group into the same issues.
        events[i["id"]] = [e for e in events[i["id"]] if e["raw"].get("artifact_set_id") == SET]
issues = [i for i in issues if events[i["id"]]]
for i in issues:
    i["occurrence_count"] = len(events[i["id"]])


def frames(ev):
    return [f for e in (ev.get("derived") or {}).get("exceptions", []) for f in e.get("frames", [])]


def find(title):
    hits = [i for i in issues if title in i["title"]]
    return hits


rows = []

# --- JavaScript on Hermes: resolved through the build's Hermes-composed map ---------------------
JS = [
    ("handled error", "JSON Parse error", "explicit", False, line_of("App.tsx", "JSON.parse('{not json')", 1)),
    ("unhandled rejection", "unhandled rejection", "unhandledrejection", False, line_of("App.tsx", "Argus example: unhandled rejection", 1)),
    ("render error (boundary)", "render error", "error_boundary", False, line_of("App.tsx", "Argus example: render error")),
    ("fatal JS error", "Error: Argus example: fatal JS error", "errorutils", True, line_of("App.tsx", "Argus example: fatal JS error", 1)),
]
for name, title, mech, fatal, line in JS:
    hits = [i for i in find(title) if i["title"].startswith(("Error", "SyntaxError", "TypeError"))]
    if not check(len(hits) == 1, name, f"expected one issue, found {[i['title'] for i in find(title)]}"):
        rows.append((name, "MISSING", ""))
        continue
    i = hits[0]
    ev = events[i["id"]][0]
    exc = ev["raw"]["exception"]
    fr = frames(ev)
    top = next((f for f in fr if f.get("in_app")), {})
    check(i["occurrence_count"] == 1, name, f"occurrences {i['occurrence_count']}")
    check(exc.get("mechanism") == mech, name, f"mechanism {exc.get('mechanism')}")
    check(bool(exc.get("fatal")) is fatal, name, f"fatal {exc.get('fatal')}")
    check(ev["raw"]["exception"]["values"][0]["stack"]["format"] == "hermes", name, "stack is not marked as Hermes bytecode")
    check(ev["symbolication_status"] == "symbolicated", name, f"status {ev['symbolication_status']}")
    check((top.get("file") or "").endswith("App.tsx") and top.get("line") == line, name, f"top in-app frame {top.get('file')}:{top.get('line')}, expected App.tsx:{line}")
    check(top.get("artifact"), name, "no artifact evidence on the frame")
    check(ev["raw"].get("session_id") and ev["raw"].get("process_run_id"), name, "missing session/run ids")
    rows.append((name, f"x{i['occurrence_count']}", f"{top.get('file')}:{top.get('line')} {top.get('function')}"))

# A fatal JS error is also seen by the native collector (RCTFatalException). One failure, one issue.
check(not [i for i in issues if "RCTFatalException" in i["title"]], "fatal JS error", "the native RCTFatalException report became a second issue")

# --- Native crashes: KSCrash report → next launch → exact dSYM ---------------------------------
native = [i for i in issues if "EXC_BAD_ACCESS" in i["title"]]
all_native = [e for i in native for e in events[i["id"]]]
check(len(all_native) == 3, "native crashes", f"expected 3 native crash occurrences (after JS, pre-JS, inside operation), found {len(all_native)}")


def classify(ev):
    names = " ".join(str(f.get("function")) for f in frames(ev))
    if "AppDelegateSubscriber.application" in names:  # crashed inside application(_:didFinishLaunchingWithOptions:)
        return "pre-JS crash"
    return "crash inside operation" if ev["raw"].get("operation_id") else "native crash"


by_kind = {classify(e): e for e in all_native}
for name in ["native crash", "pre-JS crash", "crash inside operation"]:
    ev = by_kind.get(name)
    if not check(ev is not None, name, "no such occurrence"):
        rows.append((name, "MISSING", ""))
        continue
    raw, fr = ev["raw"], frames(ev)
    top = fr[0] if fr else {}
    cc = raw.get("crash_context") or {}
    check(raw["report"]["format"] == "kscrash_json", name, "not a KSCrash report")
    check(ev["symbolication_status"] == "symbolicated", name, f"status {ev['symbolication_status']} ({(ev.get('derived') or {}).get('detail')})")
    check("crashNow" in str(top.get("function")) and (top.get("file") or "").endswith("CrashLabModule.swift") and top.get("line"), name,
          f"top frame {top.get('function')} {top.get('file')}:{top.get('line')}, expected CrashLab.crashNow in CrashLabModule.swift")
    check(top.get("in_app") and top.get("artifact"), name, "top frame is not in-app with dSYM evidence")
    check((ev.get("derived") or {}).get("crash", {}).get("signal") == "SIGSEGV", name, "signal")
    check(raw.get("process_run_id") and cc.get("collector_report_id") and cc.get("uncertain") is False, name, f"crash context {cc}")
    if name != "pre-JS crash":
        # Also for a crash right after start: the session is written durably before anything else.
        check(raw.get("session_id"), name, "no session_id on a crash that happened after JS started")
    if name == "pre-JS crash":
        # JS never ran in that process: no session, no operation, but the build identity is there.
        check(not raw.get("session_id") and not raw.get("operation_id"), name, "a pre-JS crash must not carry a session/operation")
        check(raw.get("artifact_set_id"), name, "no artifact_set_id (must come from Info.plist before JS)")
        check(any("AppDelegateSubscriber.application" in str(f.get("function")) and str(f.get("file", "")).endswith("CrashLabAppDelegateSubscriber.swift") for f in fr), name, "stack does not show application start")
    if name == "crash inside operation":
        # Context of the CRASHED run, although the reporting run logged out and identified user-2.
        check(raw.get("subject_id") == "user-1", name, f"subject {raw.get('subject_id')!r}, expected the crashed run's user-1")
        check(raw.get("operation_id"), name, "no operation_id")
        check(cc.get("identity_epoch", 0) >= 1, name, f"identity epoch {cc.get('identity_epoch')}")
        ops = get(f"/operations/{raw['operation_id']}")["data"]["events"]
        check(any(e.get("name") == "checkout.pay.started" for e in ops), name, "the operation's own events are not linked")
    rows.append((name, "x1", f"{top.get('file', '').split('/')[-1]}:{top.get('line')} {top.get('function')}"))

leaked = [e["event_id"] for e in all_native if e["raw"].get("subject_id") == "user-2"]
check(not leaked, "logout isolation", f"the next user's identity leaked into crash reports {leaked}")
ids = [e["event_id"] for e in all_native]
check(len(ids) == len(set(ids)), "report ids", "the same crash was counted twice")

w = max(len(r[0]) for r in rows)
for r in rows:
    print(f"  {r[0]:<{w}}  {r[1]:<8} {r[2]}")
print(f"\n{len(issues)} issues: " + "; ".join(f"#{i['short_id']} x{i['occurrence_count']} {i['title'][:50]}" for i in issues))
if failures:
    print(f"\nFAILED ({len(failures)}):")
    for f in failures:
        print("  -", f)
    sys.exit(1)
print("OK: iOS crash matrix (simulator) passed")
