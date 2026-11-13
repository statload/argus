---
packages: [core, browser, node, react-native]
type: feature
wire: true
commits: [e4c1c3f]
---
`startOperation(name, attrs, { critical: true })` now marks the operation's start and result events with `attributes.critical: true`, so the server can list the critical flows an issue affected. Before, the option existed only in the React Native SDK and only made the native context write durable; the flag never left the device. Core takes the option and React Native passes it through.

Wire: one boolean attribute on the operation's own `domain` events (wire-v1 §3 "Operations"). A server older than this repository's `main` stores it as an ordinary attribute; reading it as "critical" in impact analysis needs the current server. Absence means not critical, as with SDKs that predate the flag.

Upgrade: users of `@getargus/core` 0.4.0 already have this (the published 0.4.0 build contains it); it is new for `browser`, `node` and `react-native` 0.3.0 and for `core` 0.3.0.
