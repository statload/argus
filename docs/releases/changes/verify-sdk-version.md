---
packages: [build-tools]
type: fix
wire: true
commits: []
---
The test events `argus-build verify` sends report the package version as `sdk.version` (they reported `1`). Wire: the same field with a real value; any server accepts it.
