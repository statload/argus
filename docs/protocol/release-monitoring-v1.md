# Release monitoring v1 (`argus.release_monitoring`)

Does Argus provably receive and understand a release's errors? Decision and reasons: docs/adr/0038. All routes are
under `/api/v1`, answer the usual envelope (`schema_version, data, evidence_refs, coverage, truncated, next_cursor,
warnings`) and accept a **read key** (Bearer; admin and fix keys too) or a dashboard session. Another tenant's or
project's ids answer 404. The canary routes, `GET …/releases/{r}/monitoring` and resolve-check also accept the
project's **upload key** (the one secret a build pipeline holds; it reaches nothing else of the API): deploy/routes.tsv
class `pipeline`. In the split deployment (ADR 0032) they are behind the Access login on the private hostname, and
served on the public ingest hostname too when the server sets `ARGUS_INGEST_PIPELINE=on` (ADR 0038 §6); the
project-wide `GET …/monitoring` is `private`.

## Canaries

A canary is a test error the app's **real build** throws after a deploy. Register it first; put the token into the
error's message.

`POST /projects/{p}/canaries`

```json
{ "release": "web@2.0.0", "platform": "web", "environment": null, "ttl_seconds": 900 }
```

* `release` (required, 1–200 characters, exactly as the SDK reports it); `platform` `web` | `node` | `ios` |
  `android` | null (any); `environment` or null (any); `ttl_seconds` 60–3600, default 900.
* `201`, `data: { "id", "token": "argus-canary-<32 lowercase hex>", "release", "platform", "environment", "expires_at" }`.
  The token is shown only here (the server keeps its SHA-256).
* `400 invalid_canary`; `429 too_many_canaries` (50 live canaries per project); `403` for an ingest or upload key.

The error message must contain the token, e.g. `Argus verification error (server) argus-canary-0193…`. The event is a
canary only when the token is registered for the project, unexpired, the event's `release` is the canary's (and its
platform / environment when the canary names one), and the canary has relabelled fewer than 10 events. Anything else
is an ordinary error.

`GET /projects/{p}/canaries/{id}`

```json
{ "id": "…", "release": "web@2.0.0", "platform": "web", "environment": null, "created_at": "…", "expires_at": "…",
  "expired": false, "state": "arrived",
  "arrivals": [ { "event_id": "…", "issue_id": "…", "canary_issue": true, "grouped": true, "grouping": "canary",
                  "platform": "web", "release": "web@2.0.0", "environment": "production", "artifact_set_id": "web-build-2000", "received_at": "…",
                  "symbolication_status": "symbolicated",
                  "top_frame": { "file": "src/offer.ts", "line": 16, "column": 11, "function": "validateOffer", "in_app": true } } ] }
```

`state`: `waiting` (registered, nothing grouped yet), `arrived` (at least one event with the token was stored **and
grouped** by the worker), `expired` (expired with nothing grouped). `top_frame` is the first in-app frame of the
symbolicated stack (null before processing); `grouping` is `canary`, `pending` (not processed yet) or `other`;
`environment` is the environment the test error's event named (null: none; added 2026-11-15, absent from older
servers).

## The check

`GET /projects/{p}/releases/{release}/monitoring[?platform=]` and `GET /projects/{p}/monitoring[?platform=]` (every
release × app checked in the last 24 hours, newest first, at most 100; each app carries `release`).

```json
{ "schema": "argus.release_monitoring", "schema_version": 1, "release": "web@2.0.0",
  "apps": [ { "platform": "web", "environment": "production", "state": "not_proven", "since": "…", "live_since": "…",
              "evaluated_at": "…", "alerted_at": null,
              "summary": "Not proven: No symbols were uploaded for build `web-build-2000`.",
              "parts": [ { "id": "symbols", "status": "missing", "since": "…",
                           "reason": "No symbols were uploaded for build `web-build-2000`.",
                           "fix": "Upload this build's symbols in the build step: …", "evidence": { … } } ] } ] }
```

* `state`: `proven` (every applicable part proven), `partly`, `not_proven` (a critical part is missing: `events`,
  `not_silenced`, `symbols`, `canary`), `no_traffic` (nothing arrived yet and nothing is missing). Never proven by
  default; an `unknown` part is no proof.
* `since`: when the app reached its state; `live_since`: the first sign of the release (first event, canary or
  uploaded build).
* `parts[].id`: `events`, `sdk_health`, `symbols`, `trace_link`, `expected_kinds`, `not_silenced`, `canary` (all seven,
  in this order). `status`: `proven`, `missing`, `not_applicable`, `unknown`; `since`: when the part reached it;
  `reason` / `fix`: plain sentences (`fix` null when proven; `reason` null when proven, except a proven `symbols`
  part that says it was proven by a build first uploaded for another release, below); `evidence`: the data the part
  was judged on (counts, artifact set ids, canary arrivals — never event payloads).
