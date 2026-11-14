#!/usr/bin/env python3
"""Records real answers of a seeded server (seed.py) as the dashboard's mock fixtures for the G15 screens.

    record.py --url http://127.0.0.1:56701 --keys keys.jsonl --out apps/dashboard/src/mock/recorded [--monitoring-only]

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
    ap.add_argument("--monitoring-only", action="store_true", help="record only monitoring.json, keep shop.json")
    ap.add_argument("--noise-only", action="store_true", help="record only noise.json (docs/adr/0041, after seed_noise.py)")
    a = ap.parse_args()
    keys = {json.loads(l)["project"]: json.loads(l) for l in open(a.keys) if l.strip()}
    admin = keys["shop"]["admin_key"]
    base = f"{a.url}/api/v1/projects/shop"
    if a.noise_only:
        # The Noise and budget view and its controls in a file of their own.
        noise = {"noise": get(f"{base}/noise?days=7", admin), "event_budget": get(f"{base}/settings/event-budget", admin),
                 "triage_settings": get(f"{base}/settings/triage", admin)}
        top = noise["noise"]["data"]["noisiest_issues"][0]["issue_id"]
        noise["mute"] = get(f"{base}/issues/{top}/mute", admin)
        noise["sampling"] = get(f"{base}/issues/{top}/sampling", admin)
        for r in get(f"{base}/alert-rules", admin)["data"]:
            noise[f"delivery_{r['name']}"] = get(f"{base}/alert-rules/{r['id']}/delivery", admin)
        os.makedirs(a.out, exist_ok=True)
        with open(os.path.join(a.out, "noise.json"), "w") as f:
            json.dump(noise, f, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
            f.write("\n")
        print(f"{len(noise)} noise answers recorded")
        return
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
    if not a.monitoring_only:
        with open(os.path.join(a.out, "shop.json"), "w") as f:
            json.dump(rec, f, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
            f.write("\n")
        print(f"{len(rec)} answers recorded")
    # The release monitoring check (docs/adr/0038) in a file of its own: its answers can be recorded again
    # without changing the G15 ones.
    mon = {"monitoring": get(f"{base}/monitoring", admin)}
    data = mon["monitoring"]["data"]
    groups = data.get("releases") if isinstance(data.get("releases"), list) else [{"release": x["release"]} for x in data.get("apps", [])]
    for r in sorted({g["release"] for g in groups}):
        mon[f"monitoring_{r}"] = get(f"{base}/releases/{urllib.parse.quote(r, safe='')}/monitoring", admin)
    with open(os.path.join(a.out, "monitoring.json"), "w") as f:
        json.dump(mon, f, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
        f.write("\n")
    print(f"{len(mon)} monitoring answers recorded")


if __name__ == "__main__":
    main()
