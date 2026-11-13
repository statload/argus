---
packages: [react-native]
type: fix
wire: false
commits: []
---
With the Rust mobile core (`rustCore: true`), an app that sets its own `scrub` options (extra sensitive keys,
attribute allowlists) no longer lets native code queue its crash reports before JavaScript starts: the core scrubs
those with its default rules only, so the app's options were not applied to native crash reports. Such an app now
keeps them on the JavaScript path (`crashReportsBeforeJs: false`), like an app with a `beforeSend` hook. An empty
`scrub: {}` changes nothing.
