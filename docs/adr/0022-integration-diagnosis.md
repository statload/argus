# ADR 0022 — Integration diagnosis: "why does Argus not show my error?" from three vantage points

Status: accepted · 2026-11-14 · Scope: G5 (`docs/scope/p4-saglamlastirma-kapsam.md`) · Migration 0020 ·
Schemas: `docs/protocol/diagnosis-v1.md` · Code: `packages/sdk-core/src/diagnostics.ts`,
`packages/build-tools/src/setup/doctor.ts`, `crates/server/src/diagnose/`, `crates/storage-postgres/src/diagnosis.rs` ·
Proof: `crates/e2e/tests/diagnose.rs`, `packages/*/test/diagnostics.test.ts`, `packages/build-tools/test/doctor.test.ts`,
`scripts/doctor-real-e2e.sh` (VERIFICATION key G5-DOCTOR)

## The question

A user who does not see an error in Argus has one question and many possible answers: the SDK never ran, ran twice,
has no DSN in that runtime, holds the wrong key, cannot reach the host, is blocked by CORS or a CSP, dropped the event
from its queue, the server refused it (revoked key, quota, sampling, validation), accepted it but the worker is
stopped or the job died, stored it but the issue is resolved, could not symbolicate it, or the browser error never
joined the backend trace. Before this change each of these was visible somewhere — a Prometheus counter without a
project, `argus jobs dead`, the artifact report, a health report — or nowhere.

## What each vantage point can know

| Fact | the app's code | the network, from outside | the running SDK | the server |
|---|---|---|---|---|
| init missing / twice, DSN not wired, upload step missing, secret in client | yes (`discover`) | — | init count, copies | via health report |
| DSN host wrong, TLS, nothing listening | — | yes (resolves, `/health`) | yes (Node: `cause.code`; browser: hidden) | no: nothing arrives |
| key of the wrong kind / revoked | prefix only | yes (probe: 400 / 401 / 403) | 401 / 403 | **yes, if the key exists** (it names its project) |
| DSN missing at runtime | how it is wired | — | yes (`disabled_reason`) | no |
| CORS / CSP | — | yes (preflight; the page's policy) | CSP yes (`securitypolicyviolation`), CORS indistinguishable from offline | no |
| queue drops, `beforeSend`, sampling | — | — | yes | via health report |
| refused at ingest (validation, quota, sampling, duplicate, deleted subject, rate limit) | — | — | the reason, as answered | **yes** |
| queued / dead-lettered / processed, issue state, symbolication, trace join, clock skew | — | — | — | **yes** |

No single vantage point sees everything, and the server in particular cannot see what never reached it. So there is
one answer per vantage point, each usable alone (`getDiagnostics()`, `argus diagnose` / API / MCP, `argus-build
doctor` without a read key), and one command that joins them.

## Decision

1. **SDK: `getDiagnostics()`** returns facts and problems with fixes; no request of its own, no event content, the DSN
   masked to the key's prefix. It is split into `diagnosticInput(client)` (facts, self-contained on purpose: the doctor
   injects its source into a page whose bundle does not contain it) and `diagnose(input)` (pure rules, shared by the SDK
   and the doctor). Nothing of it is imported by `init` or capture: bundle cost of the init path is only the facts the
   SDK must record anyway — the failure detail code, the disabled reason, the init counter, the CSP listener, the health
   report with errors. `debug: true` logs one line per new failure.
2. **Health reports carry the same facts** (`last_failure_detail`, `last_failure_at`, `sdk`, `init_count`,
   `sdk_copies`, `csp_blocked`) and are also sent with the first error of a session (at most once a minute). ADR 0014
   listed "a silent client is not a healthy client" and `no_sdk_health_report` for short sessions: an error session now
   reports. A session without an error still reports only periodically (the cost of one more event per page view was
   not taken).
3. **The server counts what ingest turned away per project** (`ingest_rejections`, migration 0020): classes `auth`
   (a revoked key or a key of another kind — found through `argus_api_key_status`, a definer function like
   `argus_resolve_api_key`, cached 30 s per key), `request`, `event`, `duplicate`; newest detail and event id per
   minute and reason; in-memory deltas flushed with the drop counters, never a write per event. A token that never
   existed names no project and is not counted (no oracle, nothing to attribute). Each server process also keeps the
   newest 4 096 non-accepted per-event answers, so one event id can be answered ("refused: quota_exceeded at …").
   The doctor's key probe carries `x-argus-probe` and is not counted.
4. **`GET …/diagnose`** walks the event's path (credential, arrival, refusals, drops, duplicates, processing lanes,
   dead letters, issue visibility, build identity, symbolication, trace join, SDK self-reports, client clocks), in
   server receive time. Thresholds: a due job older than 60 s is lag; a runtime clock beyond 5 min is skew. The
   symbolication check quotes the artifact diagnosis report (ADR 0020) of the event asked about and of the newest event
   of each unresolved group, instead of a second artifact diagnosis.
5. **`argus-build doctor`** runs static (`discover`), network (DSN, key kind, `/health`, key probe, CORS preflight from
   the app origin, the page's CSP), app (headless Chrome running the SDK's own fact collection in the page, or a
   `getDiagnostics()` file — the way for React Native on a device) and server checks, and prints them grouped, with
   `--json` (`argus.doctor` v1). `verify` stays as it was.

`unknown` is a status of its own everywhere: a check that could not be made is never reported as passed.

## Rejected

- **A server-side "doctor" that guesses client problems from silence.** Silence has a dozen causes; the server says
  what it saw and points to the client-side tool for the rest.
- **Logging every refused event id to the database.** A flood of refused events would be a write per event — the
  quota exists to prevent exactly that. Counters per minute plus a bounded in-memory list per process.
- **Interpreting the browser's `TypeError: Failed to fetch`.** The page cannot tell CORS from an ad blocker or offline;
  the SDK says so (`fetch_failed`) and the doctor checks CORS and CSP from outside instead.

## Limits

- The per-event answers are per server process and bounded; with several servers an answer may sit in another one.
- CORS is checked by a preflight from the doctor, not by a browser; a browser extension that blocks requests is
  `fetch_failed` with no further reason.
- React Native's `getDiagnostics()` is proven with the package's test doubles and in an `expo export` bundle; the
  native module's real presence / absence on a device was not run for this change.

## Measurements

See `docs/STATUS.md` "G5" and VERIFICATION G5-DOCTOR.
