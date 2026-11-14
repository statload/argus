# G8 Next.js / browser matrix, 2026-11-14

`results.json` / `results.md`: the final run of `scripts/next-matrix.sh` (all builds, all engines) on the branch
rebased on `main` 9be8f3c, macOS arm64, Node 24.22.2, Next 15.5.29, React 19.3.1, Playwright 1.64.1 (Chromium
156.0.8078.4, Firefox 157.0, WebKit 27.2), Postgres 18, `argus server` + `argus worker` (debug build) as separate
processes. Machine shared with two other workers (load high).

Result: 209 passed, 5 reported (Edge capabilities, one per build), 2 failed, 1 not run.

* failed: `webpack webkit close`, `turbopack webkit close` — the error thrown in the same task that closes the tab
  never reached Argus (the proxy saw two other requests, no rejection is recorded). Open finding, see STATUS "G8".
* not run: `external chromium skew` — the last build of a run has no later build to replace it.

Earlier runs of the same day found the defects listed in STATUS "G8"; they are fixed and these results are after the
fixes. Across the three runs after the delivery code of the matrix was final (two full runs and one Turbopack /
Firefox / WebKit slice), the "error, then leave" cells (unload, close, beacon) lost the error in Firefox / WebKit 6
times out of 30 (Firefox close once; WebKit unload, beacon once each, close three times) and never in Chromium (0 of
30).
