---
packages: [node]
type: feature
wire: false
commits: []
---
`instrumentBullmq(bullmq)` now covers the producer side too: `Queue.add` / `addBulk` and `FlowProducer.add` /
`addBulk` (children included) pass BullMQ a copy of the job options with the trace of the active span in
`telemetry.metadata`, as `withJobTrace` does, so a job queued inside a request is linked to it without
`withJobTrace` at every call site. The caller's objects are not changed; without an active span or an enabled
client the call gets its own arguments. Left as they are: repeatable jobs (their runs are not caused by the
request), jobs that already carry a trace (`withJobTrace` keeps working, one trace), `telemetry.omitContext`
(also from the queue's `defaultJobOptions`), and queues or flow producers with BullMQ's own telemetry
configured. The function `instrumentBullmq` returns removes these patches too.
