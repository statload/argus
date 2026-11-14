#!/usr/bin/env python3
"""Checks what a real Argus stored for the tRPC load run (scripts/trpc-load-e2e.sh).

For every call of the plan (what each call really was: user, batch, procedure, position in its
HTTP batch, outcome) the stored events must say exactly that:

  client error   one per failing call; carries its request's trace + span id and names its call
                 (`attributes.procedure_path`)
  request        the client `network` event of that span; the server handling continues it
                 (parent_span_id), and its calls are exactly the calls of that batch
  call span      `trpc.<path>` under that handling, `batch_index`, `subject_id` = the user
                 (from the tRPC context, never the client's)
  server error   one per reported call (`error` and `expected`; none for `ignore`) in that span:
                 user, code, level / handled by class, the cause chain the procedure threw
  causal link    the worker's stored link for the client error names exactly its own server
                 error (`procedure_call`, proven) — never another call of the same batch; the
                 causal-graph API gives the same single root candidate
  no leak        no password, e-mail, input secret or session token anywhere in what was stored

Nothing is matched by time: only by stored ids and the tag each call carries in its error text.
"""
import json
import os
import subprocess
import sys
import time
import urllib.request
from collections import Counter, defaultdict
from pathlib import Path

WORK = Path(os.environ["TRPC_LOAD_WORK"])
DB = os.environ["ARGUS_MIGRATE_DATABASE_URL"]
PSQL = str(Path(os.environ.get("PGBIN", "/opt/homebrew/opt/postgresql@18/bin")) / "psql")
BASE, KEY, PROJECT = os.environ["ARGUS_URL"], os.environ["ARGUS_API_KEY"], os.environ["ARGUS_PROJECT"]
SECRETS = ["Pa55w0rd-hunter-zq-load", "ayse.load@example.com", "input-secret-zq-load-77", "sess_tok_Zq8vW3kLm9Pq_load"]

failures = []


def check(cond, what):
    if not cond:
        failures.append(what)
    return cond


def sql(query):
    out = subprocess.run([PSQL, DB, "-At", "-v", "ON_ERROR_STOP=1", "-v", f"slug={PROJECT}"], input=query, capture_output=True, text=True, check=True)
    return [line for line in out.stdout.splitlines() if line]


def get(path):
    req = urllib.request.Request(f"{BASE}/api/v1/projects/{PROJECT}{path}", headers={"authorization": f"Bearer {KEY}"})
    return json.load(urllib.request.urlopen(req, timeout=60))


PROJECT_ID = "(SELECT id FROM projects WHERE slug = :'slug')"
plan_doc = json.loads((WORK / "plan.json").read_text())
plan = plan_doc["plan"]
failing = [c for c in plan if c["cls"] != "ok"]
reported = [c for c in plan if c["cls"] in ("error", "expected")]
expected_errors = len(failing) + len(reported)

# ------------------------------------------------------------------ wait for the worker
deadline = time.time() + 420
while True:
    n_err = int(sql(f"SELECT count(*) FROM events WHERE project_id = {PROJECT_ID} AND kind = 'error';")[0])
    n_examined = int(sql(f"SELECT count(*) FROM causal_occurrences WHERE project_id = {PROJECT_ID};")[0])
    if n_err >= expected_errors and n_examined >= n_err:
        break
    if time.time() > deadline:
        print(f"timed out waiting: {n_err} error events stored (want {expected_errors}), {n_examined} examined by the causal job")
        break
    time.sleep(2)

events = [json.loads(r) for r in sql(f"SELECT jsonb_build_object('id', event_id, 'p', payload)::text FROM events WHERE project_id = {PROJECT_ID};")]
ev = []
for row in events:
    p = row["p"]
    p["_id"] = row["id"]
    ev.append(p)
links = defaultdict(list)
for r in sql(f"SELECT effect_event_id || ' ' || cause_event_id || ' ' || strength || ' ' || rule FROM causal_links WHERE project_id = {PROJECT_ID};"):
    effect, cause, strength, rule = r.split(" ")
    links[effect].append((cause, strength, rule))

attrs = lambda e: e.get("attributes") or {}
by_kind = defaultdict(list)
for e in ev:
    by_kind[e.get("kind")].append(e)
