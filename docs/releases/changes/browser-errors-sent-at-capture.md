---
packages: [core, browser]
type: fix
wire: false
commits: []
---
Browser: an error is sent the moment it is captured (G8). With a keepalive channel (the browser transport), the
delivery engine hands each error event to `sendBeacon` at once, in the same task — before the batch timer and
before the IndexedDB write — and keeps it queued as before; the pagehide send and the next delivery send it again
with the same `event_id`, which the server deduplicates. A tab closed, or a whole browser profile gone, in the same
task as the error could lose it when pagehide work did not run (seen in WebKit). A token bucket bounds the extra
requests: 3 at once, then 1 per 10 s — a loop throwing a thousand errors makes 3 extra requests, the rest go with the
batch. Consent, sampling, `beforeSend` and scrubbing apply as before (the engine only sees events that passed them).
`TransportRequest.beacon` marks such a send; Node and React Native have no keepalive channel and are unchanged.

Upgrade: nothing is required. An error costs one extra small request (a beacon, no response read).