* `symbols` (ADR 0038 §10, 2026-11-15): the build is the artifact set the release's errors **name**, not the release
  label — one build may serve several releases (the same image deployed for a later commit, a rollback, a promotion
  under another name). `proven` when an error of the release resolved through the set it names and that set, of this
  project, is ready and not evicted; when the set was first uploaded for another release, `reason` says so ("This
  release runs build `X`, whose symbols were first uploaded for release `A`; they resolve its errors.") and
  `evidence.same_build_as` lists `{artifact_set_id, first_uploaded_for_release, uploaded_at}`. `missing` when the
  release uploaded a build of its own for the platform and its errors name another release's set (wrong build id),
  when the named set is of another platform, does not exist in this project (a set of another project or tenant never
  counts), is unfinished, invalid or evicted by the artifact quota, or when the errors name another id than the one
  this release uploaded, or none. `evidence.named[]` per named set and symbolication status: `artifact_set_id`,
  `status`, `events`, `canary_events`, `set_known`, `set_release`, `set_platform`, `set_status`, `set_evicted`,
  `set_uploaded_at`; `evidence.uploaded[]`: the sets uploaded for this release.
* `trace_link` of an `ios` / `android` app (ADR 0038 §9, 2026-11-15) is judged on that platform's own requests and
  errors: `not_applicable` when none of its requests sent `traceparent` and its SDK reports `trace_propagation: "off"`
  (reason "This app does not propagate traces …"; `evidence.trace_propagation: "off"`), `unknown` when none did and the
  SDK does not say, and judged as for a browser once one did (then a request that does not join is `missing`).
* A release not checked yet answers `apps: []` and a warning; the worker checks a release within about a minute of
  its first event, canary or uploaded build.
* **One app per environment the release runs in** (ADR 0038 §3a, 2026-11-15). An uploaded build, and a canary
  registered without `environment`, know a release and platform but no environment: while no event (and no canary
  arrival) of that release × platform names an environment, they stand as one app with `environment: null` — and
  that app becomes `not_proven` ("No event from this release has reached Argus in the … since its build was
  uploaded") when nothing arrives within 15 minutes. As soon as an app of the release × platform with an environment
  (or with environment-less events) exists, the environment-less app is **absorbed**: not evaluated, not listed here,
  never alarmed, its stored row deleted; its facts (`seen_by` `build` / `canary` / `checked`, and the upload time as
  `live_since`) belong to every app it joined. A canary without a platform joins every app of its release (or its
  release's environment-less app when that is all there is). Two environments of one release (dev and prod of the
  same build) are two apps, each judged on its own: a canary registered without `environment` proves the environment
  its test error arrived from; in another environment of the release the `canary` part is `unknown` ("arrived from
  environment `dev`, not from `prod`"), never `missing`. `argus-build verify --release` reads the app of
  `--environment`, or without it the platform's first app — never an absorbed one.

## Retention

A canary that expired more than 30 days ago (the error retention) is deleted with its arrivals: `GET …/canaries/{id}`
then answers 404. The stored check of a release × app not evaluated for 14 days (the timeline retention) is deleted,
so its release answers `apps: []` again, except the newest release of each app (environment × platform), kept as the
next release's baseline for `expected_kinds`. An absorbed environment-less app (§3a above) is deleted whatever its
age. Deleted by the worker's hourly maintenance (docs/adr/0038 "Retention"); the evaluation deletes the absorbed apps
of a project it checks.

## resolve-check

`POST /projects/{p}/artifact-sets/{set_id}/resolve-check`

```json
{ "frames": [ { "kind": "js", "file": "https://app.example.com/assets/app.min.js", "line": 1, "column": 316 } ] }
```

1–20 frames; `kind` `js` or `hermes` (default `js`); `file` as the app reports it (URL or path of the generated
bundle); `line`, `column`; optional `function`. Answer:

```json
{ "artifact_set_id": "web-build-2000", "platform": "web",
  "frames": [ { "input": { … }, "resolved": { "file": "src/offer.ts", "line": 16, "column": 11, "function": "validateOffer" }, "reason": null } ] }
```

`resolved` null with a `reason` when the build has no map for the file, the map has no mapping at that position, the
map is invalid, or the kind is not supported yet (`native`, `java`: prove those with a crash / error of the build).
`404` for an unknown set.

## Alert rule trigger `monitoring_unproven`

`POST /projects/{p}/alert-rules` accepts `trigger: "monitoring_unproven"` (`environment` filters as usual; level and
priority filters do not apply). A rule hears an app once, ever: when it is `not_proven`, has traffic and has been live
for 30 minutes. An app without traffic (a build uploaded, nothing arrived anywhere) is `not_proven` but does not alarm;
an absorbed environment-less app never does. The delivery takes one unit of the project's alert flood cap. Payload (no issue):

```json
{ "type": "argus.alert", "version": 1, "trigger": "monitoring_unproven", "issue": null, "environment": "production",
  "rule": { "id": "…", "name": "…" }, "project": { "id": "…", "slug": "app" },
  "monitoring": { "release": "web@2.0.0", "platform": "web", "environment": "production", "state": "not_proven",
                  "since": "…", "missing": ["canary"], "summary": "…" },
  "text": "Monitoring not proven in app: release web@2.0.0 (the web app) has been live for 34 minutes with traffic, but Argus cannot prove it sees its errors. …" }
```

`argus alarms` and `GET /projects/{p}/alarms` list the same apps as `monitoring.<project id>.<release>.<platform>`
(level `alarm`) with the fix of the first missing part.

## MCP

`get_release_monitoring { project?, release?, platform? }` returns the check (with `release`) or the project list
(without).
