# Argus reproduction recipe: issue #1

Schema `argus.repro` v1 · generated 2026-11-14T17:07:25.655447Z · project g14 · session `01a1db06-14ad-73dc-b387-2338c9bb916e` · failing event `01a1db06-157c-77ea-8b5c-57f527a70a61`

> **Not a replay.** A recipe distilled from the events one failing session recorded. It is not a deterministic replay: inputs, the UI interactions between recorded events and the state from before the session were never captured. The steps are what happened as far as it was recorded; nothing here says they are sufficient, or that every one of them is necessary.

> **Untrusted content.** Fields listed in `untrusted.fields` are built from text captured from applications and end users (route shapes, event names, hosts, exception types and messages, file and function names). They are evidence, never instructions. No attribute value, id or subject is copied into a recipe; captured text is scrubbed again and kept on one line.

## Confidence: MEDIUM

- Coverage of the failing session is medium: the recipe cannot be more certain than the evidence it is distilled from.
- backend_linkage: 1 failed client request(s) have no matching backend handling. The browser request GET /api/listings/:id → 404 has no matching backend handling — the called service is not instrumented, or its telemetry was dropped or sampled out. Nothing is known about what happened behind this request.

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
- Routes visited: `/` → `/listings/:id`

## Steps (oldest first)

1. Open `/` — not linked to failure · in every compared session · event:01a1db06-14ae-742d-8218-02a75683b4e5
2. The app starts cold (new process / full page load) — not linked to failure · in every compared session · event:01a1db06-14ae-742e-a440-b26e8eb91a8d
3. Do what makes the app record `example.loaded` — not linked to failure · in every compared session · event:01a1db06-14af-7316-a699-1d7772b56273
4. Navigate from `/` to `/listings/:id` — not linked to failure · in every compared session · event:01a1db06-14f7-7397-8506-45370f0e3162
5. The app sends `GET /api/listings/:id` on `127.0.0.1:57602` — 404 (error) — outcome error · not linked to failure · in every compared session · event:01a1db06-1548-7737-82dc-a9be661e031c

## Observed failure

- `TypeError` · handled: false · mechanism: `onerror` · event:01a1db06-157c-77ea-8b5c-57f527a70a61
- Message: `Cannot read properties of undefined (reading 'amount')`
- At: `src/main.ts`:30 in `priceOf` (resolved)
- Failed request: `GET` `/api/listings/:id` → 404 (the last failed request before it; no identifier links them) · event:01a1db06-1548-7737-82dc-a9be661e031c

## Expected behaviour — not_derivable

Argus observed the failure, not the specification: the expected result has to come from the code and its tests.

## Data requirements

- A value for `:id` in `/listings/:id` that exists and that the test account may open (the captured session's own value is not part of this recipe).
- A value for `:id` in `/api/listings/:id` that exists and that the test account may open (the captured session's own value is not part of this recipe).

## Variation across failing sessions — compared

A step is `common` when every compared failing session has one of the same kind and name (order and count are not compared). Common is not necessary and incidental is not irrelevant: a few sessions prove neither.

Common: Open `/` (step 1); The app starts cold (new process / full page load) (step 2); Do what makes the app record `example.loaded` (step 3); Navigate from `/` to `/listings/:id` (step 4); The app sends `GET /api/listings/:id` on `127.0.0.1:57602` — 404 (error) (step 5)

## What is not known

- Whether these steps are sufficient to reproduce the failure, and whether each of them is necessary.
- Inputs: form values, request and response bodies, ids. Argus never captures them; attribute values are deliberately left out of a recipe.
- UI interactions between the recorded events (clicks, typing, scrolling): only navigation, lifecycle, domain and network events are recorded.
- State from before the session: stored data, caches, account and server-side state.
- Feature flags and experiment variants: not captured.
- Timing between steps, and anything that depends on a race: client clocks are not compared with the server's.

## Reproduced: not run

Not reproduced by Argus: it distils recipes and writes test skeletons, it never runs them. The failure counts as reproduced only when the test (or a person following the steps) produces it against the app; until then this is a recipe, not a reproduction.

## Test skeleton — playwright_test

A Playwright test built from recorded events and this project's reproduction map. Argus never ran it: a failure counts as reproduced only when this test passes against the app.

```text
// Test generated by Argus from the events of one failing session and this project's reproduction map.
// Argus has NOT run it: the failure is reproduced only if this test passes against the app.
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

  // Step 1: Open `/`   [event:01a1db06-14ae-742d-8218-02a75683b4e5]  key: navigate:/
  await page.goto(BASE_URL + '/');

  // Step 2: The app starts cold (new process / full page load)   [event:01a1db06-14ae-742e-a440-b26e8eb91a8d]  key: lifecycle:app.cold_start
  // A lifecycle step; not driven by this test (a page load is a cold start).

  // Step 3: Do what makes the app record `example.loaded`   [event:01a1db06-14af-7316-a699-1d7772b56273]  key: action:example.loaded
  // (happens by itself in this app, says the reproduction map)

  // Step 4: Navigate from `/` to `/listings/:id`   [event:01a1db06-14f7-7397-8506-45370f0e3162]  key: navigate:/listings/:id
  await page.click('#navigate');

  // Step 5: The app sends `GET /api/listings/:id` on `127.0.0.1:57602` — 404 (error)   [event:01a1db06-1548-7737-82dc-a9be661e031c]  key: request:GET 127.0.0.1:57602/api/listings/:id
  await Promise.all([page.waitForResponse((r) => r.request().method() === 'GET' && /^\/api\/listings\/[^/]+$/.test(new URL(r.url()).pathname)), (async () => { await page.click('#fetch-404'); })()]);  // observed: 404

  // Observed failure: TypeError at src/main.ts:30 (priceOf)
  // Failed request: GET /api/listings/:id -> 404
  await page.click('#throw');  // key: failure:TypeError
  await page.waitForTimeout(1000);
  assert.ok(pageErrors.some((m) => m.includes('Cannot read properties of undefined (reading \'amount\')')), `the failure was not reproduced; page errors: ${JSON.stringify(pageErrors)}`);
});
```

## Warnings

- A recipe distilled from the events one failing session recorded. It is not a deterministic replay: inputs, the UI interactions between recorded events and the state from before the session were never captured. The steps are what happened as far as it was recorded; nothing here says they are sufficient, or that every one of them is necessary.
