---
packages: [expo]
type: fix
wire: true
commits: []
---
An Android exit record (`ApplicationExitInfo`, reason `CRASH`) that plausibly is the crash the uncaught-exception handler
already captured, but cannot be proven to be (it came more than 10 s after the handler ran), now says so in its payload
(`match_uncertain`, wire-v1 §5) and the server keeps it an observation. Before, the module's "observation" decision
stayed on the device and the server counted the exit record as a second crash. Seen on a physical phone: the
"app has stopped" dialog keeps the crashed process alive until it is answered, so the OS writes the exit record when the
user taps "Close app" — one crash became two issues.
