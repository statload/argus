//! `POST /v1/events` — durable ingest (wire-v1).
//!
//! Order (RFC §11): credential → quota/body/decompression limits → schema validation →
//! redaction → per-project sampling + quota → identity check → durable transaction → ACK.
//! Nothing is acknowledged before commit.

use argus_domain::limits;
use argus_domain::validate::{self, EnvelopeError, Prepared};
use argus_domain::wire::{BatchResponse, EventResult, ResultStatus, SCHEMA_VERSION};
use argus_storage_postgres::auth::KeyKind;
use argus_storage_postgres::ingest as store;
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use chrono::Utc;
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::io::Read;
use uuid::Uuid;

use crate::SharedState;
use crate::auth;
use crate::diagnose::ledger::Class;
use crate::error::{ApiError, ApiResult};
use crate::quota::Verdict;

#[derive(Deserialize, Default)]
pub struct IngestQuery {
    key: Option<String>,
}

/// The request headers the ingest endpoint reads: the key, the body's type and encoding
/// ([`PROBE_HEADER`] is never sent by a browser SDK). Every other header is ignored.
const INGEST_HEADERS: [&str; 3] = ["authorization", "content-type", "content-encoding"];
/// At most this many further header names of a preflight are allowed back, each at most this long.
const MAX_EXTRA_HEADERS: usize = 16;
const MAX_HEADER_NAME: usize = 64;

fn cors(mut res: Response) -> Response {
    // The ingest key is public and no cookies are involved, so any origin may post.
    // CORS is not authentication; quota and validation are what protect this endpoint.
    // No `Access-Control-Allow-Credentials`: a browser never sends cookies or HTTP auth here.
    let h = res.headers_mut();
    h.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    h.insert(header::ACCESS_CONTROL_ALLOW_METHODS, HeaderValue::from_static("POST, OPTIONS"));
    h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, HeaderValue::from_static("authorization, content-type, content-encoding"));
    h.insert(header::ACCESS_CONTROL_EXPOSE_HEADERS, HeaderValue::from_static("retry-after"));
    h.insert(header::ACCESS_CONTROL_MAX_AGE, HeaderValue::from_static("86400"));
    res
}

/// An HTTP header name (RFC 9110 `token`), lower case, at most [`MAX_HEADER_NAME`] bytes.
fn header_name(s: &str) -> Option<String> {
    let n = s.trim();
    let ok = !n.is_empty() && n.len() <= MAX_HEADER_NAME && n.bytes().all(|b| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b));
    // `*` would be the wildcard, not a name.
    (ok && n != "*").then(|| n.to_ascii_lowercase())
}

/// `Access-Control-Allow-Headers` of a preflight: the headers ingest reads, then the further
/// names the browser asks for (`Access-Control-Request-Headers`) — a header that a test harness,
/// a browser extension, a proxy's injected script or a service worker adds to every `fetch` of
/// the page must not make the SDK's request fail (docs/security.md, "Ingest CORS"). Allowing a
/// name is safe here: ingest never reads, stores or logs a header it does not know, answers no
/// credentialed request and reflects no data of anyone. Names that are not header names are left
/// out (the browser then refuses, as it would anyway); at most [`MAX_EXTRA_HEADERS`] are added.
pub(crate) fn preflight_allow_headers(headers: &HeaderMap) -> String {
    let mut names: Vec<String> = INGEST_HEADERS.iter().map(|s| s.to_string()).collect();
    let requested = headers.get_all(header::ACCESS_CONTROL_REQUEST_HEADERS).iter().filter_map(|v| v.to_str().ok()).flat_map(|v| v.split(','));
    for name in requested.filter_map(header_name) {
        if names.len() >= INGEST_HEADERS.len() + MAX_EXTRA_HEADERS {
            break;
        }
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.join(", ")
}

pub async fn preflight(headers: HeaderMap) -> Response {
    let mut res = cors(StatusCode::NO_CONTENT.into_response());
    let h = res.headers_mut();
    if let Ok(v) = HeaderValue::from_str(&preflight_allow_headers(&headers)) {
        h.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, v);
    }
    // The answer depends on what was asked: a cache must not hand one preflight's answer to another.
    h.insert(header::VARY, HeaderValue::from_static("access-control-request-headers"));
    res
}