errors = by_kind["error"]
client_errors = [e for e in errors if "tag" in attrs(e)]
server_errors = [e for e in errors if (e.get("exception") or {}).get("mechanism") == "trpc"]
spans = by_kind["span"]
handlings = [s for s in spans if (s.get("span") or {}).get("kind") == "server"]
calls = [s for s in spans if (s.get("name") or "").startswith("trpc.")]
network = {e.get("span_id"): e for e in by_kind["network"]}
children = defaultdict(list)
for s in calls:
    children[(s.get("trace_id"), s.get("parent_span_id"))].append(s)
text = lambda e: json.dumps((e.get("exception") or {}).get("values") or [])

# ------------------------------------------------------------------ counts: nothing lost, nothing doubled
check(len(calls) == len(plan), f"{len(calls)} call spans stored for {len(plan)} calls")
check(len(client_errors) == len(failing), f"{len(client_errors)} client errors for {len(failing)} failing calls")
check(len(server_errors) == len(reported), f"{len(server_errors)} server errors for {len(reported)} reported calls (ignore → none, no double records)")
check(len(errors) == expected_errors, f"{len(errors)} error events in all, expected {expected_errors}")
check(len({(e.get('exception') or {}).get('capture_id') for e in server_errors}) == len(server_errors), "two server errors share a capture id")

# ------------------------------------------------------------------ every call
client_by_tag = defaultdict(list)
for e in client_errors:
    client_by_tag[attrs(e)["tag"]].append(e)
server_in_span = defaultdict(list)
for e in server_errors:
    server_in_span[e.get("span_id")].append(e)
