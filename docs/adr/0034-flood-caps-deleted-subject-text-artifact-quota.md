# ADR 0034 — Flood caps, a deleted subject's issue-level text, the artifact storage quota

Status: accepted · 2026-11-14 · Scope: P4 G17 (`docs/scope/p4-saglamlastirma-kapsam.md` §G17), three owner decisions of
2026-11-14 · Builds on ADR 0019 (ingest quotas per process), ADR 0020 (mobile symbols from the build), ADR 0029
(history judged by the settings in force), wire-v1 §10
Code: `crates/domain/src/flood.rs`, `crates/domain/src/artifact_quota.rs`, `crates/storage-postgres/src/flood.rs`,
`crates/storage-postgres/src/subject_text.rs`, `crates/storage-postgres/src/artifacts.rs` (`make_room`,
`storage_usage`), `crates/storage-postgres/src/alerts.rs` (`fan_out_for_event`, `fan_out_flood`),
`crates/worker/src/process.rs` (`flood_gate`), `crates/server/src/artifacts.rs` (`put_file`), migrations 0027 and 0028,
`packages/build-tools/src/mobile.ts` / `collect.ts` (emulator ABIs)
Proof: `crates/e2e/tests/flood_caps.rs`, `security_abuse.rs::distinct_fingerprints_from_a_public_key_stop_at_the_flood_caps`,
`security_deletion.rs` (whole-schema scan with the subject's free text), `artifact_quota.rs`, `domain flood::tests`,
`storage-postgres subject_text::tests`, `ops::tests::flood_trips_and_artifact_storage_warn_before_the_quota_is_reached`,
`server coverage::model::tests::a_flood_cap_that_held_errors_limits_the_evidence`, `packages/build-tools/test/mobile.test.ts`,
`collect.test.ts`, `http-upload.test.ts`, `apps/dashboard/src/test/g15.test.tsx` (data intake)

## 1. Flood caps

**Problem.** A public ingest key is in every app bundle. Every distinct fingerprint was a new issue and every new issue
one delivery per matching rule: 300 events → 300 issues → 300 webhook posts (`security_abuse.rs`, measured before this
ADR). The rate limit (2 000 burst, 200 / s per project and process) bounds the events, not what they open.

**Owner's decision:** "hesap başına limitleyelim" — limit per account. An attacker with only the public key sends
anonymous events, so both levels exist:

* **per subject** (`subject_id`, the app's user account) within a project: new issues and alerts that one subject's
  events may cause per hour;
* **per project**: new issues and alerts per hour, which also covers events without a subject.

**Defaults, from data.** Busiest measured real runs: the G8 Next matrix opened up to 70 issues in one project (one build,
70 cells) within an hour; the G6 crash battery 44 issues from one device in 26 minutes; the full-stack device runs 26 in
21 minutes. The measured attack opened 300 in seconds and could open 2 000 per burst.

| Cap | Default | Above every measured run | Below the measured attack |
|---|---|---|---|
| `new_issues_per_hour` (project) | 200 | 70 | 300 |
| `alerts_per_hour` (project) | 100 | 70 | 300 |
| `subject_new_issues_per_hour` | 50 | 44 | 300 |
| `subject_alerts_per_hour` | 50 | 44 | 300 |

An alert is one issue moment (`new_issue`, `regression`, `monitor`, `dependency`, a release signal), delivered to every
matching rule as before; recoveries, test messages and the flood alert itself are not counted. Caps are per-project
settings (`PUT …/settings/ingest` `{"flood": {…}}`, absent fields take the default, 0 is refused); history is judged by
the caps of the hour: a row records the cap that tripped when it tripped, and every settings version is in
`ingest_settings_history` (ADR 0029).

**Enforcement.** In the worker, atomically: one row per project, UTC hour of receipt and subject
(`flood_windows`, `subject_id = ''` for the project). A new issue takes a unit of the subject's row (if the event names
one), then of the project's row, with `INSERT … ON CONFLICT DO UPDATE SET n = n + 1 WHERE n < cap`; a refused project
unit gives the subject's back. It is taken inside the fingerprint's creation lock (the advisory lock `assign_issue`
takes, re-entrant in the transaction), so a unit taken is a unit used. Rows are always taken subject first, project
second. A full row is recognised by a plain read first (counters only grow within the hour), so a flood takes no row
lock per held event. The window is the hour the event was received, not processed: a backlog is judged by its hour.
Three worker processes × six slots racing over 300 events stop at exactly 200 issues and 100 alerts
(`flood_caps.rs`). Tenant isolation: the rows carry `tenant_id` with the tenant policy and FORCE RLS; another tenant's
flood does not use the victim's caps (same test file).

**Over a cap: stored without opening an issue, not a "flood issue".** Options were (a) one per-project flood issue
collecting the over-cap fingerprints, (b) storing them without an issue. (a) would put unrelated errors into one issue
whose occurrences feed release verdicts, triage, suspect commits, fix verification and impact as if they were one
failure: wrong evidence everywhere an issue is read. (b) keeps each error's identity: the error is stored, counted in
its session, keeps its fingerprint and the hour that held it (`error_events.flood_window`), and is inspectable —
`GET …/stats/flood` lists each hour's counters, what tripped, the held errors by fingerprint with a sample event id
(opened like any event) and the top subjects; the Data intake page shows the same. When the fingerprint is seen again in
an hour with room, its issue opens (one alert) and every held error of that fingerprint is reprocessed into it
(`flood_caps.rs::held_errors_join_the_issue_their_fingerprint_opens_later`): a real incident hidden in a flood
surfaces with all its events once the flood stops. Chosen: (b).

**One flood alert per hour**, to every enabled rule of the project (whatever its trigger or filters), on the first trip
of the hour (the project row's `alerted_at`; dedup key per rule and hour): which cap, its value, the subject when a
subject cap tripped, else the subject with the most new issues. Payload `trigger: "flood"`, `issue: null`,
`flood: { cap, what, limit, subject, top_subject, window_start, window_end, caps }`. Unlike every other payload it may
name a subject: the account whose events tripped the cap is what an operator blocks. Later trips of the same hour are
recorded (`issues_tripped_at`, `alerts_tripped_at`) and send nothing.

**Where it shows.** `argus alarms` and the project's alarms page: `flood.<project>` (warn) for the current and the
previous hour; the diagnosis: check `flood`; the evidence model: gap `flood_cap_held` (telemetry loss, caps at medium)
for evidence received in a tripped hour, and for a held error itself ("stored without opening an issue").

**Not capped (open):** the number of releases, dependency fingerprints and flag keys a key can create (their alerts are
capped by the project's alert cap; storage growth stays bounded by the rate limit and retention).

## 2. A deleted subject's text in issue-level text

**Problem.** `issues.title` / `culprit`, `issue_fingerprints.components` and `alert_deliveries.payload` are written once
from an issue's first event and outlive every event; after a subject deletion they still held the subject's message
(`security_deletion.rs` listed them as KNOWN_OPEN).

**How the server knows which text is the subject's** (`subject_text.rs`):

1. **Identifiers**: the subject id and the ids of its sessions are replaced by `[deleted]` wherever they occur in issue
   titles, culprits, error types, fingerprint components, every string of a stored alert payload and of a stored flood
   alert.
2. **Texts of the deleted events**: before the subject's error events are deleted, the title and culprit each would
   give its issue are computed exactly as grouping does (`fingerprint::compute` over the stored derived frames). An issue
   whose title (or culprit) is one of those is titled again from the oldest remaining event of the issue, or, when none
   remains, gets the neutral `<type>: [deleted]` (culprit: none). A fingerprint that no remaining event carries had only
   the subject's events: its text-bearing components (`msg:`, `code:`, `route:`, `name:`, `custom:`, `frame:`, `exit:`)
   become `<key>:[deleted]`; `type:`, `platform:` and `provisional` stay. Stored alert payloads of those issues get the
   new title and culprit.

The fingerprint hash never changes: grouping stays stable (`security_deletion.rs` compares every fingerprint and its
issue before and after). Text is kept only where a retained event of someone else proves it is theirs too; when
retention already removed the others' events it cannot be proven and the text goes (privacy over display). The
whole-schema scan now also looks for a name the subject's events carried in free text (no scrubbing rule masks names):
no table keeps it, nor the subject id, its sessions or event ids, beyond the ledger.

**What cannot be undone:** a Slack / e-mail / webhook message already delivered. The deletion answer (`already_sent`,
and a warning) and `docs/security.md` say so; the copies Argus stores are cleaned.

## 3. Artifact storage quota

**Measured** (owner, a real Android build of the React Native example): 713 MB per build — native ELF symbols 683 MB
(arm64-v8a 184, x86_64 174, armeabi-v7a 163, x86 162; `libreactnative.so` alone 118–134 MB per ABI), R8 mapping 23 MB,
Hermes map 5.6 MB, JS bundle 1.9 MB. The G7 build record (`docs/evidence/g7-mobile-symbols-2026-11-14/android-build-record.json`)
of the same example: 671.1 MB, of which the emulator ABIs 314.3 MB.

**Decision.**

* Per-project quota, default **20 GiB** (`artifact_storage.quota_bytes` in the ingest settings, 1 MiB … 100 TiB); usage is
  the distinct stored files of the project (`blobs`: one row per sha256), so a file shared by builds counts once.
* When an upload's new bytes would pass it, **whole builds** (artifact sets) are evicted before the bytes are stored, in
  this order: builds whose release received no event in the last `protect_active_days` (default 30, the error
  retention: their events may still be reprocessed) or that name no release, **oldest first**; only then builds of
  active releases, oldest first. *Amended 2026-11-15 (ADR 0038 §10):* a build is also protected while an error of
  **any** release named it in that window (`artifact_sets.last_named_at`, migration 0036) — one build may serve
  several releases (the same image deployed for a later commit), and keying protection by the release it was uploaded
  for let the build a live release still runs go as "the build of an old release". Never the build being uploaded,
  never a file another stored build still uses, never the file being uploaded. A per-project advisory lock makes concurrent uploads decide one after another; the evicted
  files leave the disk after the commit. A file that cannot fit with every other build evicted is refused
  (`507 artifact_quota_exceeded`) and nothing is evicted for it. Proven step by step in `artifact_quota.rs`.
* An evicted build's events show the existing "artifact missing" state (`missing_artifact`), with the reason
  `evicted_by_quota` in the symbolication report and the evidence model's `artifact_missing` gap; uploading the same
  set again restores it and reprocesses its waiting events.
* The upload answer lists the evicted builds and the storage used (`argus-build` and `argus artifacts upload` print
  them); `argus alarms` warns at 80 % of the quota (`artifact_storage.<project>`) and when builds were evicted in the
  window; the diagnosis check `artifact_storage` and the Data intake page show usage, quota and recent evictions.

**Less to store.**

* (a) `argus-build` (the Gradle task the Expo plugin installs, which EAS Build runs, and `upload android --native-libs`)
  leaves the emulator-only ABIs `x86` and `x86_64` out by default and prints how many libraries and MB it left out;
  `--include-emulator-abis` / `ARGUS_EMULATOR_ABIS=include` uploads them.
* (b) Identical files within a project are stored once: the blob store was already content-addressed per project (G7:
  `put_file` keeps one copy per sha256, and native files verified before were not sent again). Now every kind is
  reused at registration (same sha256, kind and declared JS debug id: same verdict), so an unchanged map or bundle is not
  sent again either. The G7 rule stays: verified bytes of one project are never reused by another project
  (`security_isolation.rs` §0). The owner's "every re-upload stored a full copy" was not reproduced on the server
  (`artifact_quota.rs`: two builds sharing a file → one blob row, one file on disk); what a rebuild re-sends is every
  library whose bytes changed.
* (c) **Per build after (a) and (b)**, computed from the measured file lists (no second real Android build was run):
  first build 713 → **377 MB** (owner's build) and 671 → **357 MB** (G7 record); a later build whose native dependencies
  are byte-identical stores only what changed: JS bundle 1.7 + Hermes map 5.1 + R8 mapping 24.5 + the app's own
  libraries 0.8 = **≈ 32 MB**; if the libraries compiled in the build (`libexpo-modules-core.so` 22 MB per ABI,
  `libexpo-updates.so`) are not reproducible, **≈ 75 MB**. 20 GiB then hold ≈ 57 first builds, or one first build and
  ≈ 280–660 later ones.

## Consequences

* Two new tables / columns under the tenant policy (`flood_windows`, `error_events.flood_window`; `artifacts.state`
  `evicted`, `artifact_sets.evicted_*`), one new route (`GET …/stats/flood`), in the isolation inventory.
* Found while testing: two worker processes flushing job metrics of the same minute deadlocked (rows upserted in hash
  order); fixed by one key order (`job_metrics.rs`).
