---
packages: [core]
type: fix
wire: false
commits: []
---
The delivery engine lets pending queue writes land before it removes acknowledged events. An event spooled again
with the same id while its first copy was in flight (a native crash report drained a second time by the next launch,
during an upload) used to survive the ACK and be sent once more; the server answered `duplicate`, so nothing was
counted twice, but the device kept uploading after it had its answer. Found by the G6 crash matrix (`ack_loss`, iOS
simulator, Rust core: one extra upload after the ACK).
