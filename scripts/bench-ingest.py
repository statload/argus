#!/usr/bin/env python3
"""Rough local load check for the RFC's starting targets (accept p95 < 200 ms, timeline p95 < 500 ms,
processing lag < 10 s). Standard library only.

This is a smoke-level measurement on one machine with client and server sharing CPUs. It is not a
capacity benchmark and proves nothing about production hardware.

  scripts/bench-ingest.py --url http://127.0.0.1:8790 --ingest-key … --read-key … --project demo
"""
import argparse, json, statistics, threading, time, urllib.request, uuid, datetime


def now():
    return datetime.datetime.now(datetime.timezone.utc).isoformat().replace("+00:00", "Z")


def request(method, url, key, body=None):
    req = urllib.request.Request(url, data=body, method=method, headers={"authorization": f"Bearer {key}", "content-type": "application/json"})
    t = time.perf_counter()
    try:
        with urllib.request.urlopen(req, timeout=30) as r:
            data = r.read()
            status = r.status
    except urllib.error.HTTPError as e:
        data, status = e.read(), e.code
    return status, data, (time.perf_counter() - t) * 1000


def pct(values, p):
    values = sorted(values)
    return values[min(len(values) - 1, int(len(values) * p))]


def batch(session, error_ratio, size, seq, release="bench@1"):
    events = []
    for i in range(size):
        e = {"event_id": str(uuid.uuid4()), "occurred_at": now(), "sequence": seq + i, "session_id": session}
        if (seq + i) % 100 < error_ratio * 100:
            e.update(kind="error", error_code=f"E{(seq + i) % 7}", exception={"values": [{"type": "BenchError", "message": f"bench failure {(seq + i) % 7}"}]})
        elif i % 3 == 0:
            e.update(kind="network", name="http.client", duration_ms=120, attributes={"method": "GET", "host": "api.example.com", "route": "/v1/listings/:id", "status_code": 200})
        else:
            e.update(kind="domain", name="listing.view", attributes={"category": "watches", "position": i})
        events.append(e)
    return json.dumps({"schema_version": 1, "defaults": {"platform": "ios", "release": release}, "events": events}).encode()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", default="http://127.0.0.1:8790")
    ap.add_argument("--ingest-key", required=True)
    ap.add_argument("--read-key", required=True)
    ap.add_argument("--project", required=True)
    ap.add_argument("--concurrency", type=int, default=8)
    ap.add_argument("--batches", type=int, default=40, help="batches per client")
    ap.add_argument("--batch-size", type=int, default=50)
    ap.add_argument("--error-ratio", type=float, default=0.01)
    ap.add_argument("--releases", type=int, default=1,
                    help="spread the clients over this many releases; 1 (default) makes every batch touch the same release scope, the worst case for ingest")
    a = ap.parse_args()

    latencies, statuses, lock = [], {}, threading.Lock()
    sessions = [str(uuid.uuid4()) for _ in range(a.concurrency)]

    def client(idx):
        for b in range(a.batches):
            status, _, ms = request("POST", f"{a.url}/v1/events", a.ingest_key, batch(sessions[idx], a.error_ratio, a.batch_size, b * a.batch_size, f"bench@{idx % a.releases + 1}"))
            with lock:
                latencies.append(ms)
                statuses[status] = statuses.get(status, 0) + 1

    t0 = time.perf_counter()
    threads = [threading.Thread(target=client, args=(i,)) for i in range(a.concurrency)]
    [t.start() for t in threads]
    [t.join() for t in threads]
    ingest_secs = time.perf_counter() - t0
    total = sum(statuses.values()) * a.batch_size
    # Only accepted batches were stored and processed: throttled (429) ones must not inflate the rates.
    accepted = statuses.get(200, 0) * a.batch_size

    # Processing lag: time until nothing is running or due after the last ACK.
    drained_at = None
    while time.perf_counter() - t0 < ingest_secs + 600:
        try:
            with urllib.request.urlopen(f"{a.url}/metrics") as r:
                text = r.read().decode()
            metric = {l.rsplit(" ", 1)[0]: float(l.rsplit(" ", 1)[1]) for l in text.splitlines() if l.startswith("argus_jobs")}
            # Work that is due, not everything in the table: jobs scheduled for later (the delayed
            # release evaluation, the monitor evaluator) stay queued for up to 30 s by design and
            # would otherwise be reported as processing lag.
            queued = metric.get('argus_jobs{state="running"}', 0) + (1 if metric.get("argus_jobs_oldest_queued_age_seconds", 0) > 0 else 0)
        except urllib.error.HTTPError:
            # A deployed server does not expose /metrics publicly: read the queue through the API.
            # (That count includes jobs scheduled for later, so it can overstate the lag.)
            _, data, _ = request("GET", f"{a.url}/api/v1/projects/{a.project}/health/sdk", a.read_key)
            server = json.loads(data)["data"]["server"]
            queued = server["jobs_queued"] + server["jobs_running"]
        if queued == 0:
            drained_at = time.perf_counter()
            break
        time.sleep(0.25)

    timeline = []
    for _ in range(5):
        for s in sessions:
            status, data, ms = request("GET", f"{a.url}/api/v1/projects/{a.project}/sessions/{s}/timeline", a.read_key)
            if status == 200:
                timeline.append(ms)
    issues = [request("GET", f"{a.url}/api/v1/projects/{a.project}/issues", a.read_key)[2] for _ in range(20)]

    print(json.dumps({
        "requests_by_status": statuses,
        "events_sent": total,
        "events_accepted": accepted,
        "ingest_wall_seconds": round(ingest_secs, 2),
        "ingest_events_per_second": round(accepted / ingest_secs),
        "accept_ms": {"p50": round(statistics.median(latencies), 1), "p95": round(pct(latencies, 0.95), 1), "max": round(max(latencies), 1)},
        "queue_drained_seconds_after_last_ack": None if drained_at is None else round(max(0.0, drained_at - t0 - ingest_secs), 2),
        "processing_events_per_second": None if drained_at is None else round(accepted / (drained_at - t0)),
        "timeline_ms_200_events": {"p50": round(statistics.median(timeline), 1), "p95": round(pct(timeline, 0.95), 1)} if timeline else None,
        "issue_list_ms": {"p50": round(statistics.median(issues), 1), "p95": round(pct(issues, 0.95), 1)},
    }, indent=2))


if __name__ == "__main__":
    main()
