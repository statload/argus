# Security and privacy guarantees

What a self-hosted Argus guarantees about tenant and project isolation, scrubbing, deletion, credentials and hostile
input, each with the test that fails when it stops being true. Verified 2026-11-14 (G17). Where a guarantee is
missing it says so under [Known gaps](#known-gaps). Attackers considered: someone with only the public URL; someone
with a public ingest key taken from an app bundle; someone with a legitimate key or dashboard login of another
tenant, or of another project of the same tenant.

## Isolation

| Guarantee | Test |
|---|---|
| Every route below × read / admin / fix / upload / ingest keys, OAuth MCP tokens and a dashboard owner of another tenant (same project slug) and of another project of the same tenant: the victim's project (by slug and id) answers exactly like a missing one, and the victim's real ids in the attacker's own project answer exactly like random ids; no victim id or text appears in any answer | `e2e security_isolation.rs::isolation_holds_on_every_route_tool_job_and_table` |
| The same with the schema owned by a plain role (no superuser, no BYPASSRLS: managed Postgres), where FORCE row level security binds the owner too | `…::isolation_holds_when_the_schema_owner_is_not_a_superuser` |
| A new route, MCP tool or table without a verdict fails CI: routes are scanned from `crates/server/src` and must equal the inventory; tools are enumerated from the server; tables, policies, definer functions and the runtime role's grants are read from the catalog | `…::every_route_in_the_source_is_in_the_inventory`, `…::every_mcp_tool_is_probed`, catalog part of the scenario |
| Every MCP tool (23, incl. `diagnose_integration`), with every argument form, as another tenant's / project's read key and OAuth token, with and without `project` naming the victim | scenario §1 |
| Through the worker: events of other projects reusing the victim's event, session, trace and operation ids, subject, release names, flow name, fingerprint, artifact set id and commits, plus a subject deletion there, leave every answer the victim gets unchanged; another project's tombstone does not block the victim's ingest; another project's triage prompt never carries the victim's text | scenario §3 |
| Verified native bytes (dSYM / ELF / R8) stored by one project are never reused by another project or tenant that declares their hash | scenario §0 |
| Every tenant table has exactly the policy `tenant_id = argus_tenant()` for reads and writes and FORCE RLS, except `api_keys`, `mcp_grants`, `mcp_access_tokens` (ENABLE only, read by definer lookups); bound to another tenant or to none, the runtime role sees none of the victim's rows in any of them; event partitions are not granted; definer functions pin `search_path` and are not executable by PUBLIC | catalog part of the scenario |
| SDK health and the integration diagnosis show the project's own job queue, not the deployment's | scenario §3 (each failed before its fix: `a6bcdd6`, `af3bd81`) |
| The ingest diagnosis (`GET …/diagnose`, `ingest_rejections`): a revoked, expired or wrong-kind key counts only for the project the key belongs to; another project's `?event_id=` / `session_id` / `release` find nothing of the victim's in the server's recent-answer memory or the database; requests marked `x-argus-probe` are left out of the diagnosis only | scenario §3; `security_keys.rs` (expired key named `expired_key`); `security_abuse.rs::the_probe_header_does_not_lift_the_rate_limit` |
| The before / after comparison is made inside one UTC hour: several views are anchored to the current hour (`stats/errors` buckets, flow series, release flow-impact windows); held across 00:00 UTC on purpose, the comparison fails on those views alone | `security_isolation.rs` (`room_in_this_hour`, `ARGUS_ISOLATION_HOLD_UNTIL`) |

## Credentials and administrative actions

| Guarantee | Test |
|---|---|
| Each key kind reaches exactly its gates on its own project (ingest: events only; upload: artifacts and commits; read: reads; fix: reads + fix attempts; admin: all); no credential → 401 | `e2e security_keys.rs::each_key_kind_reaches_only_its_own_gates` |
| The upload key reaches its uploads and the five build-pipeline routes of its own project (canary registration and read-back, the release monitoring state, resolve-check, the fix-attempt report; deploy/routes.tsv class `pipeline`, ADR 0038) and nothing else: every other project route, the project list, the session and `/mcp` answer 403; another project's or tenant's upload key gets 404 there; its fix-attempt report answers only ids, state, change and release; the canary limits hold for it too (≤ 1 h and ≤ 50 live per project tested with the upload key; ≤ 10 relabelled events is a limit of the canary, whoever registered it) | `security_isolation.rs::the_upload_key_reaches_only_the_pipeline_routes`, the probe matrix (attacker upload keys on every pipeline route), `release_monitoring.rs::a_build_pipeline_proves_its_release_with_the_upload_key_alone` |
| Revoking a read / admin / fix / upload key, or expiring it, takes effect on the next request in a server that already used it; an ingest key within 30 s (cached on the hot path) | `…::revocation_expiry_and_rotation_take_effect_on_the_next_request` |
| Rotation keeps the old key valid for the grace period only, never extends it; another tenant's key cannot be revoked or rotated | same |
| Removing a user from a tenant ends their dashboard access and every MCP connection they approved on the next request; `revoke-sessions` signs a user out everywhere | `…::removing_a_user_ends_their_dashboard_and_mcp_access_at_once` |
| Key and user lifecycle, artifact set registration / finalize and commit uploads write an audit row with actor, time and target, never a token | `security_keys.rs` (all), ADR 0021; earlier: rule, monitor, settings, deletion, fix attempt, triage, dead-letter re-run and MCP rows |
| Keys are stored as SHA-256 of 244 random bits, looked up by hash; sessions likewise; passwords argon2id | `crates/storage-postgres/src/auth.rs`, `crates/server/src/session.rs` |

CLI: `argus key --expires-days`, `argus keys list | revoke | rotate --grace-hours`, `argus users remove |
revoke-sessions`, `argus audit`.

## Scrubbing

| Guarantee | Test |
|---|---|
| One corpus (Luhn cards in three forms, e-mail, TR phones, TCKN with checksum, JWT, Bearer, URL query tokens and userinfo; since 2026-11-14 also credential shapes — OpenAI / Anthropic, GitHub, Slack, AWS key id and secret, Stripe, `whsec_`, Google, Argus keys, a PEM private key —, secrets written after their name in the forms a real phone run found stored, TR and DE IBANs compact and in groups of four, IPv4 and IPv6 alone and as a URL host) sent through every ingest position of every event kind never reaches any output that wire-v1 §10 promises to scrub: every API route, every MCP tool, the bundle at several budgets, handoff and repro (JSON and Markdown), triage prompts and stored results, webhook and e-mail alerts, every table, server and worker logs; protocol identifiers in the §10 list survive | `e2e security_scrub.rs::the_corpus_never_reaches_an_output_that_promises_to_scrub_it` |
| Credentials, secrets after their name, IBANs and IP addresses (§10 rules 3, 4, 7, 8, ADR 0031) are masked by the server whatever the client sent (an SDK before 0.7.0-rc.1, any other client), in attributes, `device`, `app`, flag variants, messages, raw and component stacks and report payloads; versions under a `version` key keep their dots | `domain validate::tests::credentials_ibans_and_ip_addresses_are_masked_whatever_the_client_sent` |
| The SDKs (TypeScript, the Rust mobile core) and the server mask the same values: the corpus is replayed byte for byte by TypeScript and the core, its ASCII text cases by the server; the server calls the core's code for the four rules | `fixtures/conformance/scrub.json` (`conformance.test.ts`, `mobile-core tests/conformance.rs`), `domain scrub::tests::ascii_text_is_scrubbed_exactly_as_the_sdks_scrub_it` |
| What the rules leave alone, tested: versions (`v1.2.3.4`, five-part, under a version key), times, MAC addresses, `std::fmt`, `file:line:column`, loopback; IBAN-like strings with a bad checksum, wrong length, lowercase or a trailing character; CSS classes and words containing `sk-`; `token expired`, `invalid token`, `password is required`, `max_tokens: 1024` | `sdk-core test/scrub-shapes.test.ts`, `mobile-core shapes::tests` |
| The server stores no client address: ingest records none, no SDK sends one, a non-wire-v1 `user.ip_address` is dropped; the login and MCP-registration rate limits key by address in memory only (IPv4 in full, IPv6 per /64) | `crates/server/src/ratelimit.rs` (code read 2026-11-14, no column or log line holds an address); the dropped field: same scrub test |
| Fields wire-v1 does not define are dropped at ingest at every level of the event (they were stored unscrubbed before) | `domain validate::tests::fields_wire_v1_does_not_define_are_not_stored` |
| Model-facing outputs label captured text as untrusted | same scrub test |

What §10 does **not** promise and therefore reaches every output: non-Turkish phone numbers, coordinates, names; a
secret written after its name as a bare letters-only word (`password letmein`) or in a sentence (`password is
hunter2`), Turkish suffixed forms (`şifreniz 1234`); a four-part version written bare in free text loses its last part
(read as an address); URLs inside raw stacks and crash report payloads (code locations; their IP hosts are masked);
exception `type`, frame `function` / `module`, event `name`, `error_code`, `fingerprint`, commit subjects (never
scrubbed positions, by any rule; `type` and `function` also reach alerts).

Values stored before 2026-11-14 keep what they had (ADR 0031 §5): events until retention removes them; issue-level
text of a deleted subject is cleaned with the deletion (below, ADR 0034 §2).

## Deletion

| Guarantee | Test |
|---|---|
| After a subject deletion no table holds the subject id, its sessions or any of its event ids, except the ledger (`subject_tombstones`, `deletion_requests`), `event_dedup` / `processing_ledger` (opaque event ids, 8 days) and anonymous aggregates (`flag_exposure`, ADR 0015) | `e2e security_deletion.rs` (six tests) |
| Late offline uploads, crash reports from before the deletion and retried batches of the subject are refused (`subject_deleted`); the tombstone (30 days) outlives the event age limit + skew and the dedup window | same |
| An ingest in flight during the request, and events still being processed by the worker, cannot leave data behind (per-subject advisory lock; error rows deleted first) | same (failed before `1fba29e`) |
| Restoring a backup taken before the deletion and replaying the installer's deletion SQL leaves only the ledger | same |
| Issue-level text (ADR 0034 §2): issue titles, culprits and error types, fingerprint components and every string of stored alert payloads and flood alerts lose the subject id and its session ids; an issue whose title or culprit is what the subject's deleted events would give it is titled again from another person's remaining event, else `<type>: [deleted]`; a fingerprint only the subject's events carried keeps only its `type:` / `platform:` components. The scan also looks for a name the subject's events carried in free text; the fingerprint hash and the issue it maps to never change | `security_deletion.rs::a_deleted_subject_leaves_nothing_in_any_table_but_the_ledger`, `…::a_deleted_subject_is_cleaned_from_flood_alerts_and_counters`, `storage-postgres subject_text::tests` |
| Messages already delivered (Slack, e-mail, webhooks) **cannot be recalled**: they may name the subject (a flood alert names the subject that tripped a cap) or quote an issue title built from their event. The deletion answer says so (`already_sent`, a warning); only the copies Argus stores are cleaned | `security_deletion.rs` (the answer is checked) |

## Hostile input and limits (defaults, per project and server process)

| Limit | Value | Test |
|---|---|---|
| Request body on the wire / after gzip | 1 MiB / 5 MiB (a 6 MiB gzip bomb of < 64 KiB is refused) | `e2e security_abuse.rs::request_size_decompression_and_batch_limits_hold` |
| Events per batch / per event / per crash event | 200 / 32 KiB / 512 KiB | same, `product.rs::hostile_and_malformed_input_is_bounded_per_event` |
| Ingest rate | 2000 events burst, then 200 / s → 429 with Retry-After | `security_abuse.rs::the_per_project_rate_limit_answers_429_after_the_burst` |
| Backpressure | 503 while more than 500 000 jobs are queued | `crates/server/src/ratelimit.rs` |
| Flows per project | 200 | `e2e flows.rs` |
| Artifact file / manifest / files per set | 512 MiB (after decompression) / 2 MiB / 2000; parsed in a separate `argus check-artifact` process, 120 s wall clock | `crates/domain/src/limits.rs`, `crates/server/src/artifacts.rs`; no test proves the size cap or the timeout (gap) |
| New issues / alerts per project and UTC hour (flood caps, ADR 0034 §1) | 200 / 100; over a cap errors are still stored (with their fingerprint, no issue) and one `flood` alert per hour says which cap tripped; exact with several worker slots and processes | `e2e flood_caps.rs::an_anonymous_flood_stops_at_the_project_caps_exactly_under_concurrency`, `security_abuse.rs::distinct_fingerprints_from_a_public_key_stop_at_the_flood_caps` (300 distinct anonymous fingerprints → 200 issues, 100 alerts, 1 flood alert, 300 errors stored) |
| New issues / alerts per subject (the app's user account) and hour | 50 / 50; other subjects of the project keep reporting; the flood alert names the subject | `flood_caps.rs::one_subject_stops_at_its_own_cap_and_the_others_keep_reporting` |
| Artifact storage per project (ADR 0034 §3) | 20 GiB of distinct files; an upload that would pass it evicts the oldest builds first, builds of releases with events in the last 30 days last, never the one being uploaded; a file that cannot fit is refused (507) | `e2e artifact_quota.rs::the_quota_evicts_the_oldest_builds_first_and_active_releases_last` |
| Triage spending | the project's monthly budget, reserved before every model call | `e2e triage.rs` |
| Webhook targets | https only; every resolved address public (loopback, private, link-local, metadata, CGNAT, NAT64, 6to4 / Teredo forms, IPv4-compatible / mapped IPv6, site-local, decimal / octal / hex IPv4 encodings); the connection is pinned to the checked address, no redirects, no proxy from the environment | `worker alert::tests` |

## Known gaps

* ~~Alert amplification from a public key~~ — **closed 2026-11-14** (owner: per account; ADR 0034 §1): flood caps
  per subject and per project (table above). Still uncapped: the number of releases, dependency fingerprints and flag
  keys a key can create (their alerts count against the project's alert cap); storage growth is bounded by the rate
  limit (≈ 200 × 32 KiB/s ≈ 550 GB/day per project and process at the default) and retention. The flood alert names a
  subject id, which no other alert payload does (cleaned from storage by a deletion, not from a delivered message).
* ~~Issue-level text survives a subject deletion~~ — **closed 2026-11-14** (ADR 0034 §2, table "Deletion"). Delivered
  messages cannot be recalled.
* **Artifact parsing has a time limit but no memory limit and no concurrency cap**; the worker parses stored artifacts
  in-process under the symbolication lane's time limit only. ~~No storage quota for artifacts~~ — **closed 2026-11-14**
  (ADR 0034 §3: 20 GiB per project, eviction of the oldest builds; an upload key can no longer fill the disk beyond
  the quotas of its projects).
* A deletion made after the last backup cannot be re-applied if the database is lost (no off-machine ledger).
* New events of a deleted session that carry no `subject_id` are accepted as anonymous activity.
* `argus jobs rerun` (CLI) and sign-in attempts are not in the audit log.
* The server's memory of the newest 4 096 non-accepted event answers is shared by all projects (looked up per project):
  one project's flood of refused events evicts the others' entries, so their diagnosis loses detail (low). The
  diagnosis still tells "no worker runs anywhere" from "behind", one bit about the installation.
* Supply side: see [Supply side](#supply-side).

## Network exposure (split deployment)

With two hostnames (ADR 0032, `docs/operations.md` "Production with a private dashboard") the public ingest hostname
serves only the ingest routes and the private hostname is reachable only through a Cloudflare Tunnel behind Cloudflare
Access; each route's class is `deploy/routes.tsv`, kept equal to the route inventory below by
`deploy/test/routes_test.py`. The threat model (anonymous user, public ingest key, known origin IP, stolen read key
outside Access, stolen tunnel token) is in ADR 0032. Open there: a project-bound read key still reads its project over
`/mcp` (a machine route) from anywhere; the Cloudflare side has not been run against Cloudflare yet.

## Ingest CORS

`/v1/events` is the only route that answers cross-origin requests (`crates/server/src/ingest.rs`). Every answer carries
`Access-Control-Allow-Origin: *`, `Allow-Methods: POST, OPTIONS`, `Expose-Headers: retry-after`; the preflight also
`Max-Age: 86400` (browsers cap it lower: Chromium at 2 h) and, since 2026-11-15, `Access-Control-Allow-Headers` =
`authorization, content-type, content-encoding` plus every name the browser asks for in `Access-Control-Request-Headers`
(header-name syntax, at most 64 bytes each, at most 16 more; anything else is left out and the browser refuses as
before), with `Vary: access-control-request-headers` so that a cache never hands one preflight's answer to another.
Why echoing is safe here: the endpoint is public by design and authenticates by the key in the DSN (an `Authorization`
header or `?key=`), never by a cookie or HTTP authentication; no `Access-Control-Allow-Credentials` is ever sent, so a
browser sends no credentials and exposes no answer to a credentialed request; the answer reflects nothing of anyone
(a batch result of event ids the caller itself sent). Allowing a header name lets a page send what it could already
send without CORS (a server-side client is not asked), so it grants nothing; refusing it only drops events when a
test harness, a browser extension, a corporate proxy's injected script or a service worker adds a header to every
`fetch` of the page (observed: `x-snk-smoke` from a smoke-test harness, the preflight failed, the event was lost and
the page's console showed the CORS error). Ingest ignores every request header but `authorization`, `content-type`,
`content-encoding` and `x-argus-probe` (`argus-build doctor`'s probe): nothing else is read, stored or logged (the
server has no request-logging layer). Every other route — the private API, the dashboard session routes, OAuth,
`/mcp`, uploads — answers no CORS header at all (`product.rs::ingest_preflight_allows_page_added_headers_and_only_ingest_answers_cors`);
`/mcp` validates `Origin` itself. Checked in a real browser by the `page_header` cell of the Next matrix.

## Supply side

Checked 2026-11-14: npm tarballs scanned for forbidden files, credential shapes and personal-data shapes with a
reviewed allowlist (`scripts/sdk-release/content-scan.mjs`, negative test `content-scan.test.mjs`); base images
pinned by multi-arch digest; Argus containers run as uid 10001 with all capabilities dropped and
`no-new-privileges`; every third-party GitHub Action pinned by commit SHA. `cargo audit` 0.23.0: zip 7.4.0 advisories
via symbolic-debuginfo (extract functions, not reachable), libsqlite3-sys (not compiled). `pnpm audit`: 18 advisories,
all in dev / test / example tooling, none in a published package's runtime dependencies or the image. Open: the
caddy and postgres containers keep default capabilities.

## Inventory: routes

<!-- inventory:routes -->
| Method | Path | Credential | Isolation evidence |
|---|---|---|---|
| GET | `/health` | none | liveness, no data |
| GET | `/ready` | none | schema version only; Caddy answers 404 publicly |
| GET | `/metrics` | none | process counters (project ids on drop counters); Caddy answers 404 publicly |
| POST | `/v1/events` | ingest key | the project comes from the key; probed by the pollution phase |
| OPTIONS | `/v1/events` | none | CORS preflight, no data |
| POST | `/v1/artifact-sets` | upload / admin key (project from the key) | probe matrix |
| GET | `/v1/artifact-sets/{set_id}` | upload / admin key (project from the key) | probe matrix |
| POST | `/v1/artifact-sets/{set_id}/finalize` | upload / admin key (project from the key) | probe matrix |
| PUT | `/v1/artifact-sets/{set_id}/files/{sha256}` | upload / admin key (project from the key) | probe matrix |
| GET | `/v1/releases/{release}/commits` | upload / admin key (project from the key) | probe matrix |
| POST | `/v1/releases/{release}/commits` | upload / admin key (project from the key) | probe matrix |
| POST | `/api/v1/auth/login` | dashboard session | e-mail + password; product.rs::dashboard_login_cookie_and_csrf |
| POST | `/api/v1/auth/logout` | dashboard session | ends the caller's own session only |
| GET | `/api/v1/auth/me` | dashboard session | probed: lists only the caller's projects |
| GET | `/api/v1/projects` | dashboard session | probed: lists only the caller's projects |
| GET | `/api/v1/projects/{project}/issues` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}` | read / admin / fix key, dashboard session | probe matrix |
| PATCH | `/api/v1/projects/{project}/issues/{issue}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/events` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/bundle` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/sessions` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/sessions/{session_id}/timeline` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/traces/{trace_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/operations/{operation_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases/compare` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/artifact-sets/{set_id}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/health/sdk` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/stats/errors` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/stats/web-vitals` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/stats/mobile-vitals` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/subjects/delete` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/alert-rules` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/alert-rules` | admin key, dashboard writer + CSRF | probe matrix |
| POST | `/api/v1/projects/{project}/alert-rules/{rule_id}/test` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/alert-rules/{rule_id}/delivery` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/alert-rules/{rule_id}/delivery` | admin key, dashboard writer + CSRF | probe matrix |
| PATCH | `/api/v1/projects/{project}/alert-rules/{rule_id}` | admin key, dashboard writer + CSRF | probe matrix |
| DELETE | `/api/v1/projects/{project}/alert-rules/{rule_id}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/alert-rules/{rule_id}/deliveries` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/monitors` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/monitors` | admin key, dashboard writer + CSRF | probe matrix |
| DELETE | `/api/v1/projects/{project}/monitors/{slug}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/settings/ingest` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/settings/ingest` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/settings/event-budget` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/settings/event-budget` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/mute` | read / admin / fix key, dashboard session | probe matrix |
| DELETE | `/api/v1/projects/{project}/issues/{issue}/mute` | admin key, dashboard writer + CSRF | probe matrix |
| PUT | `/api/v1/projects/{project}/issues/{issue}/mute` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/sampling` | read / admin / fix key, dashboard session | probe matrix |
| DELETE | `/api/v1/projects/{project}/issues/{issue}/sampling` | admin key, dashboard writer + CSRF | probe matrix |
| PUT | `/api/v1/projects/{project}/issues/{issue}/sampling` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/noise` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/noise/suggestions/{suggestion}/dismiss` | admin key, dashboard writer + CSRF | probe matrix |
| DELETE | `/api/v1/projects/{project}/noise/suggestions/{suggestion}/dismiss` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/stats/ingest-drops` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/stats/flood` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/priorities` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/settings/triage` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/settings/triage` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/settings/grouping` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/settings/grouping` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/settings/repro` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/settings/repro` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/triage` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/issues/{issue}/triage` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/jobs/dead` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/jobs/metrics` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/alarms` | admin key, dashboard writer + CSRF | probe matrix |
| POST | `/api/v1/projects/{project}/jobs/{id}/rerun` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/releases/{release}/regressions` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/impact` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/fix-verification` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/fix-verifications` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/handoff` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/fix-attempts` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/issues/{issue}/fix-attempts` | fix / admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/fix-attempts/{attempt}` | read / admin / fix key, dashboard session | probe matrix |
| PATCH | `/api/v1/projects/{project}/issues/{issue}/fix-attempts/{attempt}` | fix / admin key, dashboard writer + CSRF | probe matrix |
| POST | `/api/v1/projects/{project}/fix-attempts/report` | upload / fix / admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/causal-graph` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}/causal-graph` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases/{release}/commits` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/suspect-commits` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/coverage` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}/coverage` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/sessions/{session_id}/coverage` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/repro` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/repro/tests` | upload / read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/repro/runs` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/issues/{issue}/repro/runs` | upload / fix / admin key, dashboard writer + CSRF | probe matrix |
| POST | `/api/v1/projects/{project}/issues/{issue}/repro/run-requests` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/repro/run-requests` | upload / fix / admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/sessions/{session_id}/repro` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/dependencies` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/dependencies` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/dependencies/{fingerprint}` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/symbolication` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/diagnose` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/canaries` | upload / read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/canaries/{id}` | upload / read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases/{release}/monitoring` | upload / read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/monitoring` | read / admin / fix key, dashboard session | probe matrix |
| POST | `/api/v1/projects/{project}/artifact-sets/{set_id}/resolve-check` | upload / read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/events/{event_id}/symbolication` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/flags` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/flows` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/flows/{name}` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/flows/{name}/settings` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/flow-impact` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/releases/{release}/flow-impact` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/outcomes` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/outcomes/{name}` | read / admin / fix key, dashboard session | probe matrix |
| PUT | `/api/v1/projects/{project}/outcomes/{name}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/api/v1/projects/{project}/issues/{issue}/outcome` | read / admin / fix key, dashboard session | probe matrix |
| GET | `/api/v1/projects/{project}/mcp/connections` | read / admin / fix key, dashboard session | probe matrix |
| DELETE | `/api/v1/projects/{project}/mcp/connections/{id}` | admin key, dashboard writer + CSRF | probe matrix |
| GET | `/.well-known/oauth-protected-resource` | OAuth (public client + PKCE, dashboard sign-in) | static metadata |
| GET | `/.well-known/oauth-protected-resource/mcp` | OAuth (public client + PKCE, dashboard sign-in) | static metadata |
| GET | `/.well-known/oauth-authorization-server` | OAuth (public client + PKCE, dashboard sign-in) | static metadata |
| POST | `/oauth/register` | OAuth (public client + PKCE, dashboard sign-in) | anonymous client registration, no tenant data; remote_mcp.rs (anonymous floods, per-address registration, eviction) |
| GET | `/oauth/authorize` | OAuth (public client + PKCE, dashboard sign-in) | renders a sign-in step, no tenant data; remote_mcp.rs |
| GET | `/oauth/consent` | OAuth (public client + PKCE, dashboard sign-in) | lists only the signed-in user's projects; remote_mcp.rs |
| POST | `/oauth/consent` | OAuth (public client + PKCE, dashboard sign-in) | grants only a project of the user's memberships; remote_mcp.rs |
| POST | `/oauth/login` | OAuth (public client + PKCE, dashboard sign-in) | same credential check and limits as /auth/login |
| POST | `/oauth/token` | OAuth (public client + PKCE, dashboard sign-in) | PKCE + client binding; remote_mcp.rs (code replay, refresh reuse) |
| POST | `/oauth/revoke` | OAuth (public client + PKCE, dashboard sign-in) | revokes only the presenting client's token; remote_mcp.rs::cross-project revoke |
| * | `/mcp` | MCP OAuth token / project-bound read key | probed tool by tool below |
<!-- /inventory:routes -->

## Inventory: tables

<!-- inventory:tables -->
| Table | Row level security | Tenant / project columns | Verdict |
|---|---|---|---|
| `_argus_migrations` | off | — | no RLS: schema versions; the runtime role may only read it |
| `alert_deliveries` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `alert_rules` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `api_keys` | ENABLE | tenant_id, project_id | tenant policy, ENABLE (definer lookup argus_resolve_api_key) |
| `artifact_debug_ids` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `artifact_sets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `artifacts` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `audit_log` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `blobs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `canaries` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `canary_arrivals` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `causal_links` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `causal_occurrences` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `deletion_requests` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_alert_states` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_calls` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_examinations` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_occurrences` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_rollups` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `dependency_windows` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `error_event_waits` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `error_events` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `event_budget_usage` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `event_dedup` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `events` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `fix_attempts` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flag_exposure` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flood_windows` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flow_actors` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flow_buckets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flow_runs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `flows` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `ingest_drops` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `ingest_rejections` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `ingest_settings_history` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issue_fingerprints` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issue_mutes` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issue_occurrences` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issue_sampled_hours` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issue_sampling` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `job_metrics` | off | tenant_id, project_id | no RLS: worker counters (ADR 0027): counts and durations per minute, lane and kind, no payload; the API reads one project with tenant and project in the WHERE clause, admin only |
| `jobs` | off | tenant_id, project_id | no RLS: infrastructure queue (ADR 0004): payload carries ids only; the worker re-enters the job's tenant with tenant_tx |
| `mcp_access_tokens` | ENABLE | tenant_id | tenant policy, ENABLE (definer lookup argus_resolve_mcp_access) |
| `mcp_grants` | ENABLE | tenant_id, project_id | tenant policy, ENABLE (definer lookup argus_resolve_mcp_access / argus_find_mcp_refresh) |
| `memberships` | off | tenant_id | no RLS: user ↔ tenant; read for the signed-in user only |
| `monitoring_runs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `monitors` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `noise_settings_history` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `oauth_clients` | off | — | no RLS: anonymous OAuth registrations, before any tenant is known; hold no secret |
| `occurrence_flags` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `outcome_buckets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `outcome_digest_keys` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `outcome_expectations` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `outcome_instances` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `outcome_issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `perf_buckets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `priority_assessments` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `processing_ledger` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `project_grouping_versions` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `projects` | ENABLE + FORCE | tenant_id | tenant policy, FORCE |
| `release_commit_sets` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_commits` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_monitoring` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_owner_rules` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_scopes` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_signal_scopes` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_signals` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `release_traffic` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `releases` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `repo_commits` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `repro_runs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `session_flags` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `sessions` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `signal_issues` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `subject_tombstones` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `tenants` | off | — | no RLS: the tenant list itself; read only through credential resolution and the CLI |
| `triage_budget` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `triage_reservations` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `triage_runs` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
| `user_sessions` | off | — | no RLS: looked up by the hash of the session token |
| `users` | off | — | no RLS: dashboard accounts are global (one login, several memberships); reached by e-mail at sign-in |
| `verdict_candidates` | ENABLE + FORCE | tenant_id, project_id | tenant policy, FORCE |
<!-- /inventory:tables -->
