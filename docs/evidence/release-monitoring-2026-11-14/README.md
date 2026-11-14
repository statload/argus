# Release monitoring check in the dashboard, 2026-11-14

ADR 0038 (feature A, "every release proves that monitoring works"), the dashboard part.

* **Real-browser pass**: `scripts/dashboard-check/server.sh` (debug `argus server` + `argus worker` of this branch at
  001c9f6 + the dashboard changes, serving the built dashboard; database `argus_dc_monitoring` on the already running
  Postgres 18 through the new `DC_PG_URL`, port 57910) + `seed.py --bulk-issues 300` (shop, bulk, empty; the seed now
  waits until the worker has evaluated the check) + `shots.mjs` (headless Chromium 1248, 1280 and 390 px): **258 of 258
  checks** (`checks.json`), the G15 and priority screens and the monitoring ones. The server evaluated the shop's four
  live releases as `api@2.4.1 node partly`, `web@3.1.0 web not_proven`, `api@2.4.0 node partly`, `web@3.0.0 web
  not_proven` (no symbols uploaded for the web builds, no SDK self-report, no canary sent by the seed).
* What the monitoring checks compare, at both widths: every release page shows one block per app in the state the API
  gives and lists exactly the API's parts that are not proven, each with "What to do" (`release-monitoring-<release>-*`);
  Data intake lists one row per live app with a link to its release (`intake-monitoring-*`); the admin's Today header
  has the line exactly when a live app is not proven (`issues-monitoring-today-*`: "Release web@3.1.0 (web, production)
  has been live for 12 minutes with traffic, but Argus has not proven it receives its errors: No symbols were uploaded
  for build `web-3.1.0-build-77`." and "3 more on Data intake"); a viewer's header has none
  (`issues-monitoring-viewer-*`); the empty project says no release is live (`intake-monitoring-empty-*`); a viewer
  sees the release check (`release-monitoring-viewer-*`); the alert form offers "Monitoring of a release is not
  proven", explained, without a level filter (`alerts-monitoring-*`). No page error and no horizontal scroll on any.
* The real answers were recorded (`record.py --monitoring-only`) into `apps/dashboard/src/mock/recorded/monitoring.json`;
  component tests render them (`src/test/monitoring.test.tsx`, "recorded answers of the real server").

Not run: a real screen reader, Firefox / Safari, a production deployment, a release with a canary that arrived (the
seed sends none; the proven state is covered by the component tests with mock answers only).
