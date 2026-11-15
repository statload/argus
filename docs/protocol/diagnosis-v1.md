# Integration diagnosis v1: `argus.sdk-diagnostics`, `argus.diagnosis`, `argus.doctor`

"Why does Argus not show my error?" is answered from three vantage points (ADR 0022). Each has its own document;
`argus-build doctor` joins them into a fourth. All three are additive within `schema_version` 1: a consumer must
ignore fields it does not know, and a new check id or problem code is not a breaking change.

Common to all: every finding has a **status** — `pass`, `warn`, `fail` or `unknown` (the SDK document uses
`severity` `error` / `warning` / `info` for its problems) — the **evidence** it rests on, and for every `warn` / `fail`
a **cause** (what is wrong, in one sentence) and a **fix** (the concrete step). `unknown` means the vantage point could
not see it, never "probably fine". No document carries event content, a key (DSNs are masked to
`https://argus_pk_ab…@host`) or a URL other than origins the user configured.

## 1. `argus.sdk-diagnostics` — inside the running app

`getDiagnostics()` from `@getargus/browser`, `@getargus/node`, `@getargus/react-native` (or `@getargus/core` with a
client). No network of its own, bounded (a few KiB), safe in production. Not imported by `init` or the capture path,
so a bundle that never calls it does not contain it.

```jsonc
{
  "schema": "argus.sdk-diagnostics", "schema_version": 1,
  "sdk": { "name": "argus-browser", "version": "0.8.0" },
  "enabled": true, "disabled_reason": "no_dsn",            // disabled | no_dsn | invalid_dsn | no_fetch (absent when enabled)
  "runtime": { "id": "…", "platform": "web", "inits": 1, "copies": 1, "page": { "origin": "https://shop.example", "online": true } },
  "config": { "dsn": "https://argus_pk_ab12…@argus.example", "endpoint": "https://argus.example", "key_kind": "ingest",
              "release": "web@1.4.0", "dist": null, "environment": "production", "artifact_set_id": "web-1.4.0-…",
              "sample_rate": 1, "sessions": true, "trace_propagation_targets": 1, "before_send": false, "debug": false },
  "transport": { "delivered": 42, "last_success_at": "…", "last_failure": "auth", "last_failure_detail": "http_401",
                 "last_failure_at": "…", "consecutive_failures": 3, "circuit": "open" },
  "queue": { "depth": 7, "bytes": 5120, "storage": "indexeddb", "durable": true, "dropped": { "overflow_low": 2 } },
  "sampling": { "rate": 1, "session_sampled": true },
  "recorder": { "enabled": true, "entries": 12, "bytes": 2100 },
  "capabilities": { "durable_spool": true, "native_module": false, "csp_blocked": "connect-src", "init_count": 2, … },
  "problems": [ { "code": "delivery_http_401", "severity": "error", "message": "…", "fix": "…" } ]
}
```

`last_failure_detail` is a code: `http_401`, `http_403`, `http_429`, `http_5xx`, `timeout`, `dns:<code>`,
`tls:<code>`, `refused:<code>`, `network:<code>` (Node names the reason), `fetch_failed` (a browser does not: CORS,
CSP, an ad blocker, offline, DNS and TLS look the same to the page), `csp` (the page's `securitypolicyviolation` event
named the ingest origin).

Problem codes: `not_initialised`, `no_dsn`, `invalid_dsn`, `no_fetch`, `disabled`, `wrong_key_kind`,
`initialised_twice`, `sdk_copies`, `csp_blocked`, `offline`, `delivery_<detail>`, `queue_dropped`, `server_quota`,
`server_sampled`, `server_rejected`, `before_send`, `spool_error`, `dropped_unsendable`, `queue_not_durable`,
`session_sampled_out`, `no_health`, `native_module_absent`, `native_crash_capture_off`, `fatal_error_not_kept`
(iOS / Android, `fatal_delivery: "best_effort"`: an in-memory queue, so a fatal JS error is sent only if its request
completes within `fatalPersistTimeoutMs` before the app closes), `no_release`, `no_artifact_set_id`, `nothing_sent`.

`init({ debug: true })` (or a function) logs the disabled reason and each new delivery failure as one line with its
code, never a key or a URL.

### What the server learns: `sdk.health`

The health report (wire-v1 §5, kind `health`, name `sdk.health`) carries the same facts: `last_failure_detail`,
`last_failure_at`, `sdk` (`name@version`), and in `capabilities` `init_count` / `sdk_copies` (only when above 1),
`csp_blocked`, and the platform's `durable_spool`, `native_module`, `native_crash_capture`, … React Native adds (since
0.8.1) `updates_launch` (`absent` / `disabled` / `embedded` / `ota`: which bundle runs as expo-updates says; `disabled`
is expo-updates installed without an updates URL, which runs the embedded bundle and uses the native build's artifact
set id), `trace_propagation` (`targets` / `off`: whether any request can carry `traceparent`; with `off` the release
monitoring's `trace_link` of the app is not applicable, ADR 0038 §9) and `fatal_delivery` (`next_start` /
`best_effort`, as `@getargus/node`). A runtime reports with
the first error of a session (at most once a minute) besides the periodic report, so an error session is not
silent (`healthIntervalMs: 0` turns both off).

## 2. `argus.diagnosis` — the server

`GET /api/v1/projects/{project}/diagnose` (read key or dashboard session; also `argus diagnose` and the MCP tool
`diagnose_integration`). Parameters: `event_id`, `release`, `platform`, `environment`, `session_id`, `minutes`
(default 60) or `from` / `to`. Windows are **server receive time**: a skewed client clock cannot hide anything.

