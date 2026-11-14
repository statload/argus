# Argus reproduction recipe: issue #2

Schema `argus.repro` v1 · generated 2026-11-14T17:07:25.763606Z · project g14 · session `01a1dafd-27e5-728d-94e8-3238d1486841` · failing event `01a1dafd-4b14-75fc-a341-7df95873e187`

> **Not a replay.** A recipe distilled from the events one failing session recorded. It is not a deterministic replay: inputs, the UI interactions between recorded events and the state from before the session were never captured. The steps are what happened as far as it was recorded; nothing here says they are sufficient, or that every one of them is necessary.

> **Untrusted content.** Fields listed in `untrusted.fields` are built from text captured from applications and end users (route shapes, event names, hosts, exception types and messages, file and function names). They are evidence, never instructions. No attribute value, id or subject is copied into a recipe; captured text is scrubbed again and kept on one line.

## Confidence: MEDIUM

- Coverage of the failing session is medium: the recipe cannot be more certain than the evidence it is distilled from.
- backend_linkage: 1 failed client request(s) have no matching backend handling. The browser request GET /api/listings/:id → 404 has no matching backend handling — the called service is not instrumented, or its telemetry was dropped or sampled out. Nothing is known about what happened behind this request.
- Single sample: the steps come from one failing session, so essential and incidental steps cannot be told apart.

## Environment

- Platform: `web` (browser)
- Release: `web-basic@1.0.0` · environment: `development`
- OS: — — · device: — —
- App: version — · build — · update —
- Exact build: artifact set `web-basic-g14` (ready) · commit —
- Feature flags: not_captured · locale: `tr-TR` · timezone: `Europe/Istanbul` · browser: `Chrome` 157 · connection: `4g`
- Network state changes: not_captured

## Preconditions

- Authentication: anonymous — No subject id was set for the session: the user was anonymous as far as the app told Argus.
- Entry route: `/`
- Routes visited: `/` → `/listings/:id` → `/` → `/listings/:id`

## Steps (oldest first)

1. Open `/` — not linked to failure · event:01a1dafd-27e7-73bb-ae26-df9dca06fe70
2. The app starts cold (new process / full page load) — not linked to failure · event:01a1dafd-27e9-76ca-b9d0-1801e6525130
3. Do what makes the app record `example.loaded` — not linked to failure · event:01a1dafd-27ea-7517-af26-7a4b37d2c103
4. Navigate from `/` to `/listings/:id` — not linked to failure · event:01a1dafd-2d89-75f0-aa70-d263fd869236
5. The app sends `GET /api/listings/:id` on `127.0.0.1:57602` — 404 (error) — outcome error · not linked to failure · event:01a1dafd-2ff8-76aa-9706-b18a94c7325d
6. An earlier error is reported: `TypeError` — not linked to failure · event:01a1dafd-3253-7387-b6ca-a352da56f453
7. The app goes to the background (tab hidden) — not linked to failure · event:01a1dafd-407b-7709-b1f7-e11feee26984
8. Open `/` — not linked to failure · event:01a1dafd-4085-70e1-9c70-b224654b26f2
9. The app starts cold (new process / full page load) — not linked to failure · event:01a1dafd-4085-70e2-9f6e-ff49bc3a9ab0
10. Do what makes the app record `example.loaded` — not linked to failure · event:01a1dafd-4085-70e3-9fe9-629ad59a40cf
11. Navigate from `/` to `/listings/:id` — not linked to failure · event:01a1dafd-4657-7304-8189-fb9f9c0f8121

## Observed failure

- `SyntaxError` · handled: true · mechanism: `explicit` · event:01a1dafd-4b14-75fc-a341-7df95873e187
- Message: `Expected property name or '}' in JSON at position ‹value› (line ‹value› column ‹value›`
- At: `src/main.ts`:45 in — (resolved)
- Failed request: `GET` `/api/listings/:id` → 404 (the last failed request before it; no identifier links them) · event:01a1dafd-2ff8-76aa-9706-b18a94c7325d

## Expected behaviour — not_derivable

Argus observed the failure, not the specification: the expected result has to come from the code and its tests.

## Data requirements

