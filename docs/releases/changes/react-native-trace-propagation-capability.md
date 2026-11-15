---
packages: [react-native]
type: feature
wire: true
commits: []
---
Health capability `trace_propagation`: `targets` when requests carry `traceparent` to the hosts in
`tracePropagationTargets`, `off` when that list is empty (the default), network capture is disabled or no request
API could be instrumented. An app has no origin of its own, so with `off` there is no backend trace to join, and the
server's release monitoring then reports its `trace_link` part as `not_applicable` instead of judging a link that
cannot exist (an app that sets `tracePropagationTargets: []` on purpose showed "browser / app requests join the
backend trace" as failed in `argus-build verify --release`; first real Android store build, 2026-11-15). Without the
capability (older SDKs) the server keeps the part `unknown` until a request shows propagation.
