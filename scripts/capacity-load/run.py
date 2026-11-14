#!/usr/bin/env python3
"""Capacity load run against any Argus server and its database (docs/adr/0027). Standard library only.

What it does, in order (each phase is recorded in results.json):

  1. preflight   server ready, Postgres version and `fsync` (refuses fsync=off unless --allow-fsync-off), starting sizes
  2. artifacts   uploads the fixtures' dSYM once, a web build and a Hermes OTA map; later builds arrive during the load
  3. seed        fills the tables first: --seed-events events of the mix, occurred_at spread over the last 7 days, as
                 fast as the server accepts them, then waits for the queue to drain (the "tables already full" state)
  4. sizing      per kind: a burst of one kind only, drained, Δ database / Δ WAL per event (what sampling a kind saves)
  5. steps       a ladder of target ingest rates (--start-rate × --step-factor …), each --step-secs long, with read
                 traffic, artifact uploads, crash reports with symbolication and triage runs at the same time; per
                 step: accepted rate, ACK p50/p95/p99, 429/5xx, processed rate, queue growth and lag, query latency
  6. soak        --soak-minutes at --soak-fraction of the highest sustained step: memory of server / worker / postgres
                 sampled every --mem-every seconds, slope by least squares
  7. backup      --backup-cmd (prints the backup's size in bytes on its last line): backup bytes per retained event
  8. results     results.json (with `capacity_profile`, the input of `argus capacity --profile`) and results.md

A step is *sustained* when the worker kept up (processed ≥ 95 % of accepted, the queue grew by < 5 % of what was
accepted, the oldest due event job < 10 s old at the end), the ACK p95 stayed < 200 ms and nothing failed with 5xx.

Database access is a command that runs psql with -At semantics on the server's database, as a role that bypasses row
level security (the cluster's superuser / the compose stack's argus_owner):

  --psql 'psql postgres://postgres@127.0.0.1:54484/argus'
  --psql 'ssh -i key ubuntu@host sudo docker compose -f /opt/argus/compose.yaml --project-directory /opt/argus exec -T postgres psql -U argus_owner -d argus'

Memory: --mem-pids server=123,worker=456,postgres=789 (local `ps`), or --mem-docker '<prefix>' (runs
`<prefix> docker stats --no-stream`; prefix empty for the local Docker), or --sut-agent URL: sut_agent.py on the
machine under test when the load comes from another machine (memory, disk and the backup from there).

Keys: --keys FILE with one `argus bootstrap --json` line per project (several projects spread the per-project
ingest rate limit, ARGUS_INGEST_RATE, as several applications would).

  python3 -I scripts/capacity-load/run.py --url http://127.0.0.1:56401 --keys keys.jsonl \\
      --psql 'psql postgres://postgres@127.0.0.1:54484/argus' --mem-pids server=$PID,worker=$PID,postgres=$PGPID \\
      --seed-events 300000 --out /tmp/run1 --label 'dev machine, fsync on, other work running'
"""
import argparse
import datetime
import gzip
import hashlib
import json
import math
import os
import platform
import random
import shlex
import statistics
import subprocess
import sys
import threading
import time
import urllib.error
import urllib.request
import uuid

HERE = os.path.dirname(os.path.abspath(__file__))
FIXTURES = os.path.normpath(os.path.join(HERE, "..", "..", "fixtures"))


def now_iso(delta_s=0.0):
    t = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(seconds=delta_s)
    return t.isoformat(timespec="milliseconds").replace("+00:00", "Z")


def pct(values, p):
    if not values:
        return None
    s = sorted(values)
    return round(s[min(len(s) - 1, max(0, math.ceil(len(s) * p) - 1))], 2)


def uuid7():
    ms = int(time.time() * 1000)
    rnd = int.from_bytes(os.urandom(10), "big")
    v = (ms << 80) | (0x7 << 76) | ((rnd >> 68) & 0xFFF) << 64 | (0b10 << 62) | (rnd & ((1 << 62) - 1))
    return str(uuid.UUID(int=v))


# --------------------------------------------------------------------------------------------
# HTTP


def http(method, url, key, body=None, ctype="application/json", timeout=60):
    data = body if isinstance(body, (bytes, type(None))) else json.dumps(body).encode()
    req = urllib.request.Request(url, data=data, method=method, headers={"authorization": f"Bearer {key}", "content-type": ctype})
    t = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            out, status = r.read(), r.status
    except urllib.error.HTTPError as e:
        out, status = e.read(), e.code
    except (urllib.error.URLError, OSError) as e:
        out, status = str(e).encode(), 0
    return status, out, (time.perf_counter() - t) * 1000


# --------------------------------------------------------------------------------------------
# Database and host


