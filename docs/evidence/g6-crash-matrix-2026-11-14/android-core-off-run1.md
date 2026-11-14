| configuration | scenario | result | classification | frame / detail |
|---|---|---|---|---|
| sqlite-hook | handled | passed | error | App.tsx:93 runScenario |
| sqlite-hook | rejection | passed | error | App.tsx:86 runScenario |
| sqlite-hook | render | passed | error | App.tsx:32 Bomb |
| sqlite-hook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| sqlite-hook | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-hook | prejs | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-hook | op_logout | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-hook | logout_crash | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-hook | native_pii | passed | crash |  |
| sqlite-hook | offline_relaunch | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-hook | ack_loss | passed | crash |  |
| sqlite-hook | kill_during_send | passed | crash |  |
| sqlite-hook | flaky | passed | crash |  |
| sqlite-hook | corrupt_queue | passed | error |  |
| sqlite-hook | corrupt_reports | passed | crash (CRASH) |  |
| sqlite-hook | full_disk | failed | error | the queue never said it degraded: [{'dropped': '{}', 'storage': 'sqlite', 'core_moved': '0', 'queue_depth': 0, 'durable_spool': 'true'}, {'dropped': '{}', 'storage': 'sqlite', 'core_moved': '0', 'queue_depth': 0, 'durable_spool': 'true'}] |
| sqlite-hook | consent_withdraw_crash | passed | - | the run ended while consent was withheld |
| sqlite-hook | exit_clean | passed | - | a normal process exit is not a crash |
| sqlite-hook | force_stop | passed | - | a user or tool ending the process is not a crash |
| sqlite-hook | sigkill | passed | - | killed from outside: not a crash |
| sqlite-hook | upgrade_kill | passed | - | an upgrade kill is not a crash |
| sqlite-hook | oom | passed | crash |  |
| sqlite-hook | anr | passed | anr (ANR) |  |
| sqlite-hook | signal | passed | crash (CRASH_NATIVE) |  |
| sqlite-hook | native_lib | passed | crash (CRASH_NATIVE) | crashlab.cpp:9 crashlab::read_through |
| mmkv-hook | handled | passed | error | App.tsx:93 runScenario |
| mmkv-hook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| mmkv-hook | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| mmkv-hook | prejs | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| mmkv-hook | op_logout | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| mmkv-hook | offline_relaunch | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| mmkv-hook | ack_loss | passed | crash |  |
| mmkv-hook | kill_during_send | passed | crash |  |
| mmkv-hook | corrupt_queue | passed | error |  |
| mmkv-hook | full_disk | passed | error |  |
| sqlite-nohook | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-nohook | prejs | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-nohook | native_pii | passed | crash |  |
| sqlite-nohook | js_fatal | passed | error | App.tsx:82 setTimeout$argument_0 |
| sqlite-hookdrop | handled | passed | error | App.tsx:93 runScenario |
| sqlite-hookdrop | native_dropped_by_hook | passed | - | the app's beforeSend dropped it: terminal, deleted on the device |
| sqlite-withheld | consent_withheld | passed | - | consent withheld: dropped (JS) and deleted on the device (native) |
| sqlite-withheld | consent_regranted | passed | - | the run ended while consent was withheld |
| sqlite-withheld | consent_prejs | passed | - | the run that crashed had consent withheld (recorded synchronously at native start) |

failed: 1, passed: 43
