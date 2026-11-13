---
packages: [core, browser, node, react-native, build-tools]
type: feature
wire: false
commits: []
---
Integration diagnosis (G5, ADR 0022). `getDiagnostics()` (core, browser, node, react-native) returns the SDK's own
diagnosis of its runtime — effective configuration with the DSN masked, the last delivery failure as a code
(`http_401`, `dns:ENOTFOUND`, `tls:…`, `fetch_failed`, `csp`), queue depth and drops by reason, sampling, `init`
calls and copies of the package, release / build identity, recorder, native module and persistent queue on React
Native — with every problem's fix (docs/protocol/diagnosis-v1.md). It makes no request and is not part of the
`init` + capture bundle. `init({ debug: true })` logs the disabled reason and each new delivery failure as one line;
the Sentry-compatible `init` passes `debug` through instead of ignoring it. `ArgusClient.disabledReason` says why a
client is disabled. The browser SDK notes a Content-Security-Policy violation for the ingest origin
(`capabilities.csp_blocked`). The `sdk.health` report gains `last_failure_detail`, `last_failure_at`, `sdk`, and the
capabilities `init_count` / `sdk_copies` (only when above 1), and is also sent with the first error of a session (at
most once a minute), so a short error session is no longer `unknown` to the server. `argus-build doctor` joins the
app's code, the network path (DSN, key, CORS, CSP), the SDK inside the running app (headless Chrome, or a
`getDiagnostics()` file) and the server's `GET …/diagnose` into one report (`--json`: `argus.doctor` v1).

Upgrade: nothing is required. An app that sets `healthIntervalMs: 0` sends no health report with errors either. Apps
that passed `debug: true` to the Sentry-compatible `init` now get Argus's debug lines.
