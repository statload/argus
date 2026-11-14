# "Error thrown in the same task that leaves the page": where it was lost (2026-11-14)

Method: `examples/next-matrix` (webpack build, `next start`), a real `argus server` + `worker`, Playwright 1.64.1
Firefox 157.0 and WebKit 27.2 (headless, macOS). An init script traced, in the page, the `error` event,
`pagehide`, `visibilitychange`, every `fetch` to `/v1/events` (keepalive or not, whether the body held the error)
and every `sendBeacon` call; Playwright logged the network requests; a recording proxy in front of Argus kept each
request that arrived (transport, status, body in memory); afterwards Postgres was asked whether the occurrence was
stored. Each repetition carried its own label in the error message. Modes: `unload` (the click handler throws and
navigates away in the same task), `close` (the tab is closed 30 ms after the throw, the browser profile stays open),
`closefast` (the tab and the whole browser context are closed at once — what the first matrix drive did).

| Build of the SDK | Mode | Firefox lost | WebKit lost | Where |
|---|---|---|---|---|
| before (no capture-time send) | unload, close (profile stays) | 0 / 40 | 0 / 40 | — |
| before | closefast | 0 / 20 | 1 / 20 | captured (the `error` event is in the trace), **never flushed**: `pagehide` never ran before the context died, the IndexedDB write had not landed, nothing reached the proxy |
| after (sendBeacon at capture) | unload, close | 0 / 50 | 0 / 50 | — |
| after | closefast | 0 / 50 | 0 / 50 | the beacon leaves 1–2 ms after the throw |

What the first matrix runs counted as lost (6 of 30) was, for most of it, the drive: it closed the Playwright
browser context (the whole profile) as soon as the proxy saw any request, which kills in-flight keepalive requests
and pending `pagehide` work — a real browser keeps running after a tab closes. The drive now leaves the profile open
for 3 s after a navigation or a close, and a separate cell (`close_quit`) closes the profile at once on purpose.

A second artefact of the first tracing runs: labels with a 13-digit number were masked as `[card]` by the scrubber
(Luhn-valid by chance), so the stored message no longer contained the label. In every such "lost" case the proxy had
received the error; the counts matched exactly (8 of 60 and 7 of 60 masked = 8 and 7 "lost"). Labels are letters
only since.

The fix the coordinator asked for (send an error at capture) closes the one real gap: with it the error leaves before
the page can go away, in every mode, and the queued copy and the `pagehide` copy carry the same `event_id`, which the
server keeps once. The matrix cells (`unload`, `close`, `close_quit`, `beacon`, `revisit`) check this per repetition.
