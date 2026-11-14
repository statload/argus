# Noise and budget in the dashboard, 2026-11-15

ADR 0041 (feature D, "noise and budget management"), the dashboard part: the controls (mute / snooze and sampling of
an issue, the muted filter of the issue list, digest and quiet hours per alert rule, the event budget, the triage
model and monthly cap) and the "Noise and budget" page (the view of `GET …/noise` with its suggestions).

* **Real-browser pass**: `scripts/dashboard-check/server.sh` (debug `argus server` + `argus worker` of this branch,
  built from the working tree with the view routes of `crates/server/src/noise_view`, serving the built dashboard;
  database `argus_dc_noise` on the already running Postgres 18 through `DC_PG_URL`, port 57951) + `seed.py --skip-bulk`
  + the new `seed_noise.py` (300 errors of one issue from two people; 24 errors with their own fingerprints, so the
  rule "New issues to the team hook" fires 24 to 31 times (27 in the recorded run) and nobody acts on it) + the new `noise.mjs` (headless
  Chromium 1248, 1280 and 390 px): **90 of 90 checks** (`checks.json`). The server answered the seed with the
  suggestions `sample_noisy_issue` ("Issue #9 produced 64 % of this project's errors in the last 7 days (300 of 466)
  from 2 people …"), `raise_rule_min_priority` and `digest_busy_rule`.
* What `noise.mjs` compares, at both widths: the page lists exactly the API's suggestions in its order, each with
  Apply; the noisiest issue is the API's first; the alert totals are the API's; one column per UTC date of the
  window; five "left out or thinned" rows (`noise-view-*`). A suggestion is applied through the screen and the API
  shows exactly its change, then Undo through the screen and the API shows the value before (sampling at 1280, the
  rule's minimum priority — a PATCH whose answer has no undo, so the suggestion's undo is used — at 390,
  `noise-suggestion-applied-*`). On the issue page a mute (a week, until it comes back, a reason) and sampling (20 an
  hour) set through the screen are what `GET …/mute` and `GET …/sampling` return (`issue-noise-controls-*`); the
  muted issue leaves the default issue list, "1 hidden" is shown and "Only muted" lists it alone
  (`issues-muted-only-*`); Unmute, "keep every event", its Undo and the history through the screen. Digest and quiet
  hours of a rule (`alerts-delivery-*`), the event budget (`noise-budget-*`, the classes always kept are listed) and
  the triage model and cap (`noise-triage-*`: the model list is exactly `priced_models`, the "at most once per issue"
  sentence) set and undone through the screen, each checked through the API; the recent changes list them
  (`noise-history-*`). A viewer reads everything and has no Apply and no form (`noise-viewer-*`); the empty project is
  calm (`noise-empty-*`). No page error and no horizontal scroll on any.
* The seed moves the rule's alerts 26 to 70 hours back with one SQL `UPDATE` on `alert_deliveries.created_at` (and
  `sent_at`): an alert is judged acted on / ignored only 24 hours after it was created, and the API cannot create an
  alert in the past. Nothing else is written to the database; every other row comes through the API. The events were
  all received during the run, so the event chart has one day with events (the other days are zero).
* The real answers were recorded (`record.py --noise-only`) into `apps/dashboard/src/mock/recorded/noise.json`;
  `src/test/noise-view.test.tsx` renders them ("recorded answers of the real server").

Not run: a real screen reader, Firefox / Safari, a production deployment, a server with a triage provider key (the
triage switch stays off; the model and cap are saved with triage off), `raise_event_budget`, `raise_error_quota`,
`raise_artifact_quota`, `raise_triage_budget`, `mute_ignored_issue` and `lower_issue_sampling` against the real
server (the seed does not reach their thresholds; they are covered by the component tests with mock answers only),
a held digest actually sent by the worker as seen from the dashboard.