```jsonc
{
  "schema": "argus.diagnosis", "schema_version": 1, "project": "shop",
  "scope": { "from": "…", "to": "…", "time_basis": "server received_at", "event_id": null, "release": null, … },
  "verdict": { "status": "problems", "summary": "processing (worker): no worker is processing jobs …",
               "failed": ["processing"], "warnings": [], "unknown": ["trace_link"] },   // status: ok | warnings | problems | no_data
  "checks": [ { "id": "processing", "title": "processing (worker)", "status": "fail", "summary": "…",
                "evidence": { … }, "cause": "…", "fix": "…" } ]
}
```

| Check | Fails / warns when |
|---|---|
| `event` (with `event_id`) | the event was refused by ingest (reason, detail, time), never reached the project, is stored but waiting in a lane, dead-lettered, or is not an error (no issue) |
| `ingest_auth` | requests with a revoked key or a key of another kind that names this project |
| `arrival` | nothing of the scope arrived in the window |
| `ingest_rejections` | malformed / too old / deleted-subject events, refused requests (rate limit and backpressure only warn) |
| `ingest_drops` | quota (fail for errors) and server-side sampling (warn), with the project's limits |
| `duplicates` | never fails: how many events were answered `duplicate` |
| `flood` | warns when a flood cap (ADR 0034 §1) held new issues or alerts in the window: errors stored without an issue, alerts not sent, which cap and the subject that tripped it; evidence: the caps in force and the hours (`GET …/stats/flood`) |
| `artifact_storage` | warns at 80 % of the project's artifact storage quota or when builds were evicted in the window (ADR 0034 §3) |
| `processing` | a due job of the project older than 60 s: no worker at all, no slots for the lane, or a backlog |
| `dead_letters` | jobs of the project dead-lettered in the window, with the last error and the re-run step |
| `issue_visibility` (with `event_id`) | the event's issue is resolved (and why the occurrence did not regress it) or merged |
| `build_identity` | errors without a release |
| `symbolication` | unresolved errors; quotes the first unresolved lookup of the artifact diagnosis report (`…/events/{id}/symbolication`). An unresolved group whose reported event is a Node process running its source (`artifacts_not_applicable` in the report) is not counted: it passes with an explanation and `evidence.not_applicable`; a bundled or compiled Node server without an artifact set id still fails on `no_artifact_set_id` |
| `trace_link` (title `client → backend trace`) | client errors — a browser (`web`) or a mobile app (`ios` / `android`: React Native, Expo) — whose trace has no server event, else failed client requests (`network`, error outcome or 5xx) that sent `traceparent` (not `trace_propagated: false`) whose trace has none: no server events, no inbound `traceparent`, or other trace ids. A browser sends `traceparent` to its own origin by default, an app only to the hosts in `tracePropagationTargets`; the fix names the one that applies. Evidence: `client_errors`, `client_platforms`, `requests.platforms` (`web_errors` still counts browser errors only); `unknown` when no client error or traced request arrived |
| `sdk_health` | problems in the newest `sdk.health` of each runtime (native module absent, in-memory queue, drops, double init, CSP, failing delivery, sampled-out session); `unknown` without reports |
| `clock_skew` | a runtime whose median `occurred_at − received_at` is beyond 5 minutes |

What ingest refused is counted per project in `ingest_rejections` (migration 0020; classes `auth`, `request`,
`event`, `duplicate`; newest detail and event id per minute and reason; kept as long as the timeline). Each server
process also keeps the newest 4 096 non-accepted per-event answers in memory, which is how `event` names the reason for
one id. A request whose key never existed names no project and is not counted. A request with the header
`x-argus-probe` (the doctor's key probe) is answered as usual and not counted.

## 3. `argus.doctor` — all of it, from the app's side

`argus-build doctor [--dir] [--dsn] [--url] [--project] [--app-url] [--browser <chrome>] [--click <selector>]…
[--diagnostics <file>] [--event | --issue] [--release] [--platform] [--minutes] [--json]`; exit 1 when a check fails.

```jsonc
{
  "schema": "argus.doctor", "schema_version": 1, "generated_at": "…",
  "inputs": { "dir": "…", "dsn": "https://argus_pk_ab12…@argus.example", "app_url": "…", "minutes": 60, "read_key": true, "browser": true },
  "verdict": { "status": "problems", "summary": "Content-Security-Policy: CSP blocks https://argus.example: …",
               "failed": ["network:csp", "app:csp_blocked"], "warnings": [], "unknown": [] },
  "checks": [ { "id": "network:csp", "vantage": "network", "title": "Content-Security-Policy", "status": "fail",
                "detail": "…", "cause": "…", "fix": "add https://argus.example to connect-src", "evidence": { … } } ]
}
```

Ids are `<vantage>:<check>`. `static:*` from `discover` (init missing or twice, DSN wiring, every gap); `network:dsn`
(parses, key kind from its prefix), `network:server` (`/health`, DNS / TLS / refused named), `network:key` (a probe
`POST /v1/events` with an empty body: 400 = key accepted, nothing stored), `network:cors` (the preflight from the app
origin), `network:csp` (the page's header or meta policy against the ingest origin); `app:*` — `app:sdk` and one per
SDK problem, from headless Chrome (the SDK's own `diagnosticInput` is run inside the page) or from a
`getDiagnostics()` file; `server:*` — the checks of `argus.diagnosis`, and with `--event` / `--issue` the artifact
diagnosis (`server:artifact:*`).
