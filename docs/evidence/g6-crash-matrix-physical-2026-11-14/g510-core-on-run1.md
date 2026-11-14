| configuration | scenario | result | classification | frame / detail |
|---|---|---|---|---|
| core-nohook | handled | passed | error | App.tsx:103 runScenario |
| core-nohook | rejection | passed | error | App.tsx:96 runScenario |
| core-nohook | render | passed | error | App.tsx:33 Bomb |
| core-nohook | js_fatal | passed | error | App.tsx:92 setTimeout$argument_0 |
| core-nohook | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-nohook | prejs | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-nohook | op_logout | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-nohook | logout_crash | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-nohook | native_pii | passed | crash |  |
| core-nohook | offline_relaunch | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-nohook | ack_loss | passed | crash |  |
| core-nohook | kill_during_send | passed | crash |  |
| core-nohook | flaky | passed | crash |  |
| core-nohook | corrupt_queue | passed | error |  |
| core-nohook | corrupt_reports | failed |  | expected 1 occurrence(s) of crash, found 0; observed ['error:-:-'] |
| core-nohook | consent_withdraw_crash | passed | - | the run ended while consent was withheld |
| core-nohook | exit_clean | passed | - | a normal process exit is not a crash |
| core-nohook | force_stop | passed | - | a user or tool ending the process is not a crash |
| core-nohook | signal | passed | crash (CRASH_NATIVE) |  |
| core-nohook | native_lib | passed | crash (CRASH_NATIVE) | crashlab.cpp:9 crashlab::read_through |
| core-native | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-native | prejs | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-native | op_logout | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-native | logout_crash | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-native | native_pii | passed | crash |  |
| core-native | offline_relaunch | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-native | ack_loss | passed | crash |  |
| core-native | kill_during_send | passed | crash |  |
| core-native | js_fatal | passed | error | App.tsx:92 setTimeout$argument_0 |
| core-native | corrupt_reports | not_applicable | - | not_applicable: native code moves the report into the queue at its own start, before the corruption hook of the next launch can run (it would then corrupt nothing) |
| core-hook | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-hook | prejs | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-hook | native_pii | passed | crash |  |
| core-hook | js_fatal | passed | error | App.tsx:92 setTimeout$argument_0 |
| core-withheld | consent_withheld | passed | - | consent withheld: dropped (JS) and deleted on the device (native) |
| core-withheld | consent_regranted | passed | - | the run ended while consent was withheld |
| core-withheld | consent_prejs | passed | - | the run that crashed had consent withheld (recorded synchronously at native start) |

failed: 1, not_applicable: 1, passed: 35
