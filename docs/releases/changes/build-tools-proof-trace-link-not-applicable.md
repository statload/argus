---
packages: [build-tools]
type: fix
wire: false
commits: []
---
`argus-build verify --release … --platform ios|android`: the server's `trace_link` part of an app is shown when it
is `not_applicable` ("this app does not propagate traces: nothing to join"), and `unknown` for an app's trace link
no longer fails `--strict` (an app joins the backend's trace only through its `tracePropagationTargets`, and an
older SDK does not say whether that list is empty). A link the server reports `missing` still fails, as before;
web and Node are unchanged.
