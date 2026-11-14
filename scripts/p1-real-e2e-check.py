#!/usr/bin/env python3
"""Asserts what Argus recorded after scripts/p1-real-e2e.sh drove the real Next/tRPC/BullMQ app.

For every capture path (RFC §9 "P1 bitiş koşulu"): the right mechanism, exactly the expected
number of occurrences, the right TypeScript file + line + function from the deployed build's
own source maps, and the right context. Expected lines are located by searching the fixture's
sources, so editing the fixture does not silently invalidate the check.

Then the causal graph of a real browser error caused by a real failing tRPC call: the page lets
the rejection go unhandled and tells Argus nothing, and the graph must hold the chain
browser error → client request → server handling → server error with every hop proven.

Then the dependency context of a real PostgreSQL statement timeout below a tRPC procedure: the
query span is the proven cause of the procedure's error by the rule the graph already had, the
issue's dependency context names the statement by shape and fingerprint, and a dump of everything
the server stored holds neither the statement's bind parameter nor its inline literal.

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
    dict(name="browser error after recorded activity", title="payment sheet failed to open", platform="web", mechanism="onerror", count=1,
         file="app/client-lib.ts", line=line_of("app/client-lib.ts", "payment sheet failed to open"), function="failPaymentSheet", key="recorder"),
    dict(name="browser error after a reload", title="stale basket after reload", platform="web", mechanism="onerror", count=1,
         file="app/client-lib.ts", line=line_of("app/client-lib.ts", "stale basket after reload"), function="failAfterReload", key="reload"),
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
    dict(name="tRPC mutation the page leaves unhandled (server side)", title="offer confirmation store unavailable", platform="node", mechanism="trpc", count=1, level="error",
         file="server/offer.ts", line=line_of("server/offer.ts", "confirmation store unavailable"), function="confirmOffer",
         attrs={"procedure_path": "offer.confirm", "procedure_type": "mutation", "expected": False}, trace=True, key="confirm_server"),
    dict(name="tRPC client error, unhandled in the browser", title="offer confirmation store unavailable", platform="web", mechanism="unhandledrejection", count=1,
         handled=False, trace=True, key="confirm_browser"),
    dict(name="tRPC mutation whose PostgreSQL statement times out", title="canceling statement due to statement timeout", platform="node", mechanism="trpc", count=1,
         level="error", attrs={"procedure_path": "offer.reserve", "procedure_type": "mutation", "expected": False}, key="reserve_server"),
    dict(name="tRPC expected 4xx (policy: warning)", title="not your listing", platform="node", mechanism="trpc", count=1, level="warning", handled=True,
         attrs={"procedure_path": "offer.forbidden", "expected": True}),
    dict(name="BullMQ job attempts", title="smtp relay refused receipt", platform="node", mechanism="bullmq", count=2,
         file="worker/mail.ts", line=line_of("worker/mail.ts", "smtp relay refused"), function="sendReceipt"),
    dict(name="Node uncaught exception (fatal)", title="ledger reconciliation invariant", platform="node", mechanism="node_uncaught", count=1, level="fatal",
         file="worker/fatal.ts", line=line_of("worker/fatal.ts", "invariant violated"), function="reconcileLedger"),
]

issues = get("/issues?limit=50")["data"]
failures, rows, matched = [], [], set()
found = {}  # EXPECT key → (issue, sample event)


def check(cond, label, detail=""):
    if not cond:
        failures.append(f"{label}: {detail}")
    return cond


for exp in EXPECT:
    # One failure seen in two runtimes is two issues with the same text: the platform tells them apart.
    hits = [i for i in issues if exp["title"] in i["title"] and i["platform"] == exp["platform"]]
    if not check(len(hits) == 1, exp["name"], f"expected exactly one {exp['platform']} issue containing {exp['title']!r}, found {[i['title'] for i in hits]}"):
        rows.append((exp["name"], "MISSING" if not hits else "SPLIT", "", ""))
        continue
    issue = hits[0]
    matched.add(issue["id"])
    detail = get(f"/issues/{issue['id']}")["data"]
    event = get(f"/events/{detail['sample_event_ids'][0]}")["data"]
    raw, derived = event["raw"], event.get("derived") or {}
    if "key" in exp:
        found[exp["key"]] = (issue, raw)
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

# ------------------------------------------------------------------ flight recorder (real Chrome)
# The page recorded a state mark, 132 breadcrumbs (budget: 100) and two flags, then threw. None of
# that was sent before the error; the error's timeline must hold the entries, in order, scrubbed,
# and the error must say what the recorder held and what it had already evicted.


def timeline_of(session_id):
    events, cursor = [], None
    for _ in range(20):
        page = get(f"/sessions/{session_id}/timeline?limit=200" + (f"&cursor={urllib.parse.quote(cursor)}" if cursor else ""))
        events += page["data"]["events"]
        cursor = page.get("next_cursor")
        if not cursor:
            break
    return events


import urllib.parse  # noqa: E402


def when(s):
    return datetime.datetime.fromisoformat(s.replace("Z", "+00:00"))


if "recorder" in found:
    label = "flight recorder"
    issue, raw = found["recorder"]
    rec = raw.get("recorder") or {}
    classes = rec.get("classes") or {}
    crumbs = classes.get("breadcrumb") or {}
    check(rec.get("scope") == "process", label, f"scope {rec.get('scope')!r}")
    check(crumbs.get("count") == 100 and crumbs.get("evicted") == 32, label, f"132 breadcrumbs against a budget of 100: expected count 100 / evicted 32, got {crumbs}")
    check(crumbs.get("bytes", 0) > 0, label, f"no byte account: {crumbs}")
    check((classes.get("state") or {}).get("count", 0) >= 1 and (classes.get("state") or {}).get("evicted") == 0, label, f"state marks {classes.get('state')}")
    check(isinstance(rec.get("window_ms"), int) and 0 <= rec["window_ms"] < 60_000, label, f"window_ms {rec.get('window_ms')}")
    check(raw.get("flags") == {"checkout_v2": "on", "new_nav": True}, label, f"flags on the error: {raw.get('flags')}")
    events = timeline_of(raw["session_id"])
    held = [e for e in events if (e.get("attributes") or {}).get("argus_recorder")]
    before = [e for e in held if when(e["occurred_at"]) <= when(raw["occurred_at"]) and e["sequence"] < raw["sequence"]]
    mine = [e for e in before if e["name"].startswith("cart.") or e["name"] == "auth.signed_in"]
    names = [e["name"] for e in mine]
    check(names.count("cart.scroll") == 99 and names[-1] == "cart.pay.tapped" and "cart.opened" not in names, label,
          f"the newest 100 breadcrumbs must be there and the oldest 32 not: {len(names)} entries, first {names[:3]}, last {names[-2:]}")
    check(any(e["name"] == "auth.signed_in" and e["kind"] == "lifecycle" and e["attributes"]["argus_recorder"] == "state" for e in mine), label,
          "the state mark is not in the timeline: a chatty class must not evict it")
    seqs = [e["sequence"] for e in mine]
    check(seqs == sorted(seqs), label, "recorder entries are not in creation order")
    tapped = next((e for e in mine if e["name"] == "cart.pay.tapped"), {})
    check((tapped.get("attributes") or {}).get("contact") == "[email]", label, f"entry not scrubbed: {tapped.get('attributes')}")
    check("buyer@example.com" not in json.dumps(events), label, "an e-mail address recorded in a breadcrumb reached the server")
    row = next((e for e in events if e["event_id"] == raw["event_id"]), {})
    check((row.get("recorder") or {}).get("classes") == classes, label, "the error's timeline row does not carry the recorder account")
    # Flags: declared by the session (`session.flags`), reported with the error. One session is
    # not enough to claim anything, and the answer says so.
    fl = get(f"/issues/{issue['id']}/flags")
    check(fl["data"]["status"] == "insufficient_data" and fl["data"]["affected"]["sessions_with_declared_flags"] == 1 and fl["data"]["findings"] == [], label,
          f"flag correlation: {fl['data']['status']} {fl['data']['affected']}")
    check(any(e["kind"] == "session" and e["name"] == "session.flags" and e.get("flags") == {"checkout_v2": "on", "new_nav": True} for e in events), label,
          "no session.flags exposure event after setFlags")
    print(f"\nflight recorder: {len(mine)} held entries in the error's timeline; account {json.dumps(classes, sort_keys=True)}, window {rec.get('window_ms')} ms; flags {raw.get('flags')}")

if "reload" in found:
    label = "flight recorder across a reload"
    issue, raw = found["reload"]
    classes = (raw.get("recorder") or {}).get("classes") or {}
    events = timeline_of(raw["session_id"])
    carried = [e for e in events if e.get("name") in ("basket.item.added", "basket.item.removed", "auth.token_refreshed") and (e.get("attributes") or {}).get("argus_recorder")]
    check([e["name"] for e in carried] == ["auth.token_refreshed", "basket.item.added", "basket.item.removed"], label,
          f"entries recorded before the reload are not in the timeline of the error after it: {[e['name'] for e in carried]}")
    check(all(when(e["occurred_at"]) < when(raw["occurred_at"]) for e in carried), label, "carried entries are not stamped with their own time")
    check((classes.get("breadcrumb") or {}).get("count", 0) >= 2 and (classes.get("state") or {}).get("count", 0) >= 1, label, f"account after reload: {classes}")
    # The document that threw is not the one that recorded them.
    check(len({e.get("runtime_id") for e in carried} | {raw.get("runtime_id")}) == 2, label, "entries and error come from the same document: nothing was carried over")
    print(f"flight recorder across a reload: {[e['name'] for e in carried]} carried into the next document's error; account {json.dumps(classes, sort_keys=True)}")

# ------------------------------------------------------------------ causal chain (real Chrome)
# The page calls a failing tRPC mutation and lets the rejection go unhandled; it passes no ids to
# Argus. The browser SDK must have stamped the error with the request it came from, so that the
# graph proves the whole chain by identifiers — nothing in it may rest on time.
crows = []
CAUSAL = "causal chain (browser error of a failed tRPC call)"
if check("confirm_browser" in found and "confirm_server" in found, CAUSAL, "the browser or the server issue of offer.confirm is missing"):
    (_, browser_raw), (server_issue, server_raw) = found["confirm_browser"], found["confirm_server"]
    request_node = f"span:{browser_raw.get('trace_id')}:{browser_raw.get('span_id')}"
    check(bool(browser_raw.get("trace_id")) and bool(browser_raw.get("span_id")) and not browser_raw.get("parent_span_id"), CAUSAL,
          f"the browser error does not carry its request's trace and span id: {[browser_raw.get(k) for k in ('trace_id', 'span_id', 'parent_span_id')]}")
    check(browser_raw.get("trace_id") == server_raw.get("trace_id"), CAUSAL, "browser error and server error are not in one trace")
    envelope = get(f"/events/{browser_raw['event_id']}/causal-graph")
    graph, summary = envelope["data"]["graph"], envelope["data"]["summary"]
    nodes = {n["id"]: n for n in graph["nodes"]}
    browser_node, server_node = f"event:{browser_raw['event_id']}", f"event:{server_raw['event_id']}"

    def edge(kind, src, dst):
        return next((e for e in graph["edges"] if e["kind"] == kind and e["from"] == src and e["to"] == dst), None)

    def hop(label, kind, src, dst, rule):
        e = edge(kind, src, dst)
        if check(e is not None, CAUSAL, f"{label}: no {kind} edge {src} → {dst}; edges from it: {[(x['kind'], x['to']) for x in graph['edges'] if x['from'] == src]}"):
            check(e["strength"] == "proven" and e["rule"] == rule, CAUSAL, f"{label}: {e['strength']} by {e['rule']}, expected proven by {rule}")
            crows.append((label, kind, e["rule"], e["strength"], (nodes.get(src) or {}).get("label", src), (nodes.get(dst) or {}).get("label", dst)))
        return e

    # 1. the browser error is in the client request (the SDK's stamp, nothing the page passed)
    req = nodes.get(request_node) or {}
    check(req.get("type") == "request" and req.get("platform") == "web" and req.get("observed") is True, CAUSAL, f"the error's span is not a received browser request: {req}")
    check((req.get("attributes") or {}).get("status_code") == 500 and "offer.confirm" in ((req.get("attributes") or {}).get("route") or ""), CAUSAL,
          f"the request is not the failing offer.confirm call: {req.get('attributes')}")
    hop("browser error → client request", "part_of", browser_node, request_node, "span_id")
    # 2. the request triggered a server handling (traceparent sent by the browser, continued by the server)
    handlings = [e for e in graph["edges"] if e["kind"] == "triggered" and e["from"] == request_node]
    if check(len(handlings) == 1, CAUSAL, f"expected one handling of the request, found {[(e['to'], e['rule']) for e in handlings]}"):
        handling_node = handlings[0]["to"]
        handling = nodes.get(handling_node) or {}
        check(handling.get("type") == "handling" and handling.get("platform") == "node" and handling.get("failed") is True, CAUSAL, f"not a failed server handling: {handling}")
        hop("client request → server handling", "triggered", request_node, handling_node, "trace_parent")
        # 3. the server error is in a span of that handling (the procedure span, nested in it)
        inside = next((e for e in graph["edges"] if e["kind"] == "part_of" and e["from"] == server_node and e["rule"] == "span_id"), None)
        if check(inside is not None, CAUSAL, "the server error is in no span"):
            cur, steps = inside["to"], 0
            hop("server error → its span", "part_of", server_node, cur, "span_id")
            while cur != handling_node and steps < 8:
                up = next((e for e in graph["edges"] if e["kind"] == "part_of" and e["from"] == cur and e["rule"] == "span_nesting"), None)
                if not check(up is not None, CAUSAL, f"span {cur} is not nested under the handling {handling_node}"):
                    break
                hop("span → server handling", "part_of", cur, up["to"], "span_nesting")
                cur, steps = up["to"], steps + 1
            check(cur == handling_node, CAUSAL, "the server error's span does not lead to the handling the browser request triggered")
    # 4. and the failure itself: the server error is the proven root cause of the browser error
    check(summary.get("status") == "upstream_cause_proven", CAUSAL, f"status {summary.get('status')}")
    roots = summary.get("root_candidates") or []
    if check(len(roots) == 1 and roots[0].get("event_id") == server_raw["event_id"], CAUSAL, f"root candidates {[(r.get('event_id'), r.get('label')) for r in roots]}"):
        check(roots[0].get("strength") == "proven" and (roots[0].get("issue") or {}).get("id") == server_issue["id"], CAUSAL, f"root candidate {roots[0]}")
    chain = envelope["coverage"]["hops"]["causal_chain"]
    causal_hops = [h for h in chain if h.get("kind")]
    check(len(causal_hops) >= 1 and all(h["kind"] == "caused_failure" and h["strength"] == "proven" for h in causal_hops), CAUSAL, f"causal chain {chain}")
    # Nothing between this error and its request rests on time.
    check(not any(e["kind"] == "preceded" and browser_node in (e["from"], e["to"]) and request_node in (e["from"], e["to"]) for e in graph["edges"]), CAUSAL,
          "the error and its request are joined by temporal adjacency")
    check("no_backend_handling" not in [g["kind"] for g in graph["gaps"] if g.get("node") == request_node], CAUSAL, "the request is reported as unanswered")
    for h in causal_hops:
        crows.append(("failure travels", h["kind"], h["rule"], h["strength"], (nodes.get(h.get("cause")) or {}).get("label", h.get("cause")), (nodes.get(h.get("effect")) or {}).get("label", h.get("effect"))))

if crows:
    print("\n  Causal chain of the real browser error (every edge from stored identifiers):")
    cw = max(len(r[0]) for r in crows)
    for r in crows:
        print(f"  {r[0]:<{cw}}  {r[1]:<14} {r[2]:<14} {r[3]:<7} {str(r[4])[:44]} → {str(r[5])[:44]}")

# ------------------------------------------------------------------ dependency context (real PostgreSQL)
# server/reserve.ts ran four statements through the real `pg` driver; the last one was cancelled
# by the server's statement timeout. The app told Argus nothing about any of them.
DEP = "dependency context (real PostgreSQL statement timeout)"
drows = []
if check("reserve_server" in found, DEP, "the issue of offer.reserve is missing"):
    reserve_issue, reserve_raw = found["reserve_server"]
    SHAPE = "SELECT pg_sleep(?), id FROM p1_offers WHERE listing = ? AND id = ?"
    envelope = get(f"/events/{reserve_raw['event_id']}/causal-graph")
    graph, summary = envelope["data"]["graph"], envelope["data"]["summary"]
    nodes = {n["id"]: n for n in graph["nodes"]}
    failed_queries = [n for n in graph["nodes"] if n["label"].startswith("postgresql ") and n.get("failed") is True]
    if check(len(failed_queries) == 1 and failed_queries[0]["label"] == "postgresql SELECT p1_offers", DEP, f"failed query spans in the graph: {[n['label'] for n in failed_queries]}"):
        q = failed_queries[0]
        check(q["type"] == "request" and q["platform"] == "node" and q.get("observed") is True, DEP, f"the query span: {q}")
        caused = [e for e in graph["edges"] if e["kind"] == "caused_failure" and e["from"] == q["id"]]
        if check(len(caused) == 1, DEP, f"caused_failure edges from the query: {caused}"):
            e = caused[0]
            check(e["rule"] == "span_parentage" and e["strength"] == "proven", DEP, f"query → error is {e['strength']} by {e['rule']}, expected proven by span_parentage")
            # The effect is the unit of the procedure span the error was recorded in.
            error_span = f"span:{reserve_raw.get('trace_id')}:{reserve_raw.get('span_id')}"
            check(e["to"] in (error_span, f"event:{reserve_raw['event_id']}"), DEP, f"the edge ends at {e['to']}, not at the error or its span {error_span}")
            drows.append(("query → error", e["kind"], e["rule"], e["strength"], q["label"], (nodes.get(e["to"]) or {}).get("label", e["to"])))
        roots = summary.get("root_candidates") or []
        check(summary.get("status") == "upstream_cause_proven" and len(roots) == 1 and roots[0].get("node") == q["id"] and roots[0].get("strength") == "proven", DEP,
              f"status {summary.get('status')}, root candidates {[(r.get('label'), r.get('strength')) for r in roots]}")
        check(not [g for g in graph["gaps"] if g.get("node") == q["id"]], DEP, f"a gap is reported on the query span: {[g for g in graph['gaps'] if g.get('node') == q['id']]}")
    # The statements that succeeded waited in the SDK's ring and came with the error: same trace, not suspects.
    trace_names = []

    def walk_spans(spans):
        for s in spans:
            trace_names.append(s.get("name"))
            walk_spans(s.get("children", []))

    walk_spans(get(f"/traces/{reserve_raw['trace_id']}")["data"]["spans"])
    for name in ("postgresql CREATE", "postgresql INSERT p1_offers", "postgresql SELECT p1_offers"):
        check(name in trace_names, DEP, f"{name!r} is not in the trace of the failing request: {trace_names}")
    check(trace_names.count("postgresql SELECT p1_offers") == 2, DEP, f"expected the successful and the failed SELECT: {trace_names}")

    deps = get(f"/issues/{reserve_issue['id']}/dependencies")
    d = deps["data"]
    check(d["status"] == "on_causal_path" and d["occurrences"]["examined"] == 1 and d["occurrences"]["with_causal_dependency"] == 1, DEP, f"status {d['status']}, {d['occurrences']}")
    if check(len(d["on_causal_path"]) == 1, DEP, f"calls on the causal path: {d['on_causal_path']}"):
        c = d["on_causal_path"][0]
        check((c["system"], c["operation"], c["target"], c["shape"]) == ("postgresql", "SELECT", "p1_offers", SHAPE), DEP,
              f"{(c['system'], c['operation'], c['target'], c['shape'])}")
        check(c["error_class"] == "57014 query_canceled", DEP, f"error class {c['error_class']}")
        check(c["occurrences"] == 1 and c["of_examined"] == 1 and c["strength"] == {"proven": 1, "inferred_only": 0} and c["rules"] == ["span_parentage"], DEP,
              f"{c['occurrences']} of {c['of_examined']}, {c.get('strength')}, {c.get('rules')}")
        # statement_timeout is 300 ms: the call ran about that long, far from the 2 s it asked to sleep.
        check(250 <= c["duration_ms"]["p50"] < 1500, DEP, f"duration {c['duration_ms']}")
        check(c["ref"].startswith("dep:dp1") and c["ref"] in deps["evidence_refs"], DEP, f"ref {c['ref']} not citable")
        drows.append(("issue context", c["error_class"], f"{c['occurrences']} of {c['of_examined']}", "proven", c["shape"], f"{c['duration_ms']['p50']:.0f} ms"))
        drows.append(("baseline", "sdk statistics", "", "", json.dumps(c.get("baseline") and {k: c["baseline"][k] for k in ("calls", "errors", "p50_ms", "p95_ms")}), ""))
    check(d["in_same_trace"] == [], DEP, f"successful fast statements are listed as suspects: {d['in_same_trace']}")
    event = get(f"/events/{reserve_raw['event_id']}")["data"]
    on_path = (event.get("dependencies") or {}).get("on_causal_path") or []
    check(len(on_path) == 1 and on_path[0]["rule"] == "span_parentage" and on_path[0]["shape"] == SHAPE, DEP, f"event detail: {event.get('dependencies')}")
    bundle = get(f"/issues/{reserve_issue['id']}/bundle")["data"]
    check(bundle["dependencies"]["status"] == "on_causal_path" and bundle["dependencies"]["on_causal_path"][0]["shape"] == SHAPE, DEP, f"bundle: {bundle.get('dependencies')}")
    handoff = get(f"/issues/{reserve_issue['id']}/handoff")["data"]
    check(handoff["evidence"]["dependencies"]["on_causal_path"][0]["error_class"] == "57014 query_canceled", DEP, f"handoff: {handoff['evidence'].get('dependencies')}")

    # --- nothing of the statements' values is anywhere in what the server stored ---
    stored = pathlib.Path(os.environ["P1_WORK"], "stored.txt").read_text()
    lines = stored.splitlines()
    spans = [json.loads(line[len("event "):]) for line in lines if line.startswith("event ") and '"db.system"' in line]
    pg_spans = [s for s in spans if s["attributes"]["db.system"] == "postgresql"]
    # The scan is not vacuous: the four statements are there, by shape.
    shapes = sorted(s["attributes"]["db.statement_shape"] for s in pg_spans)
    check(shapes == sorted(["CREATE …", "INSERT INTO p1_offers (listing, status) VALUES (?)",
                            "SELECT id, status FROM p1_offers WHERE listing = ? AND status = ? ORDER BY id LIMIT ?", SHAPE]), DEP, f"stored statement shapes: {shapes}")
    check(all(set(s["attributes"]) <= {"db.system", "db.operation", "db.statement_shape", "db.statement_fingerprint", "db.tables", "db.rows", "db.in_transaction",
                                         "db.pool_wait_ms", "slow_threshold_ms", "error.type", "db.constraint", "procedure_path", "procedure_type",
                                         # the SDK's own tag on what it held in the flight recorder until the error (wire-v1 §3.1)
                                         "argus_recorder"} for s in pg_spans), DEP,
          f"a query span carries an attribute outside the protocol: {[sorted(s['attributes']) for s in pg_spans]}")
    # The three successful statements waited in the recorder's `dependency` class and travelled with
    # the error; the failed one was sent on its own and carries no recorder tag.
    held = sorted(s["attributes"]["db.statement_shape"] for s in pg_spans if s["attributes"].get("argus_recorder") == "dependency")
    check(len(held) == 3 and SHAPE not in held and all(s["attributes"].get("argus_recorder") in (None, "dependency") for s in pg_spans), DEP,
          f"successful statements must be held in the recorder class `dependency`, the failed one sent directly: held {held}")
    check(any(line.startswith("call ") and SHAPE in line for line in lines) and any(line.startswith("found ") and "57014 query_canceled" in line for line in lines), DEP,
          "the dependency tables do not hold the failed statement")
    # One place may show the inline literal, and it is not captured data: the source lines around a
    # symbolicated frame come from the source map the BUILD uploaded — the application's own code.
    # Everything else of `derived` is scanned like the rest.
    def without_source_context(v):
        if isinstance(v, dict):
            return {k: without_source_context(x) for k, x in v.items() if k != "context"}
        return [without_source_context(x) for x in v] if isinstance(v, list) else v

    scanned = [json.dumps(without_source_context(json.loads(line[len("derived "):]))) if line.startswith("derived ") else line for line in lines]
    for name, needle in (("bind parameter", os.environ["RESERVE_LISTING"]), ("inline literal", os.environ["RESERVE_LITERAL"]), ("job data", "job data must never be captured")):
        hits = [line[:160] for line in scanned if needle in line]
        check(not hits, DEP, f"the {name} {needle!r} is in what the server stored: {hits[:3]}")
    check(not any(os.environ["RESERVE_LISTING"] in line for line in lines), DEP, "the bind parameter is in a source context line (it is not in the source)")
    drows.append(("stored data scan", f"{len(lines)} rows", f"{len(stored)} bytes", "clean", "no bind parameter, no inline literal", ""))
    # BullMQ's own Redis traffic in the worker process: counted per command and key pattern, numbers only.
    redis_rollups = [line for line in lines if line.startswith("rollup ") and " redis " in line]
    check(len(redis_rollups) >= 1, DEP, "no Redis call statistics from the BullMQ worker reached the baseline rollup")
    drows.append(("redis baseline (BullMQ worker)", f"{len(redis_rollups)} fingerprints", "", "", f"{sum(int(line.split()[-2]) for line in redis_rollups)} calls counted", ""))

if drows:
    print("\n  Dependency context of the real PostgreSQL statement timeout:")
    dw = max(len(r[0]) for r in drows)
    for r in drows:
        print(f"  {r[0]:<{dw}}  {str(r[1]):<22} {str(r[2]):<16} {str(r[3]):<7} {str(r[4])[:70]} {r[5]}")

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
            # Chrome's own entries tell a test fault (no shift happened) from an SDK fault (it missed one).
            if chrome and chrome.get("cls_sum") == 0:
                check(False, label, "fixture: Chrome itself recorded no layout shift (the late banner came before the first paint?), so CLS > 0 could not be checked")
            else:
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
print("OK: the browser error of a failed tRPC call is proven linked to its request, the server handling and the server error")
print("OK: a real PostgreSQL statement timeout is the proven cause of its request's error; no parameter or literal was stored")
print("OK: Web Vitals from real Chrome were stored per page view and delivered while the page was going away")
