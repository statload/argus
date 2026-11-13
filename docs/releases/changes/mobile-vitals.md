---
packages: [react-native, expo]
type: feature
wire: true
commits: [a151ea9, d279fd4]
---
Mobile vitals, the React Native counterpart of Web Vitals: one `navigation` / `app_start` event per app start (cold or warm, with starts the user did not watch marked `excluded` instead of reported as a number) and one `navigation` / `screen_vitals` event per screen view (transition time, JS-thread stalls, and with `@getargus/expo` main-thread hangs). New `init` option `mobileVitals` (`boolean | { sampleRate }`, default on, sampled by the same session hash as `sampleRate`). Transitions are timed from React Navigation's dispatch when a container ref is passed (`trackRoute(pathname, { navigationRef })` for expo-router); `markNavigationStart()` and `markFirstScreenReady()` cover routers without dispatch events and apps that do not track routes. `@getargus/expo` adds the native half: `getAppStartTiming()`, `startHangMonitor()`, `stopHangMonitor()` and `takePerformanceSample()` (kernel process start time, pre-warm / background-launch detection, first native frame, warm starts, iOS run-loop observer / Android main-looper lag sampler). Without the native module only the JS-side metrics are reported (`source: "js"`).

Wire: two new event names under the existing `navigation` kind, everything in `attributes` (wire-v1 §3 "`app_start` and `screen_vitals`"). A server older than this repository's `main` accepts and stores them as ordinary navigation events; only the mobile-vitals read side (`/stats/mobile-vitals`) needs the current server.

Upgrade: vitals are on by default after the upgrade; pass `mobileVitals: false` to keep the previous event volume. The native functions need a new native build of the app (not an OTA update); with an older binary they are absent and the JS-only path is used. The iOS privacy manifest of `@getargus/expo` (`PrivacyInfo.xcprivacy`) now declares performance data (not linked, not tracking, app functionality) and the `SystemBootTime` API with reason `35F9.1`; review your App Store privacy answers accordingly.
