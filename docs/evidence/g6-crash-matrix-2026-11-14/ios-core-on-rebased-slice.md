| configuration | scenario | result | classification | frame / detail |
|---|---|---|---|---|
| core-native | native | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-native | prejs | passed | crash | CrashLabModule.swift:15 specialized static CrashLab.crashNow |
| core-native | native_pii | passed | crash |  |
| core-native | js_fatal | passed | error | App.tsx:92 setTimeout$argument_0 |
| core-withheld | consent_withheld | passed | - | consent withheld: dropped (JS) and deleted on the device (native) |
| core-withheld | consent_prejs | passed | - | the run that crashed had consent withheld (recorded synchronously at native start) |

passed: 6
