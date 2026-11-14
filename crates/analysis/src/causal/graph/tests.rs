//! Scenario tests of the graph: each builds the events several runtimes would have stored and
//! checks the edges, their strength, the analysis and the gaps. The negative cases matter most:
//! what must NOT be linked.

use super::*;
use crate::causal::rules::Exc;
use serde_json::json;

const BROWSER: u128 = 1;
const API: u128 = 2;
const PAYMENTS: u128 = 3;
const WORKER: u128 = 4;

const TA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TB: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

fn at(ms: i64) -> DateTime<Utc> {
    "2026-11-13T10:00:00Z".parse::<DateTime<Utc>>().unwrap() + chrono::Duration::milliseconds(ms)
}

fn base(kind: &str, runtime: u128, seq: i64, ms: i64) -> Ev {
    let platform = if runtime == BROWSER { "web" } else { "node" };
    Ev {
        event_id: Uuid::now_v7(),
        kind: kind.into(),
        occurred_at: at(ms),
        received_at: Some(at(ms)),
        runtime_id: Some(Uuid::from_u128(runtime)),
        sequence: Some(seq),
        platform: Some(platform.into()),
        ..Default::default()
    }
}

/// A browser `network` event: the request IS the span `span` of `trace`.
fn request(runtime: u128, seq: i64, ms: i64, trace: &str, span: &str, status: i64) -> Ev {
    let attrs = json!({ "method": "POST", "route": "/api/pay", "status_code": status });
    Ev {
        name: Some("http.client".into()),
        trace_id: Some(trace.into()),
        span_id: Some(span.into()),
        outcome: Some(if status >= 400 || status == 0 { "error" } else { "ok" }.into()),
        duration_ms: Some(120.0),
        attrs: attrs.as_object().unwrap().clone(),
        ..base("network", runtime, seq, ms)
    }
}

#[allow(clippy::too_many_arguments)]
fn span(runtime: u128, seq: i64, ms: i64, trace: &str, id: &str, parent: Option<&str>, kind: &str, status: &str) -> Ev {
    Ev {
        name: Some(format!("{kind} {id}")),
        trace_id: Some(trace.into()),
        span_id: Some(id.into()),
        parent_span_id: parent.map(str::to_string),
        span_kind: Some(kind.into()),
        span_status: Some(status.into()),
        duration_ms: Some(80.0),
        ..base("span", runtime, seq, ms)
    }
}

/// An error captured inside span `span` (whose parent the event also carries, as SDKs send it).
fn error_in(runtime: u128, seq: i64, ms: i64, trace: &str, span: &str, parent: Option<&str>, ty: &str) -> Ev {
    Ev {
        trace_id: Some(trace.into()),
        span_id: Some(span.into()),
        parent_span_id: parent.map(str::to_string),
        handled: Some(false),
        exceptions: vec![Exc { ty: Some(ty.into()), message: Some(format!("{ty} happened")) }],
        issue_id: Some(Uuid::new_v5(&Uuid::NAMESPACE_OID, ty.as_bytes())),
        ..base("error", runtime, seq, ms)
    }
}

fn lone_error(runtime: u128, seq: i64, ms: i64, ty: &str) -> Ev {
    Ev { trace_id: None, span_id: None, ..error_in(runtime, seq, ms, TA, "x", None, ty) }
}

fn graph(events: &[&Ev]) -> Graph {
    build(events.iter().map(|e| (*e).clone()).collect(), &Partial::default())
}

fn node(g: &Graph, ev: &Ev) -> usize {
    g.node_of_event(ev.event_id).expect("event is in the graph")
}

/// `(kind, rule, strength)` of the edge from `a` to `b`, if there is one.
fn edge<'a>(g: &'a Graph, a: &Ev, b: &Ev) -> Option<&'a Edge> {
    let (from, to) = (node(g, a), node(g, b));
    g.edges.iter().find(|e| e.from == from && e.to == to)
}

fn kinds(g: &Graph, kind: Kind) -> Vec<&Edge> {
    g.edges.iter().filter(|e| e.kind() == kind).collect()
}

fn labels(list: &Value) -> Vec<String> {
    list.as_array().into_iter().flatten().filter_map(|v| v["label"].as_str().map(str::to_string)).collect()
}

fn gap_kinds(g: &Graph) -> Vec<GapKind> {
    let mut k: Vec<GapKind> = g.gaps.iter().map(|x| x.kind).collect();
    k.sort();
    k.dedup();
    k
}

/// Browser request → API handling → failing call to the payments service, an error in each
/// runtime. `api_clock` / `pay_clock` shift those runtimes' timestamps.
struct Chain {
    n: Ev,
    browser_error: Ev,
    s: Ev,
    api_error: Ev,
    d: Ev,
    s3: Ev,
    pay_error: Ev,
}

impl Chain {
    fn new(api_clock: i64, pay_clock: i64) -> Chain {
        Chain {
            n: request(BROWSER, 5, 1_000, TA, "n1", 500),
            browser_error: error_in(BROWSER, 6, 1_150, TA, "n1", None, "CheckoutFailed"),
            s: span(API, 3, 1_010 + api_clock, TA, "s1", Some("n1"), "server", "error"),
            api_error: error_in(API, 2, 1_080 + api_clock, TA, "s1", Some("n1"), "PaymentError"),
            d: span(API, 1, 1_020 + api_clock, TA, "d1", Some("s1"), "client", "error"),
            s3: span(PAYMENTS, 2, 1_030 + pay_clock, TA, "p1", Some("d1"), "server", "error"),
            pay_error: error_in(PAYMENTS, 1, 1_040 + pay_clock, TA, "p1", Some("d1"), "CardVaultTimeout"),
        }
    }
    fn events(&self) -> Vec<&Ev> {
        vec![&self.n, &self.browser_error, &self.s, &self.api_error, &self.d, &self.s3, &self.pay_error]
    }
}

