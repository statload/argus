| configuration | scenario | result | classification | frame / detail |
|---|---|---|---|---|
| core-nohook | handled | passed | error | App.tsx:105 runScenario |
| core-nohook | js_fatal | passed | error | App.tsx:94 setTimeout$argument_0 |
| core-nohook | native | passed | crash | CrashLabModule.kt:25 crashOnMainThread$lambda$0 |
| core-nohook | offline_relaunch | failed | crash | expected 1 occurrence(s) of crash, found 3; observed ['crash:crash:-', 'crash:observation:CRASH'] |
| core-nohook | exit_clean | failed | - | unexpected crash events ['java.lang.RuntimeException: Argus crash lab: Java crash java']; became a crash issue: ['java.lang.RuntimeException: Argus crash lab: Java crash java'] |
| core-nohook | force_stop | passed | - | a user or tool ending the process is not a crash |
| core-nohook | oom | passed | crash |  |

failed: 2, passed: 5
