---
packages: [react-native]
type: fix
wire: true
commits: []
---
expo-updates installed but not configured (no updates URL: an app that ships store builds only) is no longer taken
for an OTA launch. Its DisabledUpdatesController reports `isEnabled: false` and `isEmbeddedLaunch: false` although the
bundle embedded in the binary runs, and 0.8.0 then sent no artifact set id (`artifact_set_source: "missing_ota"`), so
the symbols uploaded for the build were never used ("this release's errors do not say which build they come from";
found in the first real Android store build, 2026-11-15). An OTA launch now needs updates enabled, a non-embedded
launch and the id of the update that runs; otherwise the native build's id is used and `app.is_embedded` is `true`
for a disabled expo-updates (it was `false`). A true OTA launch is unchanged: the native id is never used for the
update's JS. Health names the case in the new capability `updates_launch` (`absent`, `disabled`, `embedded`, `ota`);
`updates.isEnabled` is read from the expo-updates constants already passed as `updates`.