#[test]
fn a_browser_error_is_traced_to_the_failing_dependency_across_three_runtimes() {
    let c = Chain::new(0, 0);
    let g = graph(&c.events());

    // Request → handling, twice, by trace parentage.
    for (from, to) in [(&c.n, &c.s), (&c.d, &c.s3)] {
        let e = edge(&g, from, to).expect("triggered edge");
        assert_eq!((e.kind(), e.rule.id, e.strength()), (Kind::Triggered, "trace_parent", Strength::Proven));
        assert_eq!(e.basis["trace_id"], TA);
        assert!(e.refs.contains(&format!("event:{}", from.event_id)) && e.refs.contains(&format!("event:{}", to.event_id)), "{:?}", e.refs);
    }
    // Events are part of the span they ran in; the client span is nested in the handling.
    assert_eq!(edge(&g, &c.api_error, &c.s).unwrap().rule.id, "span_id");
    assert_eq!(edge(&g, &c.browser_error, &c.n).unwrap().rule.id, "span_id");
    assert_eq!(edge(&g, &c.d, &c.s).unwrap().rule.id, "span_nesting");

    // The failure travels up: payments error → the failed call → the API error → the browser error.
    let hop = |a: &Ev, b: &Ev| {
        let e = edge(&g, a, b).unwrap_or_else(|| panic!("no edge {} → {}", label(a), label(b)));
        (e.kind(), e.rule.id, e.strength())
    };
    assert_eq!(hop(&c.pay_error, &c.d), (Kind::CausedFailure, "span_parentage", Strength::Proven));
    assert_eq!(hop(&c.d, &c.api_error), (Kind::CausedFailure, "span_parentage", Strength::Proven));
    assert_eq!(hop(&c.api_error, &c.browser_error), (Kind::CausedFailure, "span_parentage", Strength::Proven));
    assert!(kinds(&g, Kind::Preceded).is_empty(), "everything here is linked by ids: no correlation edge is needed");

    // From the browser error: one root candidate, the payments error, proven; three hops.
    let a = g.analyze(node(&g, &c.browser_error));
    assert_eq!(labels(&a["root_candidates"]), ["CardVaultTimeout: CardVaultTimeout happened"]);
    let root = &a["root_candidates"][0];
    assert_eq!((root["strength"].as_str(), root["distance"].as_u64(), root["is_focus"].as_bool()), (Some("proven"), Some(3), Some(false)));
    assert_eq!(root["path"].as_array().unwrap().len(), 3);
    assert_eq!(a["hops"].as_array().unwrap().len(), 3);
    assert!(a["hops"].as_array().unwrap().iter().all(|h| h["strength"] == "proven" && h["kind"] == "caused_failure"));
    assert_eq!(a["consequences"], json!([]));
    assert_eq!(a["unlinked"], json!([]));
    // Where the work came from: the browser request that the error is part of has no origin above it.
    assert_eq!(a["origin"], json!([]));

    // From the payments error: the same chain read downwards, with the direction intact.
    let down = g.analyze(node(&g, &c.pay_error));
    assert_eq!(down["root_candidates"][0]["is_focus"], true);
    assert_eq!(
        labels(&down["consequences"]),
        ["client d1", "PaymentError: PaymentError happened", "CheckoutFailed: CheckoutFailed happened"],
        "nearest first: the failed call, the API error, the browser error"
    );
    assert_eq!(down["origin"].as_array().unwrap().iter().map(|o| o["kind"].as_str().unwrap()).collect::<Vec<_>>(), ["triggered", "triggered"]);

    // The rollup pairs are error → nearest error: payments → API (through the failed call), API → browser.
    let pairs: Vec<(Uuid, Uuid, Strength, usize)> = g.error_pairs().into_iter().map(|(a, b, s, _, d)| (a, b, s, d)).collect();
    assert_eq!(pairs.len(), 2);
    assert!(pairs.contains(&(c.pay_error.event_id, c.api_error.event_id, Strength::Proven, 1)));
    assert!(pairs.contains(&(c.api_error.event_id, c.browser_error.event_id, Strength::Proven, 0)));
}

#[test]
fn skewed_clocks_neither_create_nor_remove_nor_reverse_an_edge() {
    let straight = graph(&Chain::new(0, 0).events());
    // API clock five minutes behind, payments clock two hours ahead: every server timestamp is
    // on the "wrong" side of the browser's.
    let skewed_chain = Chain::new(-300_000, 7_200_000);
    let skewed = graph(&skewed_chain.events());

    let shape = |g: &Graph| {
        let mut e: Vec<(&str, &str, String, String)> =
            g.edges.iter().map(|e| (e.kind().as_str(), e.rule.id, g.nodes[e.from].label.clone(), g.nodes[e.to].label.clone())).collect();
        e.sort();
        e
    };
    assert_eq!(shape(&straight), shape(&skewed), "the edge set depends on identifiers only");

    let a = skewed.analyze(node(&skewed, &skewed_chain.browser_error));
    assert_eq!(labels(&a["root_candidates"]), ["CardVaultTimeout: CardVaultTimeout happened"]);
    assert_eq!(a["root_candidates"][0]["strength"], "proven");
    // The disagreement is reported on the two links between runtimes, and only reported.
    assert_eq!(gap_kinds(&straight), Vec::<GapKind>::new());
    assert_eq!(gap_kinds(&skewed), [GapKind::ClockSkew]);
    assert_eq!(skewed.gaps.len(), 2);
    let trigger = edge(&skewed, &skewed_chain.n, &skewed_chain.s).unwrap();
    assert_eq!((trigger.basis["clock_skew_ms"].as_i64(), trigger.basis["order_basis"].as_str()), (Some(-299_990), Some("link")));
    assert!(skewed.gaps[0].message.contains("order is taken from the trace link, not from the timestamps"), "{}", skewed.gaps[0].message);
}

#[test]
fn failures_in_the_same_window_without_shared_ids_are_correlation_at_most() {
    let session = Some(Uuid::from_u128(900));
    // A request that carried no trace context fails; the app throws right after. Nothing joins them.
    let failed_request = Ev { trace_id: None, span_id: None, session_id: session, ..request(BROWSER, 7, 1_000, TA, "n", 502) };
    let error = Ev { session_id: session, ..lone_error(BROWSER, 8, 1_020, "RenderFailed") };
    // A backend error at the same moment, even carrying the same session id: another runtime.
    let backend = Ev { session_id: session, ..lone_error(API, 1, 1_010, "QueueDown") };
    let g = graph(&[&failed_request, &error, &backend]);

    let preceded = kinds(&g, Kind::Preceded);
    assert_eq!(preceded.len(), 1, "one runtime, one adjacency");
    let p = preceded[0];
    assert_eq!((p.from, p.to), (node(&g, &failed_request), node(&g, &error)));
    assert_eq!((p.strength(), p.rule.id), (Strength::CorrelationOnly, "temporal_adjacency"));
    assert_eq!((p.basis["shared"].as_str(), p.basis["order_by"].as_str()), (Some("session_id"), Some("sequence")));
    // No other edge between failures exists at all.
    assert!(
        g.edges.iter().all(|e| matches!(e.kind(), Kind::Preceded | Kind::PartOf | Kind::ObservedIn)),
        "{:?}",
        g.edges.iter().map(|e| e.rule.id).collect::<Vec<_>>()
    );

    // The analysis does not walk the correlation edge: the error is its own root, the request
    // and the backend error are "also happened".
    let a = g.analyze(node(&g, &error));
    assert_eq!(a["root_candidates"].as_array().unwrap().len(), 1);
    assert_eq!((a["root_candidates"][0]["is_focus"].as_bool(), a["root_candidates"][0]["strength"].is_null()), (Some(true), true));
    assert_eq!(a["upstream"], json!([]));
    assert_eq!(a["consequences"], json!([]));
    let unlinked = a["unlinked"].as_array().unwrap();
    assert_eq!(unlinked.len(), 2);
    let by_label = |needle: &str| unlinked.iter().find(|u| u["label"].as_str().unwrap().contains(needle)).unwrap();
    let request_entry = by_label("/api/pay");
    assert_eq!((request_entry["relation"].as_str(), request_entry["strength"].as_str()), (Some("correlation_only"), Some("correlation_only")));
    assert_eq!(request_entry["edge"], json!(p.reference()));
    let backend_entry = by_label("QueueDown");
    assert_eq!((backend_entry["relation"].as_str(), backend_entry["order_known"].as_bool()), (Some("unproven"), Some(false)));
    assert!(backend_entry["strength"].is_null() && backend_entry["edge"].is_null());
    assert_eq!(a["unlinked_with_unknown_order"], 1);
    // Nothing reaches the cross-issue rollup.
    assert!(g.error_pairs().is_empty());
    // The request that could not be followed is called out.
    assert!(g.gaps.iter().any(|x| x.kind == GapKind::RequestNotPropagated && x.message.contains("carried no trace context")));
}