graph_checked = 0
ambiguous_calls = 0
rules = Counter()
for c in plan:
    tag, path, kind = c["tag"], c["path"], c["kind"]
    where = f"{tag} ({path})"
    if c["cls"] == "ok":
        check(not client_by_tag.get(tag), f"{where}: a client error for a call that answered")
        continue
    mine = client_by_tag.get(tag, [])
    if not check(len(mine) == 1, f"{where}: {len(mine)} client errors"):
        continue
    ce = mine[0]
    check(ce.get("subject_id") == f"client-{c['user']}", f"{where}: client error subject {ce.get('subject_id')}")
    check(attrs(ce).get("procedure_path") == path, f"{where}: client error names call {attrs(ce).get('procedure_path')}")
    check(ce.get("span_id") in network, f"{where}: the client error's span is no stored request")
    handling = [h for h in handlings if h.get("trace_id") == ce.get("trace_id") and h.get("parent_span_id") == ce.get("span_id")]
    if not check(len(handling) == 1, f"{where}: {len(handling)} server handlings continue its request"):
        continue
    h = handling[0]
    batch = children[(h.get("trace_id"), h.get("span_id"))]
    want = sorted(f"{p['index']}:{p['path']}" for p in plan if p["batch"] == c["batch"] and p["type"] == c["type"])
    got = sorted(f"{attrs(s).get('batch_index')}:{attrs(s).get('procedure_path')}" for s in batch)
    check(got == want, f"{where}: the request's calls are {got}, the batch was {want}")
    check(all(s.get("subject_id") == c["user"] for s in batch), f"{where}: a call of the batch has another user: {[s.get('subject_id') for s in batch]}")
    span = [s for s in batch if attrs(s).get("procedure_path") == path and attrs(s).get("batch_index") == c["index"]]
    if not check(len(span) == 1, f"{where}: {len(span)} call spans"):
        continue
    sp = span[0]
    check(attrs(sp).get("trpc_code") == c["code"], f"{where}: span code {attrs(sp).get('trpc_code')}")
    check((sp.get("span") or {}).get("status") == ("error" if c["cls"] == "error" else "unset"), f"{where}: span status {(sp.get('span') or {}).get('status')}")
    se = server_in_span.get(sp.get("span_id"), [])
    if c["cls"] == "ignore":
        check(not se, f"{where}: an ignored call was recorded")
        check(not links.get(ce["_id"]), f"{where}: an ignored call's client error has a stored cause {links.get(ce['_id'])}")
        continue
    if not check(len(se) == 1, f"{where}: {len(se)} server errors in its span"):
        continue
    s = se[0]
    check(s.get("subject_id") == c["user"], f"{where}: server error subject {s.get('subject_id')}")
    check(s.get("name") == f"trpc.{path}" and s.get("error_code") == c["code"], f"{where}: server error {s.get('name')} {s.get('error_code')}")
    a = attrs(s)
    check(a.get("batch_index") == c["index"] and a.get("procedure_path") == path and a.get("expected") == (c["cls"] == "expected"), f"{where}: server error attributes {a}")
    check(s.get("level") == ("warning" if c["cls"] == "expected" else "error") and s["exception"].get("handled") == (c["cls"] == "expected"), f"{where}: level {s.get('level')} handled {s['exception'].get('handled')}")
    types = [v.get("type") for v in s["exception"].get("values") or []]
    want_types = {"ledger": ["TRPCError", "LedgerError", "DbError"], "limit": ["TRPCError", "OfferLimitError"], "forbidden": ["TRPCError"], "invalid": ["TRPCError", "ZodError"]}[kind]
    check(types == want_types, f"{where}: cause chain {types}, want {want_types}")
    if kind != "invalid":
        check(tag in text(s), f"{where}: the server error does not carry its call's text")
    # The worker's stored link and the reader's graph: exactly its own server error — or, when the
    # same procedure failed more than once in this request, exactly those calls' errors, as an
    # inference (the path names the procedure, not which of its calls: ADR 0025).
    twins = [p for p in plan if p["batch"] == c["batch"] and p["type"] == c["type"] and p["path"] == path and p["cls"] in ("error", "expected")]
    if len(twins) > 1:
        ambiguous_calls += 1
        twin_spans = {x.get("span_id") for x in batch if attrs(x).get("procedure_path") == path}
        want_causes = sorted(e["_id"] for e in server_errors if e.get("span_id") in twin_spans)
        want_rule = ("inferred", "procedure_call_ambiguous")
    else:
        want_causes, want_rule = [s["_id"]], ("proven", "procedure_call")
    check(len(want_causes) == len(twins), f"{where}: {len(want_causes)} server errors for {len(twins)} failing calls of {path}")
    stored = links.get(ce["_id"], [])
    if check(sorted(x[0] for x in stored) == want_causes, f"{where}: stored causes {stored}, want {want_causes}"):
        for x in stored:
            check(x[1:] == want_rule, f"{where}: stored link {x[1:]}, want {want_rule}")
            rules[x[2]] += 1
    graph = get(f"/events/{ce['_id']}/causal-graph")["data"]["summary"]
    roots = sorted(r.get("event_id") for r in graph.get("root_candidates") or [])
    check(roots == want_causes, f"{where}: causal-graph root candidates {roots}, want {want_causes}")
    graph_checked += 1

# ------------------------------------------------------------------ nothing of the input or the context was stored
dump = "\n".join(sql(f"""
SELECT payload::text FROM events WHERE project_id = {PROJECT_ID}
UNION ALL SELECT payload::text FROM error_events WHERE project_id = {PROJECT_ID}
UNION ALL SELECT title || ' ' || COALESCE(culprit, '') FROM issues WHERE project_id = {PROJECT_ID};"""))
for secret in SECRETS:
    check(secret not in dump, f"a secret of the input / context was stored: {secret[:6]}…")

issues = int(sql(f"SELECT count(*) FROM issues WHERE project_id = {PROJECT_ID};")[0])
print(f"  {plan_doc['users']} users × {plan_doc['batches']} concurrent batches each: {len(plan)} calls in {plan_doc['ms']} ms "
      f"({Counter(c['cls'] for c in plan)})")
print(f"  stored: {len(ev)} events — {len(calls)} call spans, {len(handlings)} handlings, {len(network)} client requests, "
      f"{len(client_errors)} client errors, {len(server_errors)} server errors; {issues} issues")
print(f"  causal: {sum(len(v) for v in links.values())} stored links ({dict(rules)}), {graph_checked} client errors checked through the causal-graph API, "
      f"{ambiguous_calls} of them in a request that called the same failing procedure more than once")
if failures:
    print(f"FAIL ({len(failures)}):")
    for f in failures[:60]:
        print("  -", f)
    sys.exit(1)
print("OK: every stored event matches its call")
