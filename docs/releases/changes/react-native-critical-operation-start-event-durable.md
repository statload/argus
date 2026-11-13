---
packages: [react-native]
type: fix
wire: false
commits: []
---
`startOperation(name, attrs, { critical: true }).persisted` now also waits until the operation's start event is in the
durable queue, not only until the operation id is in the native pre-crash context. A native crash right after
`await op.persisted` used to keep the operation id on the crash report but lose the operation's own start event (the
queue write had not finished), so the operation showed a crash and nothing about what it was. Found by the G6 crash
matrix (`op_logout` cell, iOS simulator).
