---
packages: [build-tools]
type: feature
wire: false
commits: []
---
`argus-build upload ios | android | files` uploads native symbols (dSYM, ELF `.so`, R8 `mapping.txt`) from Node over
HTTP: no `argus` binary is needed on the build machine. dSYM UUIDs are read from the Mach-O files and declared, ELF
build ids are left to the server, the ids the server verified are printed, files above 32 MB are streamed. A manifest
conflict (`409`) now says that an artifact set id belongs to one build. The Metro `withArgus` warning for an iOS /
Android bundle without an id now says that an embedded Release bundle reports the native build's id.

Upgrade: the default transport for native plans changes from the `argus` CLI to HTTP. To keep the CLI, set `ARGUS_BIN`
(or pass `--argus-bin` / `--transport cli`).
