#!/usr/bin/env python3
"""G13 scenario steps that talk to the running server and database (docs/adr/0030).

  check.py idle                  wait until the worker has nothing due (jobs table)
  check.py age <hours>           move every project's old-release rollups <hours> back
  check.py prepare               resolve the fixed issue in the new release, apply settings
  check.py verify                wait for the verdicts, then assert every situation

Reads RS_WORK (projects.json, written by the shell script), ARGUS_URL, PSQL (a psql command
line for the owner connection). Every wait is a condition with a deadline, never a sleep.
"""
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request

HERE = os.path.dirname(os.path.abspath(__file__))
SPEC = json.load(open(os.path.join(HERE, "scenarios.json")))
WORK = os.environ["RS_WORK"]
URL = os.environ["ARGUS_URL"].rstrip("/")
PSQL = os.environ["PSQL"].split()
PROJECTS = json.load(open(os.path.join(WORK, "projects.json")))


def sql(query):
    out = subprocess.run(PSQL + ["-At", "-c", query], check=True, capture_output=True, text=True).stdout
    return out.strip()


def api(project, path, key="read_key", method="GET", body=None):
    p = PROJECTS[project]
    req = urllib.request.Request(
        f"{URL}/api/v1/projects/{p['project']}{path}",
        method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={"Authorization": f"Bearer {p[key]}", "Content-Type": "application/json"},
    )
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            return json.load(r)
    except urllib.error.HTTPError as e:
        raise SystemExit(f"{method} {path} on {project}: {e.code} {e.read()[:400]!r}")


def until(cond, seconds, what):
    deadline = time.time() + seconds
    while True:
        got = cond()
        if got:
            return got
        if time.time() > deadline:
            raise SystemExit(f"timed out waiting for {what}")
        time.sleep(1)


def idle():
    # Nothing queued that is due, nothing running. Deferred evaluations (run_at in the future)
    # are waited for by `verify`, which needs their result anyway.
    until(lambda: sql("SELECT count(*) FROM jobs WHERE state IN ('queued', 'running') AND run_at <= now()") == "0", 600, "an idle worker")
    # The worker folds hour-bucket deltas in memory and writes them within a flush interval
    # (docs/adr/0013 §3): every counted run must be in its bucket before rows are moved in time.
    until(
        lambda: sql("SELECT (SELECT count(*) FROM flow_runs WHERE counted) = (SELECT COALESCE(sum(started), 0) FROM flow_buckets)") == "t",
        120,
        "the flow buckets to hold every counted run",
    )
    print("worker idle, buckets written")


def age(hours):
    old = SPEC["old"]
    for table in ["flow_buckets", "perf_buckets", "release_traffic"]:
        sql(f"UPDATE {table} SET bucket_at = bucket_at - interval '{int(hours)} hours' WHERE release = '{old}'")
    sql(f"UPDATE release_scopes SET first_seen_at = first_seen_at - interval '{int(hours)} hours', last_seen_at = last_seen_at - interval '{int(hours)} hours' WHERE release = '{old}'")
    sql(f"UPDATE releases SET first_seen_at = first_seen_at - interval '{int(hours)} hours' WHERE release = '{old}'")
    print(f"{old}: rollups moved {hours} hours back")


def issue_of(project, code):
    issues = api(project, "/issues?" + urllib.parse.urlencode({"q": code}))["data"]
    return issues[0]["id"] if issues else None


def prepare():
    for name in SPEC["situations"]:
        issue = until(lambda: issue_of(name, SPEC["fixed_code"]), 120, f"{name}: the {SPEC['fixed_code']} issue")
        api(name, f"/issues/{issue}", key="admin_key", method="PATCH", body={"state": "resolved", "resolved_in_release": SPEC["new"]})
        s = SPEC["situations"][name].get("settings", {})
        if "flow_timeout_seconds" in s:
            api(name, f"/flows/{SPEC['flow']}/settings", key="admin_key", method="PUT", body={"timeout_seconds": s["flow_timeout_seconds"]})
        if "max_per_kind_per_minute" in s:
            api(name, "/settings/ingest", key="admin_key", method="PUT", body={"max_per_kind_per_minute": s["max_per_kind_per_minute"]})
        PROJECTS[name]["fixed_issue"] = issue
    json.dump(PROJECTS, open(os.path.join(WORK, "projects.json"), "w"), indent=2)
    print("fixed issue resolved in", SPEC["new"], "; settings applied")