#[test]
fn a_retried_job_is_one_job_with_attempts_not_a_chain_of_causes() {
    let job = |n: i64, execution: &str| json!({ "queue_namespace": "bull:mail", "job_id": "42", "job_name": "send", "execution_id": execution, "attempt": n, "max_attempts": 3 });
    let attempt = |seq: i64, ms: i64, id: &str, n: i64, status: &str| Ev {
        attrs: job(n, "42@1700").as_object().unwrap().clone(),
        ..span(WORKER, seq, ms, TA, id, Some("s1"), "consumer", status)
    };
    // The request that enqueued the job failed too, for its own reasons.
    let s = span(API, 2, 1_000, TA, "s1", None, "server", "error");
    let request_error = error_in(API, 1, 1_005, TA, "s1", None, "ValidationError");
    let (j1, j2, j3) = (attempt(2, 5_000, "j1", 1, "error"), attempt(4, 9_000, "j2", 2, "error"), attempt(5, 15_000, "j3", 3, "ok"));
    let e1 = Ev {
        mechanism: Some("bullmq".into()),
        attrs: job(1, "42@1700").as_object().unwrap().clone(),
        ..error_in(WORKER, 1, 5_050, TA, "j1", Some("s1"), "SmtpTimeout")
    };
    let e2 = Ev {
        mechanism: Some("bullmq".into()),
        attrs: job(2, "42@1700").as_object().unwrap().clone(),
        ..error_in(WORKER, 3, 9_050, TA, "j2", Some("s1"), "SmtpTimeout")
    };
    // The same job id run again by hand later: another execution.
    let rerun = Ev { attrs: job(1, "42@1900").as_object().unwrap().clone(), ..span(WORKER, 9, 90_000, TA, "j9", Some("s1"), "consumer", "ok") };
    let g = graph(&[&s, &request_error, &j1, &j2, &j3, &e1, &e2, &rerun]);
    assert!(g.gaps.is_empty(), "{:?}", g.gaps);

    // Data of SDKs before the opaque execution id: two executions whose ids were redacted to
    // the same text are NOT one job retried.
    let redacted =
        |seq: i64, id: &str, n: i64| Ev { attrs: job(n, "42@[card]").as_object().unwrap().clone(), ..span(WORKER, seq, 0, TB, id, None, "consumer", "error") };
    let scrubbed = graph(&[&redacted(1, "r1", 1), &redacted(2, "r2", 2)]);
    assert!(kinds(&scrubbed, Kind::Retried).is_empty());
    assert!(gap_kinds(&scrubbed).contains(&GapKind::JobIdentityRedacted));

    // Current SDKs: the execution id is opaque and complete by itself. The job id is the
    // application's text and was redacted here — the attempts are still one execution, and a
    // second job redacted to the same text is still another one.
    let opaque = |seq: i64, id: &str, execution: char, n: i64| {
        let attrs =
            json!({ "queue_namespace": "bull:mail", "job_id": "[phone]", "execution_id": format!("ex1{}", execution.to_string().repeat(32)), "attempt": n });
        Ev { attrs: attrs.as_object().unwrap().clone(), ..span(WORKER, seq, 0, TB, id, None, "consumer", "error") }
    };
    let (o1, o2, other) = (opaque(1, "o1", 'c', 1), opaque(2, "o2", 'c', 2), opaque(3, "o3", 'd', 2));
    let current = graph(&[&o1, &o2, &other]);
    assert!(!gap_kinds(&current).contains(&GapKind::JobIdentityRedacted));
    assert_eq!(kinds(&current, Kind::Retried).len(), 1);
    let retried = edge(&current, &o1, &o2).unwrap();
    assert_eq!((retried.rule.id, retried.strength()), ("job_attempt_identity", Strength::Proven));
    assert!(edge(&current, &o1, &other).is_none());

    let enqueued = kinds(&g, Kind::Enqueued);
    assert_eq!(enqueued.len(), 4);
    assert!(enqueued.iter().all(|e| e.from == node(&g, &s) && e.rule.id == "job_trace_parent" && e.strength() == Strength::Proven));
    let mut attempts: Vec<(String, i64)> =
        enqueued.iter().map(|e| (e.basis["job"]["execution_id"].as_str().unwrap().to_string(), e.basis["job"]["attempt"].as_i64().unwrap())).collect();
    attempts.sort();
    assert_eq!(attempts, [("42@1700".to_string(), 1), ("42@1700".to_string(), 2), ("42@1700".to_string(), 3), ("42@1900".to_string(), 1)]);

    let retried = kinds(&g, Kind::Retried);
    assert_eq!(retried.len(), 2, "1 → 2 → 3 of one execution; the re-run is not a retry");
    assert_eq!((edge(&g, &j1, &j2).unwrap().rule.id, edge(&g, &j2, &j3).unwrap().rule.id), ("job_attempt_identity", "job_attempt_identity"));

    // No failure crosses the queue: the job's errors did not fail the request, the request's
    // error did not fail the job, and one attempt's error did not cause the next attempt's.
    assert!(kinds(&g, Kind::CausedFailure).is_empty(), "{:?}", kinds(&g, Kind::CausedFailure).iter().map(|e| &e.basis).collect::<Vec<_>>());
    assert!(g.error_pairs().is_empty());

    let a = g.analyze(node(&g, &e2));
    assert_eq!(a["root_candidates"][0]["is_focus"], true);
    assert_eq!(a["upstream"], json!([]));
    // The earlier attempt is named for what it is; the request's error is unproven context.
    let unlinked = a["unlinked"].as_array().unwrap();
    let relation = |needle: &str| {
        unlinked.iter().find(|u| u["nodes"].as_array().unwrap().iter().any(|n| n.as_str().unwrap().contains(needle))).unwrap()["relation"].clone()
    };
    assert_eq!(relation(":j1"), "another_attempt_of_the_same_job");
    assert_eq!(relation(":s1"), "unproven");
    // Where the work came from is known and proven: enqueued by the request's handling.
    let origin = a["origin"].as_array().unwrap();
    assert_eq!(origin.len(), 1);
    assert_eq!(
        (origin[0]["kind"].as_str(), origin[0]["strength"].as_str(), origin[0]["basis"]["job"]["attempt"].as_i64()),
        (Some("enqueued"), Some("proven"), Some(2))
    );
}

#[test]
fn a_job_without_trace_context_says_its_producer_is_unknown() {
    let orphan = span(WORKER, 1, 0, TB, "j1", None, "consumer", "error");
    let g = graph(&[&orphan]);
    assert!(kinds(&g, Kind::Enqueued).is_empty());
    assert_eq!(gap_kinds(&g), [GapKind::JobWithoutProducer]);
    let a = g.analyze(node(&g, &orphan));
    assert!(a["root_candidates"][0]["why_the_chain_ends_here"].as_str().unwrap().contains("carries no trace context of its producer"));
}

