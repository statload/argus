---
packages: [build-tools]
type: fix
wire: false
commits: []
---
`argus-build doctor` and `argus-build verify` work with a server that has two hostnames (a public ingest
hostname in the DSN, a private dashboard / API hostname behind Cloudflare Access, docs/operations.md "Production
with a private dashboard"). `verify` checks `/health` on the DSN host (where events go) and the read API on
`--url` / `ARGUS_URL` separately, instead of asking the API host for both; a private API host that answers with
the Access login is reported as such ("behind Cloudflare Access") instead of passing the health check on Access's
login page or reading as a wrong key. `doctor` without `--url` says the DSN host is the ingest hostname when it
has no read API (404), and with an API host behind Access names that instead of "the key sees 0 projects".
