#!/usr/bin/env python3
"""Asserts what Argus recorded after scripts/p1-real-e2e.sh drove the real Next/tRPC/BullMQ app.

For every capture path (RFC §9 "P1 bitiş koşulu"): the right mechanism, exactly the expected
number of occurrences, the right TypeScript file + line + function from the deployed build's
own source maps, and the right context. Expected lines are located by searching the fixture's
sources, so editing the fixture does not silently invalidate the check.

Then the Web Vitals that scripts/p1-drive-vitals.mjs produced in real Chrome: one report per page
view with plausible values (compared with Chrome's own entries where the driver recorded them),
delivered while the page was going away, and the per-route p75 read endpoint.
"""
import datetime, json, os, sys, urllib.request, pathlib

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

# ------------------------------------------------------------------ Web Vitals (real Chrome)
# scripts/p1-drive-vitals.mjs ran each scenario in its own Chrome process + profile and killed it,
# so a stored report was delivered while its page was going away (no later page load replays it).
RATINGS = {"good", "needs-improvement", "poor"}
MS_MAX = 60_000
vrows = []


def ts(s):
    return datetime.datetime.fromisoformat(s.replace("Z", "+00:00"))


def vitals_of(label, scenario):
    sid = (scenario or {}).get("session_id")
    if not check(bool(sid), label, "the page had no Argus session (SDK not initialised in the browser?)"):
        return None, []
    try:
        data = get(f"/sessions/{sid}/timeline")["data"]
    except Exception as e:  # noqa: BLE001 - any failure here is a failed check, not a crash
        check(False, label, f"no session timeline for {sid}: {e}")
        return None, []
    return data.get("session") or {}, [e for e in data["events"] if e["kind"] == "navigation" and e["name"] == "web_vitals"]


def ms_metric(label, attrs, name, at_least=None, chrome=None):
    m = attrs.get(name)
    if not check(isinstance(m, dict) and isinstance(m.get("value"), (int, float)), label, f"{name} missing: {attrs}"):
        return
    v = m["value"]
    check(0 < v < MS_MAX, label, f"{name}={v} ms is not plausible (expected 0 < v < {MS_MAX})")
    check(m.get("rating") in RATINGS, label, f"{name} rating {m.get('rating')!r}")
    if at_least is not None:
        check(v >= at_least, label, f"{name}={v} ms, the fixture guarantees >= {at_least}")
    if chrome is not None:
        # Same entry, read by an observer that is not the SDK's; the SDK rounds to whole ms.
        check(abs(v - chrome) <= 1, label, f"{name}={v} ms but Chrome's own entry says {chrome}")


def vitals_view(label, ev, route, nav_type, reported_on, hard, inp, chrome=None, cls_positive=False, interactions=None, going_away=True):
    a = ev.get("attributes") or {}
    chrome = chrome or {}
    check(a.get("route") == route, label, f"route {a.get('route')!r} != {route!r}")
    check(a.get("navigation_type") == nav_type, label, f"navigation_type {a.get('navigation_type')!r} != {nav_type!r}")
    check(a.get("reported_on") == reported_on, label, f"reported_on {a.get('reported_on')!r} != {reported_on!r}")
    if hard:
        for name in ("lcp", "fcp", "ttfb"):
            ms_metric(label, a, name, chrome=chrome.get(name))
        load = (a.get("timing") or {}).get("load")
        check(isinstance(load, (int, float)) and 0 < load < MS_MAX and ev.get("duration_ms") == load, label, f"page load timing {a.get('timing')} / duration_ms {ev.get('duration_ms')}")
    else:
        # Browsers measure these once per document: a soft view must not repeat the document's.
        check(not any(k in a for k in ("lcp", "fcp", "ttfb", "timing")), label, f"soft view carries document metrics: {sorted(a)}")
    cls = a.get("cls")
    if check(isinstance(cls, dict) and isinstance(cls.get("value"), (int, float)), label, f"cls missing: {a}"):
        check(0 <= cls["value"] < 10 and cls.get("rating") in RATINGS, label, f"cls {cls}")
        if cls_positive:
            check(cls["value"] > 0, label, "cls is 0 but the fixture inserts a late banner (a real layout shift)")
        if "cls_sum" in chrome:
            check(abs(cls["value"] - chrome["cls_sum"]) <= 0.001, label, f"cls {cls['value']} but Chrome's own layout-shift entries sum to {chrome['cls_sum']}")
    if inp is None:
        # No interaction happened in this view, so there is nothing to measure: absent, not zero.
        check("inp" not in a and "interactions" not in a, label, f"INP reported without any interaction: {a.get('inp')}")
    else:
        m = a.get("inp")
        if check(isinstance(m, dict) and isinstance(m.get("value"), (int, float)), label, f"inp missing after real input: {a}"):
            check(inp <= m["value"] < MS_MAX and m.get("rating") in RATINGS, label, f"inp {m} (expected >= {inp} ms)")
        if interactions is not None:
            check(a.get("interactions") == interactions, label, f"interactions {a.get('interactions')} != {interactions}")
    if going_away:
        lag = (ts(ev["received_at"]) - ts(ev["occurred_at"])).total_seconds()
        check(-5 < lag < 5, label, f"received {lag:.1f} s after it was emitted: not delivered while the page was going away")
    val = lambda k: (a.get(k) or {}).get("value")  # noqa: E731
    vrows.append((label, a.get("route"), a.get("navigation_type"), a.get("reported_on"), val("lcp"), val("fcp"), val("ttfb"), val("cls"), val("inp"), a.get("interactions")))


