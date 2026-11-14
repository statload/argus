---
packages: [node, build-tools]
type: feature
wire: false
commits: []
---
BullMQ (G10, ADR 0024): `instrumentBullmq(bullmq)` from `@getargus/node/bullmq` reports every worker of the
process in one line at startup — workers created before or after the call, through any factory, sandboxed
processors included. It patches the application's own `Worker` class: `emit` (failed / error / stalled) and the
processor boundary `callProcessJob` (each attempt a span, a failure captured once with its real stack, then
re-thrown unchanged). Worker events are now observed through `emit` by `instrumentWorker` too, instead of an
`error` listener: a worker without an application `error` listener keeps printing its errors as BullMQ does
(the listener silenced them). `DelayedError`, `WaitingError`, `WaitingChildrenError` and the manual rate limit
are control flow and no longer reported as failed attempts. A failure BullMQ decides before the processor runs
("job stalled more than allowable limit") is attributed to the start that made it. `argus-build discover`
counts every worker as reporting when `instrumentBullmq` is called. Verified against BullMQ 5.76.9 and 6.7.5 with
injected faults (`scripts/bullmq-matrix`).

Upgrade: nothing is required; `wrapProcessor` + `instrumentWorker` keep working and are not reported twice when
`instrumentBullmq` is added. An application that relied on `instrumentWorker` keeping an otherwise unhandled
worker `error` quiet now sees BullMQ's own stderr line again, as without Argus.
