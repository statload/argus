#!/usr/bin/env python3
"""Seeds a running Argus server with realistic, invented data for the dashboard check (G15).

Three projects, made with `argus bootstrap` beforehand (keys in a JSONL file, one line per project):

* `shop`  — a small marketplace: a web app (web@3.0.0 → web@3.1.0) calling a Node API (api@2.4.0 → api@2.4.1) that
  uses PostgreSQL and Redis. Checkout and offer flows (completed, failed, abandoned), errors recorded in the request
  that caused them (proven causal links), errors that only follow one another (correlation), an error whose server
  side ended ok (inferred link), dependency failures, feature flags, commits with CODEOWNERS for both API releases,
  a fix attempt, errors pointing at a build whose artifacts were never uploaded, quota drops, a monitor, and an alert
  rule whose target cannot be reached (failed deliveries). The seed ends when the worker has evaluated the release
  monitoring check (docs/adr/0038) of the live releases.
* `bulk`  — volume only: `--bulk-issues` distinct issues and as many sessions, for the large-list states.
* `empty` — nothing at all.

All names, ids and texts are invented. Subject ids are opaque (`u-1042`); no e-mail, phone or person appears.
Standard library only. Usage:

    seed.py --url http://127.0.0.1:56701 --keys keys.jsonl [--bulk-issues 12000]
"""

import argparse
import datetime
import json
import os
import random
import sys
import time
import urllib.error
import urllib.request
import uuid

RNG = random.Random(15)


def iso(age_s):
    t = datetime.datetime.now(datetime.timezone.utc) - datetime.timedelta(seconds=age_s)
    return t.isoformat(timespec="milliseconds").replace("+00:00", "Z")


def uuid7(age_s=0.0):
    ms = int((time.time() - age_s) * 1000)
    rnd = int.from_bytes(os.urandom(10), "big")
    v = (ms << 80) | (0x7 << 76) | ((rnd >> 68) & 0xFFF) << 64 | (0b10 << 62) | (rnd & ((1 << 62) - 1))
    return str(uuid.UUID(int=v))


def hexid(n):
    return os.urandom(n).hex()


