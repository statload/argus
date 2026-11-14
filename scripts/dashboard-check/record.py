#!/usr/bin/env python3
"""Records real answers of a seeded server (seed.py) as the dashboard's mock fixtures for the G15 screens.

    record.py --url http://127.0.0.1:56701 --keys keys.jsonl --out apps/dashboard/src/mock/recorded

Each file is one envelope exactly as the server answered, keyed by the route it came from (see index.json). The
seed is invented data, so nothing personal is recorded; the read key is used, never written.
"""
import argparse
import json
import os
import urllib.parse
import urllib.request


def get(url, key):
    req = urllib.request.Request(url, headers={"authorization": f"Bearer {key}"})
    with urllib.request.urlopen(req, timeout=60) as r:
        return json.loads(r.read())


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--keys", required=True)
    ap.add_argument("--out", required=True)
    a = ap.parse_args()
    keys = {json.loads(l)["project"]: json.loads(l) for l in open(a.keys) if l.strip()}
    admin = keys["shop"]["admin_key"]
    base = f"{a.url}/api/v1/projects/shop"
    issues = get(f"{base}/issues?limit=50", admin)["data"]
    by_title = {i["title"].split(":")[0]: i for i in issues}
    rec = {}

    def take(name, path):
        rec[name] = get(f"{base}/{path}", admin)

    for label, prefix in (("offer", "OfferLimitError"), ("api", "ApiError"), ("range", "RangeError"), ("payout", "ConnectionTerminatedError")):
        i = by_title[prefix]
        take(f"issue_{label}", f"issues/{i['id']}")
        for part in ("impact", "causal-graph", "coverage", "dependencies", "flags", "suspect-commits", "symbolication", "fix-attempts",
                     "fix-verification", "triage", "flow-impact"):
            take(f"{part}_{label}", f"issues/{i['id']}/{part}")
    take("issues", "issues?limit=50")
    take("flows", "flows")
    for f in rec["flows"]["data"]["flows"]:
        take(f"flow_{f['flow']}", f"flows/{urllib.parse.quote(f['flow'], safe='')}")
    take("releases", "releases")
    for r in rec["releases"]["data"]:
        q = urllib.parse.quote(r["release"], safe="")
        take(f"regressions_{r['release']}", f"releases/{q}/regressions")
        take(f"release_flow_impact_{r['release']}", f"releases/{q}/flow-impact")
        take(f"commits_{r['release']}", f"releases/{q}/commits")
    take("fix_verifications", "fix-verifications")
    take("settings_ingest", "settings/ingest")
    take("ingest_drops", "stats/ingest-drops?hours=24")
    take("stats_flood", "stats/flood?hours=24")
    take("diagnose", "diagnose")
    take("alarms", "alarms")
    take("job_metrics", "jobs/metrics?minutes=60")
    take("jobs_dead", "jobs/dead")
    os.makedirs(a.out, exist_ok=True)
    with open(os.path.join(a.out, "shop.json"), "w") as f:
        json.dump(rec, f, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
        f.write("\n")
    print(f"{len(rec)} answers recorded")


if __name__ == "__main__":
    main()