fn decode_body(headers: &HeaderMap, body: Bytes) -> ApiResult<Vec<u8>> {
    let encoding = headers.get(header::CONTENT_ENCODING).and_then(|v| v.to_str().ok()).map(|s| s.trim().to_ascii_lowercase());
    match encoding.as_deref() {
        None | Some("") | Some("identity") => Ok(body.to_vec()),
        Some("gzip") => {
            // Read one byte past the limit so "exactly at the limit" and "over" are distinguishable.
            let mut out = Vec::with_capacity(body.len().saturating_mul(4).min(limits::MAX_REQUEST_DECOMPRESSED));
            let mut reader = flate2::read::GzDecoder::new(&body[..]).take(limits::MAX_REQUEST_DECOMPRESSED as u64 + 1);
            reader.read_to_end(&mut out).map_err(|e| ApiError::bad_request("bad_encoding", format!("gzip body does not decode: {e}")))?;
            if out.len() > limits::MAX_REQUEST_DECOMPRESSED {
                return Err(ApiError::too_large(format!("decompressed body exceeds {} bytes", limits::MAX_REQUEST_DECOMPRESSED)));
            }
            Ok(out)
        }
        Some(other) => Err(ApiError::new(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_encoding",
            format!("content-encoding {other:?} is not accepted (identity, gzip)"),
        )),
    }
}

/// A request carrying this header is a credential probe (`argus-build doctor`): it is answered
/// like any other, but its refusal is not counted in the project's diagnosis, where it would
/// read as a broken app.
pub const PROBE_HEADER: &str = "x-argus-probe";

pub async fn post_events(State(state): State<SharedState>, Query(q): Query<IngestQuery>, headers: HeaderMap, body: Bytes) -> Response {
    let probe = headers.contains_key(PROBE_HEADER);
    let token = auth::bearer(&headers).or(q.key.as_deref()).map(str::to_string);
    let mut project: Option<(Uuid, Uuid)> = None;
    let result = handle(&state, token.as_deref(), &headers, body, &mut project).await;
    cors(match result {
        Ok(r) => Json(r).into_response(),
        Err(e) => {
            state.metrics.inc(&format!("argus_ingest_requests_total{{status=\"{}\"}}", e.status.as_u16()));
            if !probe {
                record_refusal(&state, token.as_deref(), project, &e).await;
            }
            e.into_response()
        }
    })
}

/// Counts a refused request for the project it belongs to (docs/adr/0022). A credential that was
/// refused still names its project when it exists: revoked, or of another kind than `ingest`.
/// The events of the batch that are canaries: (event id → canary id).
async fn recognize_canaries(state: &SharedState, tenant_id: Uuid, project_id: Uuid, prepared: &[(usize, Prepared)]) -> ApiResult<HashMap<Uuid, Uuid>> {
    use argus_domain::canary::token_in;
    use argus_domain::wire::EventKind;
    let candidates: Vec<argus_storage_postgres::monitoring::Candidate> = prepared
        .iter()
        .filter(|(_, p)| matches!(p.event.kind, EventKind::Error | EventKind::Crash))
        .filter_map(|(_, p)| {
            let e = &p.event;
            let token = e.exception.as_ref()?.values.iter().find_map(|v| v.message.as_deref().and_then(token_in))?;
            Some(argus_storage_postgres::monitoring::Candidate {
                event_id: e.event_id,
                token_sha256: crate::monitoring::token_sha256(token),
                release: e.release.clone(),
                platform: e.platform.clone(),
                environment: e.environment.clone(),
            })
        })
        .collect();
    if candidates.is_empty() {
        return Ok(HashMap::new());
    }
    let mut tx = state.db.tenant_tx(tenant_id).await?;
    let found = argus_storage_postgres::monitoring::recognize(&mut tx, project_id, &candidates).await?;
    tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
    Ok(found.into_iter().collect())
}

async fn record_refusal(state: &SharedState, token: Option<&str>, project: Option<(Uuid, Uuid)>, e: &ApiError) {
    let now = Utc::now();
    if let Some((tenant_id, project_id)) = project {
        state.ledger.record(tenant_id, project_id, now, Class::Request, e.code, Some(&e.message), None, 1);
        return;
    }
    if e.status != StatusCode::UNAUTHORIZED && e.status != StatusCode::FORBIDDEN {
        return;
    }
    let Some(status) = (match token {
        Some(t) => state.ledger.key_status(&state.db, t).await,
        None => None,
    }) else {
        return;
    };
    let Some(project_id) = status.project_id else { return };
    let secs = |at: chrono::DateTime<Utc>| at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let (reason, detail) = match (status.revoked_at, status.expires_at.filter(|at| *at <= now)) {
        (Some(at), _) => (format!("revoked_key:{}", status.kind), format!("{} key revoked at {}", status.kind, secs(at))),
        // Expired (docs/adr/0021): after a rotation's grace period, or issued with an expiry.
        (None, Some(at)) => (format!("expired_key:{}", status.kind), format!("{} key expired at {}", status.kind, secs(at))),
        (None, None) => {
            (format!("wrong_key_kind:{}", status.kind), format!("a {} key was sent to the ingest endpoint, which accepts ingest keys only", status.kind))
        }
    };
    state.ledger.record(status.tenant_id, project_id, now, Class::Auth, &reason, Some(&detail), None, 1);
}

