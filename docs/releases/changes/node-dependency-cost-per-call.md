---
packages: [node]
type: fix
wire: false
commits: []
---
`/redis` and `/bullmq` do less work per call; what is sent is unchanged (`scripts/sdk-cost/dependencies.mjs`).
The Redis integration hashed (SHA-256) the shape of every command again to make its fingerprint; it is now made
once per command and key pattern (bounded, 500 pairs). Measured on a loaded dev machine, allocation per `GET`
fell from ≈ 3.2 to ≈ 1.6 KB outside a request and from ≈ 6.8 to ≈ 5.2 KB inside one. The BullMQ processor
boundary built a job's identity (with its execution id, also a SHA-256) twice per attempt, for the span and for
the context; it is built once and each gets its own copy.
