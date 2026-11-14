# G6 crash matrix, 2026-11-14

Results of `scripts/crash-matrix/run.py` (definition: `scripts/crash-matrix/matrix.json`, ADR 0023). Each `.json` holds
every cell (result, classification, `exit_reason`, identity fields, symbolicated frame, the uploads the test proxy saw,
SDK health reported by the app) plus the proxy log; each `.md` is the table the run printed. No keys or DSNs are in
these files; event ids, run ids and the test users (`user-1` …) are synthetic.

Devices: iOS 26.4 simulator (a dedicated device, iPhone 17 Pro); Android 14 / API 34 emulator (a read-only instance
of the AVD, arm64). `examples/rn-expo` Release builds (Expo SDK 57, RN 0.86.3, Hermes, react-native-mmkv 4.3.2), symbols
uploaded by the build itself. Local Argus on Postgres 18. Physical devices: none.

| File | Build | Code | Result |
|---|---|---|---|
| `ios-core-off-run1.*` | iOS, Rust core off | before the fixes below | 36 passed, 3 failed (`op_logout`: SDK defect 1; `kill_during_send` ×2: test proxy held the wrong batch) |
| `ios-core-on-run1.*` | iOS, core on | before | 1 harness stall (`op_logout`, passes alone), 1 failed (`prejs` with a hook: defect 3) |
| `ios-core-on-run2.*` | iOS, core on | defect 1 fixed | 1 failed (`ack_loss`: defect 2) |
| `ios-core-on-run3.*` | iOS, core on | all fixes; adds `core-native` | 32 passed, 2 covered_by, 1 not_applicable, 1 harness (`core-native/prejs`: the arming launch took 45 s and never armed) |
| `ios-core-on-run3-prejs-rerun.json` | same | same | `core-native/prejs` alone: passed |
| `ios-core-on-run3-corrupt-reports.json` | same | same | `core-nohook/corrupt_reports` passed (now applicable on the JS-drain path), `core-native` not_applicable |
| `android-core-off-run1.*` | Android, core off | all fixes | 43 passed, 1 failed (`full_disk`: the SQLite fault reused free pages, nothing degraded — test fault) |
| `android-core-off-run1-fulldisk-rerun.json` | same, fault fixed | | `full_disk` SQLite + MMKV passed (`memory_fallback`, delivery continued) |
| `android-core-on-run1.*` | Android, core on | all fixes | 36 passed, 1 not_applicable |
| `ios-core-off-run2.*` | iOS, core off | all fixes | 39 passed, 3 not_supported, 2 covered_by |

Defects the matrix found (fixed, with tests): (1) a critical operation's start event was lost by a crash right after
`persisted`; (2) an event re-spooled during its upload was sent once more after the ACK; (3) a crash during
application start was marked `uncertain` although its run had no context to lose. Found by reading while building
the matrix: the native wrapper of a fatal JS error stayed a second issue when the JS error arrived later; no consent
for native reports; the app's `scrub` options skipped on the Rust core's before-JS path; unreadable KSCrash reports
never cleaned. Details: `docs/STATUS.md` "G6".