async fn handle(state: &SharedState, token: Option<&str>, headers: &HeaderMap, body: Bytes, project: &mut Option<(Uuid, Uuid)>) -> ApiResult<BatchResponse> {
    // 1. credential
    let key = auth::require_key(state, token, &[KeyKind::Ingest]).await?;
    let project_id = key.project_id.ok_or_else(|| ApiError::forbidden("ingest key is not bound to a project"))?;
    *project = Some((key.tenant_id, project_id));

    // 2. backpressure + limits. The request is charged before parsing so abusive traffic cannot
    //    buy CPU for free; the event-count charge follows once the batch size is known.
    if state.backpressure.engaged() {
        return Err(ApiError::unavailable("backpressure", 30));
    }
    let bucket = project_id.to_string();
    state.limiter.take(&bucket, 1.0).map_err(ApiError::throttled)?;
    let bytes = decode_body(headers, body)?;

    // 3. schema validation
    let envelope = validate::parse_envelope(&bytes).map_err(|e| match e {
        EnvelopeError::TooManyEvents(..) => ApiError::too_large(e.to_string()),
        other => ApiError::bad_request("invalid_batch", other.to_string()),
    })?;
    state.limiter.take(&bucket, envelope.events.len() as f64).map_err(ApiError::throttled)?;

    let received_at = Utc::now();
    let batch_id = envelope.batch_id;
    let defaults = envelope.defaults.as_ref();
    // Outcome signals (docs/adr/0039): their key and values are replaced by digests under the
    // project's key before anything is scrubbed or stored. Read (cached) only when one is sent.
    let outcome_key = if envelope.events.iter().any(validate::is_outcome_signal) {
        let mut tx = state.db.tenant_tx(key.tenant_id).await?;
        let k = argus_storage_postgres::outcomes::digest_key(&mut tx, key.tenant_id, project_id).await?;
        tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
        Some(k)
    } else {
        None
    };

    // 4. per-event validation + redaction; one bad event never fails the batch
    let mut results: Vec<EventResult> = Vec::with_capacity(envelope.events.len());
    let mut prepared: Vec<(usize, Prepared)> = Vec::new();
    let mut seen: HashSet<Uuid> = HashSet::new();
    for (index, raw) in envelope.events.into_iter().enumerate() {
        match validate::prepare_event_with(raw, defaults, received_at, outcome_key.as_ref()) {
            Ok(p) => {
                let id = p.event.event_id;
                if !seen.insert(id) {
                    state.ledger.record(
                        key.tenant_id,
                        project_id,
                        received_at,
                        Class::Event,
                        "duplicate_in_batch",
                        Some("the same event id twice in one batch"),
                        Some(id),
                        1,
                    );
                    results.push(EventResult {
                        event_id: Some(id),
                        index: None,
                        status: ResultStatus::Rejected,
                        reason: Some("duplicate_in_batch".into()),
                        detail: None,
                    });
                    continue;
                }
                results.push(EventResult { event_id: Some(id), index: None, status: ResultStatus::Retryable, reason: None, detail: None });
                prepared.push((index, p));
            }
            Err(r) => {
                state.ledger.record(key.tenant_id, project_id, received_at, Class::Event, r.reason, Some(&r.detail), r.event_id, 1);
                if let Some(id) = r.event_id {
                    state.ledger.remember(project_id, id, "rejected", r.reason, Some(&r.detail), received_at);
                }
                results.push(EventResult {
                    event_id: r.event_id,
                    index: r.event_id.is_none().then_some(index),
                    status: ResultStatus::Rejected,
                    reason: Some(r.reason.into()),
                    detail: Some(r.detail),
                })
            }
        }
    }

    // 4b. canaries (docs/adr/0038): an error whose message carries a registered, unexpired token of
    //     this project and release is a test error. Only a message that contains the token prefix
    //     costs a lookup; everything else pays a substring search.
    let canaries = recognize_canaries(state, key.tenant_id, project_id, &prepared).await?;

    // 5. per-project sampling and quota (see `quota.rs`): in memory, no database work per event.
    //    A dropped event is answered `rejected` — terminal for the SDK. `retryable` would make
    //    every client resend exactly the load the limit exists to shed.
    //    Dedup comes first: an event that is already stored (a retry after a lost ACK) is a
    //    duplicate, never a drop, and uses none of the budget (docs/adr/0019 §6).
    let mut charged: Option<(std::sync::Arc<crate::quota::IngestSettings>, i64)> = None;
    if !prepared.is_empty() {
        let settings = state.quota.settings_for(&state.db, key.tenant_id, project_id).await?;
        if !settings.is_unlimited() {
            let ids: Vec<Uuid> = prepared.iter().map(|(_, p)| p.event.event_id).collect();
            let stored = {
                let mut tx = state.db.tenant_tx(key.tenant_id).await?;
                let stored = store::already_stored(&mut tx, project_id, &ids).await?;
                tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
                stored
            };
            if !stored.is_empty() {
                prepared.retain(|(index, p)| {
                    let dup = stored.contains(&p.event.event_id);
                    if dup {
                        results[*index].status = ResultStatus::Duplicate;
                    }
                    !dup
                });
            }
            let minute = received_at.timestamp().div_euclid(60);
            charged = Some((settings.clone(), minute));
            // A canary is neither charged nor dropped: it is the check that ingest works.
            let (canary_events, rest): (Vec<_>, Vec<_>) = prepared.into_iter().partition(|(_, p)| canaries.contains_key(&p.event.event_id));
            prepared = rest;
            let verdicts = state.quota.admit(project_id, &settings, prepared.iter().map(|(_, p)| &p.event), minute);
            let mut kept = Vec::with_capacity(prepared.len());
            for ((index, p), verdict) in prepared.into_iter().zip(verdicts) {
                match verdict {
                    Verdict::Keep => kept.push((index, p)),
                    Verdict::Drop { reason, detail } => {
                        results[index].status = ResultStatus::Rejected;
                        results[index].reason = Some(reason.as_str().into());
                        results[index].detail = Some(detail);
                        state.quota.record_drop(key.tenant_id, project_id, minute, p.event.kind, reason, 1);
                        state.ledger.remember(project_id, p.event.event_id, "rejected", reason.as_str(), results[index].detail.as_deref(), received_at);
                        state.metrics.dropped(project_id, p.event.kind.as_str(), reason.as_str(), 1);
                    }
                }
            }
            kept.extend(canary_events);
            prepared = kept;
        }
    }

    // 6. durable transaction: event + dedup + error projection + job
    if !prepared.is_empty() {
        let mut tx = state.db.tenant_tx(key.tenant_id).await?;
        let subjects: Vec<String> = prepared.iter().filter_map(|(_, p)| p.event.subject_id.clone()).collect::<HashSet<_>>().into_iter().collect();
        let tombstoned = store::tombstoned_subjects(&mut tx, project_id, &subjects).await?;
        let mut to_store: Vec<Prepared> = Vec::with_capacity(prepared.len());
        for (index, p) in prepared {
            if p.event.subject_id.as_ref().is_some_and(|s| tombstoned.contains(s)) {
                // Deleted subject: a late offline upload must not bring the person back.
                results[index].status = ResultStatus::Rejected;
                results[index].reason = Some("subject_deleted".into());
                let detail = "the event names a subject whose data was deleted";
                state.ledger.record(key.tenant_id, project_id, received_at, Class::Event, "subject_deleted", Some(detail), Some(p.event.event_id), 1);
                state.ledger.remember(project_id, p.event.event_id, "rejected", "subject_deleted", Some(detail), received_at);
            } else {
                to_store.push(p);
            }
        }
        let durable = async {
            let accepted = store::insert_batch(&mut tx, key.tenant_id, project_id, received_at, &to_store).await?;
            // Release traffic: at most one write per scope and interval rides in this transaction;
            // the rest is counted in memory (see `traffic`). Dropping the claim on an error below
            // undoes its bookkeeping.
            // Canaries are no release traffic: they neither create nor order a release scope.
            let traffic_ids: HashSet<Uuid> = accepted.iter().filter(|id| !canaries.contains_key(id)).copied().collect();
            let traffic = state.traffic.claim(key.tenant_id, project_id, store::scope_traffic(&to_store, &traffic_ids, received_at), std::time::Instant::now());
            store::add_scope_traffic(&mut tx, key.tenant_id, project_id, traffic.to_write()).await?;
            let arrived: Vec<(Uuid, Uuid)> = canaries.iter().filter(|(e, _)| accepted.contains(*e)).map(|(e, c)| (*e, *c)).collect();
            argus_storage_postgres::monitoring::record_arrivals(&mut tx, key.tenant_id, project_id, received_at, &arrived).await?;
            tx.commit().await.map_err(argus_storage_postgres::StorageError::from)?;
            traffic.settle();
            Ok::<_, argus_storage_postgres::StorageError>(accepted)
        }
        .await;
        // What the quota charged for events that stored nothing new is given back: all of them
        // when the transaction failed (the client retries), the duplicates a concurrent request
        // stored first otherwise.
        if let Some((settings, minute)) = &charged {
            let unstored = to_store.iter().filter(|p| !canaries.contains_key(&p.event.event_id)).filter(|p| match &durable {
                Ok(accepted) => !accepted.contains(&p.event.event_id),
                Err(_) => true,
            });
            state.quota.refund(project_id, settings, unstored.map(|p| &p.event), *minute);
        }
        let accepted = durable?;
        // Workers wait for this instead of polling (docs/adr/0019 §2).
        if !accepted.is_empty() {
            state.jobs_wake.notify_one();
        }

        // 7. only now — after commit — do results become accepted/duplicate
        let stored: HashSet<Uuid> = to_store.iter().map(|p| p.event.event_id).collect();
        let redactions: u64 = to_store.iter().map(|p| u64::from(p.stats.redactions)).sum();
        state.metrics.add("argus_ingest_server_redactions_total", redactions);
        for r in &mut results {
            let Some(id) = r.event_id else { continue };
            if r.status == ResultStatus::Retryable && stored.contains(&id) {
                r.status = if accepted.contains(&id) { ResultStatus::Accepted } else { ResultStatus::Duplicate };
            }
        }
    }

    let duplicates: Vec<Uuid> = results.iter().filter(|r| r.status == ResultStatus::Duplicate).filter_map(|r| r.event_id).collect();
    if let Some(last) = duplicates.last() {
        let detail = "already stored: a retry of a delivered event, or the same event id sent again";
        state.ledger.record(key.tenant_id, project_id, received_at, Class::Duplicate, "duplicate", Some(detail), Some(*last), duplicates.len() as u64);
        for id in &duplicates {
            state.ledger.remember(project_id, *id, "duplicate", "duplicate", None, received_at);
        }
    }
    for r in &results {
        let name = match r.status {
            ResultStatus::Accepted => "accepted",
            ResultStatus::Duplicate => "duplicate",
            ResultStatus::Rejected => "rejected",
            ResultStatus::Retryable => "retryable",
        };
        state.metrics.event_result(name, r.reason.as_deref(), 1);
    }
    state.metrics.inc("argus_ingest_requests_total{status=\"200\"}");
    Ok(BatchResponse { schema_version: SCHEMA_VERSION, batch_id, results })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asking(values: &[&str]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for v in values {
            h.append(header::ACCESS_CONTROL_REQUEST_HEADERS, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn preflight_allows_the_ingest_headers_and_what_the_page_adds() {
        assert_eq!(preflight_allow_headers(&HeaderMap::new()), "authorization, content-type, content-encoding");
        assert_eq!(
            preflight_allow_headers(&asking(&["content-type,authorization,X-SNK-Smoke", "x-request-id"])),
            "authorization, content-type, content-encoding, x-snk-smoke, x-request-id"
        );
    }

    #[test]
    fn preflight_names_are_validated_and_bounded() {
        let long = "x".repeat(MAX_HEADER_NAME + 1);
        let got = preflight_allow_headers(&asking(&[&format!("*, bad name, a\"b, (x), {long}, ok-1, , OK-1")]));
        assert_eq!(got, "authorization, content-type, content-encoding, ok-1");
        let many: Vec<String> = (0..100).map(|i| format!("x-h{i}")).collect();
        let got = preflight_allow_headers(&asking(&[&many.join(",")]));
        assert_eq!(got.split(", ").count(), INGEST_HEADERS.len() + MAX_EXTRA_HEADERS);
        assert!(got.ends_with(&format!("x-h{}", MAX_EXTRA_HEADERS - 1)));
    }
}
