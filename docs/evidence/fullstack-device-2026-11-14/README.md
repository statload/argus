# Full-stack matrix on a physical phone, 2026-11-14

Phone → backend → queue, read back from Argus. Definition: `scripts/fullstack-matrix/matrix.json` (40 scenarios as
data), driver `scripts/fullstack-matrix/run.mjs`. VERIFICATION key FULLSTACK-DEV, STATUS "Full-stack".

* **Phone**: General Mobile G510, Android 12 / API 31 (USB, `adb reverse`; the airplane / offline scenarios use the
  phone's real Wi-Fi path to this machine through a LAN gate, which airplane mode cuts). `examples/rn-expo` Release
  (Expo SDK 57, RN 0.86.3, Hermes, R8, Rust core off), its "Full stack" screen (`src/fullstack.ts`) started by intent
  (`--es ARGUS_SCENARIO fs.<id>`), real `@trpc/client` 11.28.0 `httpBatchLink`. Symbols: the build's own upload,
  re-uploaded into each run's project (`argus-build retry-upload`).
* **Backend** (`backend.mjs`): tRPC 11.28.0 over HTTP batch (fetch adapter on `node:http`), `@getargus/node` with
  `createTrpcMiddleware` / `createTrpcOnError` (`classify`: a `BusinessRuleError` cause is expected; `subject`:
  `ctx.userId`), `instrumentPg` (pg 8.23.1 on Postgres 18), `instrumentRedis` (ioredis 5.11.1, two redis-servers: BullMQ's
  and a cache), `instrumentHttp` (a partner API stub), `instrumentBullmq` + `withJobTrace` on the producer (BullMQ 5.76.9).
* **Workers** (`jobs.mjs`): two BullMQ worker processes (stall and kill are picked up by the other), a job scheduler
  every 30 s with monitor check-ins (`graceSeconds: 0`).
* **Argus**: local `argus all`, Postgres 18; a recording ingest proxy in front of it (what the phone sent, per event
  status, Argus "down" by closing the listener).

Every run bootstraps its own project. Per scenario the driver reads: the app's own facts from the device log
(`FSAPP` lines), the issues and events of the window from the database, the event API, the causal graph of the phone's
error, the dependency context of the backend error, the traces of the job, monitors, `argus-build doctor` and
`argus diagnose`. After all scenarios: a grouping check over the whole project and a privacy sweep (every row of the
project in the database, every API answer read, every MCP tool's output, the data directory without build artifacts).

| File | Run | Result |
|---|---|---|
| `run-1.{json,md}` | 1 | 37 passed, 3 failed |
| `run-2.{json,md}` | 2 | 37 passed, 3 failed |
| `run-3.{json,md}` | 3 | 37 passed, 3 failed |

The three failures are the same product findings in every run (none passed sometimes and failed other times):
`dep_http_reset` (a backend error caused by a connection reset of an outgoing fetch is recorded without its parent
span: the dependency context says `same_trace_only`), `privacy` (a password and an unprefixed token written into an
error message are stored as written), `grouping` (different procedures and different app errors share one issue).
Details and reproducers: STATUS "Full-stack".

The JSON files hold event ids, synthetic users (`user-fs-1`), the per-scenario read-back and the ingest proxy log
(event ids, kinds, statuses); no key, DSN or captured payload.

## Triage with the real provider (Part 3): not run

Run 1's project, triage enabled with the product's default model (`claude-sonnet-5-5`), budget cap 500 cents,
manual trigger only; the provider key was read from SSM straight into the Argus process environment and never written
anywhere. Every request went through `scripts/fullstack-matrix/provider-capture.mjs` (request bodies only, kept outside
the repository). The provider refused the first call of each of the 12 runs: the key is not scoped to a workspace and
needs an `anthropic-workspace-id` header, which Argus has no setting for. All 12 runs ended `provider_error` with that
reason; 0 tokens, 0 USD. What the captured first-round prompts show: 2 of 12 carry the password and token of the
`privacy` scenario's error message (stored unscrubbed, see STATUS "Full-stack", open finding 2); no e-mail address,
phone number, Turkish ID number, card number or bearer token is in any of them.
