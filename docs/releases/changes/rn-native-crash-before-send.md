---
packages: [react-native]
type: fix
wire: false
commits: [d5fbfb9]
---
Native crash reports drained at the next launch (KSCrash, Java uncaught, ApplicationExitInfo and tombstone reports) were queued without passing through the app's `beforeSend`, so app-specific scrubbing never applied to them. They now go through `beforeSend` with the same contract as JavaScript events: returning `null` drops the report (and deletes it natively), a hook that throws fails open, and the SDK's own scrubbing still runs afterwards. The hook cannot change `event_id`, `kind` or `occurred_at`.

Upgrade: a `beforeSend` that drops or rewrites events by a broad rule now also applies to `crash` events; check that it does not discard crash reports you want to keep.
