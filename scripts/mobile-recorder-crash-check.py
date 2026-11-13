#!/usr/bin/env python3
"""Asserts the result of scripts/mobile-recorder-crash.sh: the native crash report that the next
launch sent carries the flight recorder of the run that died (ADR 0015).

Env: ARGUS_URL, ARGUS_API_KEY (read key), ARGUS_PROJECT, PLATFORM (ios | android).
"""
import datetime, json, os, sys, urllib.parse, urllib.request

BASE, KEY, PROJECT = os.environ["ARGUS_URL"], os.environ["ARGUS_API_KEY"], os.environ["ARGUS_PROJECT"]
PLATFORM = os.environ.get("PLATFORM", "ios")


def get(path):
    req = urllib.request.Request(f"{BASE}/api/v1/projects/{PROJECT}{path}", headers={"authorization": f"Bearer {KEY}"})
    return json.load(urllib.request.urlopen(req))


def when(s):
    return datetime.datetime.fromisoformat(s.replace("Z", "+00:00"))


failures = []


def check(cond, label, detail=""):
    if not cond:
        failures.append(f"{label}: {detail}")
    return bool(cond)


def timeline_of(session_id):
    events, cursor = [], None
    for _ in range(20):
        page = get(f"/sessions/{session_id}/timeline?limit=200" + (f"&cursor={urllib.parse.quote(cursor)}" if cursor else ""))
        events += page["data"]["events"]
        cursor = page.get("next_cursor")
        if not cursor:
            break
    return events


# Every stored crash event of the project that says its context was read back from the store.
crashes = []
for issue in get("/issues?limit=50")["data"]:
    for occ in get(f"/issues/{issue['id']}/events?limit=50")["data"]:
        ev = get(f"/events/{occ['event_id']}")["data"]
        if ev["raw"].get("kind") == "crash" and (ev["raw"].get("recorder") or {}).get("recovered"):
            crashes.append((issue, ev))
if not check(len(crashes) >= 1, "crash with recovered context", "no crash event carries `recorder.recovered` — the next launch did not attach the pre-crash recorder"):
    print("FAILED:\n  - " + "\n  - ".join(failures))
    sys.exit(1)
issue, ev = max(crashes, key=lambda c: c[1]["raw"]["occurred_at"])
raw = ev["raw"]
label = f"{PLATFORM} native crash"
rec = raw["recorder"]
classes = rec.get("classes") or {}
crumbs = classes.get("breadcrumb") or {}

check(raw.get("platform") == PLATFORM, label, f"platform {raw.get('platform')!r}")
check(bool(raw.get("report")) and bool(raw.get("process_run_id")) and bool(raw.get("session_id")), label, "not a native report of an identified run and session")
check(rec.get("scope") == "process" and rec.get("recovered") is True, label, f"recorder {rec}")
check(crumbs.get("count") == 100 and crumbs.get("evicted") == 32, label, f"132 breadcrumbs against a budget of 100: expected count 100 / evicted 32, got {crumbs}")
check((classes.get("state") or {}).get("count", 0) >= 1, label, f"state marks {classes.get('state')}")
check(isinstance(rec.get("window_ms"), int) and 1500 <= rec["window_ms"] < 120_000, label, f"window_ms {rec.get('window_ms')} (the app waits 2.5 s between the activity and the crash)")
check(raw.get("flags") == {"checkout_v2": "on", "new_nav": True}, label, f"flags on the crash: {raw.get('flags')}")

events = timeline_of(raw["session_id"])
held = [e for e in events if (e.get("attributes") or {}).get("argus_recorder")]
mine = [e for e in held if e["name"].startswith("cart.") or e["name"] == "connectivity.offline"]
names = [e["name"] for e in mine]
check(names.count("cart.scroll") == 99 and "cart.pay.tapped" in names and "cart.opened" not in names, label,
      f"the newest 100 breadcrumbs must be in the crash's timeline and the oldest 32 not: {len(names)} entries, first {names[:3]}, last {names[-2:]}")
check(any(e["name"] == "connectivity.offline" and e["kind"] == "lifecycle" and e["attributes"]["argus_recorder"] == "state" for e in mine), label, "the state mark is not in the timeline")
check(all(when(e["occurred_at"]) <= when(raw["occurred_at"]) for e in mine), label, "a recorder entry is stamped after the crash")
seqs = [e["sequence"] for e in mine]
check(seqs == sorted(seqs), label, "recorder entries are not in creation order")
tapped = next((e for e in mine if e["name"] == "cart.pay.tapped"), {})
check((tapped.get("attributes") or {}).get("contact") == "[email]", label, f"entry not scrubbed before it was written to the device: {tapped.get('attributes')}")
check("buyer@example.com" not in json.dumps(events), label, "an e-mail address recorded in a breadcrumb reached the server")
# The entries were recorded by the run that died, and delivered by the run after it.
runs = {e.get("release") for e in mine}
late = [e for e in mine if (when(e["received_at"]) - when(e["occurred_at"])).total_seconds() < 2]
check(not late, label, f"{len(late)} recorder entries were received within 2 s of being recorded: they were sent by the run that crashed, not held")
row = next((e for e in events if e["event_id"] == raw["event_id"]), None)
check(row is not None and (row.get("recorder") or {}).get("classes") == classes, label, "the crash's timeline row does not carry the recorder account")
# Nothing of the kind was sent for the clean run before it.
others = [e for e in get("/sessions?limit=50")["data"] if e["session_id"] != raw["session_id"]]
for s in others[:5]:
    stray = [e for e in timeline_of(s["session_id"]) if (e.get("attributes") or {}).get("argus_recorder")]
    check(not stray, label, f"session {s['session_id']} (no crash) has {len(stray)} recorder entries on the server")

print(f"  {label}: issue {issue['title']!r}")
print(f"  crash {raw['event_id']} of run {raw['process_run_id']} — {len(mine)} recorder entries in its timeline, delivered by the next launch")
print(f"  account {json.dumps(classes, sort_keys=True)}, window {rec.get('window_ms')} ms, flags {raw.get('flags')}")
if failures:
    print(f"\nFAILED ({len(failures)}):")
    for f in failures:
        print("  -", f)
    sys.exit(1)
print("OK: the next launch sent the native crash with the pre-crash flight recorder and flags")