class Host:
    def __init__(self, a):
        self.psql = shlex.split(a.psql)
        self.mem_pids = dict(p.split("=", 1) for p in a.mem_pids.split(",")) if a.mem_pids else {}
        self.mem_docker = a.mem_docker
        self.disk_cmd = a.disk_cmd
        self.agent = a.sut_agent.rstrip("/") if a.sut_agent else None

    def agent_json(self, method, path, timeout=60):
        s, body, _ = http(method, f"{self.agent}{path}", "", timeout=timeout)
        return json.loads(body) if s == 200 else None

    def sql(self, q):
        out = subprocess.run(self.psql + ["-At", "-F", "|", "-v", "ON_ERROR_STOP=1", "-c", q], capture_output=True, text=True, timeout=600)
        if out.returncode != 0:
            raise RuntimeError(f"psql failed: {out.stderr.strip()[:500]}")
        return [line.split("|") for line in out.stdout.strip().splitlines() if line]

    def one(self, q):
        rows = self.sql(q)
        return rows[0][0] if rows and rows[0] else None

    def sizes(self):
        r = self.sql("""SELECT pg_database_size(current_database()),
                               pg_wal_lsn_diff(pg_current_wal_lsn(), '0/0')::bigint,
                               (SELECT COALESCE(sum(pg_indexes_size(c.oid)), 0) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE n.nspname = 'public' AND c.relkind = 'r'),
                               (SELECT COALESCE(sum(size), 0) FROM blobs), (SELECT count(*) FROM blobs),
                               (SELECT count(*) FROM events), (SELECT count(*) FROM error_events)""")[0]
        return {"database_bytes": int(r[0]), "wal_bytes": int(r[1]), "index_bytes": int(r[2]), "artifact_bytes": int(r[3]), "artifact_files": int(r[4]),
                "events": int(r[5]), "error_events": int(r[6])}

    def tables(self):
        rows = self.sql("""SELECT CASE WHEN c.relispartition AND p.relname = 'events' THEN 'events' ELSE c.relname::text END,
                                  sum(pg_total_relation_size(c.oid)), sum(pg_indexes_size(c.oid))
                           FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
                           LEFT JOIN pg_inherits i ON i.inhrelid = c.oid LEFT JOIN pg_class p ON p.oid = i.inhparent
                           WHERE n.nspname = 'public' AND c.relkind = 'r' GROUP BY 1 ORDER BY 2 DESC LIMIT 20""")
        return [{"table": r[0], "total_bytes": int(r[1]), "index_bytes": int(r[2])} for r in rows]

    def queue(self):
        r = self.sql("""SELECT count(*) FILTER (WHERE kind = 'process_event' AND state IN ('queued', 'running')),
                               count(*) FILTER (WHERE state IN ('queued', 'running')),
                               COALESCE(extract(epoch FROM now() - min(run_at) FILTER (WHERE kind = 'process_event' AND state = 'queued' AND run_at <= now())), 0),
                               count(*) FILTER (WHERE state = 'dead')
                        FROM jobs""")[0]
        return {"event_jobs": int(r[0]), "jobs": int(r[1]), "oldest_event_job_secs": float(r[2]), "dead": int(r[3])}

    def lane_metrics(self, since_epoch):
        rows = self.sql(f"""SELECT lane, sum(completed), sum(failed), sum(dead), sum(lease_expired), sum(run_ms_sum), max(run_ms_max), max(wait_ms_max)
                            FROM job_metrics WHERE bucket >= to_timestamp({int(since_epoch)}) - interval '1 minute' GROUP BY lane ORDER BY lane""")
        return {r[0]: {"completed": int(r[1]), "failed": int(r[2]), "dead": int(r[3]), "lease_expired": int(r[4]), "run_ms_sum": float(r[5]),
                       "run_ms_max": float(r[6]), "wait_ms_max": float(r[7])} for r in rows}

    def wait_drained(self, timeout_s, label):
        t0 = time.time()
        last_print = t0
        while True:
            due = int(self.one("SELECT count(*) FROM jobs WHERE state IN ('queued', 'running') AND run_at <= now() AND kind = 'process_event'") or 0)
            if due == 0:
                return time.time() - t0
            if time.time() - t0 > timeout_s:
                print(f"  {label}: queue not drained after {timeout_s} s ({self.queue()})", flush=True)
                return None
            if time.time() - last_print > 300:
                print(f"  {label}: draining, {due} event jobs due", flush=True)
                last_print = time.time()
            # Counting a long queue is itself work for the server under test: poll it less often.
            time.sleep(min(30.0, max(1.0, due / 20_000)))

    def memory(self):
        out = {}
        if self.agent:
            out.update({k: v for k, v in (self.agent_json("GET", "/memory") or {}).items() if v})
        for name, pid in self.mem_pids.items():
            r = subprocess.run(["ps", "-o", "rss=", "-p", pid], capture_output=True, text=True)
            if r.returncode == 0 and r.stdout.strip():
                out[name] = int(r.stdout.strip()) * 1024
        if self.mem_docker is not None:
            cmd = shlex.split(self.mem_docker) + ["docker", "stats", "--no-stream", "--format", "{{.Name}} {{.MemUsage}}"]
            r = subprocess.run(cmd, capture_output=True, text=True, timeout=60)
            for line in r.stdout.splitlines():
                parts = line.split()
                if len(parts) >= 2:
                    out[parts[0]] = parse_size(parts[1])
        return out

    def disk(self):
        if self.agent:
            lines = ((self.agent_json("GET", "/disk") or {}).get("df") or "").strip().splitlines()
        elif self.disk_cmd:
            r = subprocess.run(shlex.split(self.disk_cmd), capture_output=True, text=True, timeout=60)
            lines = r.stdout.strip().splitlines()
        else:
            return None
        if len(lines) < 2:
            return None
        c = lines[1].split()
        return {"total_bytes": int(c[-5]) * 1024, "free_bytes": int(c[-3]) * 1024}


def parse_size(s):
    units = {"B": 1, "KiB": 1024, "MiB": 1024 ** 2, "GiB": 1024 ** 3, "kB": 1000, "MB": 1000 ** 2, "GB": 1000 ** 3}
    for u in sorted(units, key=len, reverse=True):
        if s.endswith(u):
            try:
                return int(float(s[: -len(u)]) * units[u])
            except ValueError:
                return None
    return None


# --------------------------------------------------------------------------------------------
# Traffic


