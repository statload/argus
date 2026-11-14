| configuration | scenario | result | classification | frame / detail |
|---|---|---|---|---|
| sqlite-hook | js_fatal | passed | error | App.tsx:92 setTimeout$argument_0 |
| sqlite-hook | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-hook | prejs | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| sqlite-hook | native_pii | passed | crash |  |
| sqlite-hook | sigkill | passed | - | killed from outside: not a crash |
| sqlite-hook | anr | passed | anr (ANR) |  |
| sqlite-hook | signal | passed | crash (CRASH_NATIVE) |  |
| sqlite-withheld | consent_withheld | passed | - | consent withheld: dropped (JS) and deleted on the device (native) |
| sqlite-withheld | consent_prejs | passed | - | the run that crashed had consent withheld (recorded synchronously at native start) |

passed: 9
