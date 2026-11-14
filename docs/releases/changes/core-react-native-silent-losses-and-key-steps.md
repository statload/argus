---
packages: [core, react-native]
type: fix
wire: false
commits: []
---
Losses the SDK knew about but never reported now reach `sdk.health` `dropped`, the only account the server's
coverage reads, so a run that lost events is no longer presented as complete (G12). New drop reasons:

- `spool_corrupt`: entries of the SQLite or MMKV queue that were unreadable (torn JSON, a malformed key, a value that
  vanished) and were removed so they could not block the queue. Each was an event that will never be sent. Counted
  also when they are found while the queue is opened, before the client exists.
- `native_report_dropped:<reason>`: crash reports native code removed without sending them — refused for good by the
  Rust core (`<reason>` as the core gave it, e.g. `too_large`, `invalid_event`), the Android exit-info store over its
  quota (`quota`) or unreadable (`corrupt`), an uncaught-exception record quarantined as unreadable or oversized
  (`uncaught_corrupt`, `uncaught_oversized`).
- `consent` now also counts crash reports native code deleted because consent was withheld.

The native counters are read with the capture health the SDK already fetches; only their increase is added, so a
refresh never counts a report twice. Other native counters (pruned runs, ignored exit reasons, unknown ACK ids) are
bookkeeping and stay out of `dropped`.

The flight recorder keeps the steps that explain a failure under heavy traffic. Within a class the oldest entry that
is not a key step leaves first; a key step is a failure (`outcome` `error` / `timeout`, a span with status `error`,
level `error` / `fatal`, an HTTP status of 500 or more; console lines never count). With one shared cap
(`recorder.maxEntries`, or the legacy `ringSize`) console lines, dependency calls and requests give way before
breadcrumbs, operations, navigation and state marks, where the oldest entry of any class used to go. So 500 console
errors and 500 successful requests after a navigation, a state mark and a failed request no longer push those three
out. What is evicted is still counted per class exactly as before.
