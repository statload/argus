---
packages: [core]
type: fix
wire: false
commits: []
---
`getDiagnostics()` on a phone (`platform` ios / android): the `delivery_fetch_failed` problem no longer talks about
CORS, a Content-Security-Policy or ad blockers, which a React Native app does not have. It names what fails a
delivery request on a device — no network, a DSN host that does not resolve or is unreachable from the device, a
certificate the device does not trust, a cleartext `http://` DSN that iOS ATS / Android blocks — and how to check
it. `offline` says "device" instead of "browser". The browser text is unchanged.
