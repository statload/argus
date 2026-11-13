# ADR 0017 — Server releases, upgrades and recovery: one pinned bundle, forward-only schema, the backup as the way back

Status: accepted · 2026-11-13 · Scope: P4 G4 · Builds on ADR 0001 (one image, Postgres only)
Code: `deploy/install.sh`, `deploy/backup.sh`, `deploy/restore-drill.sh`, `deploy/compose.yaml`, `deploy/Caddyfile`,
`deploy/release/` (bundle, layer digest), `.github/workflows/image.yml` (bundle job), `crates/storage-postgres/src/migrate.rs`
(`SchemaStatus`), `crates/cli/src/selftest.rs`, `argus migrate --plan`
Operations: `docs/operations.md` · Proof: `deploy/test/install_test.sh`, `crates/e2e/tests/migrate.rs`,
`deploy/test/install-scenario.sh` via `.github/workflows/install-test.yml` and `deploy/test/aws-install-test.sh`;
results in `docs/STATUS.md` (section "G4")

## The question

The installer had never run on an empty machine. Read closely it could not have worked for anyone outside the team:
it downloaded `compose.yaml` from `raw.githubusercontent.com/…/main` (404 while the repository is private) and pulled
`ghcr.io/saati-ne-kadar/argus:latest` (403 anonymously: the package is private too). And had both been public, it
would have combined the compose file of whatever `main` was that minute with whatever image `latest` pointed to.
There was no upgrade path beyond "pull and restart", no statement of what a migration does to going back, and the
backup scripts had never been run.

## Decision

### 1. A release is a bundle; one version is pinned everywhere

`deploy/release/make-bundle.sh` (run by the `image` workflow) builds `argus-<version>-linux-<arch>.tar.gz`: installer,
compose file, Caddyfile, backup scripts, `release.env` and the image archive. `release.env` pins the image three
ways: the registry digest of the multi-architecture index, the **layer digest** per architecture (sha256 of the
image's `RootFS.Layers` list — unlike the image id it is the same in the classic and the containerd image store and
survives `docker save` / `load` and registry round trips), and the git revision label. `compose.yaml` carries the
version in its first line and the installer refuses a compose file of another release; `SHA256SUMS` covers the
bundle. Compose never pulls the Argus image (`pull_policy: never`): only the installer obtains it — from the bundle,
or by digest from the registry — and checks it before use. Postgres, Caddy and the aws CLI image are pinned to exact
tags in the release's files. The `latest` tag is gone from the image workflow; non-release builds are `sha-<commit>`.

Why the image goes inside the bundle: while the registry is private it is the only way a customer can install at all,
and it makes air-gapped installs the same procedure. The bundle without the image exists for when the registry is
public.

### 2. The schema is forward-only; going back is the backup

Migrations stay forward-only (no down migrations: they would be written once, never run, and wrong when needed).
What changes is how a binary decides whether it may run on a database: **the applied migrations are compared as a
set**, not by the highest number (`SchemaStatus`: pending, unknown, modified). The old check let a binary that embeds
0014 start on a database that had 0015–0017 but not 0014 — the state staging was in. A database with a migration the
binary does not embed ("applied by a newer binary") is refused by server, worker, `doctor`, `/ready` and by
`migrate` itself. So after an upgrade that ran a migration, the previous binary does not run on that database: the way
back is restoring the backup taken right before the migration. Binaries released before this change only compare the
highest number; they would start on a newer schema, which is one more reason the rollback restores rather than trusts.

### 3. Upgrade = report, backup with the service stopped, switch, verify

The upgrade runs the **new** binary's `migrate --plan` against the live database first (read-only) and prints the
compatibility report and what going back will mean (no schema change: switch back; schema change: restore). Then it
stops server and worker, takes the backup, switches and migrates. Stopping costs a short ingest pause (SDKs queue and
retry; on the test machines, with a near-empty database, the whole upgrade from report to verified took 13 s —
not measured on a full one) and buys a backup that is exactly the
pre-upgrade state, so a rollback loses only what the new version received while it ran. A rollback re-applies the
deletion requests made since the backup (exported from the live database before it is replaced): no rollback or
restore may bring back a person whose data was deleted.

### 4. Verification goes through the public URL, in a project of its own

`argus selftest` checks what a user needs, through the same URL applications use: TLS against the system trust store,
dashboard login, artifact upload, an event processed by the worker and resolved through that artifact, subject
deletion. It works in an `argus-selftest` project so nothing lands in the application's issues. Each run leaves one
completed deletion request and a tombstone there — the records a restore must preserve, which the restore checks use.

### 5. Backups carry the configuration by default

`config.tar` (`.env`, `bootstrap.json`) is in every backup unless `BACKUP_INCLUDE_CONFIG=0`. Without it a restore on a
new machine has data whose dashboard password and project keys nobody may still have. The backup already holds every
event, so it is secret anyway (mode 600, private encrypted bucket); the restore keeps the new machine's database
passwords and domain and takes only the login and keys.

## Not decided here / known limits

- Online (zero-downtime) upgrades and expand/contract migrations: not with one host and forward-only migrations.
- Deletions made after the last backup are not in it; a restore after losing the machine cannot know them (the
  operator re-issues them; a deletion journal outside the database would close this).
- The bundle's GitHub release and the online bundle are produced only for `v*` tags; none has been cut yet.
