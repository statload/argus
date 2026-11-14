| configuration | scenario | result | classification | frame / detail |
|---|---|---|---|---|
| sqlite-hook | handled | passed | error | App.tsx:93 runScenario |
| sqlite-hook | rejection | passed | error | App.tsx:86 runScenario |
| sqlite-hook | render | passed | error | App.tsx:32 Bomb |
| sqlite-hook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| sqlite-hook | native | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| sqlite-hook | prejs | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| sqlite-hook | op_logout | failed | crash | the operation's own events are not linked |
| sqlite-hook | logout_crash | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| sqlite-hook | native_pii | passed | crash |  |
| sqlite-hook | offline_relaunch | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| sqlite-hook | ack_loss | passed | crash |  |
| sqlite-hook | kill_during_send | failed | crash | no re-send after the kill |
| sqlite-hook | flaky | passed | crash |  |
| sqlite-hook | corrupt_queue | passed | error |  |
| sqlite-hook | corrupt_reports | passed | - | the report on disk is destroyed: nothing to send (iOS); Android falls back to the OS exit record |
| sqlite-hook | full_disk | passed | error |  |
| sqlite-hook | consent_withdraw_crash | passed | - | the run ended while consent was withheld |
| sqlite-hook | exit_clean | passed | - | a normal process exit is not a crash |
| sqlite-hook | force_stop | passed | - | a user or tool ending the process is not a crash |
| sqlite-hook | sigkill | not_supported | - | not_supported: SIGKILL cannot be observed in process and iOS gives no exit reason to the next launch |
| sqlite-hook | upgrade_kill | passed | - | an upgrade kill is not a crash |
| sqlite-hook | oom | not_supported | - | iOS ends an app over its memory limit with SIGKILL (jetsam); no in-process handler runs and no per-run exit reason exists. Argus records nothing and says so; the simulator does not enforce the limit at all |
| sqlite-hook | anr | not_supported | - | not_supported: a watchdog termination (0x8badf00d) is a SIGKILL without an in-process report; the simulator does not enforce the watchdog. Argus records nothing |
| sqlite-hook | signal | covered_by | - | covered_by: native (EXC_BAD_ACCESS is the signal path on iOS) |
| sqlite-hook | native_lib | covered_by | - | covered_by: native (the app's own code is in the main binary on iOS) |
| mmkv-hook | handled | passed | error | App.tsx:93 runScenario |
| mmkv-hook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| mmkv-hook | native | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| mmkv-hook | prejs | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| mmkv-hook | op_logout | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| mmkv-hook | offline_relaunch | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| mmkv-hook | ack_loss | passed | crash |  |
| mmkv-hook | kill_during_send | failed | crash | no re-send after the kill |
| mmkv-hook | corrupt_queue | passed | error |  |
| mmkv-hook | full_disk | passed | error |  |
| sqlite-nohook | native | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| sqlite-nohook | prejs | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| sqlite-nohook | native_pii | passed | crash |  |
| sqlite-nohook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| sqlite-hookdrop | handled | passed | error | App.tsx:93 runScenario |
| sqlite-hookdrop | native_dropped_by_hook | passed | - | the app's beforeSend dropped it: terminal, deleted on the device |
| sqlite-withheld | consent_withheld | passed | - | consent withheld: dropped (JS) and deleted on the device (native) |
| sqlite-withheld | consent_regranted | passed | - | the run ended while consent was withheld |
| sqlite-withheld | consent_prejs | passed | - | the run that crashed had consent withheld (recorded synchronously at native start) |

covered_by: 2, failed: 3, not_supported: 3, passed: 36