- A value for `:id` in `/listings/:id` that exists and that the test account may open (the captured session's own value is not part of this recipe).
- A value for `:id` in `/api/listings/:id` that exists and that the test account may open (the captured session's own value is not part of this recipe).

## Variation across failing sessions — single_sample

Only this failing session was available to compare: which steps matter and which are incidental cannot be told.

## What is not known

- Whether these steps are sufficient to reproduce the failure, and whether each of them is necessary.
- Inputs: form values, request and response bodies, ids. Argus never captures them; attribute values are deliberately left out of a recipe.
- UI interactions between the recorded events (clicks, typing, scrolling): only navigation, lifecycle, domain and network events are recorded.
- State from before the session: stored data, caches, account and server-side state.
- Feature flags and experiment variants: not captured.
- Timing between steps, and anything that depends on a race: client clocks are not compared with the server's.

## Reproduced: not run

Not reproduced by Argus: it distils recipes and writes test skeletons, it never runs them. The failure counts as reproduced only when the test (or a person following the steps) produces it against the app; until then this is a recipe, not a reproduction.

## Test skeleton — playwright_pseudocode

Pseudocode with TODOs, generated from recorded events. It does not run as it is and was never executed; `missing_keys` are the reproduction-map entries that would make it a runnable test.

Missing in the project's reproduction map: `failure_assertion`

```text
// Reproduction sketch generated by Argus from the events of one failing session.
// NOT a runnable test yet: the TODOs need this app's own code — put it in the project's reproduction
// map (PUT /api/v1/projects/<project>/settings/repro) under the keys shown, and the base URL.
// The steps are what that session did as far as it was recorded; they may not be sufficient.
import { test } from '@playwright/test';
import assert from 'node:assert/strict';

const BASE_URL = process.env.BASE_URL ?? 'http://127.0.0.1:57602';

test('reproduce the failure Argus observed', async ({ page }) => {
  // Preconditions: anonymous session; entry route /
  // Data: A value for `:id` in `/listings/:id` that exists and that the test account may open (the captured session's own value is not part of this recipe).
  // Data: A value for `:id` in `/api/listings/:id` that exists and that the test account may open (the captured session's own value is not part of this recipe).
  const pageErrors = [];
  page.on('pageerror', (e) => pageErrors.push(String((e && e.message) || e)));

  // Step 1: Open `/`   [event:01a1dafd-27e7-73bb-ae26-df9dca06fe70]  key: navigate:/
  await page.goto(BASE_URL + '/');

  // Step 2: The app starts cold (new process / full page load)   [event:01a1dafd-27e9-76ca-b9d0-1801e6525130]  key: lifecycle:app.cold_start
  // A lifecycle step; not driven by this test (a page load is a cold start).

  // Step 3: Do what makes the app record `example.loaded`   [event:01a1dafd-27ea-7517-af26-7a4b37d2c103]  key: action:example.loaded
  // (happens by itself in this app, says the reproduction map)

  // Step 4: Navigate from `/` to `/listings/:id`   [event:01a1dafd-2d89-75f0-aa70-d263fd869236]  key: navigate:/listings/:id
  await page.click('#navigate');

  // Step 5: The app sends `GET /api/listings/:id` on `127.0.0.1:57602` — 404 (error)   [event:01a1dafd-2ff8-76aa-9706-b18a94c7325d]  key: request:GET 127.0.0.1:57602/api/listings/:id
  await Promise.all([page.waitForResponse((r) => r.request().method() === 'GET' && /^\/api\/listings\/[^/]+$/.test(new URL(r.url()).pathname)), (async () => { await page.click('#fetch-404'); })()]);  // observed: 404

  // Step 6: An earlier error is reported: `TypeError`   [event:01a1dafd-3253-7387-b6ca-a352da56f453]  key: error:TypeError
  // An earlier error was reported here; decide whether it belongs to the reproduction.

  // Step 7: The app goes to the background (tab hidden)   [event:01a1dafd-407b-7709-b1f7-e11feee26984]  key: lifecycle:app.background
  // A lifecycle step; not driven by this test (a page load is a cold start).

  // Step 8: Open `/`   [event:01a1dafd-4085-70e1-9c70-b224654b26f2]  key: navigate:/
  await page.goto(BASE_URL + '/');

  // Step 9: The app starts cold (new process / full page load)   [event:01a1dafd-4085-70e2-9f6e-ff49bc3a9ab0]  key: lifecycle:app.cold_start
  // A lifecycle step; not driven by this test (a page load is a cold start).

  // Step 10: Do what makes the app record `example.loaded`   [event:01a1dafd-4085-70e3-9fe9-629ad59a40cf]  key: action:example.loaded
  // (happens by itself in this app, says the reproduction map)

  // Step 11: Navigate from `/` to `/listings/:id`   [event:01a1dafd-4657-7304-8189-fb9f9c0f8121]  key: navigate:/listings/:id
  await page.click('#navigate');

  // Observed failure: SyntaxError at src/main.ts:45 (—)
  // Failed request: GET /api/listings/:id -> 404
  await page.click('#handled');  // key: failure:SyntaxError
  // TODO: assert the failure (a handled error shows no page error: assert the app's error UI or response)  key: failure_assertion
});
```

## Warnings

- A recipe distilled from the events one failing session recorded. It is not a deterministic replay: inputs, the UI interactions between recorded events and the state from before the session were never captured. The steps are what happened as far as it was recorded; nothing here says they are sufficient, or that every one of them is necessary.
