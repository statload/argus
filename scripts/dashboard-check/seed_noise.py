#!/usr/bin/env python3
"""Adds noise to the `shop` project of a seeded dashboard-check server (seed.py) for the Noise and budget screens
(docs/adr/0041): one issue with many events from two people, and a rule that fired often and was never acted on.

* 300 errors of one issue (`PriceWidgetError`) from two subjects (`u-noise-1`, `u-noise-2`) of the web app;
* 24 errors with distinct fingerprints, so the rule "New issues to the team hook" fires 24 times; nobody acknowledges,
  resolves or reports a fix for them;
* with `--pg-url` (the superuser URL of the server's own database, as server.sh made it) the alerts of that rule are
  moved 26 to 70 hours back: an alert is judged "acted on / ignored" only 24 hours after it was created, and the API
  cannot create an alert in the past. Nothing else is changed in the database.

Waits (polling, no fixed sleep) until the worker has grouped the events, sent the alerts and the view answers with
suggestions; prints the suggestion kinds. All names and ids are invented. Standard library only.

    seed_noise.py --url http://127.0.0.1:57951 --keys OUT/keys.jsonl [--pg-url postgres://postgres@127.0.0.1:54502/argus_dc_noise]
"""

import argparse
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from seed import Sender, http, iso, uuid7  # noqa: E402

RULE = "New issues to the team hook"
FRAMES = [
    {"function": "renderPrice", "file": "https://shop.example.com/assets/app.4f2a.min.js", "line": 1, "column": 4411},
    {"function": "PriceWidget", "file": "https://shop.example.com/assets/app.4f2a.min.js", "line": 1, "column": 9120},
]


def wait(what, check, timeout_s=300):
    deadline = time.time() + timeout_s
    while True:
        got = check()
        if got:
            return got
        if time.time() > deadline:
            sys.exit(f"timed out waiting for {what}")
        time.sleep(1.5)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--keys", required=True)
    ap.add_argument("--pg-url", help="superuser URL of the server's database: age the rule's alerts past the 24-hour judgement")
    ap.add_argument("--skip-events", action="store_true", help="the events were sent by an earlier run: only wait, age and check")
    a = ap.parse_args()
    keys = {json.loads(l)["project"]: json.loads(l) for l in open(a.keys) if l.strip()}
    shop = keys["shop"]
    api = f"{a.url}/api/v1/projects/shop"

    snd = Sender(a.url, shop["ingest_key"]) if not a.skip_events else None
    sessions = [uuid7(3600), uuid7(3000)]
    for k in range(300 if snd else 0):
        age = 60 + k * 9
        who = k % 2
        snd.add({"event_id": uuid7(age), "kind": "error", "occurred_at": iso(age), "session_id": sessions[who], "subject_id": f"u-noise-{who + 1}",
                 "platform": "web", "release": "web@3.1.0", "environment": "production", "level": "error",
                 "exception": {"handled": False, "mechanism": "onerror",
                               "values": [{"type": "PriceWidgetError", "message": "price is undefined for widget 7", "stack": {"format": "js", "frames": FRAMES}}]}})
    for k in range(24 if snd else 0):
        age = 120 + k * 30
        snd.add({"event_id": uuid7(age), "kind": "error", "occurred_at": iso(age), "session_id": uuid7(age), "platform": "node", "release": "api@2.4.1",
                 "environment": "production", "level": "error", "fingerprint": ["noise-check", f"job-{k}"],
                 "exception": {"handled": True, "mechanism": "explicit", "values": [{"type": "SyncJobError", "message": f"sync job {k} failed",
                               "stack": {"format": "js", "premapped": True, "frames": [{"function": "runSync", "file": "/srv/app/src/jobs/sync.ts", "line": 20 + k, "column": 5, "in_app": True}]}}]}})
    if snd:
        snd.flush()
        print(f"noise: {snd.sent} events sent, not accepted: {snd.rejected}")

    def noisy():
        s, out = http("GET", f"{api}/issues?q=PriceWidgetError&limit=5", shop["read_key"])
        rows = out.get("data", []) if s == 200 else []
        return rows[0] if rows and rows[0]["occurrence_count"] >= 300 else None
    issue = wait("the noisy issue to hold 300 events", noisy)
    print(f"noisy issue #{issue['short_id']}: {issue['occurrence_count']} events, {issue['subjects_affected']} people")

    s, out = http("GET", f"{api}/alert-rules", shop["admin_key"])
    rule = next(r for r in out["data"] if r["name"] == RULE)

    def alerts():
        s, out = http("GET", f"{api}/alert-rules/{rule['id']}/deliveries", shop["admin_key"])
        rows = [d for d in out.get("data", []) if d.get("issue_id")] if s == 200 else []
        return rows if len(rows) >= 24 else None
    rows = wait(f"{RULE} to have fired 24 times", alerts)
    print(f"rule {RULE}: {len(rows)} alerts")

    if a.pg_url:
        sql = ("UPDATE alert_deliveries SET created_at = created_at - make_interval(hours => 26 + mod(abs(hashtext(id::text)), 44)), "
               "sent_at = sent_at - interval '26 hours' WHERE rule_id = '%s' AND trigger <> 'test'" % rule["id"])
        psql = os.path.join(os.environ.get("PGBIN", "/opt/homebrew/opt/postgresql@18/bin"), "psql")
        subprocess.run([psql, "-q", a.pg_url, "-c", sql], check=True)
        print("alerts of the rule moved 26 to 70 hours back")

    def suggestions():
        s, out = http("GET", f"{api}/noise?days=7", shop["read_key"])
        if s == 404:
            sys.exit("the server has no GET …/noise route")
        kinds = [x["kind"] for x in out.get("data", {}).get("suggestions", [])] if s == 200 else []
        return kinds if "sample_noisy_issue" in kinds and (not a.pg_url or "raise_rule_min_priority" in kinds) else None
    print(f"suggestions: {wait('the view to suggest sampling the noisy issue (and raising the rule)', suggestions, 120)}")


if __name__ == "__main__":
    main()