#[test]
fn two_concurrent_requests_in_one_session_keep_their_own_causes() {
    let session = Some(Uuid::from_u128(901));
    let with_session = |e: Ev| Ev { session_id: session, ..e };
    // Request A and request B overlap in time; both fail; each has its own trace.
    let a_req = with_session(request(BROWSER, 10, 1_000, TA, "na", 500));
    let b_req = with_session(request(BROWSER, 11, 1_005, TB, "nb", 500));
    let a_handling = span(API, 2, 1_010, TA, "sa", Some("na"), "server", "error");
    let b_handling = span(API, 4, 1_012, TB, "sb", Some("nb"), "server", "error");
    let a_error = error_in(API, 1, 1_020, TA, "sa", Some("na"), "StockError");
    let b_error = error_in(API, 3, 1_022, TB, "sb", Some("nb"), "TaxError");
    // The app reports the failure of request A, with A's ids.
    let ui_error = with_session(error_in(BROWSER, 12, 1_200, TA, "na", None, "CartFailed"));
    let g = graph(&[&a_req, &b_req, &a_handling, &b_handling, &a_error, &b_error, &ui_error]);

    let a = g.analyze(node(&g, &ui_error));
    assert_eq!(labels(&a["root_candidates"]), ["StockError: StockError happened"]);
    assert_eq!(a["root_candidates"][0]["strength"], "proven");
    let upstream = labels(&a["upstream"]);
    assert!(!upstream.iter().any(|l| l.contains("TaxError")), "request B's failure is not a cause of A's: {upstream:?}");
    assert!(edge(&g, &b_error, &ui_error).is_none());

    // B's failure is there, as something that also happened; its own cause is one step away.
    let unlinked = a["unlinked"].as_array().unwrap();
    assert_eq!(unlinked.len(), 2, "request B (with nothing recorded in it) and its backend error: {unlinked:?}");
    let b_side = unlinked.iter().find(|u| u["nodes"].as_array().unwrap().contains(&json!(format!("span:{TB}:nb")))).unwrap();
    assert_eq!(b_side["relation"], "correlation_only", "B failed right before the UI error in the same runtime: adjacency, labelled");
    assert_eq!(labels(&b_side["its_root_candidates"]), ["TaxError: TaxError happened"]);
    assert!(unlinked.iter().all(|u| u["relation"] != "another_attempt_of_the_same_job"));

    // The rollup links CartFailed to StockError only.
    let pairs = g.error_pairs();
    assert_eq!(pairs.len(), 1);
    assert_eq!((pairs[0].0, pairs[0].1), (a_error.event_id, ui_error.event_id));
}

#[test]
fn a_request_nothing_answered_for_ends_the_chain_with_a_reason() {
    let n = request(BROWSER, 1, 0, TA, "n1", 500);
    let ui_error = error_in(BROWSER, 2, 150, TA, "n1", None, "CheckoutFailed");
    let g = graph(&[&n, &ui_error]);
    assert_eq!(gap_kinds(&g), [GapKind::NoBackendHandling]);
    let message = &g.gaps[0].message;
    assert!(message.starts_with("The browser request POST /api/pay → 500 has no matching backend handling — the called service is not instrumented, or its telemetry was dropped or sampled out."), "{message}");

    let a = g.analyze(node(&g, &ui_error));
    assert_eq!(a["root_candidates"][0]["is_focus"], true);
    assert_eq!(a["root_candidates"][0]["why_the_chain_ends_here"].as_str(), Some(message.as_str()));

    // A successful request without a stored handling is not a gap worth a warning.
    let fine = graph(&[&request(BROWSER, 1, 0, TA, "n1", 200)]);
    assert!(fine.gaps.is_empty());
    // If the trace was not loaded completely, the absence proves nothing and is not claimed.
    let mut partial = Partial { truncated_traces: HashSet::from([TA.to_string()]), ..Default::default() };
    let cut = build(vec![n.clone(), ui_error.clone()], &partial);
    assert_eq!(gap_kinds(&cut), [GapKind::TraceTruncated]);
    // …unless the loader asked for this request's children by id and found none.
    partial.children_loaded.insert((TA.to_string(), "n1".to_string()));
    let asked = build(vec![n.clone(), ui_error.clone()], &partial);
    assert_eq!(gap_kinds(&asked), [GapKind::NoBackendHandling, GapKind::TraceTruncated]);
}

/// What the browser and mobile SDKs send since they stamp an error with the request it came
/// from (ADR 0011 addendum 1): the error carries the request's own trace and span id — no
/// parent — and every request is a span, sent or not.
#[test]
fn an_error_stamped_with_its_request_is_proven_part_of_it_and_takes_the_backend_failure_as_its_cause() {
    let n = request(BROWSER, 1, 0, TA, "n1", 500);
    let ui_error = Ev { mechanism: Some("unhandledrejection".into()), handled: Some(false), ..error_in(BROWSER, 2, 150, TA, "n1", None, "TRPCClientError") };
    let handling = span(API, 2, 20, TA, "s1", Some("n1"), "server", "error");
    let api_error = Ev { handled: Some(false), ..error_in(API, 1, 60, TA, "s1", Some("n1"), "LedgerError") };
    // In the same tick of the same session the app throws something else, and a second request
    // fails: nothing names a request on that error.
    let other_request = request(BROWSER, 3, 160, TB, "n2", 500);
    let unrelated = lone_error(BROWSER, 4, 170, "RenderFailed");
    let session = Some(Uuid::from_u128(77));
    let in_session = |e: &Ev| Ev { session_id: session, ..e.clone() };
    let (n, ui_error, other_request, unrelated) = (in_session(&n), in_session(&ui_error), in_session(&other_request), in_session(&unrelated));
    let g = graph(&[&n, &ui_error, &handling, &api_error, &other_request, &unrelated]);

    // browser error → client request → server handling → server error, every hop proven.
    let member = edge(&g, &ui_error, &n).unwrap();
    assert_eq!((member.kind(), member.rule.id, member.strength()), (Kind::PartOf, "span_id", Strength::Proven));
    let triggered = edge(&g, &n, &handling).unwrap();
    assert_eq!((triggered.kind(), triggered.rule.id, triggered.strength()), (Kind::Triggered, "trace_parent", Strength::Proven));
    let in_handling = edge(&g, &api_error, &handling).unwrap();
    assert_eq!((in_handling.kind(), in_handling.strength()), (Kind::PartOf, Strength::Proven));
    let cause = edge(&g, &api_error, &ui_error).unwrap();
    assert_eq!((cause.kind(), cause.rule.id, cause.strength()), (Kind::CausedFailure, "span_parentage", Strength::Proven));
    let a = g.analyze(node(&g, &ui_error));
    assert_eq!(labels(&a["root_candidates"]), ["LedgerError: LedgerError happened"]);
    assert_eq!(a["root_candidates"][0]["strength"], "proven");
    assert_eq!(g.error_pairs().iter().map(|p| (p.0, p.1, p.2)).collect::<Vec<_>>(), [(api_error.event_id, ui_error.event_id, Strength::Proven)]);

    // The unrelated error is joined to nothing but by adjacency, which is never a cause.
    assert!(edge(&g, &unrelated, &other_request).is_none() && edge(&g, &unrelated, &n).is_none());
    assert!(g.edges.iter().filter(|e| e.from == node(&g, &unrelated) || e.to == node(&g, &unrelated)).all(|e| {
        e.kind() == Kind::Preceded && e.strength() == Strength::CorrelationOnly || matches!(e.kind(), Kind::PartOf | Kind::ObservedIn) && e.rule.id != "span_id"
    }));
    let b = g.analyze(node(&g, &unrelated));
    assert_eq!(b["root_candidates"][0]["is_focus"], true);
}

