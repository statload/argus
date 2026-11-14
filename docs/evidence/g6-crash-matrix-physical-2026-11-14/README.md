# G6 crash matrix on a physical Android phone, 2026-11-14

`scripts/crash-matrix-device.sh android <serial>` (both builds: Rust core off, then on) on a **General Mobile G510,
Android 12 / API 31, arm64-v8a** (build `S.G510.231205.A-s`, MediaTek, locale en-US), connected over USB, not rooted.
`examples/rn-expo` Release builds (Expo SDK 57, RN 0.86.3, Hermes, R8), symbols uploaded by the build itself; local Argus
(`argus all`, Postgres 18) reached through `adb reverse`. Matrix definition: `scripts/crash-matrix/matrix.json`
(ADR 0023). No keys or DSNs are in these files; event ids and the test users (`user-1` …) are synthetic.

| File | Build | Code | Result |
|---|---|---|---|
| `g510-core-off-run1.*` | core off | main `1354eba` | 42 passed, 1 failed (`sqlite-hook/corrupt_reports`), 1 not_run (`sigkill`: needs root) |
| `g510-core-on-run1.*` | core on | same | 35 passed, 1 failed (`core-nohook/corrupt_reports`), 1 not_applicable |
| `g510-core-on-corrupt-reports-rerun-before-dialog-fix.json` | core on | same | the cell alone: failed again (deterministic on this phone) |
| `g510-core-on-corrupt-reports-rerun-dialog-answered.json` | core on | harness answers the crash dialog | passed (`CRASH` from the OS exit record, stack unavailable) |
| `g510-core-on-native-double-crash-repro{1,2}.json` | core on | same | `native` failed twice: ONE crash became TWO crash issues (product defect, below) |
| `g510-core-off-fix-verification.*` | core off | `match_uncertain` fix, rebuilt app, waits ×2 | `native`, `corrupt_reports`, `native_lib` passed; the dialog answered 17.5 s after the crash → one crash + one observation (`match_uncertain: outside_strict_time_window`) |

## What the phone showed that the emulator did not

1. **Play Protect holds every `adb install`** of a locally built APK ("Send app for a security check?"). Harness:
   `scripts/android-play-protect.py` answers "Don't send" for this app only (used by `run.py` and
   `scripts/android-build-example.sh`); nothing else on the phone is touched.
2. **The "app has stopped" dialog keeps a crashed process alive** until it is answered (the emulator kills at once).
   A force-stop while the dialog is up makes Android record the exit as `USER_REQUESTED`, not `CRASH`. With an intact
   uncaught-exception record that does not matter (every crash cell passed); for `corrupt_reports` — where the OS exit
   record is the only evidence left — it means there is no crash to report. Harness: `run.py` answers the dialog
   ("Close app", this app's dialog only) before it stops the app, as a user would. With that the cell passes.
3. **Product defect found by (2): one crash, two issues.** When the dialog is answered more than 10 s after the crash,
   the OS writes the exit record after the module's strict matching window; the module decided "plausibly the same
   crash → observation", but that decision never left the device and the server counted the exit record as a second
   crash (`native`, reproduced twice). Fixed: the module sends `match_uncertain` in the exit-record payload (wire-v1 §5),
   the server keeps such a record an observation (`crates/symbolication` test `exit_info_classification`). Verified on
   the phone with the rebuilt app (see STATUS "G6 fiziksel").
4. **ANR**: the phone's real ANR dialog appeared and was answered ("Close app"): `anr` with the OS thread dump, as on
   the emulator. Vendor ApplicationExitInfo reasons were the standard ones (`APP CRASH(EXCEPTION)`, `APP CRASH(NATIVE)`,
   `ANR`, `USER REQUESTED`, `EXIT_SELF`), tombstones were available (API 31).
5. Battery optimisation did not kill the app during the runs (screen kept on with `svc power stayon true`).

Cells per build: see the `.md` tables. `sigkill` is `not_run` (no root shell on a retail phone). Everything else that
the matrix marks supported on Android ran on the phone.
