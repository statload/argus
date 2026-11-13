---
packages: [core, browser, node, react-native]
type: feature
wire: true
commits: [206e899]
---
The start and result events of an operation (`<name>.started`, and `<name>.completed` / `.failed` / `.cancelled`) now carry `attributes.operation_event` (`"start"` / `"result"`); events recorded with `op.track(name)` (steps) carry none. This lets the server tell a step named like a result (`op.track('payment.completed')`) from the operation's real result. The SDK sets the attribute last, so an application attribute of the same name cannot change it.

Wire: one string attribute on operation events (wire-v1 §3 "Operations", "Flows"). A server older than this repository's `main` stores it as an ordinary attribute; the current server uses it and falls back to the naming rule for events without it.

Upgrade: an application attribute named `operation_event` on `startOperation` / its result is overwritten by the SDK. Result events now always have an `attributes` object, even when the app passed no attributes.
