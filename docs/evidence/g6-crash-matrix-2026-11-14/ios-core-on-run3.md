| configuration | scenario | result | classification | frame / detail |
|---|---|---|---|---|
| core-nohook | handled | passed | error | App.tsx:93 runScenario |
| core-nohook | rejection | passed | error | App.tsx:86 runScenario |
| core-nohook | render | passed | error | App.tsx:32 Bomb |
| core-nohook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| core-nohook | native | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-nohook | prejs | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-nohook | op_logout | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-nohook | logout_crash | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-nohook | native_pii | passed | crash |  |
| core-nohook | offline_relaunch | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-nohook | ack_loss | passed | crash |  |
| core-nohook | kill_during_send | passed | crash |  |
| core-nohook | flaky | passed | crash |  |
| core-nohook | corrupt_queue | passed | error |  |
| core-nohook | corrupt_reports | not_applicable | - | not_applicable: with the Rust core and no hook the report is moved into the queue at native start, before the corruption hook of the next launch can run (it would then corrupt nothing) |
| core-nohook | consent_withdraw_crash | passed | - | the run ended while consent was withheld |
| core-nohook | exit_clean | passed | - | a normal process exit is not a crash |
| core-nohook | force_stop | passed | - | a user or tool ending the process is not a crash |
| core-nohook | signal | covered_by | - | covered_by: native (EXC_BAD_ACCESS is the signal path on iOS) |
| core-nohook | native_lib | covered_by | - | covered_by: native (the app's own code is in the main binary on iOS) |
| core-native | native | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-native | prejs | failed |  | expected 1 occurrence(s) of crash, found 0; observed [] |
| core-native | op_logout | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-native | logout_crash | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-native | native_pii | passed | crash |  |
| core-native | offline_relaunch | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-native | ack_loss | passed | crash |  |
| core-native | kill_during_send | passed | crash |  |
| core-native | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| core-hook | native | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-hook | prejs | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-hook | native_pii | passed | crash |  |
| core-hook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| core-withheld | consent_withheld | passed | - | consent withheld: dropped (JS) and deleted on the device (native) |
| core-withheld | consent_regranted | passed | - | the run ended while consent was withheld |
| core-withheld | consent_prejs | passed | - | the run that crashed had consent withheld (recorded synchronously at native start) |

covered_by: 2, failed: 1, not_applicable: 1, passed: 32
