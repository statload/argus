# Reproduction runs on real failures (2026-11-15, ADR 0040)

What was done: a local Argus (`argus all`, this branch, Postgres 18) with two projects. `examples/web-basic` built with
esbuild and its source maps uploaded (and two variants for the controls, `build-variant.mjs`: `fixed` guards the missing
price, `different` throws a RangeError from the same button); `examples/next-matrix` built with `next build` (webpack, maps
uploaded by `withArgus`) and served by `next start`. Each failing flow was played by a user with real input in headless
Chromium (`drive.mjs`: Playwright clicks, one browser context = one session); then `measure.py` generated the issue's test
from that session and ran it against the real app with `argus repro run <issue> --session <session> --base-url <app>`
(`cases-web.json`, `cases-next.json`). Argus grouped what each run observed and stored the verdict; `round-1.json` and
`round-2.json` are the runs as Argus stored them (status, why, path, observed fingerprints and issues, the manifest's steps).
`bench.mjs` measured the collector's CPU per interaction. Apple M2, Node 24, Playwright 1.64.1 (Chromium 1248).

## Round 1 — the first generator and runner

| Case | Failure (known cause) | Status | What was missing |
|---|---|---|---|
| W1 | web-basic: uncaught TypeError (click *Throw*) | reproduced | — |
| W2 | web-basic: unhandled rejection (click *Reject*) | reproduced | — |
| W3 | web-basic: **handled** SyntaxError (click *Handled error*) | reproduced | — (seen through the app's own SDK batch, which the run intercepts) |
| W4 | web-basic: navigate, fetch 404, throw (G14 flow 1) | reproduced, path diverged | "Fetch → 404" loses its name (three digits) and its id (`fetch-404`): `p > button` matched 8 buttons, the first was pressed |
| W5 | web-basic: refused fetch, rejection (G14 flow 3) | reproduced | — |
| W6 | web-basic: two navigations, handled error (G14 flow 2) | reproduced | — |
| N1 | next-matrix `uncaught` | reproduced | — |
| N2 | next-matrix `rejection` | reproduced | — |
| N3 | next-matrix `boundary` (error.tsx) | reproduced | — |
| N4 | next-matrix `navigation` | reproduced, path diverged | a prefetch of `/rsc` recorded in the session was not sent in the run |
| N5 | next-matrix `global_error` (page load) | reproduced | — |
| N6 | next-matrix `offline` | reproduced | — |
| N7 | next-matrix `chunk` (lazy chunk refused) | blocked (path) | the refused chunk request was waited for, not made to fail |
| N8 | next-matrix `hydration` | not measured | the harness looked for the wrong issue title (React's minified error #418) |
| N9 | next-matrix `rsc` (server component fails) | not generated | a backend issue: its events have no session |
| N10 | next-matrix `action` (server action fails) | not generated | same |

12 of 16 reproduced (2 on a diverged path), 1 blocked, 2 not generated, 1 not measured.

## Fixes, then round 2 (every case run again with the final code)

* the selector of a target without test id, stable id or usable name carries its place among same-tag siblings
  (`:nth-of-type`): W4 follows its path;
* a request that got no answer in production is staged (aborted) from the interaction before it: N7;
* a backend issue's recipe comes from the client session whose request shares its trace; the run gives each page load a
  fresh `traceparent`; the backend's own report in the run's traces, grouped by the worker, decides; and "passed" for a
  backend failure needs the backend to have reported in the run's traces (else `blocked: backend_unobserved`): N9;
* N8's case looks for `418`.

See `round-2.json` for the statuses and the table in ADR 0040 for the counts: 15 of 16 reproduced, N10 blocked.

## Round 3 — interactions also go with a failed request (rebased on main 149798e)

The browser SDK now also sends the recorded interactions with a request that got no answer or a 5xx when no client error
comes with it (decision of 2026-11-15). Fresh database, every case driven and run again (`round-3.json`): **16 of 16
reproduced**, every path followed; N10's recipe now has the click on the server-action button (step 6) before the failed
`POST /`. Controls unchanged: C1 passed, C2 failed differently, C3 (fix check) passed, C4 reproduced.

## Limits seen

* N10 (rounds 1–2): the click on the server-action button stayed in the browser — interactions were sent only with a
  client error. Fixed in round 3 (above).
* Not run: `scripts/fullstack-matrix` backend failures, the tRPC load app, `scripts/bullmq-matrix` — they have no client
  session, and the server-test layer is not built (ADR 0040, limits). Firefox and WebKit, CI.
