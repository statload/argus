# G14: reproduction recipes followed by an agent (2026-11-14)

What was done: a local Argus (`argus all`, this branch, Postgres 18), `examples/web-basic` built with its real
source maps uploaded and served, three failing flows driven in headless Chrome (`drive.mjs`):

| Flow (buttons) | Issue | Failure |
|---|---|---|
| Navigate → Fetch 404 → Throw | #1 | uncaught `TypeError: Cannot read properties of undefined (reading 'amount')` at `src/main.ts:30` |
| Navigate → Navigate → Handled error | #2 | handled `SyntaxError` (JSON.parse) |
| Fetch → network error → Reject a promise | #3 | unhandled rejection `Error: offer could not be loaded` |

Then the agent (the G14 worker) took each issue's recipe (`GET …/issues/{issue}/repro`, Markdown and JSON) and tried
to reproduce the failure with nothing but the recipe and the app.

## What the first recipes looked like, and what was wrong

1. **Steps after the failure were listed as steps towards it.** The recipe reads the session until five seconds after
   the failure (room for a backend's clock) — and the next flow began within those seconds, so recipe #1 listed
   "the app goes to the background", "Open `/`", "the app starts cold" *after* the failure; recipe #2 listed six such
   steps. A person following the steps in order would have reproduced the failure and carried on into unrelated
   navigation. **Fixed** (`repro::distill`): what the failing runtime did after the failure (by its own sequence, else
   its clock), and what another runtime of the same client platform did after it (a new page load of the same tab or a
   new launch on the same phone share the device clock), is not a step; only a backend keeps the skew window.
   `denoising.dropped.after_the_failure` counts them. Unit test
   `what_the_failing_runtime_did_after_the_failure_is_not_a_step`.
2. **The action that raised the failure is not in any recipe.** User interactions are not recorded, so "click *Throw*"
   appears nowhere; neither does which button sends `GET /api/listings/:id` or performs the navigation. An agent with
   the source can find it (the failure site `src/main.ts:30 priceOf` is resolved); a person with only the recipe
   cannot. **Not fixable from events** — **added** a per-project reproduction map (`PUT …/settings/repro`: base URL,
   a code line per recipe step key, a failure assertion), and the recipe's test skeleton now lists `missing_keys`.
3. **The skeleton's request step could never pass for a request without an answer.** Recipe #3's
   `fetch → network error` was emitted as `waitForResponse`; a refused connection has no response, so the generated
   test timed out (first run: `FAIL 3.test.mjs: page.waitForResponse: Timeout 30000ms exceeded`). **Fixed**: a failed
   request without a status waits for `requestfailed`; a route the SDK did not record is not matched by path.
4. Recipes #2 / #3 still begin with the whole earlier session (the three flows ran in one tab, one session). That is
   correct — nothing says the earlier steps are unrelated, and every step is labelled `not_linked_to_failure` — but it
   makes a single-sample recipe long. Not changed.

## With the map: the generated tests, run

`reproduction-map.json` is the map this app needs (eight entries). With it the skeletons of #1 and #3 are
`playwright_test` with no `missing_keys`; #2 (a handled error) stays `playwright_pseudocode` with
`missing_keys: ["failure_assertion"]`, because a handled error leaves no page error to assert on and the map gave no
assertion — the generator does not invent one.

`test-runs.txt` (the generated files, run with `run-test.mjs`: the `playwright` library and the installed Chrome in
place of `@playwright/test`, which the repository does not install):

* `PASS recipe-1` — the uncaught `TypeError` was produced again by following the recipe's steps;
* `PASS recipe-3` — the unhandled rejection was produced again;
* `FAIL 1-control` — the same test with the failing click replaced by a harmless one fails with
  "the failure was not reproduced; page errors: []": the assertion is what decides.

Argus itself still says `reproduction.status: not_run` for every recipe: it never runs these tests, and a recipe or a
runnable test is not a reproduction until it has passed against the app.

Followable as written (before the fixes): none of the three by a person without the source (the triggering click is
never recorded); #1 and #3 by an agent with the source, after skipping the post-failure steps; #2 not without
deciding how to observe a handled error. After the fixes and with the map: #1 and #3 reproduced by the generated
tests; #2 needs an assertion in the map.
