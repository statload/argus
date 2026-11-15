# Argus wire protocol v1

Status: **normative** for SDKs and server. Changes go through an ADR and bump `schema_version`.
Source of truth for the Rust types: `crates/domain/src/wire.rs`. For TypeScript: `packages/sdk-core/src/wire.ts`.

## 1. Transport

| Item | Value |
|---|---|
| Endpoint | `POST {base}/v1/events` |
| Body | UTF-8 JSON batch, optional `Content-Encoding: gzip` (only encoding accepted) |
| Content-Type | `application/json` (`text/plain` is also accepted so `sendBeacon` avoids a CORS preflight) |
| Auth | `Authorization: Bearer <ingest key>` **or** `?key=<ingest key>` (beacon). The ingest key is public (embedded in apps); it selects project + quota only. |
| Other headers | Ignored (never read, stored or logged), except `x-argus-probe` (a credential probe, `argus-build doctor`). |
| CORS | Any origin, no credentials. The preflight (`OPTIONS /v1/events`) allows `authorization, content-type, content-encoding` and every header name the browser asks for (`Access-Control-Request-Headers`, at most 16 more, header-name syntax), `Vary: access-control-request-headers`, `Max-Age: 86400`: a header a page adds to every `fetch` does not stop delivery (docs/security.md, "Ingest CORS"). |
| DSN | `https://<ingest key>@<host>[:port]` → base `https://<host>[:port]`, key `<ingest key>` |
| Max request | 1 MiB on the wire, 5 MiB after decompression |
| Max batch | 200 events |
| Max event | 32 KiB serialized (`crash` kind: 512 KiB) |
| JSON depth | 16 |

`tenant_id` / `project_id` are never sent by clients. The server derives them from the credential.

## 2. Batch

```jsonc
{
  "schema_version": 1,
  "batch_id": "0193b2c4-...",            // UUID, stable across retries of the same batch
  "sent_at": "2026-11-12T10:00:01.000Z", // optional, client clock when sending
  "sdk": { "name": "argus-rn", "version": "0.1.0" },
  "defaults": { /* any event field from §3 except event_id/kind/name/occurred_at/sequence */ },
  "events": [ /* 1..200 events */ ]
}
```

`defaults` is merged into every event (event fields win). It exists to keep batches small:
put `release`, `environment`, `platform`, `artifact_set_id`, `runtime_id`, `device`, `app` there.

Unknown fields are ignored (forward compatibility). Missing optional fields are valid.

## 3. Event

```jsonc
{
  "event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f", // UUID (v7 recommended). Generated ONCE; never changes on retry.
  "kind": "error",                 // error | crash | domain | network | navigation | lifecycle | session | span | health
  "name": "offer.submit.failed",   // ≤ 200 chars. For error kind: optional.
  "occurred_at": "2026-11-12T10:00:00.000Z",
  "monotonic_ms": 123456,          // ms since runtime start (monotonic clock), optional
  "sequence": 42,                  // per-runtime_id counter, strictly increasing

  "session_id": "uuid",            // product session (30 min inactivity timeout)
  "runtime_id": "uuid",            // one JS/native runtime instance
  "process_run_id": "uuid",        // native process run (mobile) / process (node)
  "operation_id": "uuid",          // business operation correlated client<->server
  "subject_id": "opaque-string",   // ≤ 128 chars; UNVERIFIED client claim
  "trace_id": "32 lowercase hex",  // W3C
  "span_id": "16 lowercase hex",
  "parent_span_id": "16 lowercase hex",
  "request_id": "string ≤ 128",    // app-level correlation id; NOT a trace id

  "release": "app@1.2.0+34",       // human readable; NOT the artifact identity
  "dist": "34",
  "environment": "production",
  "platform": "ios",               // ios | android | web | node
  "artifact_set_id": "string ≤ 128", // exact build/OTA artifact identity (see artifacts-v1.md)

  "level": "error",                // debug | info | warning | error | fatal
  "duration_ms": 420,
  "outcome": "error",              // ok | error | cancelled | timeout  (domain/network/span)
  "error_code": "OFFER_LIMIT",     // ≤ 100 chars

  "device": { "os": "iOS", "os_version": "19.1", "model": "iPhone17,1", "arch": "arm64", "api_level": 35,
              // Reproduction context (optional; the browser SDK sends them, collect.deviceContext: false turns them off):
              "locale": "tr-TR",              // BCP 47 tag, ≤ 35 chars
              "timezone": "Europe/Istanbul",  // IANA zone, ≤ 64 chars
              "browser": "Chrome", "browser_version": "131",  // family ≤ 40, MAJOR version only ≤ 20
              "connection": "4g" },           // effective connection type when the SDK started, ≤ 20
              // These five are kept only as short tokens ([A-Za-z0-9 -_./+], not starting with space or /);
              // anything else under these names is dropped by the server (crates/domain/src/validate.rs DEVICE_CONTEXT).
  "app":    { "version": "1.2.0", "build": "34", "runtime_version": "1.2.0", "update_id": "uuid", "is_embedded": false },

  "fingerprint": ["teklif-odeme-degismez", "tutar"], // error|crash: application-chosen grouping key, ≤ 8 parts × 128 chars.
                                                     // Replaces computed grouping (scoped by platform); never scrubbed, so no personal data here.
  "attributes": { "any": "bounded JSON" }, // ≤ 64 keys/object, key ≤ 64 chars, string ≤ 2048 bytes, depth ≤ 6
  "flags": { "checkout_v2": "on", "new_nav": true },  // §3.2, error | crash | session: flag evaluations in effect
  "recorder": { /* §3.1, error | crash: what the flight recorder flushed with this event */ },

  "exception": { /* §4, kinds error|crash */ },
  "report":    { /* §5, kind crash */ },
  "crash_context": { /* §5 */ },
  "span":      { /* §6, kind span */ }
}
```

Required: `event_id`, `kind`, `occurred_at`. Everything else is optional.

For `network` and `span` events `occurred_at` is when the request/span **started** and `occurred_at + duration_ms`
is when it ended. Domain result events (`offer.submit.failed`) are stamped when the result happened; their
`duration_ms` looks backwards to the operation's start.

### Kind conventions

| kind | `name` | notable fields |
|---|---|---|
| `error` | optional | `exception` required |
| `crash` | optional | `report` and/or `exception` required; `crash_context` recommended |
| `domain` | app-defined, e.g. `offer.submit.failed` | `operation_id`, `outcome`, `error_code`, `duration_ms`; operations: see below |
| `network` | `http.client` | `attributes.method`, `attributes.host`, `attributes.route` (normalized, no query), `attributes.status_code`; `duration_ms`, `trace_id`, `span_id`, `request_id`; see below |
| `navigation` | `navigation` | `attributes.from`, `attributes.to` (route names; params off by default) |
| `navigation` | `web_vitals` | one per page view, see below |
| `navigation` | `app_start` \| `screen_vitals` | mobile vitals: one per app start / per screen view, see below |
| `lifecycle` | `app.foreground` \| `app.background` \| `app.cold_start` | |
| `lifecycle` | app-defined state mark, e.g. `network.offline`, `memory.warning`, `auth.signed_out` | `mark()`: held in the flight recorder (§9.1), sent only with an error |
| `session` | `session.start` \| `session.heartbeat` \| `session.end` | `flags` on `session.start` (§3.2) |
| `session` | `session.flags` | `flags`: the set after it changed within the session (§3.2) |
| `domain` | `console.error` \| `console.warn` | `attributes.message`; only when the app opted in, only with an error (§9.1) |
| `domain` | `ui.click` \| `ui.submit` \| `ui.input` \| `ui.key` | user interactions, value-free: `attributes.target`, `attributes.input` / `key`; only with an error (§9.1, "User interactions") |
| `span` | span name, e.g. `trpc.offer.submit` | `span` required, `trace_id` + `span_id` required |
| `health` | `sdk.health` | `attributes.queue_depth`, `attributes.dropped` (`{reason: count}`; reasons: `sampled_out`, `consent`, `before_send`, `overflow_<priority>`, `ttl_expired`, `spool_error`, `spool_corrupt`, `emergency_corrupt`, `too_large`, `bad_request`, `throttled`, `native_report_invalid`, `native_report_dropped:<reason>`, `rejected:<reason>`; coverage classes in ADR 0029 §2 — an unknown reason is counted as loss), `attributes.last_success_at`, `attributes.capabilities`; since 0.6.0-rc.2 (final: 0.8.0) also `last_failure_detail` (a code: `http_401`, `dns:ENOTFOUND`, `fetch_failed`, `csp` …), `last_failure_at`, `sdk` (`name@version`) and the capabilities `init_count` / `sdk_copies` (only above 1) and `csp_blocked`; React Native since 0.8.1 also `updates_launch`, `trace_propagation` and `fatal_delivery` (docs/protocol/diagnosis-v1.md §1). Sent periodically when a counter changed and with the first error of a session (at most once a minute); see docs/protocol/diagnosis-v1.md |
| `health` | `argus.monitor.checkin` (reserved) | scheduled-job check-in, see §11: `attributes.monitor`, `attributes.status`, `attributes.check_in_id`, `attributes.schedule`; `duration_ms` |
| `health` | `argus.outcome` (reserved) | one side of an outcome expectation, see "Outcomes" below: `attributes.outcome`, `outcome_event` (`expect` \| `fulfil`), `key`, `within_ms`, `values`, `states`, `state`, `critical`, `show_key` |
| `health` | `argus.dependency.stats` (reserved) | per-fingerprint call counts and duration histograms of a server runtime, see "Dependency calls" below |
| `span` | `postgresql <VERB> …` \| `redis <COMMAND>` | a datastore call: `attributes.db.system`, `db.statement_shape`, `db.statement_fingerprint`, …; see "Dependency calls" below |

