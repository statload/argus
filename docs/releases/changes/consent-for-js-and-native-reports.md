---
packages: [core, react-native, expo]
type: feature
wire: false
commits: []
---
Telemetry consent. `init({ consent: 'granted' | 'withheld' })` (default `granted`: unchanged behaviour without a
consent flow) and `setConsent(state)` in `@getargus/core` and `@getargus/react-native`. While consent is withheld
every event is dropped before the queue (health `dropped.consent`, capability `consent`), what is already queued is
removed, and nothing captured meanwhile is sent later. `@getargus/expo` persists the decision natively and records it
per run (`setConsent(granted)` of the module, `consent` in `getCaptureHealth()`): a native crash report is deleted on
the device, unsent, when consent is withheld now or was withheld when its run ended — by the drain and by the Rust
core's before-JavaScript path alike (docs/adr/0023-mobile-crash-matrix-consent-exits-native-delivery.md). A run
without a recorded consent is treated as before. Native capture stays installed while consent is withheld; its
reports never leave the device. The `sdk.health` self-report is not emitted while consent is withheld, and
`getDiagnostics()` names the state (`consent_withheld`, severity info).

Upgrade: apps with a consent flow pass the stored decision to `init({ consent })` (read it synchronously: that is what
applies to the first events of a launch and to the drain of the previous run's crash reports) and call
`setConsent('granted' | 'withheld')` when the user changes it. Run `expo prebuild` / rebuild the native app so the
module has `setConsent`; with an older native module consent is applied to JavaScript events only.