def scope_of(project, release):
    res = api(project, f"/releases/{urllib.parse.quote(release, safe='')}/regressions")
    scopes = res["data"]["scopes"]
    return scopes[0] if scopes else None


def settled(project):
    """Both releases evaluated after the last event and the last abandonment of the project."""
    pid = PROJECTS[project]["project_id"]
    pending = sql(
        f"SELECT count(*) FROM jobs WHERE project_id = '{pid}' AND kind IN ('evaluate_release', 'sweep_flows', 'process_event') AND state IN ('queued', 'running')"
    )
    open_runs = sql(f"SELECT count(*) FROM flow_runs WHERE project_id = '{pid}' AND outcome = 'open'")
    return pending == "0" and open_runs == "0"


def verify():
    # Open runs are abandoned at their deadline (+ the sweeper's 30 s); the release is then
    # evaluated after its debounce (30 s) and its signals at most once a minute.
    for name in SPEC["situations"]:
        until(lambda: settled(name), 420, f"{name}: verdicts settled")
    failures, rows = [], []
    for name, s in SPEC["situations"].items():
        exp = s["expect"]
        new, old = scope_of(name, SPEC["new"]), scope_of(name, SPEC["old"])
        got_new = new["health"]["state"] if new else None
        got_old = old["health"]["state"] if old else None
        fix = api(name, f"/issues/{PROJECTS[name]['fixed_issue']}/fix-verification")["data"]
        got_fix = fix.get("state") if fix else None
        rows.append((name, got_new, got_old, got_fix, fix.get("held_back_by") if fix else None, new["health"]["reasons"] if new else None))
        if got_new != exp["new"]:
            failures.append(f"{name}: {SPEC['new']} health is {got_new}, expected {exp['new']} ({json.dumps(new and new['health'])})")
        if exp["old"] is not None and got_old != exp["old"]:
            failures.append(f"{name}: {SPEC['old']} health is {got_old}, expected {exp['old']} ({json.dumps(old and old['health'])})")
        if exp["fix"] is not None and got_fix != exp["fix"]:
            failures.append(f"{name}: fix verification is {got_fix}, expected {exp['fix']} ({json.dumps(fix)[:600]})")
        if exp["fix"] is None and got_fix == "recurred":
            failures.append(f"{name}: the fix is reported recurred")
        if "fix_held_back_by" in exp and (fix or {}).get("held_back_by") != exp["fix_held_back_by"]:
            failures.append(f"{name}: fix held back by {(fix or {}).get('held_back_by')}, expected {exp['fix_held_back_by']}")
        # Nothing but the real regression may be called one — by any surface.
        if exp["new"] != "regressed":
            for scope, rel in [(new, SPEC["new"]), (old, SPEC["old"])]:
                if not scope:
                    continue
                if scope["health"]["state"] == "regressed":
                    failures.append(f"{name}: {rel} is called regressed")
                attributed = scope["health"]["counts"]["signals_regressed"] + scope["health"]["counts"]["errors_escalated"]
                if attributed:
                    failures.append(f"{name}: {rel} has {attributed} release-attributed regression(s): {json.dumps(scope['signals'])[:600]}")
        listed = api(name, "/releases")["data"]
        row = next((r for r in listed if r["release"] == SPEC["new"]), None)
        listed_state = row and row["health"] and row["health"][0]["health"]["state"]
        if listed_state != got_new:
            failures.append(f"{name}: the release list says {listed_state}, the release page {got_new}")
    print("| situation | app@1.1.0 health | app@1.0.0 health | fix verification | held back by | reasons (new release) |")
    print("|---|---|---|---|---|---|")
    for r in rows:
        print("| " + " | ".join(str(x) for x in r) + " |")
    json.dump({"rows": rows, "failures": failures}, open(os.path.join(WORK, "result.json"), "w"), indent=2)
    if failures:
        print("\nFAILED:\n- " + "\n- ".join(failures))
        sys.exit(1)
    print("\nall situations named correctly; none of the look-alikes is called a regression")


if __name__ == "__main__":
    cmd = sys.argv[1]
    if cmd == "idle":
        idle()
    elif cmd == "age":
        age(sys.argv[2])
    elif cmd == "prepare":
        prepare()
    elif cmd == "verify":
        verify()
    else:
        raise SystemExit(f"unknown step {cmd}")