#[test]
fn a_request_whose_ids_were_never_sent_is_linked_to_its_error_and_says_why_no_backend_is() {
    let third_party = |seq: i64, span: &str, propagated: Value| {
        let mut r = request(BROWSER, seq, 0, TA, span, 0);
        r.attrs = json!({ "method": "GET", "host": "[external]", "status_code": 0, "trace_propagated": propagated }).as_object().unwrap().clone();
        r
    };
    let n = third_party(1, "n1", json!(false));
    let ui_error = error_in(BROWSER, 2, 150, TA, "n1", None, "TypeError");
    let g = graph(&[&n, &ui_error]);
    // The link between the error and its request holds without any backend…
    let member = edge(&g, &ui_error, &n).unwrap();
    assert_eq!((member.kind(), member.rule.id, member.strength()), (Kind::PartOf, "span_id", Strength::Proven));
    assert!(kinds(&g, Kind::Preceded).is_empty(), "one failure, not two next to each other");
    // …and the chain ends with the true reason: the ids never left the browser.
    assert_eq!(gap_kinds(&g), [GapKind::RequestNotPropagated]);
    let a = g.analyze(node(&g, &ui_error));
    let why = a["root_candidates"][0]["why_the_chain_ends_here"].as_str().unwrap();
    assert!(why.starts_with("The browser request GET [external] → 0 carried no trace context"), "{why}");
    // Only the SDK's explicit `false` says so: anything else is a request that was sent with its ids.
    let sent = third_party(1, "n1", json!("false"));
    assert_eq!(gap_kinds(&graph(&[&sent, &ui_error])), [GapKind::NoBackendHandling]);
}

#[test]
fn spans_that_were_not_received_still_link_through_the_ids_their_events_carry() {
    // Spans sampled out, errors kept: the API error still names its span and that span's parent.
    let n = request(BROWSER, 1, 0, TA, "n1", 500);
    let ui_error = error_in(BROWSER, 2, 150, TA, "n1", None, "CheckoutFailed");
    let api_error = error_in(API, 1, 60, TA, "s1", Some("n1"), "PaymentError");
    let g = graph(&[&n, &ui_error, &api_error]);

    let e = edge(&g, &api_error, &ui_error).expect("linked through the unreceived span");
    assert_eq!((e.rule.id, e.strength()), ("span_parentage", Strength::Proven));
    assert_eq!((e.basis["source_span_status"].as_str(), e.basis["surfaced_in_span_id"].as_str()), (Some("not_received"), Some("n1")));
    let virtual_span = g.nodes.iter().find(|x| x.id == format!("span:{TA}:s1")).unwrap();
    assert!(!virtual_span.observed && virtual_span.failed.is_none());
    assert_eq!(gap_kinds(&g), [GapKind::SpanNotReceived]);
    // The request has a child now: no "no backend handling" claim.
    assert!(!g.gaps.iter().any(|x| x.kind == GapKind::NoBackendHandling));

    // A HANDLED error in an unreceived span: the ids connect it, nothing says the handling failed.
    let handled = Ev { handled: Some(true), ..api_error.clone() };
    let g = graph(&[&n, &ui_error, &handled]);
    let e = edge(&g, &handled, &ui_error).unwrap();
    assert_eq!((e.rule.id, e.strength()), ("span_parentage_unverified_hop", Strength::Inferred));
    let a = g.analyze(node(&g, &ui_error));
    assert_eq!((a["root_candidates"][0]["strength"].as_str(), a["hops"][0]["strength"].as_str()), (Some("inferred"), Some("inferred")));

    // The browser request itself is missing: the API error is where the evidence starts, and says why.
    let g = graph(&[&api_error]);
    assert_eq!(gap_kinds(&g), [GapKind::MissingParent, GapKind::SpanNotReceived]);
    let a = g.analyze(node(&g, &api_error));
    assert!(a["root_candidates"][0]["why_the_chain_ends_here"].as_str().unwrap().contains("references parent span n1, which was not received"));
}

#[test]
fn a_hop_that_was_not_observed_failing_makes_the_link_an_inference() {
    // failing call → a span that ended ok → the handling in which an error surfaced.
    let s = span(API, 4, 0, TA, "s1", None, "server", "error");
    let api_error = error_in(API, 3, 90, TA, "s1", None, "PaymentError");
    let middle = span(API, 2, 10, TA, "m1", Some("s1"), "internal", "ok");
    let call = span(API, 1, 20, TA, "d1", Some("m1"), "client", "error");
    let g = graph(&[&s, &api_error, &middle, &call]);
    let e = edge(&g, &call, &api_error).unwrap();
    assert_eq!((e.kind(), e.rule.id, e.strength()), (Kind::CausedFailure, "span_parentage_unverified_hop", Strength::Inferred));
    assert_eq!((e.basis["spans_between"].clone(), e.basis["spans_between_status"].clone()), (json!(["m1"]), json!(["ok"])));
    let pairs = g.error_pairs();
    assert!(pairs.is_empty(), "the failed call is not an error report: nothing for the cross-issue rollup");
}

#[test]
fn a_call_that_began_after_the_error_was_recorded_is_not_its_cause() {
    let s = span(API, 9, 0, TA, "s1", None, "server", "error");
    let api_error = error_in(API, 1, 100, TA, "s1", None, "PaymentError");
    // A cleanup call made in the error handler, 400 ms after the error was captured; it fails too.
    let cleanup = span(API, 2, 500, TA, "d1", Some("s1"), "client", "error");
    let g = graph(&[&s, &api_error, &cleanup]);
    assert!(edge(&g, &cleanup, &api_error).is_none());
    // It did contribute to the handling ending in error: that much parentage proves.
    // (next to the nesting edge that joins the same two spans)
    let causes = kinds(&g, Kind::CausedFailure);
    assert_eq!(causes.len(), 1);
    assert_eq!((causes[0].from, causes[0].to, causes[0].strength()), (node(&g, &cleanup), node(&g, &s), Strength::Proven));
    // The same call in ANOTHER runtime's clock cannot be excluded by time.
    let remote_cleanup = Ev { runtime_id: Some(Uuid::from_u128(PAYMENTS)), ..cleanup.clone() };
    let g = graph(&[&s, &api_error, &remote_cleanup]);
    assert!(edge(&g, &remote_cleanup, &api_error).is_some());
}

#[test]
fn an_echoed_request_id_links_two_traces_and_an_ambiguous_one_links_nothing() {
    let rid = Some("req-7f3a".to_string());
    // No traceparent reached the server: its handling started a trace of its own.
    let n = Ev { request_id: rid.clone(), ..request(BROWSER, 1, 0, TA, "n1", 500) };
    let s = Ev { request_id: rid.clone(), ..span(API, 2, 10, TB, "s1", None, "server", "error") };
    let api_error = Ev { request_id: rid.clone(), ..error_in(API, 1, 20, TB, "s1", None, "PaymentError") };
    // The app attached the request id of the failed response to the error it threw.
    let ui_error = Ev { request_id: rid.clone(), ..lone_error(BROWSER, 2, 150, "CheckoutFailed") };
    let g = graph(&[&n, &s, &api_error, &ui_error]);

    let trigger = edge(&g, &n, &s).unwrap();
    assert_eq!((trigger.kind(), trigger.rule.id, trigger.strength()), (Kind::Triggered, "request_id_echo", Strength::Proven));
    assert_eq!(trigger.basis["request_id"], "req-7f3a");
    assert_eq!(edge(&g, &ui_error, &n).unwrap().rule.id, "request_id_local");
    let e = edge(&g, &api_error, &ui_error).unwrap();
    assert_eq!((e.kind(), e.strength()), (Kind::CausedFailure, Strength::Proven));
    assert!(g.gaps.is_empty(), "{:?}", g.gaps);

    // The client retried with the same id: two requests, one id. It no longer identifies a request.
    let retry = Ev { request_id: rid.clone(), ..request(BROWSER, 3, 300, "cccccccccccccccccccccccccccccccc", "n2", 500) };
    let g = graph(&[&n, &retry, &s, &api_error, &ui_error]);
    assert!(kinds(&g, Kind::Triggered).is_empty());
    assert!(kinds(&g, Kind::CausedFailure).is_empty());
    assert!(gap_kinds(&g).contains(&GapKind::AmbiguousRequestId));
    assert!(g.gaps.iter().any(|x| x.message.contains("matches 2 request(s) and 1 handling(s)")), "{:?}", g.gaps);
}

