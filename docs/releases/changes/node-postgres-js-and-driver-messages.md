---
packages: [core, node]
type: feature
wire: false
commits: []
---
postgres.js (G10, ADR 0024): `instrumentPostgres(sql)` from `@getargus/node/postgres` records every statement of
the `postgres` (porsager) driver — tagged templates, `sql.unsafe` (what `drizzle-orm/postgres-js` calls),
`sql.file`, statements inside `sql.begin` / savepoints and on `sql.reserve()` connections — as dependency spans
with the literal-free shape, fingerprint, verb, tables, row count, SQLSTATE and constraint name, never the
parameters, rows or message. It patches `Query.prototype.handle` and observes the statement's own settle
functions, so an unhandled statement rejection stays unhandled and `.values()` / `.raw()` / `.execute()` behave
as before; cursors, `forEach` and streams are not recorded. Captured error messages: Drizzle's
`Failed query: <statement>\nparams: <values>` becomes the statement shape and the parameter count, and a
PostgreSQL data exception (SQLSTATE class 22) has its quoted input replaced by `"?"` (`@getargus/core` gains
`addMessageRewriter`, used by `@getargus/node`'s `init`). Redis `QUIT` (connection teardown) is no longer recorded:
a QUIT on a closed connection — BullMQ 6 closing its connections — counted as a Redis error in every shutdown.

Upgrade: nothing is required. Issues of Drizzle query errors captured before this version were titled with the
full statement and its parameters; new occurrences carry the shape, which can group them into a new issue.
