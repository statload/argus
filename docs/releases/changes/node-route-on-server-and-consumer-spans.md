---
packages: [node]
type: feature
wire: true
commits: []
---
Every `server` and `consumer` span carries `attributes.route`, the low-cardinality key of the server's latency
regressions (docs/adr/0013 SDK note 2): `wrapHttpHandler` / `wrapFetchHandler` already sent the normalised path,
and now also normalise a template the app passes (ids it left in become `:id`, the query is cut) and fall back to
the path when the `route` option throws; a tRPC call span carries its procedure path (`offers.create`), and a call
that no request span encloses (the endpoint is not wrapped in `wrapFetchHandler`) is now the `server` span itself
instead of an `internal` span without a parent, so such setups get per-procedure latency; a BullMQ attempt span
carries `<queue>/<job name>` (ids replaced). Next.js `onRequestError` emits no span (its error events already carry
the route template).