#[test]
fn one_error_on_several_paths_is_joined_by_capture_id_and_digest() {
    // A job's last attempt fails; the worker listener records "retries exhausted" pointing at it.
    let job_error = Ev { capture_id: Some("cap-1".into()), ..lone_error(WORKER, 1, 0, "SmtpTimeout") };
    let exhausted = Ev {
        name: Some("bullmq.job.retries_exhausted".into()),
        outcome: Some("error".into()),
        ref_capture_id: Some("cap-1".into()),
        ..base("domain", WORKER, 2, 10)
    };
    let g = graph(&[&job_error, &exhausted]);
    let e = edge(&g, &job_error, &exhausted).unwrap();
    assert_eq!((e.kind(), e.rule.id, e.strength(), e.directed), (Kind::SameErrorObserved, "capture_id_reference", Strength::Proven, true));
    assert_eq!(labels(&g.analyze(node(&g, &exhausted))["root_candidates"]), ["SmtpTimeout: SmtpTimeout happened"]);

    // A server render error and the browser boundary that saw its digest.
    let digest = Some("2971158".to_string());
    let server = Ev { digest: digest.clone(), mechanism: Some("next_request".into()), ..lone_error(API, 1, 0, "RenderError") };
    let observed =
        Ev { name: Some("next.server_error.observed".into()), outcome: Some("error".into()), digest: digest.clone(), ..base("domain", BROWSER, 4, 999_000) };
    let g = graph(&[&server, &observed]);
    let e = edge(&g, &server, &observed).unwrap();
    assert_eq!((e.kind(), e.rule.id, e.strength()), (Kind::SameErrorObserved, "error_digest", Strength::Proven));
    let a = g.analyze(node(&g, &server));
    assert_eq!(labels(&a["consequences"]), ["next.server_error.observed"]);
    assert_eq!(a["consequences"][0]["platform"], "web");

    // The same error rendered twice: the digest no longer says which occurrence the browser saw.
    let again = Ev { event_id: Uuid::now_v7(), received_at: Some(at(998_000)), ..server.clone() };
    let g = graph(&[&server, &again, &Ev { received_at: Some(at(998_500)), ..observed.clone() }]);
    let digest_edges = kinds(&g, Kind::SameErrorObserved);
    assert_eq!(digest_edges.len(), 1);
    assert_eq!((digest_edges[0].rule.id, digest_edges[0].strength()), ("error_digest_occurrence_unknown", Strength::Inferred));
    assert_eq!(digest_edges[0].from, node(&g, &again), "closest by server receive time");
    assert_eq!(
        (digest_edges[0].basis["server_reports_with_digest"].as_i64(), digest_edges[0].basis["server_reports_one_issue"].as_bool()),
        (Some(2), Some(true))
    );

    // Two reports of one thrown error with no cause chain to order them: one failure, not two.
    let twin = Ev { event_id: Uuid::now_v7(), sequence: Some(3), ..job_error.clone() };
    let g = graph(&[&job_error, &twin]);
    let same = kinds(&g, Kind::SameErrorObserved);
    assert_eq!((same.len(), same[0].directed, same[0].rule.id), (1, false, "capture_id"));
    assert_eq!(g.units.len(), 1);
    assert!(g.error_pairs().is_empty());
}

#[test]
fn a_wrapped_error_points_at_what_it_wraps() {
    let inner = Ev { capture_id: Some("cap-9".into()), ..lone_error(API, 1, 0, "DbTimeout") };
    let wrapper = Ev {
        capture_id: Some("cap-9".into()),
        exceptions: vec![Exc { ty: Some("CheckoutError".into()), message: Some("payment failed".into()) }, inner.exceptions[0].clone()],
        issue_id: Some(Uuid::from_u128(5)),
        ..lone_error(API, 2, 5, "CheckoutError")
    };
    let g = graph(&[&wrapper, &inner]);
    let e = edge(&g, &inner, &wrapper).unwrap();
    assert_eq!((e.kind(), e.rule.id, e.strength()), (Kind::CausedFailure, "capture_cause_chain", Strength::Proven));
    assert_eq!(g.error_pairs().len(), 1);

    // No capture id, same trace: the cause chain alone is an inference.
    let in_trace = |e: &Ev| Ev { capture_id: None, trace_id: Some(TA.into()), ..e.clone() };
    let (inner, wrapper) = (in_trace(&inner), in_trace(&wrapper));
    let g = graph(&[&wrapper, &inner]);
    let e = edge(&g, &inner, &wrapper).unwrap();
    assert_eq!((e.rule.id, e.strength()), ("cause_chain_match", Strength::Inferred));
    // No capture id and nothing shared: the same words in two places are not a link.
    let elsewhere = Ev { trace_id: Some(TB.into()), ..inner.clone() };
    let g = graph(&[&wrapper, &elsewhere]);
    assert!(kinds(&g, Kind::CausedFailure).is_empty());
}

#[test]
fn the_output_is_bounded_and_the_cut_keeps_the_causal_chain() {
    let c = Chain::new(0, 0);
    let mut events: Vec<Ev> = c.events().into_iter().cloned().collect();
    // 600 successful spans under the API handling: a large, mostly healthy trace.
    for i in 0..600 {
        events.push(span(API, 100 + i, 1_011 + i, TA, &format!("ok{i}"), Some("s1"), "internal", "ok"));
    }
    let g = build(events, &Partial::default());
    assert!(g.nodes.len() > 600);
    let focus = node(&g, &c.browser_error);
    let (data, omitted_nodes, omitted_edges) = g.to_json(&[focus], 25);
    let nodes = data["nodes"].as_array().unwrap();
    let edges = data["edges"].as_array().unwrap();
    assert_eq!(nodes.len(), 25);
    assert!(edges.len() <= 75);
    assert_eq!(omitted_nodes, g.nodes.len() - 25);
    assert!(omitted_edges > 500);
    // Every node of the causal chain survived the cut, and so did its three edges.
    for ev in c.events() {
        assert!(nodes.iter().any(|n| n["event_id"] == json!(ev.event_id)), "{} was cut", label(ev));
    }
    assert_eq!(edges.iter().filter(|e| e["kind"] == "caused_failure").count(), 3);
    assert!(edges.iter().all(|e| nodes.iter().any(|n| n["id"] == e["from"]) && nodes.iter().any(|n| n["id"] == e["to"])), "no dangling edge");
    assert_eq!(nodes.iter().filter(|n| n["is_focus"] == true).count(), 1);
    // Uncut, every edge names its rule, its strength and evidence that resolves to stored events.
    let (full, none, _) = g.to_json(&[focus], 5_000);
    assert_eq!(none, 0);
    for e in full["edges"].as_array().unwrap() {
        assert!(e["ref"].as_str().unwrap().starts_with("edge:") && e["id"].as_str().unwrap().len() == 16);
        assert!(crate::causal::rules::RULES.iter().any(|r| r.id == e["rule"] && r.strength.as_str() == e["strength"] && r.kind.as_str() == e["kind"]));
        assert!(e["evidence_refs"].as_array().unwrap().iter().any(|r| r.as_str().unwrap().starts_with("event:")), "{e}");
    }
}

