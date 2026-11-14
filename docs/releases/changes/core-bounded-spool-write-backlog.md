---
packages: [core]
type: fix
wire: false
commits: []
---
The delivery engine no longer grows the app's memory when the spool cannot keep up. With ingest unreachable and the
Node file spool at its cap, every event was its own spool write followed by a full prune (sorting ~10 000 records
and appending a removal marker), chained one after another without a bound: above roughly 150–500 events/s the
chain of pending writes and the heap grew for as long as the outage lasted (17 650 pending and rising at 500
events/s; found by `scripts/sdk-cost/node-memory-growth.mjs`, G16). Events waiting for the spool are now written in
batches (one write and at most one prune per batch), and at most 1 000 of them (4 MiB) wait: past that the
lowest-priority, oldest one is dropped — the spool's own eviction rule — and counted in health as
`overflow_<priority>` like every other eviction. Errors and crashes outrank telemetry, as before.