class Traffic:
    """Builds events of the mix. Deterministic per seed, except ids and times."""

    def __init__(self, mix, seed=7):
        self.mix = mix
        self.rng = random.Random(seed)
        self.lock = threading.Lock()
        self.sources = [e["source"] for e in mix["events"]]
        self.weights = [e["weight"] for e in mix["events"]]
        self.variants = {e["source"]: e.get("variants", 1) for e in mix["events"]}
        self.sessions = [uuid7() for _ in range(mix["sessions"]["pool"])]
        self.long_sessions = self.sessions[: mix["sessions"]["long_sessions"]]
        self.web_sets = []
        self.hermes_sets = []
        self.dsym_uuid = None
        self.new_issue_seq = 0
        self.seq = 0
        js = json.load(open(os.path.join(FIXTURES, "js", "dist", "stack.json")))
        self.js_message = js["message"]
        self.hermes = json.load(open(os.path.join(FIXTURES, "hermes", "stacks.json")))
        self.native = json.load(open(os.path.join(FIXTURES, "native", "expected.json")))

    def _next(self):
        with self.lock:
            self.seq += 1
            return self.seq

    def take_new_issue(self):
        with self.lock:
            self.new_issue_seq += 1
            return self.new_issue_seq

    def event(self, source=None, age_s=0.0, new_issue=False):
        rng = self.rng
        source = source or rng.choices(self.sources, self.weights)[0]
        session = rng.choice(self.sessions)
        variant = rng.randrange(self.variants.get(source, 1))
        if new_issue:
            variant = 1_000_000 + self.take_new_issue()
        e = {"event_id": uuid7(), "occurred_at": now_iso(age_s), "session_id": session, "sequence": self._next(), "environment": "production"}
        trace = os.urandom(16).hex()
        if source == "span":
            e.update(kind="span", name=rng.choice(["GET /api/orders/:id", "POST /api/offers", "GET /api/listings"]), platform="node", release="api@2.4.1",
                     duration_ms=rng.randint(2, 900), trace_id=trace, span_id=os.urandom(8).hex(),
                     span={"kind": "server", "status": "ok" if rng.random() > 0.02 else "error"},
                     attributes={"http.method": "GET", "http.status_code": 200, "http.route": "/api/orders/:id"})
        elif source == "network":
            e.update(kind="network", name="http.client", platform="web", release="web@3.1.0", duration_ms=rng.randint(20, 1500), trace_id=trace,
                     span_id=os.urandom(8).hex(), attributes={"method": "GET", "host": "api.example.com", "route": "/v1/listings/:id",
                                                               "status_code": rng.choice([200, 200, 200, 200, 404, 500])})
        elif source == "navigation":
            e.update(kind="navigation", name="navigation", platform="web", release="web@3.1.0",
                     attributes={"from": "/listings", "to": rng.choice(["/listings/:id", "/offers", "/profile"])})
        elif source == "domain":
            e.update(kind="domain", name=rng.choice(["offer.submit.completed", "listing.view", "search.run"]), platform="web", release="web@3.1.0",
                     operation_id=uuid7(), outcome="ok", duration_ms=rng.randint(5, 2000), attributes={"category": "watches", "position": rng.randint(0, 40)})
        elif source == "lifecycle":
            e.update(kind="lifecycle", name=rng.choice(["app.foreground", "app.background"]), platform="ios", release="app@1.2.0+34")
        elif source == "session":
            e.update(kind="session", name=rng.choice(["session.start", "session.heartbeat", "session.heartbeat", "session.end"]), platform="web", release="web@3.1.0")
        elif source == "error_web_symbolicated" and self.web_sets:
            cols = [316, 397, 431, 549]
            frames = [{"function": f, "file": "https://app.example.com/assets/app.min.js?v=3", "line": 1, "column": c + (variant % 3 if i == 0 else 0)}
                      for i, (f, c) in enumerate(zip(["s", "a", "c", "<anonymous>"], cols))]
            e.update(kind="error", platform="web", release="web@3.1.0", artifact_set_id=rng.choice(self.web_sets), level="error",
                     exception={"handled": False, "mechanism": "onerror", "values": [{"type": f"OfferLimitError{variant}", "message": self.js_message,
                                                                                       "stack": {"format": "js", "frames": frames}}]})
        elif source == "error_hermes" and self.hermes_sets:
            u = self.hermes["updates"]["ota1"]
            e.update(kind="error", platform="android", release="argus-rn-example@1.0.0+1", artifact_set_id=self.hermes_sets[0],
                     exception={"handled": True, "mechanism": "explicit", "values": [{"type": f"{u['type']}{variant}", "message": u["message"],
                                                                                       "stack": {"format": "hermes", "frames": u["frames"]}}]})
        elif source == "crash_ios_dsym" and self.dsym_uuid:
            n = self.native
            load, pc, ret = (int(n[k], 16) for k in ("load_address", "crash_pc", "return_address"))
            slide = 0x4F0_0000 + variant * 0x1000
            image = load + slide
            e.update(kind="crash", platform="ios", release="app@1.2.0+34", process_run_id=uuid7(),
                     crash_context={"context_revision": 1, "identity_epoch": 1, "collector_report_id": f"R-{uuid7()}", "installation_id": "I-load", "uncertain": False},
                     report={"format": "kscrash_json", "version": "3.9.0", "payload": {
                         "report": {"id": "R-1", "version": "3.9.0", "type": "standard"}, "system": {"CFBundleExecutable": "fixture"},
                         "binary_images": [{"cpu_type": 16777228, "cpu_subtype": 0, "image_addr": image, "image_size": 65536, "uuid": self.dsym_uuid,
                                            "name": "/var/containers/Bundle/Application/7B1C/fixture.app/fixture"}],
                         "crash": {"error": {"type": "mach", "address": 0, "mach": {"exception_name": "EXC_BAD_ACCESS", "code_name": "KERN_INVALID_ADDRESS"},
                                             "signal": {"name": "SIGSEGV"}},
                                   "threads": [{"index": 0, "crashed": True, "backtrace": {"contents": [
                                       {"instruction_addr": pc + slide, "object_addr": image, "object_name": "fixture"},
                                       {"instruction_addr": ret + slide, "object_addr": image, "object_name": "fixture"}]}}]}}})
        else:  # error_node, and the artifact-bound sources before their artifacts exist
            e.update(kind="error", platform="node", release="api@2.4.1", trace_id=trace, span_id=os.urandom(8).hex(),
                     exception={"handled": rng.random() < 0.7, "mechanism": "express", "values": [{"type": "TypeError", "message": f"Cannot read properties of undefined (reading 'id{variant}')",
                                "stack": {"format": "js", "frames": [{"function": f"handler{variant}", "file": "/srv/app/dist/routes/orders.js", "line": 40 + variant, "column": 17},
                                                                     {"function": "Layer.handle", "file": "/srv/app/node_modules/express/lib/router/layer.js", "line": 95, "column": 5}]}}]})
        return e

    def long_session_event(self, session, age_s):
        e = self.event("domain", age_s)
        e["session_id"] = session
        return e


# --------------------------------------------------------------------------------------------
# Artifacts


def upload_set(url, key, manifest, files):
    for f in manifest["files"]:
        data = files[f["name"]]
        f["sha256"], f["size"] = hashlib.sha256(data).hexdigest(), len(data)
    t0 = time.perf_counter()
    s, body, _ = http("POST", f"{url}/v1/artifact-sets", key, manifest)
    if s not in (200, 201):
        return {"ok": False, "status": s, "detail": body[:300].decode(errors="replace")}
    total = 0
    for f in manifest["files"]:
        data = files[f["name"]]
        s, body, _ = http("PUT", f"{url}/v1/artifact-sets/{manifest['artifact_set_id']}/files/{f['sha256']}", key, data, "application/octet-stream", timeout=600)
        total += len(data)
        if s not in (200, 201, 204):
            return {"ok": False, "status": s, "detail": body[:300].decode(errors="replace")}
    s, body, _ = http("POST", f"{url}/v1/artifact-sets/{manifest['artifact_set_id']}/finalize", key)
    return {"ok": s in (200, 201), "status": s, "bytes": total, "secs": round(time.perf_counter() - t0, 2)}


def web_set(url, key, set_id):
    dist = os.path.join(FIXTURES, "js", "dist")
    files = {"assets/app.min.js.map": open(os.path.join(dist, "app.min.js.map"), "rb").read(), "/assets/app.min.js": open(os.path.join(dist, "app.min.js"), "rb").read()}
    m = {"schema_version": 1, "artifact_set_id": set_id, "platform": "web", "release": "web@3.1.0",
         "files": [{"kind": "sourcemap", "name": "assets/app.min.js.map", "bundle_name": "/assets/app.min.js"}, {"kind": "js_bundle", "name": "/assets/app.min.js"}]}
    return upload_set(url, key, m, files)


