#!/usr/bin/env python3
"""Issue list latency on the dashboard-check `bulk` project (12 000 issues), for docs/adr/0037: run once against a
server built before issue priority (LABEL `before`) and once after (LABEL `after`, which also waits until every bulk
issue has a priority and times the priority filters and GET …/priorities). Needs `psql` and the cluster of
server.sh (DC_PG_PORT, default 54489). Standard library only.

    list-latency.py URL KEYS_JSONL before|after OUT_JSON [--wait-issues N] [--wait-priorities]
"""
import json, os, statistics, subprocess, sys, time, urllib.request, urllib.parse

url, keys_path, label, out = sys.argv[1:5]
args = sys.argv[5:]
keys = {json.loads(l)["project"]: json.loads(l) for l in open(keys_path) if l.strip()}
key = keys["bulk"]["read_key"]
PSQL = ["psql", "-qAt", f"postgres://postgres@127.0.0.1:{os.environ.get('DC_PG_PORT', '54489')}/argus"]


def sql(q):
    return subprocess.run(PSQL + ["-c", q], capture_output=True, text=True, check=True).stdout.strip()


def get(path):
    req = urllib.request.Request(url + path, headers={"authorization": f"Bearer {key}"})
    t = time.perf_counter()
    with urllib.request.urlopen(req, timeout=60) as r:
        body = json.loads(r.read())
    return (time.perf_counter() - t) * 1000, body


want = int(args[args.index("--wait-issues") + 1]) if "--wait-issues" in args else 12000
deadline = time.time() + 1800
while time.time() < deadline:
    n = int(sql("SELECT count(*) FROM issues i JOIN projects p ON p.id = i.project_id WHERE p.slug = 'bulk'"))
    queued = int(sql("SELECT count(*) FROM jobs WHERE state <> 'dead' AND kind = 'process_event'"))
    if n >= want and queued == 0:
        break
    time.sleep(2)
waited = {"issues": n}
if "--wait-priorities" in args:
    t0 = time.time()
    while time.time() < deadline:
        left = int(sql("SELECT count(*) FROM issues i JOIN projects p ON p.id = i.project_id WHERE p.slug = 'bulk' AND (i.priority_dirty OR i.priority IS NULL)"))
        if left == 0:
            break
        time.sleep(2)
    waited["priorities_done_after_s"] = round(time.time() - t0, 1)
    waited["assessment"] = sql("SELECT last_run::text FROM priority_assessments a JOIN projects p ON p.id = a.project_id WHERE p.slug = 'bulk'")
    waited["levels"] = sql("SELECT string_agg(coalesce(priority,'none') || '=' || n, ' ') FROM (SELECT priority, count(*) n FROM issues i JOIN projects p ON p.id = i.project_id WHERE p.slug = 'bulk' GROUP BY 1 ORDER BY 1) s")

cases = {
    "page1_default": "/api/v1/projects/bulk/issues?limit=25",
    "page1_last_seen": "/api/v1/projects/bulk/issues?limit=25&order=last_seen",
    "page1_search": "/api/v1/projects/bulk/issues?limit=25&q=job%2042",
    "page1_max_limit": "/api/v1/projects/bulk/issues?limit=50",
}
if label == "after":
    cases["page1_priority_filter"] = "/api/v1/projects/bulk/issues?limit=25&priority=urgent,high,medium"
    cases["page1_breaks_flow"] = "/api/v1/projects/bulk/issues?limit=25&breaks_flow=true"
    cases["priorities_summary"] = "/api/v1/projects/bulk/priorities"
result = {"label": label, "waited": waited, "cases": {}}
for name, path in cases.items():
    for _ in range(3):
        get(path)  # warm
    ms = sorted(get(path)[0] for _ in range(30))
    result["cases"][name] = {"p50_ms": round(statistics.median(ms), 1), "p95_ms": round(ms[int(len(ms) * 0.95) - 1], 1), "max_ms": round(ms[-1], 1)}

# Deep page: follow the cursor 40 pages (1 000 issues) and time the 40th.
path = "/api/v1/projects/bulk/issues?limit=25"
for _ in range(39):
    _, body = get(path)
    path = "/api/v1/projects/bulk/issues?limit=25&cursor=" + urllib.parse.quote(body["next_cursor"])
ms = sorted(get(path)[0] for _ in range(20))
result["cases"]["page40_default"] = {"p50_ms": round(statistics.median(ms), 1), "p95_ms": round(ms[int(len(ms) * 0.95) - 1], 1), "max_ms": round(ms[-1], 1)}
plan = sql("EXPLAIN (ANALYZE, BUFFERS, FORMAT TEXT) SELECT i.id FROM issues i JOIN projects p ON p.id = i.project_id WHERE p.slug = 'bulk' AND i.merged_into IS NULL "
           + ("ORDER BY i.priority_rank DESC, i.last_seen_at DESC, i.id DESC" if label == "after" else "ORDER BY i.last_seen_at DESC, i.id DESC") + " LIMIT 26")
result["plan_tail"] = plan.splitlines()[-2:]
json.dump(result, open(out, "w"), indent=1)
print(json.dumps(result, indent=1))
