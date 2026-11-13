---
packages: [build-tools]
type: feature
wire: false
commits: [b9ea407]
---
New `argus-build commits --release <r>` uploads, for one release, the commit it was built from and the commits since the previous build — id, parents, author display name, time, subject, changed paths and line ranges — plus the CODEOWNERS rules of that commit, for suspect commits and code owners. File contents are never sent. Options: `--since <sha>` (default: asked from the server; first build: the last 20 commits), `--identity none|name|name+email` (default `name`, or `$ARGUS_COMMIT_IDENTITY`), `--include-body`, `--path-prefix <dir>`, `--platform`, `--environment`, `--max-commits` / `--max-files` / `--max-hunks` / `--lookback` (defaults 200 / 300 / 100 / 20), `--dir`, `--dry-run`. It uses Node and the local `git` binary with argument arrays, no shell. A shallow clone, an unknown base or a cut list is reported as an incomplete range instead of failing. `withArgus` (`@getargus/build-tools/next`) now uploads the commits after the source maps, with new options `uploadCommits`, `release` (default `ARGUS_RELEASE`; also written to the artifact sets), `commitIdentity` and `commitPathPrefix`; `onUploadError` applies to it. Outside a git checkout, without a release name, or against a server without the commits endpoint nothing is sent and one log line says why.

Upgrade: for a Next.js build that uploads source maps and has a release name, `withArgus` now also sends commit metadata, including author display names, by default. Set `uploadCommits: false` to turn it off, or `commitIdentity: 'none'` to send no author identity. With `onUploadError: 'fail'`, a failed commit upload fails the build.