### Client requests and the errors they cause (kind `network`, browser and mobile)

An `http.client` event **is** a span: its `trace_id` + `span_id` identify the request.

* The ids are present on every request, whether or not `traceparent` was sent. When it was not (the host is not a
  trace propagation target, or the application set its own `traceparent`), the event carries
  `attributes.trace_propagated: false` — the only value ever sent; absence means the ids travelled with the request.
  Published SDKs up to `@getargus/browser` / `react-native` 0.3.0 (and `main` before `88dc292`) omitted the ids on
  such requests instead; the change was first published in the release candidate 0.6.0-rc.2, and its first final
  release is 0.8.0 (0.5.0 was cut but never published; 0.6.0 and 0.7.0 exist only as the candidates 0.6.0-rc.2 and
  0.7.0-rc.1).
* An `error` event that the SDK can **prove** came from one request carries that request's `trace_id` + `span_id`
  (and no `parent_span_id`): it is reported as recorded in the request's span. Proof is object identity only — the
  error a `fetch` rejected with, or an error that references the `Response` / XHR of the request (`cause`, `response`,
  `request`, tRPC's `meta.response`, `linkErrorToResponse(err, res)`, `captureException(err, { response })`).
  An error that merely follows a failed request carries nothing, and the server keeps the two as `preceded`
  (correlation). A cancelled request (`AbortError`) is never the source of an error. See ADR 0011, addendum 1.

### tRPC calls (`@getargus/node/trpc`, and the client error of a call)

One HTTP request may carry several calls (tRPC HTTP batching). Each call has its own span (`kind: span`,
`span.kind: internal`, name `trpc.<path>`, a child of the request's `server` span), and the error reported for it
(`exception.mechanism: trpc`, name `trpc.<path>`) is recorded in that span. A call that no request span encloses (the
endpoint is not wrapped in `wrapFetchHandler`) is the server's handling of the request itself: its span is
`span.kind: server`, the root of its trace (since 0.7.0-rc.1 (final: 0.8.0); before, `internal` without a parent). The
call's span carries `attributes.route` = `procedure_path` (absent when the path is not sent). Both carry in
`attributes`:

| key | value |
|---|---|
| `procedure_path` | `offer.submit` — segments of `[A-Za-z0-9_$-]` joined by `.`; a path the client sent that is not of this form is not sent (the name is then `trpc.unknown`) |
| `procedure_type` | `query` \| `mutation` \| `subscription` \| `unknown` |
| `batch_index` | JSON number from 0: the call's position in its HTTP batch (middleware only; tRPC ≥ 11) |
| `trpc_code` | the tRPC error code, e.g. `FORBIDDEN` (span: when the call failed) |
| `expected` | error only: `true` when the application classified the failure `expected` (then `handled: true`, level `warning`, and the span is not `error`) |
| `requested_path` | error only, a path no procedure has (since 0.8.0): what the client asked for, ids → `:id` and opaque tokens → `:token` per `.` segment, at most 128 characters, scrubbed like every attribute. The event is then name `trpc.unknown`, no `procedure_path`, `procedure_type: unknown`, message `unknown procedure` (tRPC's own text quotes the path) and `fingerprint: ["trpc", "unknown_procedure"]`: one issue per app, whatever was asked |
| `content_type` | error only, `UNSUPPORTED_MEDIA_TYPE`: the media type the client sent when it is a `type/subtype` token (message `Unsupported content-type`) |

Other answers tRPC gives before or around a procedure and words from what the client sent carry a fixed message
instead (since 0.8.0): `Invalid URL-encoding in path`, `Invalid JSON input` (the input was not JSON: V8's parse
error quotes a piece of it), and a `METHOD_NOT_SUPPORTED` whose method is not one of the standard ones reads
`Unsupported non-standard request to <type> procedure at path "<path>"` (the path is the router's own).

The client error of a call, stamped with its request (above), carries `attributes.procedure_path` too, taken from the
error shape the server sent for that call. That is how the server tells the calls of one request apart (ADR 0025):
nothing else of the response, and never the input, is read. Additive within `schema_version` 1; `attributes` is an
open object, so no field was added.

### Queue job attempts (BullMQ integration)

The attempt span (`span.kind: consumer`), the error captured in it, `bullmq.job.retries_exhausted` and every event
emitted while the processor runs carry in `attributes`:

| key | value |
|---|---|
| `queue_namespace` | `bull:<queue name>` — application text |
| `job_id`, `job_name` | as given to the queue — application text |
| `execution_id` | `ex1` + 32 letters `a`–`p`: the first 16 bytes of `SHA-256(queue_namespace "\n" job id "\n" creation timestamp ms)`, each nibble as a letter. One value per execution of a job; a re-run of the same job id is another execution |
| `attempt`, `max_attempts` | JSON numbers, `attempt` from 1 |
| `route` | attempt span only: `<queue name>/<job name>`, a segment that looks like an id (§10) replaced by `:id` — application text, keep ids out of job names (since 0.7.0-rc.1 (final: 0.8.0)) |

`execution_id` is the identity of the execution **by itself**. `job_id` and `queue_namespace` are scrubbed like any
other string (§10) — an application may well use a phone number as a de-duplication id — and must not be needed to
tell two executions apart. Published SDKs up to `@getargus/node` 0.3.0 (and `main` before `c2b0de6`) sent
`execution_id` as `<job id>@<creation timestamp ms>` (the opaque id was first published in the release candidate 0.6.0-rc.2, first final in 0.8.0;
0.5.0 was cut but never published); the server
still links attempts by such a value when it arrives intact, and reports `job_identity_redacted` when it does not
(§10.1).

### Dependency calls (server runtimes: PostgreSQL, Redis, outgoing HTTP)

One event per call of a dependency, a child (`parent_span_id`) of the request / job span it was made in. Additive
within `schema_version` 1: a server that does not know these attributes stores the events as any span.

| Call | Event | `name` | `attributes` |
|---|---|---|---|
| PostgreSQL statement | kind `span`, `span.kind: client` | `postgresql <VERB> [<first table>]` | `db.system: "postgresql"`, `db.operation` (verb), `db.statement_shape`, `db.statement_fingerprint`, `db.tables` (≤ 8 names), `db.rows` (affected / returned row count), `db.in_transaction: true`, `db.pool_wait_ms` (first statement after a pool checkout), `db.constraint` (name of the violated constraint) |
| Redis command | kind `span`, `span.kind: client` | `redis <COMMAND>` | `db.system: "redis"`, `db.operation` (command), `db.key_pattern`, `db.statement_shape` (`<COMMAND> <key pattern>`), `db.statement_fingerprint` |
| Outgoing HTTP request | kind `network`, name `http.client` (as above) | `http.client` | `method`, `host`, `route` (normalised, no query), `status_code` (0 without a response), `http.fingerprint`, `retry_count` (from an `x-retry-count` request header), `trace_propagated: false` |
| all three | | | `error.type` on failure, `slow_threshold_ms` when the call took at least the integration's threshold |

* **`db.statement_shape`** is the statement with every literal and bind placeholder replaced by `?`, comments and
  whitespace removed, lists collapsed (`IN (?)`, `VALUES (?)`), bounded to 300 characters (a long select list becomes
  `SELECT … FROM`). It is assembled from token classes that cannot hold a value — keywords, identifiers, operators,
  punctuation; where the lexer cannot tell where a literal ends it stops (`… ` at the end). Statements that are not
  SELECT / INSERT / UPDATE / DELETE / MERGE are sent as their first keyword only (`SET …`). **Bind parameters, result
  rows, Redis values and arguments, HTTP query strings, headers and bodies are never sent.**
* **`db.key_pattern`** is a Redis key reduced to its leading word segments and `*` (`cart:8812:items` → `cart:*`):
  it stops at the first segment with a digit or any character outside letters `_` `-`, never keeps the last segment
  of a multi-segment key, and keeps at most three. Commands whose first argument is not a key send no pattern.
* **Fingerprints** (`db.statement_fingerprint`, `http.fingerprint`) are `dp1` + 32 letters `a`–`p`: the first 16
  bytes of SHA-256, each nibble as a letter (§10.1), over the parts joined by `\n` — `"postgresql"` + the whole
  normalised statement (tokens joined by one space, unquoted words lower-cased); `"redis"` + the shape; `"http"` +
  method + host + route. A server derives one from system, operation and target when none (or a malformed one) is sent.
* **Outcome.** `span.status: error` and `outcome: error | timeout` on failure. `error_code` is a code, never a message:
  the SQLSTATE (`23505`, `57014`, `40001`, `55P03`), the leading word of a Redis error reply (`MOVED`, `WRONGTYPE`), a
  transport code (`ECONNREFUSED`, `UND_ERR_HEADERS_TIMEOUT`) or the HTTP status of a 5xx. `error.type` is the class when
  the code does not say: `timeout`, `connection`, `pool_timeout`, `moved`, `cluster`, `readonly`, `loading`, `busy`,
  `oom`, `noscript`, `wrongtype`, `auth`, `transaction`, `reply_error`, `http_5xx`, `http_4xx`, `error`. An HTTP 4xx
  carries no `outcome` (an answer, not a failure of the dependency); a call the caller aborted is `cancelled`.
* **Sampling in the SDK.** A failed or slow call is always sent — at most 30 per fingerprint per minute and process
  (`maxSentPerMinute`); beyond that it is treated like a successful one. A successful call inside a request / job is
  held in the flight recorder's `dependency` class (§9.1) and sent only with an error of the same trace, unless its trace falls into the
  integration's `sampleRate` (deterministic by trace id, default 0). A successful call outside any request / job
  produces no event. Every call is counted in the statistics below, whatever happens to its event.
* **`argus.dependency.stats`** (kind `health`): because of that sampling the stored calls are a biased sample, so the
  baseline is counted by the SDK over **every** call and sent once a minute per process — numbers only:

  ```jsonc
  { "kind": "health", "name": "argus.dependency.stats",
    "attributes": {
      "interval_ms": 60000,
      "entries": [                               // ≤ 60 per event; a process sends several events when it has more
        { "f": "dp1…", "s": "postgresql",        // fingerprint, system (postgresql | redis | http)
          "n": 1234, "e": 2,                     // calls, failed calls
          "b": [0,3,800,400,20,5,3,2,1,0,0,0,0,0,0,0] } // calls per duration bucket: upper bounds 1, 2, 5, 10, 20, 50,
      ],                                         // 100, 200, 500 ms, 1, 2, 5, 10, 30, 60 s (inclusive), then everything above
      "overflow_calls": 0                        // calls of fingerprints beyond the 600 a process tracks per interval
    } }
  ```

  The server folds an entry into `project × fingerprint × release × day` only when it is exactly this (`sum(b) = n`,
  `0 ≤ e ≤ n`, a well-formed fingerprint); anything else is ignored. The event is ordinary telemetry for §12: it counts
  towards `max_events_per_minute` and is never sampled (the SDK sends `health` unconditionally).
* **Queue job attempts** additionally carry `backoff_delay_ms`, `backoff_type` (the job's retry policy) and
  `stalled_count` (how often the job was re-queued after a stall), when they apply.
* Read side: `GET /api/v1/projects/{project}/issues/{issue}/dependencies`, `data.dependencies` of an error's event
  detail, of the investigation bundle and of the handoff (`evidence.dependencies`). See ADR 0016.

### Operations (kind `domain`)

A business operation (`startOperation(name, attrs, { critical })`) is a set of `domain` events sharing one `operation_id`:
`<name>.started`, then exactly one of `<name>.completed` (`outcome: ok`), `<name>.failed` (`outcome: error`) or
`<name>.cancelled` (`outcome: cancelled`), each result with `duration_ms`. Errors captured inside it carry the same
`operation_id`.

* The server derives the operation's **name** by removing that suffix, and its **outcome** from the result event. An
  operation with no stored result event (still running, process died, event sampled out or over quota) has outcome
  `unknown`.
* `attributes.critical: true` (JSON boolean, on the start and the result event) marks a flow the app declared
  critical. Any other value, or its absence, means not critical — SDK versions that predate the flag never send it.
* Impact analysis (`GET /api/v1/projects/{project}/issues/{issue}/impact`) lists the operations an issue's errors
  happened in by name, with the outcome split. `domain` events are subject to project sampling and quotas (§12) and to
  the timeline retention; errors are not, so an affected operation can be known by id only.
* **Flows** (docs/adr/0013). The server counts every operation as a run of the *flow* named by the operation
  (`GET /api/v1/projects/{project}/flows`): started / completed / failed (by `error_code`) / cancelled / abandoned,
  distinct sessions and subjects per outcome, and the duration of completed runs. One run is one `operation_id` **on
  one `platform`**; events may arrive in any order and more than once.
  * A run with no result within the flow's timeout is **abandoned**. The timeout is the project's setting for the flow,
    else 3 × the p99 of its completed runs (60 s … 60 min), else 30 minutes. Nothing else abandons a run — not
    `session.end`, not `app.background`. A result that arrives later takes the abandonment back.
  * A result without a stored start still counts as a started run. A second result of the same run is ignored.
  * `attributes.operation_event` marks the run's own events: `"start"` on `<name>.started`, `"result"` on the result.
    The SDK sets it last, so an app attribute of that name cannot change it, and never sets it on a step. A marker that
    contradicts the name (`"start"` on a result-shaped name, any other value) is ignored.
  * Any other `domain` event that carries the `operation_id` (`op.track(name)`) is a **step**; the last one, by
    `(occurred_at, sequence)`, is where a stuck run stopped. Once any event of a run carried the marker, every unmarked
    event of that run is a step, whatever its name; a step processed before the first marked event, if named like a
    result, is counted by the naming rule below and taken back when the marked event arrives.
  * **Without the marker** (SDKs before it): a step named `<something>.started | completed | failed | cancelled` cannot
    be told from a result before the run's own `.started` is processed (the server corrects itself when the start
    arrives; a run whose start never arrives stays counted under the step's name). Do not name steps like that there.
  * An operation name is a flow name: keep ids out of it. A project tracks at most 200 flows.
  * `attributes.operation_started_at` (RFC 3339 string in UTC with milliseconds, `2026-11-14T10:00:00.000Z`) is the
    run's own start time: the `occurred_at` of its `<name>.started` event, on that event and on its result (since
    0.7.0-rc.1 (final: 0.8.0)). A run whose start was dropped, sampled out or never arrived therefore still has an exact
    window from the result alone (`operation_started_at` … `occurred_at`; `duration_ms` is the monotonic measure of
    the same interval). Set by the SDK after the app's attributes, like `operation_event`: an app attribute of that
    name is overwritten. Absent from steps and from older SDKs; a value that is not such a string means "unknown".
  * `withOperation(name, fn, { critical, attributes, errorCode, expected })` (core, browser, node, react-native) is
    `startOperation` around a function: `fn` returning / resolving is `completed`, throwing / rejecting is `failed`
    with `error_code` (default: the error's own string `code` when it reads as a code) and the error captured once —
    except an `expected` rejection, which is `failed` without an error event — and an `AbortError` is `cancelled`.
    The events are the same as those of `startOperation`; on Node, `fn` runs in the operation's context, so errors
    and spans inside carry its `operation_id`.

### Outcomes (`health` / `argus.outcome`, docs/adr/0039)

"When X happened, Y must follow within T, with these values." One event per side; both sides of one occurrence
share `outcome` (the expectation's name) and `key`. The event's own fields (`trace_id`, `operation_id`,
`subject_id`, `release`, `platform`, `environment`) say where it happened; an event emitted inside a BullMQ job
carries the job's attributes (`queue_namespace`, `job_name`), from which the server learns where fulfilments run.

| attribute | side | value |
|---|---|---|
| `outcome` | both | the expectation's name, `[A-Za-z0-9][A-Za-z0-9._:-]{0,99}` — a kind of outcome (`order.paid`), never an id |
| `outcome_event` | both | `expect` \| `fulfil` (set by the SDK after the app's attributes) |
| `key` | both | the business key naming ONE occurrence: a string of 1–256 bytes or an integer. Never personal data |
| `within_ms` | expect | the deadline after the expect event's own time, 1 000 … 604 800 000 (7 days); required |
| `values` | both | up to 16 fields `[A-Za-z0-9._-]{1,64}` → string (≤ 256 bytes), number or boolean; `null` is "not reported". The fulfilment's values must equal the expectation's: numbers and decimal text compare as numbers (`"120.50"` = `120.5`), other strings exactly |
| `states` | expect | up to 16 states `[A-Za-z0-9._:-]{1,64}` that are a correct result |
| `state` | fulfil | the result's state |
| `critical` | expect | JSON `true`: an unmet one ranks like a broken critical flow |
| `show_key` | both | JSON `true`: keep the key as (scrubbed) text on the server |

* **Never sampled, never limited.** Like a check-in, the event is exempt from SDK `sampleRate`, server-side
  sampling and project quotas (§12): a sampled-out fulfilment would read as an unmet expectation.
* **Sealed at ingest, before the scrubber.** The server replaces `key` by `key_digest` and `values` by
  `value_digests` (`[[field, digest], …]`) — HMAC-SHA256 under a per-project key that never leaves the server,
  16 bytes as 32 letters `a`–`p` — and stores neither the key (unless `show_key`, then scrubbed as any string)
  nor any value. A malformed event is refused `invalid_schema` with the reason. A key that carries a mark of the
  SDK's scrubber (`[phone]`, `[email]`, …) is refused: it would equal every other key rewritten the same way. A
  value that carries one is not compared. The SDK scrubber leaves `key` alone while it reads as an id
  (`[\w.:-]{1,128}`), as it does for a check-in id.
* **One verdict per (name, environment, key):** `met` (fulfilled by the deadline as expected), `late` (correct,
  after it), `wrong` (a value differs or the state is not allowed — the field is named, never the value),
  `unmet` (no fulfilment by the deadline plus the server's settle time), `unknown` (no fulfilment, and the
  fulfilling side's SDKs reported drops in the window, or a rule's fulfilment events were refused or sampled —
  never `unmet` on missing evidence). A repeated side is counted as a duplicate; a fulfilment before its
  expectation waits for it (7 days); one after `unmet` / `unknown` revises it to `late` / `wrong`; the first
  fulfilment decides, a later different one is counted as conflicting.
* Server-side **rules** (`PUT /api/v1/projects/{project}/outcomes/{name}`) derive the same two sides from `domain`
  or `span` events the app already sends (a key attribute, optional `status` / `where` / compared attributes /
  allowed states). Their events stay ordinary events, sampled and limited as such; that is part of their loss check.

### 3.1 `recorder` (kinds `error`, `crash`)

What the SDK's flight recorder (§9.1) flushed with this event — and what it could no longer flush. It is the SDK's
own account, so that a reader can tell "nothing happened before the error" from "what happened was not kept".

```jsonc
"recorder": {
  "window_ms": 41200,          // time between the oldest flushed entry and the error
  "scope": "process",          // process: everything the runtime held · trace: the error's own trace (servers)
  "classes": {                 // only classes that held or evicted something; `{}` = the recorder was empty
    "network":    { "count": 40, "bytes": 18230, "evicted": 340 },  // 40 newest kept, 340 older ones evicted
    "breadcrumb": { "count": 100, "bytes": 35314, "evicted": 32 },
    "state":      { "count": 1, "bytes": 356, "evicted": 0 }
  },
  "evicted_exact": false,      // only ever `false`: scope `trace`, and evictions of this trace can no longer be told apart
  "recovered": true            // only ever `true`: crash events — the entries were read back from the device's store
}
```

* `count` entries were sent ahead of the event, in creation order, as ordinary events carrying
  `attributes.argus_recorder = "<class>"` (set by the SDK after scrubbing; an application attribute of that name is
  overwritten). `bytes` is their size as the recorder budgeted it — an estimate of the serialized size, exact for
  entries that were persisted. `evicted` counts entries of the class dropped since the previous flush because the
  class was over budget (or switched off).
* Absent: an SDK without the recorder, a disabled recorder, or a crash whose run left nothing in the store.
* Class names are `[a-z][a-z0-9_]{0,31}`; at most 16. The server keeps exactly these fields, as non-negative
  integers and booleans, and drops everything else in the object (it is never free text). A `recorder` that is not
  an object rejects the event (`invalid_schema`).

### 3.2 `flags` (kinds `error`, `crash`, `session`)

The feature flag / experiment evaluations the user had: `{ "<flag key>": "<variant>" }`.

| | |
|---|---|
| Entries | ≤ 64 per event; the SDK keeps the first 64 in the order they were set |
| Key | 1..64 characters (UTF-16 units in the SDKs) |
| Variant | a string (≤ 64 characters after scrubbing), a boolean or a finite number. Objects, arrays and `null` are not variants |

* On `error` / `crash`: the set in effect when the error happened. For a native crash it is the set the crashed run
  last wrote to the device (§9.1), attached by the launch that reports it.
* On `session.start`, and on one `session.flags` event after the set changed during the session (changes within one
  second are one event; at most 20 per session): the session **declares** its flags. This is what gives the server
  a denominator — `GET /api/v1/projects/{project}/issues/{issue}/flags` compares the sessions an issue affected with
  all sessions that declared the same flag, and answers `exposure_unknown` for flags that arrive on errors only.
* Not on any other event: flags are context for failures, not a telemetry dimension.
* Flag keys are application configuration, not personal data: they are **not** matched against the sensitive-key
  list (§10) — `new_token_flow: true` is kept as it is. String variants go through the value rules of §10.
* The server stores a variant as text (`true`, `2`, `0.25`): a string `"true"` and the boolean are one variant. An
  entry that does not fit the table is dropped; `flags` that is not an object rejects the event (`invalid_schema`).

### `web_vitals` (kind `navigation`, browser)

One event per page view, sent when the page is first hidden or an SPA route change ends the view.
No dedicated wire field: everything is in `attributes`, so older servers store it unchanged.

```jsonc
{
  "kind": "navigation", "name": "web_vitals",
  "duration_ms": 900,                    // page load (navigation start → loadEventEnd); full page loads only
  "attributes": {
    "route": "/offers/:id",              // normalized path of the view being reported, never the raw URL
    "navigation_type": "navigate",       // navigate | reload | back_forward | prerender | back_forward_cache | soft (SPA route change)
    "reported_on": "hidden",             // hidden | route_change
    "lcp":  { "value": 2600, "rating": "needs-improvement" }, // ms; full page loads only
    "fcp":  { "value": 400,  "rating": "good" },              // ms; full page loads only
    "ttfb": { "value": 120,  "rating": "good" },              // ms; full page loads only
    "cls":  { "value": 0.13, "rating": "needs-improvement" }, // unitless, per view
    "inp":  { "value": 304,  "rating": "needs-improvement" }, // ms, per view; absent without interactions
    "interactions": 3,                   // interaction count behind `inp`
    "timing": { "dom_interactive": 300, "dom_content_loaded": 350, "load": 900 } // ms; full page loads only
  }
}
```

`rating` is `good | needs-improvement | poor` by the published thresholds (LCP 2500/4000 ms, CLS 0.1/0.25,
INP 200/500 ms, TTFB 800/1800 ms, FCP 1800/3000 ms). A metric the browser cannot measure is absent, never `0`.
`occurred_at` is the report time (end of the view), not its start.
Read side: `GET /api/v1/projects/{project}/stats/web-vitals` (p75 per metric per route). LCP, INP and CLS are also
rolled up per release, route and hour and judged for regressions against the release's baseline (docs/adr/0013).

### `app_start` and `screen_vitals` (kind `navigation`, React Native)

The mobile counterpart of `web_vitals`, in the same shape: no dedicated wire field, every metric is
`attributes.<metric> = { "value": <ms>, "rating": "good | needs-improvement | poor" }`, and a metric that could not be
measured is absent, never `0`. `platform` (`ios` | `android`) is the event's own field.

```jsonc
{
  "kind": "navigation", "name": "app_start",
  "duration_ms": 812,                      // = the start metric's value; absent for an excluded start
  "attributes": {
    "start_type": "cold",                  // cold | warm
    "source": "native",                    // native: measured from the kernel's process start; js: no native module
    "route": "/home",                      // first screen (cold) / screen returned to (warm), when known
    "cold_start": { "value": 812, "rating": "good" },  // process start → first screen ready (native only)
    "js_boot":    { "value": 400 },        // SDK init → first screen ready; no rating
    "timing": { "native_init": 112, "js_init": 412, "first_native_frame": 300, "first_screen": 812 }, // ms since process start
    "excluded": "prewarmed",               // prewarmed | background_launch | backgrounded | implausible — then NO cold_start / warm_start
    "launch_hook": false,                  // only when false: native started from JS, so a background launch cannot be told apart
    "warm_start": { "value": 180, "rating": "good" },  // start_type warm: return to the foreground → first frame
    "activity_recreated": false            // warm, Android only
  }
}
{
  "kind": "navigation", "name": "screen_vitals",
  "duration_ms": 5400,                     // time the view was on screen (foreground only)
  "attributes": {
    "route": "/offers/[id]",               // normalised route / route name of the view, never ids
    "from": "/home",
    "view_type": "navigation",             // initial | navigation | resume (same route after a return to the foreground)
    "reported_on": "route_change",         // route_change | background
    "transition": { "value": 180, "rating": "good" },  // navigation start → commit of this route; absent without a start mark
    "js_stall": { "value": 600, "rating": "needs-improvement", "count": 1, "severe": 0, "total": 600 }, // JS thread
    "hang":     { "value": 0,   "rating": "good", "count": 0, "severe": 0, "total": 0 }                 // native main thread; absent without the native module
  }
}
```

For `js_stall` / `hang`, `value` is the **longest** stall of the view in ms (0 = none), `count` how many there were,
`severe` how many of those reached 2 s, `total` their sum. A stall is counted from 250 ms.

Ratings: `cold_start` 2000 / 5000 ms, `warm_start` 1000 / 2000 ms, `transition` 250 / 1000 ms (good `≤` first, poor `>`
second); `js_stall` / `hang`: good = no stall (`value < 250`), poor = a severe one (`value ≥ 2000`). These are Argus'
own bars (justified in `packages/sdk-react-native/src/vitals.ts`), not a published standard.
`occurred_at` is the report time; a warm start is stamped with the time of its first frame.
Read side: `GET /api/v1/projects/{project}/stats/mobile-vitals[?platform=ios|android]` — p75 per metric, app starts
per platform (with the count of excluded starts per reason), screen metrics per platform and route. `cold_start`
(cold, not excluded) and `transition` are also rolled up per release and hour and judged for regressions
(docs/adr/0013); so is the `duration_ms` of `server` and `consumer` spans (§6), keyed by `attributes.route`, else by
the span name. Every `server` / `consumer` span of `@getargus/node` carries `route`, a low-cardinality template:
`wrapHttpHandler` / `wrapFetchHandler` the request path with ids replaced by `:id` and no query, or the template the
app passes (`/listings/:id`, a Next.js `/api/listings/[id]`; ids left in it are still replaced); a tRPC call span
the procedure path; a BullMQ attempt `<queue>/<job name>`.

## 4. `exception`

```jsonc
{
  "handled": false,
  "fatal": true,
  "mechanism": "onerror",   // onerror | unhandledrejection | error_boundary | explicit | errorutils
                            // | next_request | trpc | bullmq | node_uncaught | node_rejection
                            // | native_ios | native_android | android_exit_info
  "capture_id": "uuid",     // same underlying Error seen via several paths shares one capture_id
  "values": [               // values[0] = the thrown error, values[1..] = cause chain (≤ 8)
    {
      "type": "TypeError",
      "message": "undefined is not a function", // ≤ 2048 bytes, scrubbed
      "stack": {
        "format": "js",     // js | hermes | java | native
        "premapped": false, // true when the runtime already applied source maps (node --enable-source-maps)
        "frames": [         // frames[0] = top of stack (most recent call). ≤ 128 frames
          { "function": "submitOffer", "file": "https://app.example/_next/static/chunks/app-123.js",
            "line": 1, "column": 53211, "debug_id": "uuid-optional", "in_app": true },
          // java:   { "module": "a.b.c", "function": "d", "file": "SourceFile", "line": 12 }
          // native: { "instruction_addr": "0x1042a4f10", "image_addr": "0x104200000", "image_uuid": "UUID",
          //           "symbol_addr": "0x...", "function": "optional", "package": "MyApp" }
        ],
        "raw": "optional raw stack string, ≤ 16 KiB"
      }
    }
  ],
  "component_stack": "optional React component stack ≤ 8 KiB",
  "debug_images": [         // native only
    { "type": "macho", "uuid": "E5B0A378-...", "arch": "arm64", "image_addr": "0x104200000",
      "image_size": 1234567, "name": "MyApp" }
    // { "type": "elf", "build_id": "hex", "arch": "arm64-v8a", "image_addr": "0x...", "name": "libfoo.so" }
  ]
}
```

Line numbers are 1-based. Columns are 1-based for `js`.

`format: "hermes"` means **bytecode frames** (`address at file:L:C` in the Hermes stack): `line` is the segment id + 1
and `column` is the **0-based virtual bytecode offset exactly as printed by Hermes** — the SDK forwards both numbers
untouched and the server looks the offset up in the Hermes-composed map. Hermes running from source (dev builds)
prints ordinary locations and must be sent as `format: "js"`.

## 5. `report` and `crash_context` (kind `crash`)

Native collectors do not pre-digest crash reports. They ship the raw record; the server owns parsing.

```jsonc
"report": {
  "format": "kscrash_json",   // kscrash_json | argus_android_uncaught | android_exit_info | android_tombstone_pb
  "version": "2.0.0",         // collector/report schema version as known by the collector
  "payload": { },             // JSON object for kscrash_json / argus_android_uncaught / android_exit_info
  "payload_b64": "..."        // base64 for binary formats (android_tombstone_pb)
},
"crash_context": {
  "context_revision": 17,                 // monotonically increasing per process_run_id
  "context_persisted_at": "2026-11-12T09:59:58.120Z",
  "identity_epoch": 3,                    // bumped on logout/identify
  "collector_report_id": "string",        // collector-native report id
  "installation_id": "uuid",
  "uncertain": false                      // true when the active operation at crash time cannot be proven
}
```

`event_id` for a crash is derived deterministically by the native module from
`(installation_id, process_run_id, collector_report_id)` (UUIDv5, namespace
`6ba7b811-9dad-11d1-80b4-00c04fd430c8`, name = the three values joined by `/`), so draining the same
report twice yields the same `event_id`.

The top-level `session_id` / `operation_id` / `subject_id` / `artifact_set_id` / `process_run_id` of a crash event
are those persisted for the **crashed run**, never those of the run that uploads the report.

### `argus_android_uncaught` payload (v1)

```jsonc
{
  "thread": { "name": "main", "id": 2 },
  "exceptions": [   // [0] = thrown, then cause chain
    { "class": "a.b.C", "message": "…",
      "frames": [ { "class": "a.b.c", "method": "a", "file": "SourceFile", "line": 12 } ] }
  ],
  "timestamp_ms": 1794477600000,
  "pid": 1234,
  "process_name": "com.example.app"
}
```

### `android_exit_info` payload (v1)

```jsonc
{
  "reason": "CRASH_NATIVE", // name of ApplicationExitInfo reason constant
  "reason_code": 5,
  "description": "…", "timestamp_ms": 1794477600000, "pid": 1234, "process_name": "com.example.app",
  "importance": 100, "pss_kb": 1, "rss_kb": 1, "status": 11,
  "matched_uncaught_event_id": "uuid-or-null", // set when the module proved it is the crash its uncaught handler captured
  "matched_event_id": "uuid-or-null",          // set when another shipped event (e.g. the tombstone) already represents this exit
  "match_uncertain": "outside_strict_time_window", // optional: a captured crash of the same process fits, but not provably (reason)
  "trace_text": "optional ANR/text trace ≤ 256 KiB"
}
```
`match_uncertain` (`outside_strict_time_window` · `multiple_candidates` · `candidate_already_matched`): the module found
an uncaught-handler record of the same pid and process that could be this crash but could not prove it — on a phone the
"app has stopped" dialog keeps the crashed process alive until it is answered, so the exit record can come long after the
handler ran. Such a record is an observation, like a matched one: a crash is never counted twice on a guess.
A native tombstone (API 31+) travels as a separate `android_tombstone_pb` report (`payload_b64`, the raw protobuf from
`getTraceInputStream()`); its companion exit-info record then carries `matched_event_id` = the tombstone event's id.
The server classifies exit records: `CRASH`/`CRASH_NATIVE` → crash, `ANR` → anr, everything else and every matched record →
observation (timeline only, never a second occurrence).

**Server output, not wire input** (ADR 0023 §4): the derived state of every crash-like event (`GET …/events/{id}`,
`derived.crash`) carries `classification`, `exit_reason`, `exit_kind` (`crash` · `anr` · `low_memory_kill` ·
`resource_kill` · `signal_kill` · `initialization_failure` · `user_stop` · `self_exit` · `package_update` ·
`other_kill`), `evidence` (`in_process_handler` · `os_exit_record` · `os_tombstone` · `heuristic`) and, when the report
has no stack, `stack_unavailable` with the reason. An SDK never sends these: they are computed by the worker, and a
client that put them on an event would see them dropped as undefined fields. Consent (`init({ consent })`) adds no
wire field either: it decides on the device whether an event is sent at all.

## 6. `span` (kind `span`)

```jsonc
"span": { "kind": "server", // server | client | internal | producer | consumer
          "start": "2026-11-12T10:00:00.000Z", "status": "error", // ok | error | unset
          "links": [ { "trace_id": "…", "span_id": "…" } ] }
```
`duration_ms`, `trace_id`, `span_id`, `parent_span_id` live on the event.

## 7. Response

HTTP 200 for every syntactically valid batch, even if individual events are rejected:

```jsonc
{
  "schema_version": 1,
  "batch_id": "…",
  "results": [
    { "event_id": "…", "status": "accepted" },
    { "event_id": "…", "status": "duplicate" },
    { "event_id": "…", "status": "rejected", "reason": "invalid_schema", "detail": "exception.values: empty" },
    { "event_id": "…", "status": "retryable", "reason": "quota" }
  ]
}
```

| status | SDK action |
|---|---|
| `accepted` | durable (committed). Delete from spool. |
| `duplicate` | already durable. Delete from spool. |
| `rejected` | terminal. Delete from spool, count in health as `rejected:<reason>`. |
| `retryable` | keep, retry later with the **same** `event_id`. |

Results are positional-safe **and** keyed by `event_id`. Events whose `event_id` is unparsable are reported with
`"event_id": null, "index": <n>`.

Reject reasons: `invalid_schema`, `too_large`, `unsupported_kind`, `subject_deleted`, `too_old`, `duplicate_in_batch`,
`quota_exceeded`, `sampled` (the last two: §12).
Retryable reasons: `quota`, `backpressure`. An SDK must treat a reason it does not know by its **status** alone.

`quota_exceeded` and `sampled` are `rejected`, not `retryable`, on purpose: the project asked the server to shed that
load, and a retry would send exactly the same load again. They are not an error in the event. `Retry-After` belongs
to whole-request throttling (HTTP 429 / 503) and is never set for per-event results.

| HTTP | Meaning | SDK action |
|---|---|---|
| 200 | per-event results | as above |
| 400 | envelope unparsable / wrong `schema_version` | terminal for the batch; drop + health counter |
| 401 / 403 | credential invalid / revoked | open circuit breaker (exponential, max 1 h); keep spool within TTL |
| 413 | request too large | halve the batch; a single event that still gets 413 is dropped (`too_large`) |
| 429 / 503 | throttled / unavailable | retry with backoff + full jitter; honor `Retry-After` |
| network error / timeout | unknown | retry with the same event ids |

The ACK is sent only **after** the Postgres transaction (event + dedup + job) commits.

## 8. Server-side dedup contract

Dedup key is `(project, event_id)`, retained ≥ 8 days (max client retry TTL is 7 days).
Events with `occurred_at` older than 8 days are rejected with `too_old`.

## 9. SDK delivery defaults

| Setting | Default |
|---|---|
| flush | 5 s or 50 events, 256 KiB batch target |
| normal event TTL | 72 h |
| error/crash TTL | 7 d |
| spool cap | 10 MiB (RN SQLite), IndexedDB best-effort (web) |
| retry | exponential backoff, full jitter, base 1 s, cap 5 min |
| drop priority | debug/network first → normal domain → errors last (reserved share for crashes) |
| flight recorder | §9.1: breadcrumbs, state marks, sampled-out telemetry and successful dependency calls, held per record class and sent only when an error follows (servers: the error's own trace) |

SDK must never instrument its own ingest requests. Data is scrubbed **before** it is written to the local spool.

### 9.1 Flight recorder

What an SDK keeps in memory for a possible later error. Nothing in it is sent unless an `error` or `crash` is
captured; then it is flushed ahead of that event, in creation order, and the event says what was flushed (§3.1).

| Class | Holds | Default budget (browser, mobile) | Servers (`ringScope: 'trace'`) |
|---|---|---|---|
| `navigation` | navigation, vitals and lifecycle events held back by sampling | 30 entries / 16 KiB | 30 / 16 KiB |
| `network` | request summaries held back by sampling, failures included | 40 / 32 KiB | 200 / 128 KiB |
| `operation` | domain events and spans held back by sampling | 40 / 32 KiB | 200 / 128 KiB |
| `dependency` | events a collector holds on purpose (`EventInput.delivery: 'ring'`): successful database, cache and outgoing HTTP calls of the Node SDK | 40 / 32 KiB | 400 / 256 KiB |
| `breadcrumb` | `breadcrumb()` | 100 / 64 KiB | 200 / 128 KiB |
| `state` | `mark()`: connectivity, memory warnings, app and auth state — never the identity | 20 / 8 KiB | 20 / 8 KiB |
| `console` | `console.error` / `console.warn`, off unless `recorder.console` is set | 20 / 16 KiB | 50 / 32 KiB |
| `interaction` | user interactions (`ui.*`, below), recorded by the browser SDK since 0.7.x (change record `browser-interaction-capture`) and by the React Native SDK with `<ArgusTouchBoundary>` (`react-native-interaction-capture`) | 30 / 16 KiB | 30 / 16 KiB |

* A class is over budget when it exceeds its entries **or** its bytes; its own oldest entry is evicted. No class can
  evict another's entries, so a polling request cannot push out the last navigation or a state mark. An optional total
  cap (`recorder.maxEntries`; the legacy `ringSize` is that cap with every class allowed to fill it) evicts the oldest
  entry of any class.
* `dependency` is its own class because these events are the highest-volume ones on a server: a request that makes
  two hundred queries evicts older queries, never the breadcrumbs or operations of its own or another request. A
  collector's `delivery: 'always'` (a failed or slow call) is sent whatever the SDK's sample rate says and is not held.
* Budgets are set per class in `init({ recorder: { classes: { network: { maxEntries, maxBytes } } } })`;
  `maxEntries: 0` switches a class off, `recorder.enabled: false` (or `ringSize: 0`) the whole recorder.
* **Scrubbing is deferred, never skipped.** An entry is held as a bounded structural copy of what the application
  passed (taken when it is recorded, so later mutation cannot change it); `beforeSend` and the scrubber of §10 run
  when it leaves memory — on its way to the spool, to the device's recorder store, or out of the debugging accessor.
  There is no other way out. An entry estimated above 16 KiB is scrubbed at once, which bounds its strings.
* **Servers** flush per trace: an error takes the entries of its own trace and those without one; `evicted` counts
  the same entries. More than 2048 traces with evictions at once make that count a lower bound (`evicted_exact: false`).
* **Mobile, across a native crash.** With native crash capture and a store (SQLite or MMKV), the recorder is mirrored
  to the device under the native `process_run_id`: scrubbed entries, in batches — at most once per
  `recorder.persistIntervalMs` (default 1 s) or 32 entries, at once when the app goes to the background and after an
  error flushed the recorder — and the flag set (§3.2) at every change. The next launch reads the store of the run a
  drained crash report belongs to, sends its entries ahead of the report and puts `flags` and `recorder`
  (`recovered: true`) on it. Entries recorded within the last batch interval before the process died are lost; a run
  without a crash report leaves nothing behind.
* **Browser, across a page load.** On `pagehide` the newest 50 entries / 32 KiB are written once to `sessionStorage`
  (scrubbed) and taken back by the next document of the same tab and product session. Nothing is written while the
  page is alive: an error flushes the recorder into the durable spool by itself.
* `logout` (`reset()`) empties the recorder, its store and the flag set.
* Flushed entries are events of their own kind (`domain`, `network`, `lifecycle`, …): §12 sampling and quotas apply
  to them as to any event. `recorder` on the error is what the SDK sent, not what the server kept.

### 9.2 User interactions (class `interaction`)

What a reproduction has to press, never what the user typed or saw (ADR 0040). `kind: "domain"`, held in the flight
recorder, `attributes.argus_recorder = "interaction"`. Sent with an error (like every class), and — this class alone —
ahead of a `network` event whose request got no answer or a 5xx, when no error came with it: what the class holds
then is taken (sent once), its evictions are left for the next error's `recorder` account, and the network event
carries no `recorder`:

```jsonc
{ "kind": "domain", "name": "ui.click", "level": "info",
  "attributes": {
    "target": { "tag": "button", "role": "button", "name": "Send offer", "test_id": "offer-send",
                "selector": "[data-testid=\"offer-form\"] > button[type=\"submit\"]" },
    "argus_recorder": "interaction" } }
// ui.input: "input": { "kind": "email", "length": "9-32" }   (password / file: { "kind" } only)
// ui.key:   "key": "Enter"        (Enter | Escape | Tab | ArrowUp | ArrowDown | ArrowLeft | ArrowRight)
// ui.submit: target is the form;  a same-origin link adds "href": "/listings/:id" (route shape)
```

| Field | Rule (browser SDK) |
|---|---|
| `target.tag` | lowercase tag name |
| `target.role` | `role` attribute (first token), else the implicit role of `button` / `a` / `input` / `select` / `textarea` |
| `target.name` | wording the app's code wrote: `data-argus-name`, else `aria-label`, else the field's first `<label>`, else the value of an `<input type=submit\|button\|reset>`, else the text of an element whose role is `button`, `tab`, `menuitem`, `checkbox`, `radio` or `switch`. Whitespace collapsed, at most 48 characters, no run of three digits and no `"` / `\`; otherwise absent. Link, cell and any other page text never |
| `target.test_id` | the app's test id attribute (`testIdAttribute`, default `data-testid`), at most 64 characters, no run of three digits |
| `target.href` | links on the page's origin: the path, URL-normalized (§10) |
| `target.selector` | the nearest of: `[<test id attribute>="…"]`, `#id` (an id of `[A-Za-z][\w-]{0,63}` without three digits), else `tag[name="…"]`, else `tag`, `tag[type="…"]` with `:nth-of-type(n)` (n ≤ 99) when the parent has several children of that tag; at most three levels joined by ` > ` |
| `input.kind` | the input `type`, `textarea` or `select` |
| `input.length` | `empty`, `1-8`, `9-32`, `33-256`, `257+`: the committed value's length in UTF-16 units, never its content |

* Recorded: `click` on the nearest interactive ancestor (not a click into a text field: its committed value is the
  `ui.input`), `submit`, `change` of a text-like field, select or file input (checkbox / radio: the click is the
  step), `keydown` of a named key without Ctrl / Meta / Alt and not repeated (arrows inside a text field are caret
  moves, not recorded). Only events the browser marks `isTrusted`.
* Not recorded: anything inside `[data-argus-ignore]`; `contenteditable` content; route changes (the navigation
  collector's events).
* Off with `init({ collect: { interactions: false } })` or `recorder.classes.interaction.maxEntries: 0`; installed
  only while the client is active (never when disabled or consent is withheld).
* The server scrubs `attributes` as always (§10) and the recipe reads only these fields (crates/server/src/repro).

**React Native** (`@getargus/react-native` with `<ArgusTouchBoundary>` around the app's root, ADR 0042) sends the
same events and fields, with these differences:

| Field | Rule (React Native SDK) |
|---|---|
| `target.tag` | the `displayName` of the component that handled the press (the outermost of the ancestors sharing its handler: `Button`, `Pressable`, `TouchableOpacity`, `Text`, `TextInput`); mixed case, `[A-Za-z][A-Za-z0-9_-]{0,31}`; absent when none is set |
| `target.role` | `role`, else `accessibilityRole` (lowercased); `textbox` for a text field |
| `target.name` | `data-argus-name`, else `accessibilityLabel` / `aria-label`, else a text field's `placeholder`, else the text inside an element whose role is `button`, `tab`, `menuitem`, `checkbox`, `radio`, `switch` or `togglebutton`; the browser's limits. Row, card, link and any other text never |
| `target.test_id` | `testID` (at most 64 characters, no white space, no run of three digits) |
| `target.href` | an expo-router `Link`'s `href` starting with `/`, URL-normalized (§10) |
| `target.selector` | never sent |
| `input.kind` | `password`, `one-time-code`, `cc-number` (these three without `length`), `email`, `tel`, `number`, `url`, `search`, `textarea`, `text` — from `secureTextEntry`, `textContentType`, `autoComplete`, `inputMode`, `keyboardType`, `multiline` |
| `input.length` | the committed text's length in UTF-16 units, as a class |

* Recorded: `ui.click` for a one-finger touch that ended within 12 dp of its start on a component with an `onPress` /
  `onLongPress` handler that is not disabled (not a touch into a text field); `ui.input` when a field that was typed
  into ends editing, or before the next tap or return key; `ui.key` `Enter` for a text field's return key. No
  `ui.submit`.
* Not recorded: anything inside `<ArgusIgnore>` or under a `data-argus-ignore` prop; gestures; native controls
  without a press handler.
* The server accepts a mobile event's (`platform` `ios` / `android`) target with a mixed-case `tag`, and with its
  `tag` alone (a tap on an unnamed component); browser targets keep the lowercase rule and need a test id, selector
  or name.

## 10. Scrubbing (applies in SDK before spool, and again in server before durable write)

* Sensitive keys → value replaced by `"[redacted]"`. A key is sensitive when, case-insensitively,
  * it **contains** one of `password|passwd|secret|token|authorization|cookie|api_key|apikey|sessionid|session_id|creditcard|credit_card|cardnumber|card_number`, or
  * one of its **word segments** equals `pin|otp|cvv|cvc|ssn|tckn|iban|card`. Segments are produced by splitting on
    non-alphanumerics and camelCase boundaries (`userPin` → `user`,`pin`; `OTPCode` → `otp`,`code`; `shipping` is one segment and is *not* sensitive).
* String values, replaced in this order (`\b`, `\d`, `\s` are ASCII; rules 3, 4, 7 and 8 since 0.7.0-rc.1 (final: 0.8.0) / the server of
  2026-11-14, owner decision of that day, ADR 0031):
  1. JWT-like `eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]{5,}` → `[jwt]`
  2. `(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{8,}` → `Bearer [redacted]`
  3. credentials → `[credential]`; a PEM private key block → `[private key]`. The list is `CREDENTIAL_RULES` in
     `packages/sdk-core/src/shapes.ts` (the tarball scan reads the same list):

     | Shape | Pattern |
     |---|---|
     | PEM private key, up to its END line or the end of the text | `-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?(?:-----END [A-Z ]*PRIVATE KEY-----\|$)` |
     | Anthropic / OpenAI | `\bsk-(?:(?:ant\|proj\|svcacct\|admin)-[A-Za-z0-9_-]{20,}\|[A-Za-z0-9]{32,})` |
     | GitHub | `\bgh[pousr]_[A-Za-z0-9]{36,}`, `\bgithub_pat_[A-Za-z0-9_]{40,}` |
     | npm | `\bnpm_[A-Za-z0-9]{36}` |
     | Slack token, webhook URL | `\bxox[abposr]-[A-Za-z0-9-]{10,}`, `hooks\.slack\.com/services/T[A-Za-z0-9]+/B[A-Za-z0-9]+/[A-Za-z0-9]+` |
     | AWS access key id, with the secret written next to it | `\b(?:AKIA\|ASIA)[0-9A-Z]{16}\b(?:[ \t]*[,:;=\|][ \t]*["']?[A-Za-z0-9/+]{40})?` |
     | AWS secret by its name (the name is kept: `aws_secret_access_key=[credential]`) | `\b(?:aws_secret_access_key\|AWS_SECRET_ACCESS_KEY\|aws_secret_key\|AWS_SECRET_KEY\|secretAccessKey\|SecretAccessKey)["']?[ \t]*[:=][ \t]*["']?[A-Za-z0-9/+]{40}` |
     | Stripe secret / restricted key, webhook signing secret (also Argus's) | `\b(?:sk\|rk)_(?:live\|test)_[A-Za-z0-9]{16,}`, `\bwhsec_[A-Za-z0-9+/=]{24,}` |
     | Google API key | `\bAIza[0-9A-Za-z_-]{35}` |
     | Argus API keys and MCP tokens | `\bargus_(?:pk\|up\|rk\|ak\|fk\|mt\|mr)_[0-9A-Za-z]{16,}` |

     A 40-character secret alone is not a shape (it is also a commit SHA); `pk_…` (Stripe publishable) and
     `argus_cl_…` (an OAuth client id) are public.
  4. a secret written after its name → the name kept, the value `[redacted]` (`maskNamedSecrets` in shapes.ts). The
     name: `password|passwd|passphrase|pwd|secret|token|api[ _-]?key|authorization|cookie|session[ _-]?id|şifre|sifre|parola`
     (ASCII letters case-insensitive; `Şifre` too), at the end of a longer name as well (`db_password`,
     `access_token`, `x-api-key`; not `max_tokens`, `token_count`, `tokens`); then `=` or `:` (a closing quote of
     the name before it allowed, as in JSON) or white space; optionally the scheme `Basic` / `Digest`; then the
     value — quoted up to its closing quote, or bare up to white space or `"'`,;&(){}<>[]`. Masked when the value is
     quoted, follows `=` written right after the name (`password=…`, an assignment) or a scheme and has a letter or
     digit, or — after `:`, white space or a spaced `=`, where the words of a sentence or an SQL statement stand — has
     a digit among at least four letters and digits, or twenty of them. Kept, so that messages about secrets and the
     SDK's literal-free statement shapes stay readable: `token expired`, `invalid token`, `password is required`,
     `password: required`, `token: null`, `reset your password in 24 hours`, `Authorization: Bearer [redacted]`,
     `u.token = ?`, `SET token = excluded.token`. Not caught: a bare value of letters only
     after a space or colon (`password letmein`), `password is hunter2`, Turkish suffixed forms (`şifreniz 1234`).
  5. e-mail `[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}` → `[email]`
  6. embedded URLs `https?://[^\s"'<>)]+` → normalized URL (see below)
  7. IBAN → `[iban]`: at a word boundary, a country code of the SWIFT IBAN registry (`IBAN_COUNTRIES` in shapes.ts,
     89 countries; `TR` = 26 characters) and two digits, then exactly that country's length of `[A-Z0-9]` in total,
     a single space allowed between characters after the first four (the print form `TR33 0006 1005 …`), no word
     character after the last one, passing ISO 13616 mod 97. Uppercase only: a lowercase 16-character hex id after
     `be` + two digits has the length of a Belgian IBAN and passes mod 97 one time in 97.
  8. IP addresses, never kept in full:
     * IPv4 `[0-9]{1,3}(?:\.[0-9]{1,3}){3}`, every octet 0–255 without a leading zero, not preceded by a word
       character or `.`, not followed by a word character or by `.` and a digit → last octet `0`
       (`203.0.113.42` → `203.0.113.0`). Kept: loopback `127.x.x.x` and `0.0.0.0` (they identify nobody).
       Not addresses: `v1.2.3.4`, `1.2.3.4.5`, `1.2.3.4a`, `01.02.03.04`, `256.1.1.1`, `10.0.19045`.
     * IPv6: 8 groups, or fewer around one `::`, of 1–4 hex digits, at least two groups and one decimal digit, not
       inside a word or a longer hex / colon run; a single leading or trailing `:` is punctuation
       (`ip:2001:db8::1`); a group followed by `.` and a digit starts an embedded IPv4 address, which the IPv4
       rule masks → the first 48 bits, `2001:db8:85a3::` (lowercase, trailing zero groups dropped). Not
       addresses: `::1`, `fe80::`, `ab::cd`, `std::fmt`, `10:20:30`, `00:1a:2b:3c:4d:5e`, `a.js:10:20`.
     * **Version keys**: rule 8 does not apply to a value whose key (at any level above it in the walk) has a word
       segment `version` (`version`, `app_version`, `osVersion`, `os.version`; not `versions`): a version there
       is never read as an address. Every other rule still applies there. The protocol's own version fields
       (`release`, `dist`, `sdk.version`, `app.version` / `build`) are not scrubbed or are identifier positions.
  9. card-like `\b(?:\d[ -]?){12,18}\d\b` whose digits pass Luhn → `[card]`
  10. TR phone `(?:\+90|0090|\b0)[ -]?5\d{2}[ -]?\d{3}[ -]?\d{2}[ -]?\d{2}\b` → `[phone]`
  11. TR identity number `\b[1-9]\d{10}\b` passing the TCKN checksum → `[tckn]`
* Rules 9–11 (the digit rules) never apply to a match that overlaps a UUID-shaped token
  (`[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}`): debug ids and event ids are identifiers.
* Every rule is idempotent: the server applies them again to what an SDK already scrubbed, and a masked value masks
  to itself (`203.0.113.0`, `2001:db8::`, `[iban]`).
* URL normalization: query string and fragment removed; path segments that are all digits, a UUID, ≥ 16 hex chars,
  or contain `@` → `:id`. Userinfo (`user:pass@`) removed.
* Where it applies:
  * `attributes` (recursive): sensitive keys + all string-value rules; a string that is entirely a path (`/a/b?c`) is also URL-normalized;
  * exception `message`: string-value rules;
  * `stack.raw`, `component_stack`: every rule but 6 (URLs there are code locations; their IP hosts are masked);
  * frame `file`: query string and fragment removed, nothing else (hashed chunk names must survive for artifact matching);
  * `report.payload`: sensitive keys + every rule but 6 on string leaves;
  * `flags` (§3.2): all string-value rules on string variants (rule 8 not under a version key), then the length
    bound. Keys are **not** checked against the sensitive-key list: they are flag names. `__proto__` is never a flag key;
  * `recorder` (§3.1): not scrubbed by the SDK (it produces only numbers and two booleans); the server rebuilds it
    from the named fields, so nothing else can ride along;
  * `device`, `app`: as `attributes`, in the server only (the SDKs take both from the platform).
* Identifier fields (`event_id`, `trace_id`, `subject_id`, …) are validated, never pattern-scrubbed.
* **Protocol identifiers inside scrubbed objects** are left as they are — exactly the positions below, and only while
  the value matches the grammar; otherwise it is scrubbed like any string. The list is closed and positional (event
  kind + name + top-level key). It is never a pattern on key names: an application chooses its own attribute keys, and
  a key it happens to call `check_in_id` on another event is its own free text. A key the application declared
  sensitive (`extraSensitiveKeys`) is still redacted.

  | Where | Key | Grammar | Why |
  |---|---|---|---|
  | `attributes` of `health` / `argus.monitor.checkin` (§11) | `monitor` | `[a-z0-9][a-z0-9._-]{0,99}` | validated at ingest; a rewritten value rejects the check-in and the run reads as missed |
  | | `check_in_id` | `[A-Za-z0-9_-]{1,64}` | pairs the two check-ins of a run; jobs use a timestamp as run id |
  | `app` (server) | `version`, `build`, `runtime_version`, `update_id` | `[A-Za-z0-9._+-]{1,64}` | a build number is often `yyyymmddHHMMSS` |

### 10.1 Identifiers an SDK generates

An identifier that travels in a scrubbed position must survive both scrubbers **by its form**, not by an exemption:
it is a UUID, or it has fewer than 11 decimal digits in all. The digit rules need at least 11 (phone, identity
number) or 13 (card) digits — a card or phone number may have spaces or dashes between them — and stop at a UUID.

| Identifier | Where | Form | Digit rules |
|---|---|---|---|
| `event_id`, `batch_id`, `session_id`, `runtime_id`, `process_run_id`, `operation_id` | own fields | UUID | fields are not scrubbed |
| `trace_id`, `span_id`, `parent_span_id` | own fields | 32 / 16 hex | fields are not scrubbed. Never written into attributes or messages: an all-decimal 16-digit span id is card-like as text |
| `request_id`, `subject_id`, `artifact_set_id`, `release`, `dist` | own fields | application-chosen | fields are not scrubbed (validated / bounded) |
| `exception.capture_id`, `attributes.capture_id` | `exception`, `attributes` | UUID | UUID rule |
| BullMQ `execution_id` | `attributes` | `ex1` + 32 letters | no digits |
| `db.statement_fingerprint`, `http.fingerprint`, stats `f` | `attributes` | `dp1` + 32 letters | no digits |
| `db.statement_shape`, `db.key_pattern` | `attributes` | literal-free text built by the SDK | **scrubbed** like any string, and unchanged by it: the SDK emits no quote, no number outside an identifier, no URL. The server re-checks a shape before showing it and withholds one that could hold a literal |
| monitor `check_in_id` — generated | `attributes` | UUID, or the BullMQ `execution_id` | UUID rule / no digits |
| monitor `check_in_id` — chosen by the job, `monitor` slug | `attributes` | §11 grammar | listed position above |
| Next.js `digest` (default) | `attributes` | decimal 32-bit hash, ≤ 10 digits | too short for any rule. A digest the application sets itself is its own text |
| `app.build`, `app.version`, … | `app` | application-chosen | listed position above (server) |
| BullMQ `job_id`, `queue_namespace` | `attributes` | application-chosen | **scrubbed**, deliberately: not identifiers of the protocol. `execution_id` exists so that nothing depends on them |

Shared tests: `crates/domain/src/scrub.rs` and `packages/sdk-core/test/scrub.test.ts` generate these forms from the
same description; `packages/sdk-node/test/identifiers.test.ts` runs the SDK code paths that produce them. The Rust mobile
core (`crates/mobile-core`) applies the same identifier positions; `fixtures/conformance/scrub.json` holds the cases.
`attributes.argus_recorder` (§3.1) is one of the seven class names: letters only.

## 11. Monitor check-ins (scheduled jobs)

A scheduled job reports its runs as ordinary events on `POST /v1/events` — no extra endpoint, same batching,
spool, dedup and retries. The reserved name `argus.monitor.checkin` on kind `health` marks a check-in. It is a
`health` event on purpose: SDKs never sample `health` out, and a dropped check-in would read as a missed run.
It is additive within `schema_version` 1: a server that does not know the name stores it as any other health event.

```jsonc
{
  "event_id": "…", "kind": "health", "name": "argus.monitor.checkin",
  "occurred_at": "2026-11-12T03:00:04.120Z",   // when the run started (in_progress) or ended (ok | error)
  "duration_ms": 5321,                         // optional, on ok | error: how long the run took
  "environment": "production",                 // matched against alert rules, as for errors
  "attributes": {
    "monitor": "nightly-report",               // slug, [a-z0-9][a-z0-9._-]{0,99}; unique per project
    "status": "ok",                            // in_progress | ok | error
    "check_in_id": "0193b2c4-…",               // optional, 1..64 of [A-Za-z0-9_-]; same value on the
                                               // in_progress and the final check-in of ONE run
    "schedule": {                              // optional; creates the monitor on first sight, updates it on change
      "cron": "0 3 * * *",                     //   5 fields (a leading seconds field is accepted), OR
      "timezone": "Europe/Istanbul",           //   IANA name, cron only, default "UTC"
      "every_seconds": 300,                    //   a fixed interval (1..31622400) instead of cron + timezone
      "grace_seconds": 60,                     //   0..86400, default 60: how late a run may check in
      "max_runtime_seconds": 1800              //   1..604800, default 1800: how long a run may stay in_progress
    }
  }
}
```

Rules:

* Validated at ingest like any event: a bad slug, status, id or schedule rejects **that event** with
  `invalid_schema` (`detail` starts with `monitor check-in:`), so an SDK sees it in the batch result.
* A check-in **with** `schedule` upserts the monitor: the SDK is the source of truth, and a changed schedule
  restarts the monitor (state `pending`, open incident resolved). `grace_seconds` / `max_runtime_seconds`
  that are absent keep the stored value. A check-in **without** `schedule` for a monitor that does not exist
  is accepted and ignored (monitors can also be declared through `POST /api/v1/projects/{project}/monitors`).
* `in_progress` accounts for the scheduled run and starts the runtime budget; it does not by itself make a
  failing monitor healthy. `ok` / `error` end the run. A final check-in without a preceding `in_progress`
  is valid (heartbeat style).
* The check-in time is `occurred_at` (client clock), capped at the server's receive time. Check-ins older than
  the newest one already applied are ignored, so retries and reordered delivery cannot move a monitor backwards.
  A check-in stamped up to `min(grace_seconds, 60 s, ¼ of the gap between runs)` **before** a cron tick counts
  for that tick (clock skew between the job host and the server).
* Server states: `pending` (no check-in yet) · `ok` · `missed` (no check-in within schedule + grace) ·
  `timed_out` (`in_progress` longer than `max_runtime_seconds`) · `failed` (`error`). See `docs/adr/0006`.

## 12. Project quotas and server-side sampling

A project may limit what the server stores (`PUT /api/v1/projects/{project}/settings/ingest`, admin key; `GET` with a
read key). Nothing is configured by default: only the deployment-wide token bucket applies (whole request, HTTP 429).

```jsonc
{
  "max_events_per_minute": 6000,                              // all non-error telemetry without a limit of its own; null = unlimited
  "max_errors_per_minute": 60000,                             // kind `error` only, ≥ 1; null = unlimited
  "max_per_kind_per_minute": { "network": 1000, "span": 500 },// domain | network | navigation | lifecycle | session | span
  "sample_rates": { "network": 0.25, "span": 0.1 }            // fraction kept, 0..1: domain | network | navigation | lifecycle | span
}
```

`PUT` replaces the whole object (`{}` = unlimited again); unknown fields and kinds are refused with 400 `invalid_settings`.

| Event | Sampling | Limit |
|---|---|---|
| `crash` | never | never dropped by quota |
| `error` | never | `max_errors_per_minute` only — telemetry limits never touch errors |
| `health` named `sdk.health` or `argus.monitor.checkin` | never | never (a dropped check-in would read as a missed run) |
| kind with an entry in `max_per_kind_per_minute` | its `sample_rates` entry | its own limit, **instead of** the shared one |
| any other event | its `sample_rates` entry | `max_events_per_minute` |

* **Result.** A dropped event is answered `rejected` with reason `quota_exceeded` or `sampled` and a human-readable
  `detail`. The SDK deletes it and counts `rejected:quota_exceeded` / `rejected:sampled` in its health drops; it never
  retries it. Other events of the same batch are unaffected.
* **Sampling is deterministic.** The key is `session_id`, else `trace_id`, else `event_id`; the event is kept when
  `uint64_be(SHA-256(key)[0..8]) >> 11` divided by 2^53 is below the rate (`session_id` / `event_id` hashed as their
  16 raw bytes, `trace_id` as its 32 hex characters). A session — or a trace outside any session — is therefore kept or
  dropped as a whole, on every server and on every retry, and a session kept at one rate is kept at every higher rate.
  Sampling runs before the limits: sampled-out events use no quota.
* **Windows** are fixed wall-clock minutes of the server's receive time. A burst across a minute boundary can pass up
  to twice a limit within 60 seconds.
* **Limits are per server process** (in memory, no database work per event). With N server processes behind a load
  balancer a project can pass up to N × a configured limit. Sampling is unaffected. A settings change applies at once
  on the server that received it and within 30 s on the others.
* **Visibility.** `GET /api/v1/projects/{project}/stats/ingest-drops?hours=1` → `total`, `by_reason`, `by_kind`
  (`[{kind, reason, count}]`), hourly `series`, `last_drop_at`; the same total is under `server.ingest_drops` of
  `GET …/health/sdk`. Prometheus: `argus_ingest_dropped_events_total{project="<project id>",kind,reason}`. Counters are
  persisted per project / minute / kind / reason (kept 14 days) by a background flush every 10 s, so a hard kill of a
  server can lose its last 10 s of counts — never events that were acknowledged.
* A retried batch is judged again: an event that was stored is answered `duplicate` or, if the window is full by then,
  `quota_exceeded` — both terminal, neither stores it twice. Such a repeat is counted as a drop again.