def http(method, url, key, body=None, csrf=None, cookie=None):
    data = None if body is None else json.dumps(body).encode()
    headers = {"content-type": "application/json"}
    if key:
        headers["authorization"] = f"Bearer {key}"
    req = urllib.request.Request(url, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            return r.status, json.loads(r.read() or b"null")
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            return e.code, json.loads(raw)
        except ValueError:
            return e.code, raw.decode(errors="replace")


class Sender:
    """Batches of ≤ 200 events; waits on 429 (the per-project token bucket) instead of losing events."""

    def __init__(self, url, key):
        self.url, self.key, self.buf, self.sent, self.rejected = url, key, [], 0, {}

    def add(self, e):
        self.buf.append(e)
        if len(self.buf) >= 200:
            self.flush()

    def flush(self):
        while self.buf:
            batch, self.buf = self.buf[:200], self.buf[200:]
            while True:
                s, out = http("POST", f"{self.url}/v1/events", self.key,
                              {"schema_version": 1, "batch_id": str(uuid.uuid4()), "sdk": {"name": "dashboard-seed", "version": "1"}, "events": batch})
                if s == 429:
                    time.sleep(1.0)
                    continue
                if s >= 300:
                    sys.exit(f"ingest failed: HTTP {s} {out}")
                for r in out.get("results", []):
                    if r.get("status") not in ("accepted", "duplicate"):
                        reason = r.get("reason", r.get("status"))
                        self.rejected[reason] = self.rejected.get(reason, 0) + 1
                self.sent += len(batch)
                break


# ------------------------------------------------------------------------------------------------
# shop

WEB_OLD, WEB_NEW = "web@3.0.0", "web@3.1.0"
API_OLD, API_NEW = "api@2.4.0", "api@2.4.1"
DAY = 86400
WEB_DEVICE = {"os": "macOS", "os_version": "15.1", "model": "Chrome 131"}
ORDERS_FRAMES = [
    {"function": "loadOrder", "file": "src/routes/orders.ts", "line": 42, "column": 17, "in_app": True},
    {"function": "Layer.handle", "file": "/srv/app/node_modules/express/lib/router/layer.js", "line": 95, "column": 5, "in_app": False},
]
OFFER_FRAMES = [
    {"function": "applyOfferLimit", "file": "src/offers/limit.ts", "line": 27, "column": 11, "in_app": True},
    {"function": "submitOffer", "file": "src/routes/offers.ts", "line": 63, "column": 9, "in_app": True},
    {"function": "Layer.handle", "file": "/srv/app/node_modules/express/lib/router/layer.js", "line": 95, "column": 5, "in_app": False},
]
WEB_MIN_FRAMES = [
    {"function": "s", "file": "https://shop.example.com/assets/app.4f2a.min.js", "line": 1, "column": 31602},
    {"function": "a", "file": "https://shop.example.com/assets/app.4f2a.min.js", "line": 1, "column": 8812},
]


def web_error(age, session, subject, release, typ, msg, frames, **extra):
    e = {"event_id": uuid7(age), "kind": "error", "occurred_at": iso(age), "session_id": session, "subject_id": subject,
         "platform": "web", "release": release, "environment": "production", "level": "error", "device": WEB_DEVICE,
         "exception": {"handled": False, "mechanism": "onunhandledrejection",
                       "values": [{"type": typ, "message": msg, "stack": {"format": "js", "frames": frames}}]}}
    e.update(extra)
    return e


def node_error(age, release, typ, msg, frames, trace, span, handled=False, **extra):
    e = {"event_id": uuid7(age), "kind": "error", "occurred_at": iso(age), "platform": "node", "release": release,
         "environment": "production", "level": "error", "trace_id": trace, "span_id": span,
         "exception": {"handled": handled, "mechanism": "express", "values": [{"type": typ, "message": msg, "stack": {"format": "js", "premapped": True, "frames": frames}}]}}
    e.update(extra)
    return e


def seed_shop(url, keys, sessions=160):
    snd = Sender(url, keys["ingest_key"])
    seq = [0]

    def nxt():
        seq[0] += 1
        return seq[0]

    flags_on = {"checkout_v2": "on", "new_search": True}
    flags_off = {"checkout_v2": "off", "new_search": True}

    for i in range(sessions):
        newer = i >= sessions * 0.45
        age0 = RNG.uniform(60, 2.5 * DAY) if newer else RNG.uniform(2.6 * DAY, 6 * DAY)
        web, api = (WEB_NEW, API_NEW) if newer else (WEB_OLD, API_OLD)
        sid = uuid7(age0)
        subject = f"u-{1000 + i % 120}" if i % 7 else None
        flags = flags_on if i % 3 else flags_off
        base = {"session_id": sid, "platform": "web", "release": web, "environment": "production", "device": WEB_DEVICE}
        if subject:
            base["subject_id"] = subject
        t = age0

        def ev(kind, name, dt, **extra):
            nonlocal t
            t -= dt
            e = {"event_id": uuid7(t), "kind": kind, "name": name, "occurred_at": iso(t), "sequence": nxt(), **base}
            e.update(extra)
            snd.add(e)
            return e

        ev("session", "session.start", 0, flags=flags)
        ev("navigation", "navigation", 1.2, attributes={"from": "/", "to": "/listings"})
        ev("navigation", "navigation", 4.0, attributes={"from": "/listings", "to": "/listings/:id"})

        # offer flow: on the new release, a third of the submissions hit the new offer limit
        op = uuid7(t)
        ev("domain", "offer.submit.started", 2.0, operation_id=op, attributes={"critical": True, "operation_event": "start", "category": "watches"})
        trace, span_req, span_srv = hexid(16), hexid(8), hexid(8)
        fails = newer and i % 3 == 0
        status = 500 if fails else 201
        ev("network", "http.client", 0.3, trace_id=trace, span_id=span_req, duration_ms=180 + RNG.randint(0, 400),
           attributes={"method": "POST", "host": "api.shop.example.com", "route": "/v1/offers", "status_code": status},
           **({"outcome": "error", "error_code": "500"} if fails else {"outcome": "ok"}))
        srv = {"event_id": uuid7(t), "kind": "span", "name": "POST /v1/offers", "occurred_at": iso(t - 0.02), "platform": "node", "release": api,
               "environment": "production", "trace_id": trace, "span_id": span_srv, "parent_span_id": span_req, "duration_ms": 150,
               "span": {"kind": "server", "status": "error" if fails else "ok"}, "attributes": {"http.method": "POST", "http.route": "/v1/offers", "http.status_code": status}}
        snd.add(srv)
        # a PostgreSQL insert inside the request; on failures a unique violation
        snd.add({"event_id": uuid7(t), "kind": "span", "name": "postgresql INSERT offers", "occurred_at": iso(t - 0.05), "platform": "node", "release": api,
                 "environment": "production", "trace_id": trace, "span_id": hexid(8), "parent_span_id": span_srv, "duration_ms": 12 if not fails else 31,
                 "span": {"kind": "client", "status": "error" if fails else "ok"}, **({"outcome": "error", "error_code": "23505"} if fails else {}),
                 "attributes": {"db.system": "postgresql", "db.operation": "INSERT", "db.statement_shape": "INSERT INTO offers (listing_id, amount, buyer) VALUES (?)",
                                "db.statement_fingerprint": "dp1" + "abcdefghijklmnop" * 2, "db.tables": ["offers"], "db.rows": 0 if fails else 1,
                                **({"db.constraint": "offers_listing_buyer_key"} if fails else {})}})
        if fails:
            # the server error, recorded in the server span (proven cause of the browser error)
            snd.add(node_error(t - 0.06, api, "OfferLimitError", "offer amount exceeds the limit for this listing", OFFER_FRAMES, trace, span_srv))
            snd.add(web_error(t - 0.4, sid, subject, web, "ApiError", "Request failed with status 500 (POST /v1/offers)", WEB_MIN_FRAMES,
                              trace_id=trace, span_id=span_req, operation_id=op, sequence=nxt(), artifact_set_id="web-3.1.0-build-77", flags=flags))
            ev("domain", "offer.submit.failed", 0.5, operation_id=op, outcome="error", error_code="OFFER_LIMIT", duration_ms=900,
               attributes={"critical": True, "operation_event": "result"})
        else:
            ev("domain", "offer.submit.completed", 0.5, operation_id=op, outcome="ok", duration_ms=700 + RNG.randint(0, 900),
               attributes={"critical": True, "operation_event": "result"})

        # checkout flow with steps; some runs are abandoned at the payment step
        if i % 2 == 0:
            op2 = uuid7(t)
            ev("domain", "checkout.started", 3.0, operation_id=op2, attributes={"critical": True, "operation_event": "start"})
            ev("domain", "checkout.address_entered", 9.0, operation_id=op2)
            if i % 8 == 0:
                ev("domain", "checkout.payment_opened", 6.0, operation_id=op2)  # no result: abandoned after the timeout
            elif i % 10 == 2:
                ev("domain", "checkout.payment_opened", 6.0, operation_id=op2)
                ev("domain", "checkout.failed", 4.0, operation_id=op2, outcome="error", error_code="CARD_DECLINED", duration_ms=19000,
                   attributes={"critical": True, "operation_event": "result"})
            else:
                ev("domain", "checkout.payment_opened", 6.0, operation_id=op2)
                ev("domain", "checkout.completed", 5.0, operation_id=op2, outcome="ok", duration_ms=20000 + RNG.randint(0, 9000),
                   attributes={"critical": True, "operation_event": "result"})

        # a browser-only error that just follows a slow search (correlation only), on both releases
        if i % 5 == 1:
            ev("network", "http.client", 1.0, trace_id=hexid(16), span_id=hexid(8), duration_ms=4200, outcome="timeout",
               attributes={"method": "GET", "host": "search.partner.example.net", "route": "/v2/search", "status_code": 0, "trace_propagated": False})
            snd.add(web_error(t - 0.2, sid, subject, web, "TypeError", "Cannot read properties of undefined (reading 'items')",
                              [{"function": "renderResults", "file": "https://shop.example.com/assets/app.4f2a.min.js", "line": 1, "column": 20311}],
                              sequence=nxt(), artifact_set_id="web-3.1.0-build-77" if newer else "web-3.0.0-build-61", flags=flags))

        # an order page error whose server side ended ok with a handled error (inferred link)
        if i % 9 == 4:
            tr, sp_req, sp_srv = hexid(16), hexid(8), hexid(8)
            ev("network", "http.client", 2.0, trace_id=tr, span_id=sp_req, duration_ms=95, outcome="ok",
               attributes={"method": "GET", "host": "api.shop.example.com", "route": "/v1/orders/:id", "status_code": 200})
            snd.add({"event_id": uuid7(t), "kind": "span", "name": "GET /v1/orders/:id", "occurred_at": iso(t - 0.01), "platform": "node", "release": api,
                     "environment": "production", "trace_id": tr, "span_id": sp_srv, "parent_span_id": sp_req, "duration_ms": 60,
                     "span": {"kind": "server", "status": "ok"}, "attributes": {"http.method": "GET", "http.route": "/v1/orders/:id", "http.status_code": 200}})
            snd.add({"event_id": uuid7(t), "kind": "span", "name": "redis GET", "occurred_at": iso(t - 0.015), "platform": "node", "release": api,
                     "environment": "production", "trace_id": tr, "span_id": hexid(8), "parent_span_id": sp_srv, "duration_ms": 1500,
                     "span": {"kind": "client", "status": "error"}, "outcome": "timeout", "error_code": "ETIMEDOUT",
                     "attributes": {"db.system": "redis", "db.operation": "GET", "db.key_pattern": "order:*", "db.statement_shape": "GET order:*",
                                    "db.statement_fingerprint": "dp1" + "ponmlkjihgfedcba" * 2, "error.type": "timeout", "slow_threshold_ms": 500}})
            snd.add(node_error(t - 0.03, api, "CacheTimeoutError", "order cache read timed out; served from database", ORDERS_FRAMES, tr, sp_srv, handled=True, level="warning"))
            # the page then fails on the (stale) answer of that request: linked by ids, but the server span ended ok (inferred)
            snd.add(web_error(t - 0.3, sid, subject, web, "RangeError", "Invalid time value (order.updatedAt)",
                              [{"function": "formatOrderDate", "file": "https://shop.example.com/assets/app.4f2a.min.js", "line": 1, "column": 44120}],
                              trace_id=tr, span_id=sp_req, sequence=nxt(), artifact_set_id="web-3.1.0-build-77" if newer else "web-3.0.0-build-61", flags=flags))

        ev("session", "session.end", 20.0)

    # backend errors without a browser: a nightly job
    for k in range(14):
        age = RNG.uniform(60, 5 * DAY)
        snd.add(node_error(age, API_NEW if age < 2.5 * DAY else API_OLD, "ConnectionTerminatedError", "Connection terminated due to connection timeout",
                           [{"function": "syncPayouts", "file": "/srv/app/src/jobs/payouts.ts", "line": 88, "column": 3, "in_app": True}], hexid(16), hexid(8)))

    # monitor: a nightly job that checked in a few times, then failed
    for k, status in enumerate(["ok", "ok", "ok", "error"]):
        snd.add({"event_id": uuid7(), "kind": "health", "name": "argus.monitor.checkin", "occurred_at": iso((4 - k) * 3600), "environment": "production",
                 "duration_ms": 52000, "attributes": {"monitor": "payout-sync", "status": status, "schedule": {"every_seconds": 3600, "grace_seconds": 120}}})
    snd.flush()
    return snd


def commits_upload(url, upload_key):
    """api@2.4.0 → api@2.4.1: the commit that rewrote the offer limit is a line-overlap suspect."""
    base_sha, mid_sha, head_sha, old_sha = "a" * 40, "b1" * 20, "c2" * 20, "9" * 40
    owners = {"source": ".github/CODEOWNERS", "truncated": False, "skipped_lines": 0,
              "rules": [{"pattern": "*", "owners": ["@shop/platform"], "line": 1},
                        {"pattern": "/services/api/src/offers/", "owners": ["@shop/payments"], "line": 4}]}
    first = {"schema_version": 1, "head_sha": base_sha, "base_sha": old_sha, "range": {"complete": True, "reason": None}, "platform": "node",
             "environment": "production", "path_prefix": "services/api", "identity": "name", "owners": owners,
             "commits": [{"sha": base_sha, "parents": [old_sha], "author": {"name": "Developer A"}, "committed_at": iso(7 * DAY), "subject": "Release 2.4.0",
                          "files": [{"path": "services/api/src/routes/orders.ts", "change": "modified", "hunks": [[10, 2, 10, 2]]}]}]}
    second = {"schema_version": 1, "head_sha": head_sha, "base_sha": base_sha, "range": {"complete": True, "reason": None}, "platform": "node",
              "environment": "production", "path_prefix": "services/api", "identity": "name", "owners": owners,
              "commits": [{"sha": head_sha, "parents": [mid_sha], "author": {"name": "Developer B"}, "committed_at": iso(2.8 * DAY),
                           "subject": "Lower the offer limit for new listings",
                           "files": [{"path": "services/api/src/offers/limit.ts", "change": "modified", "hunks": [[25, 4, 25, 3]]}]},
                          {"sha": mid_sha, "parents": [base_sha], "author": {"name": "Developer C"}, "committed_at": iso(3 * DAY),
                           "subject": "Copy changes on the listing page",
                           "files": [{"path": "services/api/src/routes/listings.ts", "change": "modified", "hunks": [[5, 1, 5, 1]]}]}]}
    for rel, body in ((API_OLD, first), (API_NEW, second)):
        s, out = http("POST", f"{url}/v1/releases/{rel}/commits", upload_key, body)
        if s not in (200, 201):
            sys.exit(f"commit upload {rel}: HTTP {s} {out}")


def quota_settings(url, admin_key, project):
    """Set after the seed: navigation sampled at 50 %, a low limit on network events (drops in the check)."""
    s, out = http("PUT", f"{url}/api/v1/projects/{project}/settings/ingest", admin_key,
                  {"max_events_per_minute": 20000, "max_per_kind_per_minute": {"network": 40}, "sample_rates": {"navigation": 0.5}})
    if s != 200:
        sys.exit(f"settings: HTTP {s} {out}")


def setup_project(url, admin_key, project):
    api = f"{url}/api/v1/projects/{project}"
    rules = [
        {"name": "New issues to the team hook", "trigger": "new_issue", "channel": "webhook", "webhook_url": "https://hooks.invalid-target.example/argus", "min_level": "error"},
        {"name": "Regressions", "trigger": "regression", "channel": "webhook", "webhook_url": "https://hooks.invalid-target.example/regressions", "min_level": "warning"},
    ]
    for r in rules:
        s, out = http("POST", f"{api}/alert-rules", admin_key, r)
        if s not in (200, 201):
            sys.exit(f"alert rule: HTTP {s} {out}")


def find_issue(url, read_key, project, text):
    s, out = http("GET", f"{url}/api/v1/projects/{project}/issues?q={urllib.request.quote(text)}&limit=5", read_key)
    rows = out.get("data", []) if s == 200 else []
    return rows[0] if rows else None


def fix_attempt(url, admin_key, read_key, project):
    issue = None
    for _ in range(60):
        issue = find_issue(url, read_key, project, "ConnectionTerminatedError")
        if issue:
            break
        time.sleep(1)
    if not issue:
        print("no payout issue yet; fix attempt skipped", file=sys.stderr)
        return
    base = f"{url}/api/v1/projects/{project}/issues/{issue['id']}/fix-attempts"
    s, out = http("POST", base, admin_key, {"pr_url": "https://git.example.com/shop/api/pull/412", "commit_sha": "d3" * 20, "branch": "fix/payout-timeout",
                                             "agent": "manual", "summary": "Raise the pool connection timeout of the payout job and retry once."})
    if s not in (200, 201):
        print(f"fix attempt: HTTP {s} {out}", file=sys.stderr)
        return
    att = out["data"].get("attempt", out["data"])
    http("PATCH", f"{base}/{att['id']}", admin_key, {"state": "merged", "release": API_NEW})


def burst_network(url, ingest_key):
    """Over the network limit within one minute: quota drops show on the settings screen."""
    snd = Sender(url, ingest_key)
    for _ in range(120):
        snd.add({"event_id": uuid7(), "kind": "network", "name": "http.client", "occurred_at": iso(1), "platform": "web", "release": WEB_NEW,
                 "environment": "production", "trace_id": hexid(16), "span_id": hexid(8), "duration_ms": 40,
                 "attributes": {"method": "GET", "host": "api.shop.example.com", "route": "/v1/listings", "status_code": 200}})
    snd.flush()
    return snd


def wait_monitoring(url, read_key, project, timeout_s=300):
    """Waits until the worker has evaluated the release monitoring check (docs/adr/0038) of the live releases.

    The check is periodic, so the seed waits on its answer (polling, not a fixed sleep). Returns the rows as
    "release platform state" strings, or None when the server has no such route (an older binary)."""
    deadline = time.time() + timeout_s
    while True:
        s, out = http("GET", f"{url}/api/v1/projects/{project}/monitoring", read_key)
        if s == 404:
            print("monitoring check: the server has no GET …/monitoring route", file=sys.stderr)
            return None
        if s == 200:
            data = out.get("data") or {}
            groups = data.get("releases")
            rows = [dict(a, release=a.get("release", r.get("release"))) for r in groups for a in r.get("apps", [])] if isinstance(groups, list) else data.get("apps", [])
            if rows:
                return [f"{a.get('release')} {a.get('platform')} {a.get('state')}" for a in rows]
        if time.time() > deadline:
            print(f"monitoring check: no evaluated release after {timeout_s} s (HTTP {s})", file=sys.stderr)
            return []
        time.sleep(2)


# ------------------------------------------------------------------------------------------------
# bulk


def seed_bulk(url, keys, n):
    # Volume, not an attack: the flood caps (docs/adr/0034, 200 new issues an hour by default) would hold all but the
    # first 200 of these distinct fingerprints, so the bulk project raises them for the seed.
    s, out = http("PUT", f"{url}/api/v1/projects/bulk/settings/ingest", keys["admin_key"],
                  {"flood": {"new_issues_per_hour": n + 1000, "subject_new_issues_per_hour": n + 1000}})
    if s != 200:
        sys.exit(f"bulk flood caps: HTTP {s} {out}")
    snd = Sender(url, keys["ingest_key"])
    for k in range(n):
        age = RNG.uniform(60, 6 * DAY)
        snd.add({"event_id": uuid7(age), "kind": "error", "occurred_at": iso(age), "session_id": uuid7(age), "platform": "node",
                 "release": f"worker@1.{k % 40}.0", "environment": "production", "level": "error",
                 "fingerprint": ["bulk", f"job-{k}"],
                 "exception": {"handled": True, "mechanism": "explicit", "values": [{"type": "JobFailedError", "message": f"import job {k} failed at row {k % 997}",
                               "stack": {"format": "js", "premapped": True, "frames": [{"function": "runImport", "file": "/srv/worker/src/import.ts", "line": 10 + k % 50, "column": 3, "in_app": True}]}}]}})
    snd.flush()
    return snd


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--keys", required=True, help="JSONL from `argus bootstrap --json`, projects shop, bulk, empty")
    ap.add_argument("--bulk-issues", type=int, default=12000)
    ap.add_argument("--skip-bulk", action="store_true")
    a = ap.parse_args()
    keys = {}
    with open(a.keys) as f:
        for line in f:
            if line.strip():
                k = json.loads(line)
                keys[k["project"]] = k
    shop = keys["shop"]
    setup_project(a.url, shop["admin_key"], "shop")
    commits_upload(a.url, shop["upload_key"])
    s = seed_shop(a.url, shop)
    print(f"shop: {s.sent} events sent, not accepted: {s.rejected}")
    quota_settings(a.url, shop["admin_key"], "shop")
    b = burst_network(a.url, shop["ingest_key"])
    print(f"shop burst: {b.sent} sent, not accepted: {b.rejected}")
    fix_attempt(a.url, shop["admin_key"], shop["read_key"], "shop")
    mon = wait_monitoring(a.url, shop["read_key"], "shop")
    print(f"shop monitoring check: {mon}")
    if not a.skip_bulk:
        bk = seed_bulk(a.url, keys["bulk"], a.bulk_issues)
        print(f"bulk: {bk.sent} sent, not accepted: {bk.rejected}")


if __name__ == "__main__":
    main()
