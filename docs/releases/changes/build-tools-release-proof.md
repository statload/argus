---
packages: [build-tools]
type: feature
wire: false
commits: []
---
`argus-build verify --release <r>` proves that monitoring of exactly this release works, after a deploy (CI) or a
mobile build (EAS hook), and exits 1 naming what is missing and what to do (docs/setup.md "Prove monitoring on every
release", docs/adr/0038). Web / Node: it registers a canary on the server, makes the
deployed app's real build throw an error carrying the canary token through the check route (`/api/argus-verify`) and,
with `--browser`, the check page in headless Chrome (kept open until the server confirms arrival; opened again with
`--no-sandbox` where Chrome's sandbox cannot start), then waits for the server to confirm that the error arrived,
landed in the canary issue, carries the release and resolves to the marker line of the route / page source (an
error the server filed as an ordinary issue because the app reports another release is named as such).
`--platform ios|android` (no device): the release and the DSN compiled into the build recorded in
`.argus/builds/<platform>.json` (or `--set-id`, `--sourcemap`, `--bundle`), and one known frame of the build's own
source map resolved by the server through the symbols uploaded for that build; native dSYM / ELF / R8 symbols are
reported as not covered by this check. Finally the server's monitoring state of the release
(`GET …/releases/{r}/monitoring`); `--strict` also fails on parts nobody could prove yet; `--json` prints the
`argus.release_proof` report. In this mode the tool stores no test event of its own (the ingest key is checked with
the probe request the server never stores).

Key and hosts: the build pipeline's calls (canary, its read-back, the release's monitoring state, resolve-check) take
the upload key the build already holds (`ARGUS_UPLOAD_KEY`; else the read key `ARGUS_API_KEY`), so CI needs one
secret, and go to the DSN host. In the split deployment (private dashboard behind Cloudflare Access) that is the
public ingest hostname, which serves them when the server sets `ARGUS_INGEST_PIPELINE=on`; `ARGUS_URL` (the private
hostname) is then only asked whether its read API answers, and the hints that need it (the ordinary issue an error of
another release became, the browser trace check) are skipped behind Access. Without the read API the project is
named with `--project` / `ARGUS_PROJECT`. When `ARGUS_URL` is unset or names the DSN host, every call goes there, as
before; a server that does not yet take the upload key on these routes is asked again with the read key. A DSN host
that does not serve the routes is named with the server switch to turn on.

`verify` without `--release` is unchanged, except that the release of its own test event now comes from
`ARGUS_RELEASE` only (before, `--release` set it too). The check route `setup --with-verify-route` generates keeps up
to 64 characters of the nonce (was 40), so a canary token passes unchanged; an older route is named with the one-line
fix.

Upgrade: `--release` on `verify` now proves the release; to label the test event of a plain `verify`, set
`ARGUS_RELEASE` instead.
