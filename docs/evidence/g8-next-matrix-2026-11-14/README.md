# G8 Next.js / browser matrix, 2026-11-14

macOS arm64, Node 24.22.2, Next 15.5.29, React 19.3.1, Playwright 1.64.1 (Chromium 156.0.8078.4, Firefox 157.0,
WebKit 27.2), Postgres 18, `argus server` + `argus worker` (debug build) as separate processes. Machine shared with
other workers (load high).

* `results.json` / `results.md` — the final full run of `scripts/next-matrix.sh` (all builds, all engines, one
  repetition per cell) on the branch rebased on `main` b5b6bab: **228 passed, 5 reported** (Edge capabilities, one
  per build), **1 failed**, **1 not run**. The failure was the matrix's own `behaviour` drive in Firefox (the bfcache
  probe read the page while it was being replaced: "Execution context was destroyed"); fixed in the drive afterwards
  and re-run, see below. Not run: `external chromium skew` (the last build of a run has no later build to replace it).
* `behaviour-rerun.md` — the `behaviour` cell after the drive fix, webpack and Turbopack × three engines: 6 / 6
  passed (the app's own observers, error and rejection listeners, fetch results equal with the SDK on and off;
  click → frame 20–22 ms both ways; client navigation medians within 26 ms of each other).
* `delivery-100.json` / `.md` — the acceptance of the delivery fix: `unload`, `close`, `close_quit`, `beacon` at
  100 repetitions each and `revisit` at 30, in Chromium, Firefox and WebKit (webpack build): **1 590 repetitions,
  0 lost, each stored exactly once**; most reached the server twice (the capture-time beacon and the pagehide send,
  same `event_id`). `MATRIX_BUILDS=webpack MATRIX_CELLS=unload,close,close_quit,beacon,revisit MATRIX_REPEAT=100`.
* `delivery-root-cause.md` — where the "error, then the page goes away" was lost before the fix, per engine.
