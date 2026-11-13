---
packages: [core, node]
type: fix
wire: true
commits: [c5f2852]
---
The SDK scrubber no longer treats protocol identifiers at a closed list of positions as free text: `attributes.monitor` and `attributes.check_in_id` of `health` / `argus.monitor.checkin` events are left as they are while they match their grammar (`[a-z0-9][a-z0-9._-]{0,99}` and `[A-Za-z0-9_-]{1,64}`). Before, a check-in whose run id was a millisecond timestamp was rewritten to `[card]` about one time in ten, failed the check-in grammar and was rejected, so the run read as missed. The exemption is positional (event kind + name + top-level key); a key of the same name anywhere else is still scrubbed, and a key the app declared sensitive (`extraSensitiveKeys`) is still redacted.

Wire: the same fields, now sent unscrubbed at those positions (wire-v1 §10). The server scrubs again before writing; the same exemption is in the server on this repository's `main`, so a server older than that can still rewrite such an id and reject the check-in.
