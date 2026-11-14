---
packages: [expo]
type: fix
wire: false
commits: []
---
A crash report whose run left no context sidecar is no longer marked `crash_context.uncertain` (`context_missing`)
when that run provably had no context to lose: the report names its own run and saw no context revision at all,
i.e. it died before native start wrote revision 1 and before JavaScript could set anything (a crash during
application start). Its build identity comes from the report itself. A report that saw a revision, or an Android exit
record (no revision), stays uncertain as before. Found by the G6 crash matrix (`prejs`, iOS simulator with the Rust
core: the start-up crash won the race against the first sidecar write).
