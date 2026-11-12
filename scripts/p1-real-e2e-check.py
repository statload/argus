#!/usr/bin/env python3
"""Asserts what Argus recorded after scripts/p1-real-e2e.sh drove the real Next/tRPC/BullMQ app.

For every capture path (RFC §9 "P1 bitiş koşulu"): the right mechanism, exactly the expected
number of occurrences, the right TypeScript file + line + function from the deployed build's
own source maps, and the right context. Expected lines are located by searching the fixture's
sources, so editing the fixture does not silently invalidate the check.
"""
import json, os, sys, urllib.request, pathlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
APP = ROOT / "examples" / "next-trpc"
BASE, KEY, PROJECT = os.environ["ARGUS_URL"], os.environ["ARGUS_API_KEY"], os.environ["ARGUS_PROJECT"]


def get(path):
    req = urllib.request.Request(f"{BASE}/api/v1/projects/{PROJECT}{path}", headers={"authorization": f"Bearer {KEY}"})
    return json.load(urllib.request.urlopen(req))


def line_of(rel, needle):
    for n, line in enumerate((APP / rel).read_text().splitlines(), 1):
        if needle in line:
            return n
    raise SystemExit(f"fixture changed: {needle!r} not found in {rel}")


# title fragment → expectation
EXPECT = [
    dict(name="browser uncaught", title="cannot render offer form", platform="web", mechanism="onerror", count=1,
         file="app/client-lib.ts", line=line_of("app/client-lib.ts", "cannot render offer form"), function="explodeInBrowser"),
    dict(name="browser unhandled rejection", title="background sync failed", platform="web", mechanism="unhandledrejection", count=1,
         file="app/client-lib.ts", line=line_of("app/client-lib.ts", "background sync failed"), function="rejectInBrowser"),
    dict(name="React render (error.tsx boundary)", title="render exploded", platform="web", mechanism="error_boundary", count=1,
         file="app/page.tsx", line=line_of("app/page.tsx", "render exploded"), function="RenderBomb"),
    dict(name="Next server component render", title="could not be loaded from the database", platform="node", mechanism="next_request", count=2,
         file="server/listing.ts", line=line_of("server/listing.ts", "could not be loaded"), function="loadListing",
         attrs={"route": "/rsc-boom", "route_type": "render"}, digest=True),
    dict(name="Next route handler", title="fee amount must not be negative", platform="node", mechanism="next_request", count=1,
         file="server/fees.ts", line=line_of("server/fees.ts", "must not be negative"), function="chargeFee", attrs={"route": "/api/boom", "route_type": "route"}),
    dict(name="Next server action", title="server action could not publish", platform="node", mechanism="next_request", count=1,
         file="app/action/actions.ts", line=line_of("app/action/actions.ts", "could not publish"), function="failingAction", attrs={"route_type": "action"}),
    dict(name="tRPC mutation (unexpected)", title="offer ledger rejected write", platform="node", mechanism="trpc", count=1, level="error",
         file="server/offer.ts", line=line_of("server/offer.ts", "ledger rejected"), function="persistOffer",
         attrs={"procedure_path": "offer.submit", "procedure_type": "mutation", "expected": False}, trace=True),
    dict(name="tRPC query in HTTP batch (unexpected)", title="toFixed", platform="node", mechanism="trpc", count=1, level="error",
         file="server/offer.ts", line=line_of("server/offer.ts", "toFixed(2)"), function="quoteOffer",
         attrs={"procedure_path": "offer.quote", "procedure_type": "query"}, trace=True, batch=True),
    dict(name="tRPC expected 4xx (policy: warning)", title="not your listing", platform="node", mechanism="trpc", count=1, level="warning", handled=True,
         attrs={"procedure_path": "offer.forbidden", "expected": True}),
    dict(name="BullMQ job attempts", title="smtp relay refused receipt", platform="node", mechanism="bullmq", count=2,
         file="worker/mail.ts", line=line_of("worker/mail.ts", "smtp relay refused"), function="sendReceipt"),
    dict(name="Node uncaught exception (fatal)", title="ledger reconciliation invariant", platform="node", mechanism="node_uncaught", count=1, level="fatal",
         file="worker/fatal.ts", line=line_of("worker/fatal.ts", "invariant violated"), function="reconcileLedger"),
]

issues = get("/issues?limit=50")["data"]
failures, rows, matched = [], [], set()


def check(cond, label, detail=""):
    if not cond:
        failures.append(f"{label}: {detail}")
    return cond


