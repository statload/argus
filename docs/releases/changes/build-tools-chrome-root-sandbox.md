---
packages: [build-tools]
type: fix
wire: false
commits: []
---
`argus-build doctor` and `argus-build verify --release`: a headless Chrome that refuses to start because the
process is root (`Running as root without --no-sandbox is not supported`, the default user of most CI containers)
is opened again with `--no-sandbox`, like every other sandbox failure, and the reason is reported. Until now this
message was not recognised, so the check ended with "Chrome did not start" in a root container. Found by the first
real pipeline run of the release proof; running the step as a non-root user avoids it on 0.8.0.
