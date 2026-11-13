---
packages: [core]
type: fix
wire: false
commits: [6dcdc17]
---
When an event is fitted to the size limits, strings cut by characters (exception messages, `component_stack`, long attribute values) could end between the two halves of a UTF-16 surrogate pair, for example in the middle of an emoji. The lone half is not valid UTF-8 on the wire and the server refused the whole request, losing every event in that batch. Cuts now never split a surrogate pair. Found by the conformance corpus shared with the Rust mobile core.
