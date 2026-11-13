---
packages: [core, browser]
type: fix
wire: false
commits: [713c8c8]
---
Two delivery bugs found in a real Chrome run. (1) Events emitted while the page unloads (`pagehide` / `visibilitychange` to hidden), including the final `web_vitals` report and `app.background`, were never sent, because the unloading document finishes neither the spool write nor the async delivery cycle. The delivery engine in `@getargus/core` now sends the newest events (up to 100 kept in memory) from memory in the same turn on the transport's keepalive channel; the spool stays the source of truth, and unconfirmed events are retried with the same event id. The browser queues `app.background` before that flush. (2) The click that causes an SPA route change is delivered by Chrome after the `pushState`, so its INP was lost depending on timing. A view ended by a route change now stays open for up to 1 s (`ROUTE_CHANGE_SETTLE_MS`) for entries that started in it, or until the page is hidden or the route changes again.

Upgrade: users of `@getargus/core` 0.4.0 already have the core half (it is in the published 0.4.0); the browser half is new for `@getargus/browser` 0.3.0. A `web_vitals` report for a soft navigation can arrive up to 1 s after the route change.
