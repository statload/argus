---
packages: [build-tools]
type: fix
wire: false
commits: []
---
The support matrix `argus-build discover` reports lists Android 12 / API 31 on a physical General Mobile G510 as
"Supported" (was "Supported (one run)"): the G6 crash matrix ran on that phone with both builds (Rust core off / on) and
the full-stack matrix three times (VERIFICATION G6-PHYS, FULLSTACK-DEV).
