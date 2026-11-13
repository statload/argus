---
packages: [node]
type: breaking
wire: true
commits: [c2b0de6]
---
The BullMQ integration (`@getargus/node/bullmq`) now sends `attributes.execution_id` as `ex1` + 32 letters `a`–`p`: the first 16 bytes of `SHA-256(queue_namespace "\n" job id "\n" creation timestamp ms)`, one letter per nibble. 0.3.0 sent `<job id>@<creation timestamp ms>`, whose 13-digit timestamp passed the card checksum about one time in ten and was scrubbed to `[card]` in the SDK and again in the server, breaking the link between a job's attempts. The new id contains no digits and nothing of the job id (which stays application text and is still scrubbed). The `check_in_id` of a monitored repeatable job is the same value. `executionId(job, ns)` is exported.

Wire: same attribute, new value format (wire-v1 §3 "Queue job attempts", §10.1). The field is an opaque string to the server, so a server older than this repository's `main` stores it; the current server still links attempts by an old-style id when it arrives intact and reports `job_identity_redacted` when it does not (ADR 0011, addendum 1).

Upgrade: execution identity changes across the upgrade. A job execution that is in flight while the worker is upgraded shows as two executions (old id, new id), and stored executions keep their old ids; anything that matched or parsed `execution_id` as `<job id>@<timestamp>` must use `job_id` (application text, may be scrubbed) or treat the id as opaque.
