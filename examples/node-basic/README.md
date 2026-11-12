# node-basic

Plain Node.js scripts using `@argus-sdk/node`. No framework, no build step.

```sh
pnpm install && pnpm -r build          # once, from the repo root (builds the SDK packages)
cd examples/node-basic
export ARGUS_DSN='http://<ingest key>@127.0.0.1:8787'   # the DSN printed by `argus bootstrap`

pnpm start    # handled error, offer.submit operation (ok + failed), HTTP server span with a failing handler
pnpm crash    # uncaught exception: exits with code 1, leaves a fatal record on disk
pnpm start    # …which this run delivers (same event_id), plus its own events
```

| Script | What reaches Argus |
|---|---|
| `src/main.mjs` | `error` (handled `TypeError`), `offer.submit.started/completed/failed` with one linked `error`, two `span` events (`GET /health` ok, `GET /orders/:id` error) and the `error` raised inside the failing handler (same `trace_id` / `request_id` as its span), `example.finished` |
| `src/crash.mjs` | `example.about_to_crash`, then a fatal `error` (`mechanism: node_uncaught`) delivered by the next start |

Queued events live in `.argus-spool/` next to this file; delete it to start clean.
`main.mjs` exits non-zero when something could not be delivered and prints the SDK health line.
