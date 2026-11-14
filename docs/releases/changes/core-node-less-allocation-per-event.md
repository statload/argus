---
packages: [core, node]
type: fix
wire: false
commits: []
---
The SDK allocates less per event, so a long-lived Node worker's young generation grows later and the spool no
longer churns the heap while ingest is unreachable (G16, `scripts/sdk-cost/node-memory-growth.mjs`). Measured at
≈ 150 events/s on a dev machine, allocation the SDK adds to the worker fell from ≈ 3.2 to ≈ 2.2 MiB/s with ingest
reachable and from ≈ 7.2 to ≈ 1.5 MiB/s with it unreachable; the worker's RSS over the same worker without the SDK
(600 s, matched runs) from +50.6 to +38.0 MiB and from +158.3 to +66.1 MiB, and its CPU from 44 / 76 to 37 / 36
ms/s. The causes, each fixed without changing what is sent,
kept or dropped:

- A full spool pruned by walking and sorting every record on every write (≈ 4 MiB/s with ingest down). Spools in
  memory (`MemorySpool`, the Node `FileSpool`) now keep their records per priority class as well (`SpoolIndex`),
  so a prune costs what it evicts; `planPrune` (IndexedDB, SQLite, MMKV spools) no longer copies and sorts the
  list. Same eviction order and drop counts (a randomised test checks the index against `planPrune`).
- The scrubber split every attribute key again for every event (`keySegments`, the largest allocation of an
  event): its verdict per key is now remembered (bounded; checked against a changed `extraSensitiveKeys` list).
- The Node `FileSpool` opened and closed its segment for every write (`appendFile`, ≈ 100 times a second): the
  segment now stays open while writes come and is closed after an idle second; compaction writes in 256 KiB
  pieces instead of building one string of the whole spool (up to 10 MiB).
- Batches compared `device` / `app` by serialising them for every event, and built their event copies with
  `delete` (slow, larger objects); ids were formatted through intermediate strings and a buffer per id.

What remains is V8's sizing of the young generation, not something the SDK holds: a Node 24 process that allocates
more than about 1 MB/s while objects survive scavenges grows `new_space` up to 128 MiB (`--max-semi-space-size`
caps it; the SDK sets no V8 flags). See docs/STATUS.md "G16: SDK maliyeti".