for exp in EXPECT:
    hits = [i for i in issues if exp["title"] in i["title"]]
    if not check(len(hits) == 1, exp["name"], f"expected exactly one issue containing {exp['title']!r}, found {[i['title'] for i in hits]}"):
        rows.append((exp["name"], "MISSING" if not hits else "SPLIT", "", ""))
        continue
    issue = hits[0]
    matched.add(issue["id"])
    detail = get(f"/issues/{issue['id']}")["data"]
    event = get(f"/events/{detail['sample_event_ids'][0]}")["data"]
    raw, derived = event["raw"], event.get("derived") or {}
    exc = raw.get("exception", {})
    frames = [f for e in derived.get("exceptions", []) for f in e.get("frames", [])]
    n = exp["name"]
    check(issue["occurrence_count"] == exp["count"], n, f"occurrences {issue['occurrence_count']} != {exp['count']}")
    check(issue["platform"] == exp["platform"], n, f"platform {issue['platform']}")
    check(exc.get("mechanism") == exp["mechanism"], n, f"mechanism {exc.get('mechanism')} != {exp['mechanism']}")
    if "level" in exp:
        check(issue["level"] == exp["level"], n, f"level {issue['level']} != {exp['level']}")
    if "handled" in exp:
        check(exc.get("handled") is exp["handled"], n, f"handled {exc.get('handled')}")
    where = ""
    if "file" in exp:
        check(event["symbolication_status"] == "symbolicated", n, f"status {event['symbolication_status']} ({derived.get('detail')})")
        check(not issue["provisional"], n, "issue is provisional")
        target = [f for f in frames if f.get("file") == exp["file"] and f.get("line") == exp["line"]]
        top_in_app = next((f for f in frames if f.get("in_app")), None)
        where = f"{(top_in_app or {}).get('file')}:{(top_in_app or {}).get('line')} {(top_in_app or {}).get('function')}"
        if check(bool(target), n, f"no frame at {exp['file']}:{exp['line']}; top in-app frame is {where}"):
            check(target[0].get("function") == exp["function"], n, f"function {target[0].get('function')!r} != {exp['function']!r}")
            check(target[0].get("status") == "symbolicated" and target[0].get("artifact"), n, "frame lacks artifact evidence")
            check(top_in_app is target[0], n, f"the failing line is not the top in-app frame (top is {where})")
    for k, v in exp.get("attrs", {}).items():
        check((raw.get("attributes") or {}).get(k) == v, n, f"attribute {k}={(raw.get('attributes') or {}).get(k)!r} != {v!r}")
    if exp.get("digest"):
        check(bool((raw.get("attributes") or {}).get("digest")), n, "no digest recorded")
    if exp.get("trace"):
        if check(bool(raw.get("trace_id")), n, "no trace_id"):
            tr = get(f"/traces/{raw['trace_id']}")
            platforms = set(tr["coverage"]["platforms"])
            check({"web", "node"} <= platforms, n, f"trace does not join browser and server: platforms={sorted(platforms)}, warnings={tr['warnings'][:2]}")
            if exp.get("batch"):
                # One HTTP request carried several procedures: one request span, one span per procedure.
                def walk(spans):
                    for s in spans:
                        yield s
                        yield from walk(s.get("children", []))
                names = [s.get("name") for s in walk(tr["data"]["spans"])]
                check(sum(1 for x in names if x and x.startswith("trpc.")) >= 2 or len(names) >= 3, n, f"batch trace has no per-procedure spans: {names}")
    rows.append((n, f"x{issue['occurrence_count']}", exc.get("mechanism"), where))

payloads = json.dumps([get(f"/events/{e}")["data"]["raw"] for i in issues for e in get(f"/issues/{i['id']}")["data"]["sample_event_ids"]])
for secret in ["secretNote", "job data must never be captured", '"amount"', "5000"]:
    check(secret not in payloads, "data minimisation", f"{secret!r} found in stored payloads (inputs / job data must not be captured)")

extra = [i for i in issues if i["id"] not in matched]
check(not extra, "single occurrence policy", f"unexpected extra issues (duplicates of a failure seen through a second path?): {[(i['platform'], i['title']) for i in extra]}")
check(os.environ.get("FATAL_EXIT") == "1", "Node fatal semantics", f"uncaught exception exit code was {os.environ.get('FATAL_EXIT')}, Node's own is 1")

w = max(len(r[0]) for r in rows)
for r in rows:
    print(f"  {r[0]:<{w}}  {r[1]:<8} {r[2] or '':<19} {r[3]}")
print(f"\n{len(issues)} issues recorded, {len(EXPECT)} capture paths checked")
if failures:
    print(f"\nFAILED ({len(failures)}):")
    for f in failures:
        print("  -", f)
    sys.exit(1)
print("OK: every capture path produced the expected single issue with the right source line and context")