work = os.environ.get("P1_WORK")
scenarios = json.loads((pathlib.Path(work) / "vitals-scenarios.json").read_text()) if work and (pathlib.Path(work) / "vitals-scenarios.json").exists() else None
if check(scenarios is not None, "web vitals", "no vitals-scenarios.json (scripts/p1-drive-vitals.mjs did not run; set P1_WORK)"):
    def one(label, key, count):
        s = scenarios.get(key)
        session, evs = vitals_of(label, s)
        ok = check(len(evs) == count, label, f"expected {count} web_vitals event(s) in the session, found {[(e['attributes'].get('route'), e['attributes'].get('reported_on')) for e in evs]}")
        if session is not None:
            # Set only on `next start` (ARGUS_ENVIRONMENT → <meta name="argus-environment">): the
            # browser can know it only through the runtime meta tags, like its DSN.
            check(session.get("environment") == "e2e-runtime", label, f"session environment {session.get('environment')!r}: the browser did not take its config from the runtime meta tags")
        return (s or {}), (evs if ok else [])

    s, evs = one("vitals: full load, tab closed", "tab_close", 1)
    if evs:
        check((s.get("page") or {}).get("dsn_meta") is True, "vitals: full load, tab closed", "no <meta name=argus-dsn> in the served page")
        vitals_view("vitals: full load, tab closed", evs[0], "/", "navigate", "hidden", hard=True, inp=80, chrome=s.get("chrome"), cls_positive=True, interactions=3)
    s, evs = one("vitals: client-side navigation", "route_change", 2)
    if evs:
        check((s.get("arrived") or {}).get("same_document") is True, "vitals: client-side navigation", f"the navigation was not client-side: {s.get('arrived')}")
        # INP of `/` is the click on the link itself (whatever it took): it must not be lost.
        vitals_view("vitals: route change (previous route)", evs[0], "/", "navigate", "route_change", hard=True, inp=0, cls_positive=True, interactions=1, going_away=False)
        vitals_view("vitals: soft view, navigated away", evs[1], "/listings/:id", "soft", "hidden", hard=False, inp=80, interactions=1)
    s, evs = one("vitals: full load, tab hidden", "tab_hidden", 1)
    if evs:
        check(s.get("visibility") == "hidden", "vitals: full load, tab hidden", f"the page never became hidden ({s.get('visibility')}, via {s.get('how')})")
        vitals_view("vitals: full load, tab hidden", evs[0], "/listings/:id", "navigate", "hidden", hard=True, inp=80, chrome=s.get("chrome"), interactions=1)
    s, evs = one("vitals: bounce (1.5 s, no input)", "bounce", 1)
    if evs:
        vitals_view("vitals: bounce (1.5 s, no input)", evs[0], "/listings/:id", "navigate", "hidden", hard=True, inp=None)

    stats = get("/stats/web-vitals?hours=1")
    by_route = {r["route"]: r for r in stats["data"]}
    check(stats["coverage"].get("percentile") == 75, "vitals stats", f"coverage {stats['coverage']}")
    for route, views in (("/", 2), ("/listings/:id", 3)):
        row = by_route.get(route)
        if not check(row is not None, "vitals stats", f"route {route!r} missing from stats/web-vitals: {sorted(by_route)}"):
            continue
        check(row["page_views"] >= views, "vitals stats", f"{route}: page_views {row['page_views']} < {views}")
        for name in ("lcp", "fcp", "ttfb", "cls", "inp"):
            m = (row.get("metrics") or {}).get(name) or {}
            p75 = m.get("p75")
            lo_ok = isinstance(p75, (int, float)) and (0 <= p75 < 10 if name == "cls" else 0 < p75 < MS_MAX)
            check(lo_ok and m.get("samples", 0) >= 1 and m.get("rating") in RATINGS, "vitals stats", f"{route} {name}: {m}")
        vrows.append((f"stats p75 ({row['page_views']} views)", route, "", "", *[((row.get("metrics") or {}).get(n) or {}).get("p75") for n in ("lcp", "fcp", "ttfb", "cls", "inp")], ""))
    check(not any(any(ch.isdigit() for ch in r) for r in by_route), "vitals stats", f"a route is not normalised: {sorted(by_route)}")

if vrows:
    print("\n  Web Vitals stored by the server (ms; CLS unitless):")
    head = ("", "route", "nav", "reported_on", "LCP", "FCP", "TTFB", "CLS", "INP", "n")
    vw = max(len(r[0]) for r in vrows)
    for r in [head] + vrows:
        cells = ["-" if c is None else str(c) for c in r]
        print(f"  {cells[0]:<{vw}}  {cells[1]:<14} {cells[2]:<9} {cells[3]:<13} {cells[4]:>6} {cells[5]:>6} {cells[6]:>6} {cells[7]:>7} {cells[8]:>5} {cells[9]:>3}")

if failures:
    print(f"\nFAILED ({len(failures)}):")
    for f in failures:
        print("  -", f)
    sys.exit(1)
print("\nOK: every capture path produced the expected single issue with the right source line and context")
print("OK: Web Vitals from real Chrome were stored per page view and delivered while the page was going away")
