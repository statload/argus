---
packages: [build-tools]
type: fix
wire: false
commits: []
---
`argus-build doctor --browser` on Linux runners and containers: when headless Chrome could not start, the report
said only "Chrome did not start (no DevTools endpoint)" after a fixed 10 s. Doctor now waits up to 20 s or until Chrome
exits, names what Chrome said (its last telling stderr line), and when the reason is Chrome's sandbox (Ubuntu 23.10+
restricts unprivileged user namespaces) it tries once more with `--no-sandbox` and says so in the report
(`app:browser`). Seen in the first CI run of the G8 matrix (ubuntu-24.04), where every `static_page` cell lost its
`app:no_dsn` check this way; Chrome's own reason was not recorded then, the sandbox is the likely one.

Upgrade: nothing is required.