def hermes_set(url, key, set_id):
    data = gzip.open(os.path.join(FIXTURES, "hermes", "ota1.hbc.map.gz")).read()
    m = {"schema_version": 1, "artifact_set_id": set_id, "platform": "android", "release": "argus-rn-example@1.0.0+1", "is_embedded": False,
         "runtime_version": "1.0.0", "files": [{"kind": "sourcemap", "name": "index.hbc.map", "bundle_name": "index.hbc"}]}
    return upload_set(url, key, m, {"index.hbc.map": data})


def dsym_set(url, key, set_id, uuid_):
    data = open(os.path.join(FIXTURES, "native", "fixture.dwarf"), "rb").read()
    name = "fixture.app.dSYM/Contents/Resources/DWARF/fixture"
    m = {"schema_version": 1, "artifact_set_id": set_id, "platform": "ios", "release": "app@1.2.0+34",
         "files": [{"kind": "dsym", "name": name, "debug_ids": [{"debug_id": uuid_, "arch": "arm64"}]}]}
    return upload_set(url, key, m, {name: data})


def large_map(mib, salt):
    """A valid source map of about `mib` MiB: many lines of real VLQ mappings and source text."""
    line = ("AAAA,CAAC,CAAC,CAAC,CAAC,CAAC,CAAC,CAAC;" * 8)
    target = mib * 1024 * 1024
    mappings = line * max(1, (target // 2) // len(line))
    content = (f"// {salt}\n" + "export function f(a, b) { return a + b; }\n" * max(1, (target // 2) // 43))
    return json.dumps({"version": 3, "file": "big.min.js", "sources": ["src/big.ts"], "sourcesContent": [content], "names": [], "mappings": mappings}).encode()


def big_set(url, key, set_id, mib):
    data = large_map(mib, set_id)
    m = {"schema_version": 1, "artifact_set_id": set_id, "platform": "web", "release": "web@3.1.0",
         "files": [{"kind": "sourcemap", "name": "assets/big.min.js.map", "bundle_name": "/assets/big.min.js"}]}
    return upload_set(url, key, m, {"assets/big.min.js.map": data})


# --------------------------------------------------------------------------------------------
# Load


class Stats:
    def __init__(self):
        self.lock = threading.Lock()
        self.ack = []
        self.accepted = 0
        self.rejected = {}
        self.status = {}
        self.sent = 0
        self.bytes = 0

    def add(self, status, ms, body, n, nbytes):
        with self.lock:
            self.status[status] = self.status.get(status, 0) + 1
            self.sent += n
            self.bytes += nbytes
            if status == 200:
                self.ack.append(ms)
                try:
                    for r in json.loads(body)["results"]:
                        if r["status"] in ("accepted", "duplicate"):
                            self.accepted += 1
                        else:
                            k = f"{r['status']}:{r.get('reason')}"
                            self.rejected[k] = self.rejected.get(k, 0) + 1
                except (ValueError, KeyError):
                    pass


def ingest_loop(url, projects, traffic, rate, until, stats, batch_size, age_range_s=None, new_issue_rate=0.0, stop=None):
    """One client: sends batches at `rate` events/s until `until` (epoch) or `stop` is set."""
    interval = batch_size / rate if rate > 0 else 0
    nxt = time.time()
    new_issue_credit = 0.0
    while time.time() < until and not (stop and stop.is_set()):
        project = random.choice(projects)
        events = []
        for _ in range(batch_size):
            age = random.uniform(*age_range_s) if age_range_s else 0.0
            events.append(traffic.event(age_s=age))
        new_issue_credit += new_issue_rate * batch_size
        while new_issue_credit >= 1.0:
            events[random.randrange(len(events))] = traffic.event("error_node", new_issue=True)
            new_issue_credit -= 1.0
        body = json.dumps({"schema_version": 1, "batch_id": uuid7(), "sdk": {"name": "capacity-load", "version": "1"}, "events": events}).encode()
        s, out, ms = http("POST", f"{url}/v1/events", project["ingest_key"], body)
        stats.add(s, ms, out, len(events), len(body))
        if s == 429:
            time.sleep(0.2)
        if interval:
            nxt += interval
            delay = nxt - time.time()
            if delay > 0:
                time.sleep(delay)
            elif delay < -2:
                nxt = time.time()  # far behind: do not burst to catch up


def run_ingest(url, projects, traffic, total_rate, secs, clients, batch_size, age_range_s=None, new_issue_rate=0.0, stop=None):
    stats = Stats()
    until = time.time() + secs
    per = total_rate / clients if total_rate else 0
    threads = [threading.Thread(target=ingest_loop, args=(url, projects, traffic, per, until, stats, batch_size, age_range_s, new_issue_rate, stop), daemon=True)
               for _ in range(clients)]
    for t in threads:
        t.start()
    return stats, threads


class Readers:
    """Read traffic at a fixed rate: latency per query kind."""

    def __init__(self, url, project, mix, host):
        self.url, self.p, self.mix, self.host = url, project, mix, host
        self.lat = {}
        self.errors = {}
        self.stop = threading.Event()
        self.lock = threading.Lock()
        self.issues, self.events = [], []
        self.thread = None

    def refresh_ids(self):
        s, body, _ = http("GET", f"{self.url}/api/v1/projects/{self.p['project']}/issues?limit=50", self.p["read_key"])
        if s == 200:
            try:
                data = json.loads(body)["data"]
                items = data if isinstance(data, list) else data.get("issues", [])
                self.issues = [i["id"] for i in items if "id" in i] or self.issues
            except (ValueError, KeyError, TypeError):
                pass

    def path(self, q):
        base = f"/api/v1/projects/{self.p['project']}"
        if q == "issue_list":
            return f"{base}/issues"
        if q == "stats_errors":
            return f"{base}/stats/errors"
        if q == "session_timeline":
            return f"{base}/sessions/{random.choice(self.p['long_sessions'])}/timeline"
        if not self.issues:
            return None
        issue = random.choice(self.issues)
        if q == "issue_detail":
            return f"{base}/issues/{issue}"
        if q == "issue_events":
            return f"{base}/issues/{issue}/events"
        if q == "issue_bundle":
            return f"{base}/issues/{issue}/bundle"
        if q == "event_detail":
            s, body, _ = http("GET", f"{self.url}{base}/issues/{issue}/events?limit=1", self.p["read_key"])
            try:
                ev = json.loads(body)["data"]
                ev = ev[0] if isinstance(ev, list) else ev.get("events", [{}])[0]
                return f"{base}/events/{ev['event_id']}"
            except (ValueError, KeyError, IndexError, TypeError):
                return None
        return None

    def run(self):
        kinds = [m["query"] for m in self.mix["mix"]]
        weights = [m["weight"] for m in self.mix["mix"]]
        interval = 1.0 / self.mix["per_sec"]
        last_refresh = 0
        while not self.stop.is_set():
            if time.time() - last_refresh > 20:
                self.refresh_ids()
                last_refresh = time.time()
            q = random.choices(kinds, weights)[0]
            path = self.path(q)
            if path:
                s, _, ms = http("GET", f"{self.url}{path}", self.p["read_key"])
                with self.lock:
                    if s == 200:
                        self.lat.setdefault(q, []).append(ms)
                    else:
                        self.errors[f"{q}:{s}"] = self.errors.get(f"{q}:{s}", 0) + 1
            self.stop.wait(interval)

    def start(self):
        self.lat, self.errors = {}, {}
        self.stop.clear()
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def finish(self):
        self.stop.set()
        if self.thread:
            self.thread.join(timeout=70)
        return {q: {"n": len(v), "p50_ms": pct(v, 0.5), "p95_ms": pct(v, 0.95), "p99_ms": pct(v, 0.99)} for q, v in sorted(self.lat.items())}, dict(self.errors)


class Uploader:
    """Builds arriving during the load: web sets, Hermes maps, a large map now and then."""

    def __init__(self, url, projects, traffic, cfg):
        # Every project gets every web build: the traffic sends those artifact set ids to all of them. Later Hermes
        # maps (events name only the first) and the large map are load only: one project per upload, in turn, as one
        # application's release would be (all projects at once would multiply the large map's disk use by their number).
        self.url, self.projects, self.t, self.cfg = url, projects, traffic, cfg
        self.turn = 0
        self.stop = threading.Event()
        self.results = []
        self.thread = None

    def run(self):
        last = {"web": time.time(), "hermes": time.time(), "big": time.time()}
        n = 0
        while not self.stop.wait(1.0):
            now = time.time()
            for kind, every, fn in (("web", self.cfg["web_set_every_secs"], web_set), ("hermes", self.cfg["hermes_set_every_secs"], hermes_set),
                                    ("big", self.cfg["large_map_every_secs"], None)):
                if now - last[kind] < every:
                    continue
                last[kind] = now
                n += 1
                set_id = f"load-{kind}-{int(now)}-{n}"
                ok = True
                targets = self.projects if kind == "web" else [self.projects[self.turn % len(self.projects)]]
                if kind != "web":
                    self.turn += 1
                for p in targets:
                    r = big_set(self.url, p["upload_key"], set_id, self.cfg["large_map_mib"]) if kind == "big" else fn(self.url, p["upload_key"], set_id)
                    r["kind"] = kind
                    self.results.append(r)
                    ok = ok and r["ok"]
                if ok and kind == "web":
                    self.t.web_sets.append(set_id)

    def start(self):
        self.results = []
        self.stop.clear()
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def finish(self):
        self.stop.set()
        if self.thread:
            self.thread.join(timeout=900)
        ok = [r for r in self.results if r.get("ok")]
        return {"uploads": len(self.results), "ok": len(ok), "bytes": sum(r.get("bytes", 0) for r in ok),
                "secs_p95": pct([r["secs"] for r in ok], 0.95), "failed": [r for r in self.results if not r.get("ok")][:5]}


def slope(points):
    """Least-squares slope of (t, y) pairs, per hour."""
    if len(points) < 3:
        return None
    ts = [p[0] for p in points]
    ys = [p[1] for p in points]
    mt, my = statistics.mean(ts), statistics.mean(ys)
    den = sum((t - mt) ** 2 for t in ts)
    if den == 0:
        return None
    return sum((t - mt) * (y - my) for t, y in zip(ts, ys)) / den * 3600


# --------------------------------------------------------------------------------------------
# Phases


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--url", required=True)
    ap.add_argument("--keys", required=True, help="file: one `argus bootstrap --json` line per project")
    ap.add_argument("--psql", required=True)
    ap.add_argument("--mix", default=os.path.join(HERE, "mix.json"))
    ap.add_argument("--out", required=True)
    ap.add_argument("--label", required=True, help="what machine and conditions this is (goes into every result)")
    ap.add_argument("--run-id", default=None)
    ap.add_argument("--ready-path", default="/ready", help="readiness URL path (/health through Caddy, which keeps /ready internal)")
    ap.add_argument("--mem-pids", default="")
    ap.add_argument("--mem-docker", default=None)
    ap.add_argument("--disk-cmd", default=None, help="prints `df -Pk` of the server's data disk")
    ap.add_argument("--backup-cmd", default=None, help="takes a backup, prints its size in bytes on the last line")
    ap.add_argument("--sut-agent", default=None, help="URL of sut_agent.py on the machine under test (memory, disk, backup)")
    ap.add_argument("--seed-events", type=int, default=300_000)
    ap.add_argument("--seed-rate", type=float, default=0, help="0 = as fast as accepted")
    ap.add_argument("--clients", type=int, default=8)
    ap.add_argument("--start-rate", type=float, default=100)
    ap.add_argument("--step-factor", type=float, default=1.5)
    ap.add_argument("--max-rate", type=float, default=20_000)
    ap.add_argument("--step-secs", type=int, default=120)
    ap.add_argument("--soak-minutes", type=float, default=30)
    ap.add_argument("--ack-p95-limit", type=float, default=200, help="a step with a higher ACK p95 (ms) is not sustained (ADR 0027: 200)")
    ap.add_argument("--soak-fraction", type=float, default=0.5)
    ap.add_argument("--soak-rate", type=float, default=0, help="soak at this rate instead of --soak-fraction of the sustained step")
    ap.add_argument("--mem-every", type=float, default=30)
    ap.add_argument("--drain-timeout", type=int, default=1800)
    ap.add_argument("--allow-fsync-off", action="store_true")
    ap.add_argument("--skip", default="", help="comma list of phases to skip: seed,sizing,steps,soak,backup")
    a = ap.parse_args()
    skip = set(filter(None, a.skip.split(",")))
    os.makedirs(a.out, exist_ok=True)
    mix = json.load(open(a.mix))
    host = Host(a)
    projects = [json.loads(line) for line in open(a.keys) if line.strip()]
    for p in projects:
        p["long_sessions"] = []
    traffic = Traffic(mix)
    run_id = a.run_id or f"{platform.node().split('.')[0]}-{datetime.datetime.now(datetime.timezone.utc).strftime('%Y%m%dT%H%M%SZ')}"
    res = {"run_id": run_id, "label": a.label, "ack_p95_limit_ms": a.ack_p95_limit, "url": a.url, "started_at": now_iso(), "projects": len(projects), "mix": a.mix,
           "client": {"host": platform.node(), "python": platform.python_version(), "os": platform.platform()}, "phases": {}}

    def save():
        res["finished_at"] = now_iso()
        with open(os.path.join(a.out, "results.json"), "w") as f:
            json.dump(res, f, indent=2)
        with open(os.path.join(a.out, "results.md"), "w") as f:
            f.write(markdown(res))

    # 1. preflight
    s, body, _ = http("GET", f"{a.url}{a.ready_path}", "")
    fsync = host.one("SHOW fsync")
    res["server"] = {"ready": s == 200, "ready_body": body[:200].decode(errors="replace"), "postgres": host.one("SHOW server_version"), "fsync": fsync,
                     "synchronous_commit": host.one("SHOW synchronous_commit"), "shared_buffers": host.one("SHOW shared_buffers"),
                     "full_page_writes": host.one("SHOW full_page_writes")}
    print(f"server ready={s == 200}, postgres {res['server']['postgres']}, fsync={fsync}", flush=True)
    if s != 200:
        sys.exit(f"the server at {a.url} is not ready ({s} {body[:200]!r})")
    if fsync != "on" and not a.allow_fsync_off:
        sys.exit("fsync is off on this database: the numbers would not mean anything for production (--allow-fsync-off to run anyway)")
    res["phases"]["start"] = {"sizes": host.sizes(), "memory": host.memory(), "disk": host.disk()}
    save()

    # 2. artifacts the traffic needs
    traffic.dsym_uuid = traffic.native["uuid"]
    # Every project's events name these sets, so every project gets them; a kind is ok when all its uploads were.
    # Set ids carry the start time: a second run against the same installation uploads new sets instead of colliding.
    tag = str(int(time.time()))
    per = {"dsym": [], "web": [], "hermes": []}
    for p in projects:
        per["dsym"].append(dsym_set(a.url, p["upload_key"], f"load-dsym-{tag}", traffic.dsym_uuid))
        per["web"].append(web_set(a.url, p["upload_key"], f"load-web-{tag}"))
        per["hermes"].append(hermes_set(a.url, p["upload_key"], f"load-hermes-{tag}"))
    arts = {k: {"ok": all(r["ok"] for r in v), "uploads": v} for k, v in per.items()}
    if arts["web"]["ok"]:
        traffic.web_sets.append(f"load-web-{tag}")
    if arts["hermes"]["ok"]:
        traffic.hermes_sets.append(f"load-hermes-{tag}")
    res["phases"]["artifacts"] = arts
    # Triage: automatic on new issues where the server has a provider configured.
    triage = {}
    for p in projects:
        s, body, _ = http("PUT", f"{a.url}/api/v1/projects/{p['project']}/settings/triage", p["admin_key"],
                          {"enabled": True, "monthly_budget_usd_cents": 1_000_000, "triggers": ["new_issue"], "max_rounds": 2})
        triage[p["project"]] = s if s == 200 else f"{s} {body[:120].decode(errors='replace')}"
    res["phases"]["triage_settings"] = triage
    print(f"artifacts: {[(k, v.get('ok')) for k, v in arts.items()]}; triage: {triage}", flush=True)

    # 3. seed: the tables already full
    if "seed" not in skip and a.seed_events > 0:
        t0 = time.time()
        b0 = host.sizes()
        # Long sessions first: timelines of realistic length for the session query.
        long_events = []
        for p in projects:
            for sid in traffic.long_sessions:
                p["long_sessions"].append(sid)
                long_events += [(p, traffic.long_session_event(sid, random.uniform(0, 3600))) for _ in range(mix["sessions"]["long_session_events"])]
        for i in range(0, len(long_events), mix["batch_size"]):
            chunk = long_events[i:i + mix["batch_size"]]
            http("POST", f"{a.url}/v1/events", chunk[0][0]["ingest_key"], {"schema_version": 1, "events": [e for _, e in chunk]})
        stop = threading.Event()
        rate = a.seed_rate or 1e9
        secs = a.seed_events / a.seed_rate if a.seed_rate else 10 ** 6
        stats, threads = run_ingest(a.url, projects, traffic, rate, secs, a.clients, mix["batch_size"], age_range_s=(0, 7 * 86_400 - 3600), stop=stop)
        while stats.accepted < a.seed_events and any(t.is_alive() for t in threads):
            time.sleep(0.5)
            if int(time.time() - t0) % 30 == 0:
                print(f"  seed: sent {stats.sent}, accepted {stats.accepted}, queue {host.queue()['event_jobs']}", flush=True)
        stop.set()
        for t in threads:
            t.join()
        ingest_secs = time.time() - t0
        drain = host.wait_drained(a.drain_timeout, "seed")
        b1 = host.sizes()
        res["phases"]["seed"] = {"sent": stats.sent, "accepted": stats.accepted, "rejected": stats.rejected, "status": stats.status, "ingest_secs": round(ingest_secs, 1),
                                 "accepted_per_sec": round(stats.accepted / ingest_secs, 1), "drain_after_ingest_secs": drain and round(drain, 1),
                                 "ack_p50_ms": pct(stats.ack, 0.5), "ack_p95_ms": pct(stats.ack, 0.95), "sizes_before": b0, "sizes_after": b1,
                                 "tables_after": host.tables()}
        print(f"seed: {stats.accepted} accepted in {ingest_secs:.0f} s, drained {drain} s later", flush=True)
        save()
    else:
        for p in projects:
            p["long_sessions"] = traffic.long_sessions[:]

    # 4. per kind sizing
    if "sizing" not in skip:
        sizing = {}
        cfg = mix["per_kind_sizing"]
        for kind in cfg["kinds"]:
            host.wait_drained(a.drain_timeout, f"sizing {kind}")
            b0 = host.sizes()
            n = cfg["events_per_kind"]
            sent, failures = 0, 0
            while sent < n:
                batch = [traffic.event(kind) for _ in range(min(mix["batch_size"], n - sent))]
                s, out, _ = http("POST", f"{a.url}/v1/events", random.choice(projects)["ingest_key"], {"schema_version": 1, "events": batch})
                if s != 200:
                    failures += 1
                    if failures > 50:
                        sys.exit(f"sizing {kind}: ingest keeps failing ({s} {out[:200]!r})")
                    time.sleep(1)
                    continue
                sent += len(batch)
            host.wait_drained(a.drain_timeout, f"sizing {kind}")
            b1 = host.sizes()
            stored = b1["events"] - b0["events"]
            sizing[kind] = {"events": stored, "database_bytes_per_event": round((b1["database_bytes"] - b0["database_bytes"]) / max(stored, 1), 1),
                            "index_bytes_per_event": round((b1["index_bytes"] - b0["index_bytes"]) / max(stored, 1), 1),
                            "wal_bytes_per_event": round((b1["wal_bytes"] - b0["wal_bytes"]) / max(stored, 1), 1)}
            print(f"sizing {kind}: {sizing[kind]}", flush=True)
        res["phases"]["sizing"] = sizing
        save()

    # 5. rate steps under the full mix
    sustained = None
    if "steps" not in skip:
        readers = Readers(a.url, projects[0], mix["queries"], host)
        uploader = Uploader(a.url, projects, traffic, mix["artifacts"])
        steps = []
        rate = a.start_rate
        while rate <= a.max_rate:
            host.wait_drained(a.drain_timeout, "before step")
            q0, s0 = host.queue(), host.sizes()
            t0 = time.time()
            readers.start()
            uploader.start()
            stats, threads = run_ingest(a.url, projects, traffic, rate, a.step_secs, a.clients, mix["batch_size"],
                                        new_issue_rate=mix["new_issues_per_minute"] / 60.0 / rate)
            mem = []
            while any(t.is_alive() for t in threads):
                time.sleep(min(a.mem_every, 10))
                mem.append(host.memory())
            secs = time.time() - t0
            q1, s1 = host.queue(), host.sizes()
            reads, read_errors = readers.finish()
            ups = uploader.finish()
            processed = stats.accepted - (q1["event_jobs"] - q0["event_jobs"])
            lanes = host.lane_metrics(t0)
            st = {"target_per_sec": rate, "secs": round(secs, 1), "accepted": stats.accepted, "accepted_per_sec": round(stats.accepted / secs, 1),
                  "processed_per_sec": round(processed / secs, 1), "queue_growth": q1["event_jobs"] - q0["event_jobs"],
                  "oldest_event_job_secs_at_end": round(q1["oldest_event_job_secs"], 1), "ack_p50_ms": pct(stats.ack, 0.5), "ack_p95_ms": pct(stats.ack, 0.95),
                  "ack_p99_ms": pct(stats.ack, 0.99), "status": stats.status, "rejected": stats.rejected, "request_bytes_per_event": round(stats.bytes / max(stats.sent, 1), 1),
                  "queries": reads, "query_errors": read_errors, "uploads": ups, "lanes": lanes, "memory_last": mem[-1] if mem else {},
                  "dead_added": q1["dead"] - q0["dead"], "database_growth_bytes": s1["database_bytes"] - s0["database_bytes"]}
            five = sum(v for k, v in stats.status.items() if isinstance(k, int) and k >= 500) + stats.status.get(0, 0)
            st["sustained"] = (stats.accepted > 0 and processed >= 0.95 * stats.accepted and st["queue_growth"] < 0.05 * stats.accepted
                               and q1["oldest_event_job_secs"] < 10 and (st["ack_p95_ms"] or 1e9) < a.ack_p95_limit and five == 0
                               and stats.accepted >= 0.9 * rate * secs)
            steps.append(st)
            print(f"step {rate:.0f}/s: accepted {st['accepted_per_sec']}/s processed {st['processed_per_sec']}/s ack p95 {st['ack_p95_ms']} ms "
                  f"queue +{st['queue_growth']} lag {st['oldest_event_job_secs_at_end']} s 429={stats.status.get(429, 0)} sustained={st['sustained']}", flush=True)
            res["phases"]["steps"] = steps
            save()
            if st["sustained"]:
                sustained = st
            else:
                break
            rate *= a.step_factor
        res["phases"]["steps"] = steps

    # 6. soak: memory over a long run
    if "soak" not in skip and a.soak_minutes > 0:
        rate = a.soak_rate or (sustained["accepted_per_sec"] if sustained else a.start_rate) * a.soak_fraction
        host.wait_drained(a.drain_timeout, "before soak")
        readers = Readers(a.url, projects[0], mix["queries"], host)
        uploader = Uploader(a.url, projects, traffic, mix["artifacts"])
        readers.start()
        uploader.start()
        t0 = time.time()
        stats, threads = run_ingest(a.url, projects, traffic, rate, a.soak_minutes * 60, a.clients, mix["batch_size"],
                                    new_issue_rate=mix["new_issues_per_minute"] / 60.0 / max(rate, 1))
        series = []
        while any(t.is_alive() for t in threads):
            m = host.memory()
            q = host.queue()
            series.append({"t": round(time.time() - t0, 1), "memory": m, "event_jobs": q["event_jobs"], "oldest_event_job_secs": round(q["oldest_event_job_secs"], 1)})
            time.sleep(a.mem_every)
        reads, read_errors = readers.finish()
        ups = uploader.finish()
        names = sorted({k for s_ in series for k in s_["memory"]})
        half = [s_ for s_ in series if s_["t"] >= series[-1]["t"] / 2] if series else []
        growth = {n: {"first_bytes": next((s_["memory"][n] for s_ in series if n in s_["memory"]), None),
                      "last_bytes": next((s_["memory"][n] for s_ in reversed(series) if n in s_["memory"]), None),
                      "max_bytes": max((s_["memory"].get(n) or 0) for s_ in series),
                      "slope_bytes_per_hour_second_half": slope([(s_["t"], s_["memory"][n]) for s_ in half if s_["memory"].get(n)])} for n in names}
        res["phases"]["soak"] = {"rate_per_sec": round(rate, 1), "minutes": a.soak_minutes, "accepted": stats.accepted, "ack_p95_ms": pct(stats.ack, 0.95),
                                 "status": stats.status, "queries": reads, "query_errors": read_errors, "uploads": ups, "memory": growth, "series": series,
                                 "max_oldest_event_job_secs": max((s_["oldest_event_job_secs"] for s_ in series), default=None)}
        print(f"soak {a.soak_minutes} min at {rate:.0f}/s: memory {json.dumps({n: g['slope_bytes_per_hour_second_half'] for n, g in growth.items()})}", flush=True)
        save()

    # 7. backup
    host.wait_drained(a.drain_timeout, "before backup")
    end = host.sizes()
    res["phases"]["end"] = {"sizes": end, "tables": host.tables(), "memory": host.memory(), "disk": host.disk(), "queue": host.queue()}
    if (a.backup_cmd or host.agent) and "backup" not in skip:
        t0 = time.time()
        if host.agent:
            size, err = (host.agent_json("POST", "/backup", timeout=7200) or {}).get("bytes"), "see the machine's journal"
        else:
            r = subprocess.run(a.backup_cmd, shell=True, capture_output=True, text=True, timeout=7200)
            lines = r.stdout.strip().splitlines()
            size, err = (int(lines[-1]) if r.returncode == 0 and lines and lines[-1].isdigit() else None), r.stderr[-300:]
        res["phases"]["backup"] = {"ok": size is not None, "bytes": size, "secs": round(time.time() - t0, 1), "error": err if size is None else ""}
        print(f"backup: {res['phases']['backup']}", flush=True)

    # 8. the profile `argus capacity --profile` reads
    start = res["phases"]["start"]["sizes"]
    sizing = res["phases"].get("sizing", {})
    stored = end["events"] - start["events"]
    profile = {"run_id": run_id, "label": a.label, "fsync": fsync, "postgres": res["server"]["postgres"],
               "sustained_events_per_sec": sustained["accepted_per_sec"] if sustained else None,
               "sustained_step": sustained and {k: sustained[k] for k in ("target_per_sec", "accepted_per_sec", "processed_per_sec", "ack_p95_ms", "ack_p99_ms")},
               "first_unsustained_step": next(({k: s_[k] for k in ("target_per_sec", "accepted_per_sec", "processed_per_sec", "ack_p95_ms", "queue_growth")}
                                               for s_ in res["phases"].get("steps", []) if not s_["sustained"]), None),
               "bytes_per_event": {"database_all_in": round(end["database_bytes"] / max(end["events"], 1), 1),
                                   "database_growth": round((end["database_bytes"] - start["database_bytes"]) / max(stored, 1), 1),
                                   "indexes_growth": round((end["index_bytes"] - start["index_bytes"]) / max(stored, 1), 1),
                                   "wal": round((end["wal_bytes"] - start["wal_bytes"]) / max(stored, 1), 1),
                                   "backup": (round(res["phases"]["backup"]["bytes"] / max(end["events"], 1), 1) if res["phases"].get("backup", {}).get("ok") else None),
                                   "by_kind": {k: v["database_bytes_per_event"] for k, v in sizing.items()}},
               "artifact_bytes": end["artifact_bytes"] - start["artifact_bytes"],
               "events_stored": stored}
    if profile["bytes_per_event"]["backup"] is None:
        del profile["bytes_per_event"]["backup"]
    res["capacity_profile"] = profile
    save()
    print(f"results: {os.path.join(a.out, 'results.json')}", flush=True)


def fmt(v):
    return "—" if v is None else (f"{v:,.1f}" if isinstance(v, float) else f"{v:,}" if isinstance(v, int) else str(v))


def markdown(r):
    out = [f"# Capacity load run {r['run_id']}", "", f"**{r['label']}**", "",
           f"Server {r['url']} · Postgres {r.get('server', {}).get('postgres')} · fsync **{r.get('server', {}).get('fsync')}** · "
           f"synchronous_commit {r.get('server', {}).get('synchronous_commit')} · {r['projects']} project(s) · client {r['client']['host']} · {r['started_at']} → {r.get('finished_at')}", ""]
    ph = r["phases"]
    if "seed" in ph:
        s = ph["seed"]
        out += ["## Seed (tables filled first)", "", "| Accepted | Ingest | Accepted/s | Drained after | ACK p50 / p95 | DB before → after | Events after |", "|---:|---:|---:|---:|---|---|---:|",
                f"| {fmt(s['accepted'])} | {fmt(s['ingest_secs'])} s | {fmt(s['accepted_per_sec'])} | {fmt(s['drain_after_ingest_secs'])} s | {fmt(s['ack_p50_ms'])} / {fmt(s['ack_p95_ms'])} ms | "
                f"{s['sizes_before']['database_bytes'] / 2**20:,.0f} → {s['sizes_after']['database_bytes'] / 2**20:,.0f} MiB | {fmt(s['sizes_after']['events'])} |", ""]
    if ph.get("sizing"):
        out += ["## Bytes per event by kind (one kind at a time, drained)", "", "| Kind | Events | Database | of which indexes | WAL |", "|---|---:|---:|---:|---:|"]
        out += [f"| {k} | {fmt(v['events'])} | {fmt(v['database_bytes_per_event'])} | {fmt(v['index_bytes_per_event'])} | {fmt(v['wal_bytes_per_event'])} |" for k, v in ph["sizing"].items()]
        out.append("")
    if ph.get("steps"):
        out += ["## Rate steps (full mix: reads, artifact uploads, crashes with symbolication, triage at the same time)", "",
                "| Target/s | Accepted/s | Processed/s | ACK p50 / p95 / p99 ms | 429 | 5xx | Queue growth | Lag at end s | Issue list p95 ms | Timeline p95 ms | Uploads ok | Sustained |",
                "|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|---:|---|"]
        for s in ph["steps"]:
            five = sum(v for k, v in s["status"].items() if str(k).isdigit() and int(k) >= 500)
            out.append(f"| {s['target_per_sec']:.0f} | {fmt(s['accepted_per_sec'])} | {fmt(s['processed_per_sec'])} | {fmt(s['ack_p50_ms'])} / {fmt(s['ack_p95_ms'])} / {fmt(s['ack_p99_ms'])} | "
                       f"{s['status'].get(429, s['status'].get('429', 0))} | {five} | {fmt(s['queue_growth'])} | {fmt(s['oldest_event_job_secs_at_end'])} | "
                       f"{fmt(s['queries'].get('issue_list', {}).get('p95_ms'))} | {fmt(s['queries'].get('session_timeline', {}).get('p95_ms'))} | "
                       f"{s['uploads']['ok']}/{s['uploads']['uploads']} | {'yes' if s['sustained'] else '**no**'} |")
        out.append("")
    if "soak" in ph:
        s = ph["soak"]
        out += [f"## Soak: {s['minutes']} min at {s['rate_per_sec']}/s", "", f"ACK p95 {fmt(s['ack_p95_ms'])} ms; worst lag {fmt(s['max_oldest_event_job_secs'])} s.", "",
                "| Process | First | Last | Max | Slope, second half |", "|---|---:|---:|---:|---:|"]
        for n, g in s["memory"].items():
            sl = g["slope_bytes_per_hour_second_half"]
            out.append(f"| {n} | {(g['first_bytes'] or 0) / 2**20:,.1f} MiB | {(g['last_bytes'] or 0) / 2**20:,.1f} MiB | {(g['max_bytes'] or 0) / 2**20:,.1f} MiB | "
                       f"{'—' if sl is None else f'{sl / 2**20:+,.2f} MiB/h'} |")
        out.append("")
    if "capacity_profile" in r:
        p = r["capacity_profile"]
        b = p["bytes_per_event"]
        out += ["## Capacity profile (input of `argus capacity --profile`)", "", "| Measure | Value |", "|---|---:|",
                f"| Sustained ingest (highest step that kept up) | {fmt(p['sustained_events_per_sec'])} events/s |",
                f"| Database, all-in per retained event | {fmt(b['database_all_in'])} bytes |",
                f"| Database growth per stored event (this run) | {fmt(b['database_growth'])} bytes |",
                f"| Index growth per stored event | {fmt(b['indexes_growth'])} bytes |",
                f"| WAL per stored event | {fmt(b['wal'])} bytes |",
                f"| Backup per retained event | {fmt(b.get('backup'))} bytes |",
                f"| Artifacts uploaded | {p['artifact_bytes'] / 2**20:,.1f} MiB |", ""]
    return "\n".join(out) + "\n"


if __name__ == "__main__":
    main()
