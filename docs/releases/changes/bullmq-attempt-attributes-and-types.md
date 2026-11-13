---
packages: [node]
type: fix
wire: true
commits: [af1dfa1, d895b95]
---
`wrapProcessor` from `@getargus/node/bullmq` keeps the processor's own job type, so `new Worker(name, wrapProcessor(fn))` type-checks against real BullMQ types exactly like `new Worker(name, fn)`, without casts. Attempt events now also carry the job's retry policy and stall count when they apply: `attributes.backoff_delay_ms`, `attributes.backoff_type` and `attributes.stalled_count` (how often BullMQ re-queued the job after a stall).

Wire: three additive attributes on the attempt span and the events emitted while the processor runs (wire-v1 §3 "Dependency calls", "Queue job attempts additionally carry …"). A server older than this repository's `main` stores them as ordinary attributes.

Upgrade: casts added around `wrapProcessor(...)` to satisfy BullMQ's `Worker` typings can be removed.