#[test]
fn edge_ids_are_stable_and_hostile_parent_cycles_end() {
    let c = Chain::new(0, 0);
    let ids = |g: &Graph| {
        let mut v: Vec<String> = g.edges.iter().map(|e| e.id.clone()).collect();
        v.sort();
        v
    };
    let forward = graph(&c.events());
    let mut reversed_input = c.events();
    reversed_input.reverse();
    assert_eq!(ids(&forward), ids(&graph(&reversed_input)), "the same events give the same edge ids in any load order");

    // Two failed spans naming each other as parent.
    let a = span(API, 1, 0, TA, "x1", Some("x2"), "internal", "error");
    let b = span(API, 2, 5, TA, "x2", Some("x1"), "internal", "error");
    let g = graph(&[&a, &b]);
    let analysis = g.analyze(node(&g, &a));
    assert_eq!(analysis["is_failure"], true);
    assert!(analysis["upstream"].as_array().unwrap().len() <= 1);
    // A span claiming to be its own parent, and a second event claiming an existing span id.
    let own = span(API, 3, 0, TB, "y1", Some("y1"), "server", "error");
    let twin = span(API, 4, 9, TB, "y1", None, "server", "ok");
    let g = graph(&[&own, &twin]);
    assert_eq!(g.nodes.iter().filter(|n| n.id.starts_with("span:")).count(), 1, "the first event stands for the span");
    assert_eq!(g.analyze(g.node_of_event(own.event_id).unwrap())["root_candidates"][0]["is_focus"], true);
}

#[test]
fn a_focus_that_did_not_fail_has_no_cause_but_keeps_its_origin() {
    let c = Chain::new(0, 0);
    let ok_child = span(PAYMENTS, 9, 1_031, TA, "ok1", Some("p1"), "internal", "ok");
    let mut events = c.events();
    events.push(&ok_child);
    let g = graph(&events);
    let a = g.analyze(node(&g, &ok_child));
    assert_eq!(a["is_failure"], false);
    assert_eq!(a["root_candidates"], json!([]));
    assert_eq!(a["origin"].as_array().unwrap().iter().map(|o| o["rule"].as_str().unwrap()).collect::<Vec<_>>(), ["trace_parent", "trace_parent"]);
}

#[test]
fn membership_and_release_edges_are_proven_facts_not_causes() {
    let op = Some(Uuid::from_u128(77));
    let session = Some(Uuid::from_u128(78));
    let started = Ev { name: Some("checkout.started".into()), operation_id: op, session_id: session, ..base("domain", BROWSER, 1, 0) };
    let failed =
        Ev { name: Some("checkout.failed".into()), operation_id: op, session_id: session, outcome: Some("error".into()), ..base("domain", BROWSER, 3, 90) };
    let error = Ev { operation_id: op, session_id: session, release: Some("web@2.0.0".into()), ..lone_error(BROWSER, 2, 80, "CardDeclined") };
    let g = graph(&[&started, &failed, &error]);
    let part_of: Vec<(&str, &str)> = kinds(&g, Kind::PartOf).iter().map(|e| (e.rule.id, g.nodes[e.to].ty)).collect();
    assert_eq!(part_of.iter().filter(|p| **p == ("operation_id", "operation")).count(), 3);
    assert_eq!(part_of.iter().filter(|p| **p == ("session_id", "session")).count(), 2, "failures only: the session node is context, not a hub");
    let observed = kinds(&g, Kind::ObservedIn);
    assert_eq!((observed.len(), g.nodes[observed[0].to].id.as_str()), (1, "release:web@2.0.0"));
    // The error and the failed result share an operation and are adjacent: that is `preceded`, nothing more.
    assert!(kinds(&g, Kind::CausedFailure).is_empty());
    let p = kinds(&g, Kind::Preceded);
    assert_eq!((p.len(), p[0].basis["shared"].as_str()), (1, Some("operation_id")));
    assert_eq!(g.analyze(node(&g, &failed))["root_candidates"][0]["is_focus"], true);
}

/// One HTTP request carrying several tRPC calls (an HTTP batch). Each call has its own span on
/// the server, and the browser error of each call names its call (`procedure_path`, ADR 0025).
struct Batch {
    n: Ev,
    handling: Ev,
    calls: Vec<(Ev, Option<Ev>)>,
    ui: Vec<Ev>,
}

fn with_path(mut ev: Ev, path: &str) -> Ev {
    ev.attrs.insert("procedure_path".into(), json!(path));
    ev
}

/// `calls`: (procedure path, does it fail on the server, does the browser report it).
fn batch(calls: &[(&str, bool, bool)]) -> Batch {
    let n = request(BROWSER, 1, 0, TA, "n1", 207);
    let handling = span(API, 100, 5, TA, "s1", Some("n1"), "server", "ok");
    let mut out = Vec::new();
    let mut ui = Vec::new();
    for (i, (path, fails, reported)) in calls.iter().enumerate() {
        let id = format!("p{i}");
        let i = i64::try_from(i).unwrap();
        let call = with_path(span(API, 10 + i, 10 + i, TA, &id, Some("s1"), "internal", if *fails { "error" } else { "ok" }), path);
        let err = fails.then(|| with_path(error_in(API, 20 + i, 20 + i, TA, &id, Some("s1"), &format!("ServerError{i}")), path));
        out.push((call, err));
        if *reported {
            ui.push(with_path(error_in(BROWSER, 2 + i, 150 + i, TA, "n1", None, &format!("TRPCClientError{i}")), path));
        }
    }
    Batch { n, handling, calls: out, ui }
}

impl Batch {
    fn events(&self) -> Vec<&Ev> {
        let mut v = vec![&self.n, &self.handling];
        for (call, err) in &self.calls {
            v.push(call);
            v.extend(err.iter());
        }
        v.extend(self.ui.iter());
        v
    }
}

#[test]
fn the_calls_of_one_batch_are_told_apart_by_their_procedure_path() {
    let b = batch(&[("offer.quote", true, true), ("health.ping", false, false), ("offer.forbidden", true, true)]);
    let g = graph(&b.events());
    let (quote_err, forbidden_err) = (b.calls[0].1.as_ref().unwrap(), b.calls[2].1.as_ref().unwrap());
    let (quote_ui, forbidden_ui) = (&b.ui[0], &b.ui[1]);

    // Each browser error has its own call's failure as its cause, and only that one.
    let e = edge(&g, quote_err, quote_ui).expect("quote → its client error");
    // Proven although the handling ended ok (207): the call failed, and its client error names it.
    assert_eq!((e.rule.id, e.strength()), ("procedure_call", Strength::Proven));
    assert_eq!(e.basis["procedure_path"], "offer.quote");
    assert!(edge(&g, forbidden_err, quote_ui).is_none(), "the other call of the batch is not a cause");
    assert!(edge(&g, quote_err, forbidden_ui).is_none());
    assert!(edge(&g, forbidden_err, forbidden_ui).is_some());
    let a = g.analyze(node(&g, quote_ui));
    assert_eq!(labels(&a["root_candidates"]), ["ServerError0: ServerError0 happened"]);
    let mut pairs: Vec<(Uuid, Uuid)> = g.error_pairs().iter().map(|p| (p.0, p.1)).collect();
    pairs.sort();
    let mut want = vec![(quote_err.event_id, quote_ui.event_id), (forbidden_err.event_id, forbidden_ui.event_id)];
    want.sort();
    assert_eq!(pairs, want);
    // The two browser errors are two failures, not one.
    assert_ne!(g.unit_of_node(node(&g, quote_ui)), g.unit_of_node(node(&g, forbidden_ui)));
}

#[test]
fn a_batch_call_whose_client_error_was_not_reported_causes_nothing_on_the_client() {
    // offer.quote failed on the server, but only offer.forbidden's error reached Argus from the browser.
    let b = batch(&[("offer.quote", true, false), ("offer.forbidden", true, true)]);
    let g = graph(&b.events());
    let (quote_err, forbidden_err, forbidden_ui) = (b.calls[0].1.as_ref().unwrap(), b.calls[1].1.as_ref().unwrap(), &b.ui[0]);
    assert!(edge(&g, quote_err, forbidden_ui).is_none());
    assert!(edge(&g, forbidden_err, forbidden_ui).is_some());
    assert_eq!(labels(&g.analyze(node(&g, forbidden_ui))["root_candidates"]), ["ServerError1: ServerError1 happened"]);
}

#[test]
fn the_same_procedure_twice_in_one_batch_is_linked_but_only_as_an_inference() {
    let b = batch(&[("offer.quote", true, true), ("offer.quote", true, true), ("health.ping", true, true)]);
    let g = graph(&b.events());
    let (q0, q1, ping) = (b.calls[0].1.as_ref().unwrap(), b.calls[1].1.as_ref().unwrap(), b.calls[2].1.as_ref().unwrap());
    // The path says which procedure, not which of its two calls.
    let a = g.analyze(node(&g, &b.ui[0]));
    let mut roots = labels(&a["root_candidates"]);
    roots.sort();
    assert_eq!(roots, ["ServerError0: ServerError0 happened", "ServerError1: ServerError1 happened"]);
    for e in [q0, q1] {
        let edge = g.edges.iter().find(|x| x.from == node(&g, e) && x.kind() == Kind::CausedFailure).unwrap();
        assert_eq!((edge.rule.id, edge.strength()), ("procedure_call_ambiguous", Strength::Inferred));
        assert_eq!(edge.basis["client_errors_with_path"], 2);
    }
    // The third call is told apart as before.
    assert!(edge(&g, ping, &b.ui[2]).is_some() && edge(&g, ping, &b.ui[0]).is_none() && edge(&g, ping, &b.ui[1]).is_none());
    // Both calls failed but the app reported only one client error: still neither is named.
    let b = batch(&[("offer.quote", true, true), ("offer.quote", true, false)]);
    let g = graph(&b.events());
    for (_, err) in &b.calls {
        let e = edge(&g, err.as_ref().unwrap(), &b.ui[0]).expect("linked to the one client error");
        assert_eq!((e.rule.id, e.basis["failed_calls_with_path"].as_u64()), ("procedure_call_ambiguous", Some(2)));
    }
    // One of the two calls answered: the one that failed is named, proven.
    let b = batch(&[("offer.quote", true, true), ("offer.quote", false, false)]);
    let g = graph(&b.events());
    assert_eq!(edge(&g, b.calls[0].1.as_ref().unwrap(), &b.ui[0]).unwrap().rule.id, "procedure_call");
}

#[test]
fn a_request_level_failure_reaches_every_call_and_errors_without_a_path_keep_the_old_behaviour() {
    // The handling itself failed (no procedure path): every call of the batch failed because of it.
    let mut b = batch(&[("offer.quote", false, true), ("offer.forbidden", false, true)]);
    b.handling.span_status = Some("error".into());
    let ctx = error_in(API, 30, 30, TA, "s1", Some("n1"), "ContextError");
    let mut events = b.events();
    events.push(&ctx);
    let g = graph(&events);
    for ui in &b.ui {
        let e = edge(&g, &ctx, ui).expect("the request's failure reaches each call");
        assert_eq!((e.rule.id, e.strength()), ("span_parentage", Strength::Proven));
    }

    // SDKs before the procedure path (or an errorFormatter that drops `path`): one unit, as before.
    let b = batch(&[("offer.quote", true, true), ("offer.forbidden", true, true)]);
    let strip = |e: &Ev| {
        let mut e = e.clone();
        e.attrs.remove("procedure_path");
        e
    };
    let ui: Vec<Ev> = b.ui.iter().map(strip).collect();
    let mut events: Vec<&Ev> = vec![&b.n, &b.handling];
    for (call, err) in &b.calls {
        events.push(call);
        events.extend(err.iter());
    }
    events.extend(ui.iter());
    let g = graph(&events);
    assert_eq!(g.unit_of_node(node(&g, &ui[0])), g.unit_of_node(node(&g, &ui[1])));
    let mut roots = labels(&g.analyze(node(&g, &ui[0]))["root_candidates"]);
    roots.sort();
    assert_eq!(roots, ["ServerError0: ServerError0 happened", "ServerError1: ServerError1 happened"]);
}

#[test]
fn a_handling_that_failed_only_through_its_calls_does_not_join_their_failures() {
    // Every call failed with INTERNAL_SERVER_ERROR: tRPC answers 500, the handling span is an error,
    // and nothing was recorded in the handling itself.
    let mut b = batch(&[("offer.quote", true, true), ("offer.submit", true, true)]);
    b.handling.span_status = Some("error".into());
    let g = graph(&b.events());
    let (quote_err, submit_err) = (b.calls[0].1.as_ref().unwrap(), b.calls[1].1.as_ref().unwrap());
    let e = edge(&g, quote_err, &b.ui[0]).unwrap();
    assert_eq!((e.rule.id, e.strength()), ("procedure_call", Strength::Proven));
    assert!(edge(&g, submit_err, &b.ui[0]).is_none() && edge(&g, quote_err, &b.ui[1]).is_none());
    assert_eq!(labels(&g.analyze(node(&g, &b.ui[1]))["root_candidates"]), ["ServerError1: ServerError1 happened"]);
    // A single call (httpLink) is the same shape with one call.
    let mut one = batch(&[("offer.confirm", true, true)]);
    one.handling.span_status = Some("error".into());
    let g = graph(&one.events());
    let a = g.analyze(node(&g, &one.ui[0]));
    assert_eq!(
        (labels(&a["root_candidates"]), a["root_candidates"][0]["strength"].as_str()),
        (vec!["ServerError0: ServerError0 happened".to_string()], Some("proven"))
    );
}

#[test]
fn an_expected_answer_is_the_cause_of_its_client_error_but_a_stray_handled_error_is_not_proof() {
    // FORBIDDEN, classified expected: the call span is not failed, the integration's report is a handled warning.
    let mut b = batch(&[("secret.read", true, true), ("offer.quote", true, true)]);
    b.calls[0].0.span_status = Some("unset".into());
    let report = b.calls[0].1.as_mut().unwrap();
    report.handled = Some(true);
    report.mechanism = Some("trpc".into());
    let g = graph(&b.events());
    let e = edge(&g, b.calls[0].1.as_ref().unwrap(), &b.ui[0]).unwrap();
    assert_eq!((e.rule.id, e.strength()), ("procedure_call", Strength::Proven));

    // A handled error the app captured itself in a call that did not fail: linked, not proven.
    b.calls[0].1.as_mut().unwrap().mechanism = Some("explicit".into());
    let g = graph(&b.events());
    let e = edge(&g, b.calls[0].1.as_ref().unwrap(), &b.ui[0]).unwrap();
    assert_eq!((e.rule.id, e.strength()), ("span_parentage_unverified_hop", Strength::Inferred));
}
