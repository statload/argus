# Operating an Argus server: install, upgrade, backup, restore, recover

One host runs the "Lite" profile: Caddy (TLS) → `server` + `worker` (one image) → Postgres 18. Everything here goes
through one tool, `install.sh`, which ships in every release bundle and installs itself as `/opt/argus/install.sh`.
Decisions and their reasons: `docs/adr/0017-server-releases-upgrades-recovery.md`. What has been proven and where:
`docs/STATUS.md` (section "G4") and `docs/evidence/g4-install-2026-11-13/`.

## What a release is

A release bundle `argus-<version>-linux-<arch>.tar.gz` (built by the `image` workflow, attached to the GitHub
release of tag `v<version>`) contains `install.sh`, `compose.yaml`, `Caddyfile`, `backup.sh`, `restore-drill.sh`,
`release.env`, `SHA256SUMS` and the image itself (`images/argus-<arch>.tar.gz`). `argus-<version>.tar.gz` is the same
without the image; it pulls the image from the registry by digest.

One version, pinned everywhere:

| What | Pinned by |
|---|---|
| installer, `compose.yaml`, scripts | the bundle; `compose.yaml` line 1 `# argus-release: <version>` must equal `release.env` (`install.sh` refuses a mix) and `SHA256SUMS` must match |
| Argus image | `release.env`: registry digest (`ARGUS_IMAGE_DIGEST`), the layer digest per architecture (`ARGUS_IMAGE_LAYERS_<ARCH>`) and the git revision label; checked after every load or pull. Compose never pulls it (`pull_policy: never`) |
| Postgres, Caddy, aws CLI | exact tags in `compose.yaml` / `backup.sh` (`postgres:18.7-bookworm`, `caddy:2.11.8`, `amazon/aws-cli:2.39.7`) |

There is no `latest` tag and nothing is downloaded from a branch. Builds that are not releases are tagged
`sha-<commit>` and bundled as version `0.0.0-dev.<commit>`.

While the repository and its registry are private, the bundle with the image inside is the way in: download it from
the release (or the `argus-bundles` artifact of an `image` run) with an account that can read the repository, copy it
to the server, unpack it. Once public, the same bundle can be fetched with `curl`.

## Install

Requirements: Linux amd64 or arm64; 2 GiB of memory (4 GiB recommended, add swap on 2 GiB); 20 GiB of free disk is
recommended (5 GiB is the hard minimum); a DNS name for the host; ports 80 and 443 reachable from the internet (the
public CA validates through them) unless you use `ARGUS_TLS=internal`; Docker Engine ≥ 24 with the compose plugin
≥ 2.20 — or, on Debian / Ubuntu, `--install-docker` installs both (and curl) from the distribution packages.

```bash
tar -xzf argus-0.2.0-linux-arm64.tar.gz && cd argus-0.2.0
sudo ARGUS_DOMAIN=argus.example.com ./install.sh check          # optional: checks only, changes nothing
sudo ARGUS_DOMAIN=argus.example.com ARGUS_ADMIN_EMAIL=you@example.com ./install.sh --install-docker
```

The pre-install check (`check`, and the first step of every install / upgrade) reports `ok`, `WARN` or `FAIL` for:
Linux and the architecture; root; curl; Docker Engine and Compose versions and a reachable daemon; the domain
resolving; ports 80 and 443 free; **whether the domain actually reaches this machine on 80 and 443** (a throwaway
container answers a random token on both ports and the installer asks for it by name — this catches a wrong DNS record
or a closed security group before Caddy fails to get a certificate; `ARGUS_PREFLIGHT_SKIP=reach` skips it where the
network cannot loop back); memory and swap; free disk for Docker's data root, `/opt` and the backup directory; the
owner and mode of `/opt/argus` and `.env`; clock synchronization. Any `FAIL` stops before anything is changed.

Then it loads and verifies the image, writes `/opt/argus/.env` (generated database and dashboard passwords, mode
600), starts the stack, creates the project (`ARGUS_PROJECT`, default `app`) and a separate `argus-selftest` project,
and **verifies the installation end to end through its public URL** (`argus selftest`):

1. `https://<domain>/health` with the certificate checked against the system trust store (curl and the image's own
   client);
2. dashboard login with the admin user and a session that `/api/v1/auth/me` accepts;
3. a source map + bundle uploaded as an artifact set;
4. a JS error sent through ingest, **processed by the worker** and resolved through that artifact to
   `src/offer.ts:16` — so ingest, queue, worker, blob store and symbolication all work;
5. the event's subject deleted, the event gone, and a new event of that subject refused (`subject_deleted`).

It all happens in `argus-selftest`, never in your project. Output ends with `selftest ok`, or names the failed step.

| File in `/opt/argus` | |
|---|---|
| `.env` | secrets (database passwords, `ARGUS_ADMIN_PASSWORD`), domain, `ARGUS_IMAGE`, `ARGUS_VERSION`, `ARGUS_MCP_REMOTE` |
| `bootstrap.json` | DSN and the project's ingest / upload / read / admin keys (shown nowhere else) |
| `selftest.json` | keys of the `argus-selftest` project |
| `compose.yaml`, `Caddyfile`, `Caddyfile.split`, `release.env`, `install.sh`, `backup.sh`, `restore-drill.sh` | the installed release (`Caddyfile.split` is used only with two hostnames, "Production with a private dashboard") |
| `caddy-root.crt` | only with `ARGUS_TLS=internal`: Caddy's public root certificate, mode 644 |
| `state/` | the previous release's files and the record of the last upgrade (for `rollback`) |

**Running the installer again changes nothing** when that version is installed and healthy: same containers (not
recreated), same secrets and keys, no second bootstrap; it re-checks and re-verifies (`nothing changed: same
containers, secrets and keys`). A missing piece (a stopped container, a missing selftest project) is repaired.

`ARGUS_TLS=internal` installs with Caddy's internal CA instead of a public certificate, for hosts the public CA cannot
reach (private networks, CI). Applications must then trust `/opt/argus/caddy-root.crt`.

**Remote MCP** (claude.ai custom connectors, Claude Code over HTTP; `docs/mcp-remote.md`, ADR 0018) is off by
default. Install with `ARGUS_MCP_REMOTE=true`, or set `ARGUS_MCP_REMOTE=true` in `/opt/argus/.env` later and run
`sudo /opt/argus/install.sh install` again (the server is recreated with the new setting; nothing else changes). Only
`true` or `false` is accepted. With it on, the verification also checks through the public URL that
`/.well-known/oauth-protected-resource/mcp` names `https://<domain>/mcp` and that `/mcp` answers an unauthenticated
request with `401`. It needs a public certificate (claude.ai connects from the internet); every connection is
approved by a dashboard user for one project, read-only. The compose file also sets `ARGUS_TRUST_FORWARDED_FOR=true`
for the server: Caddy is its only way in and sets `X-Forwarded-For`, so sign-in and registration limits count per
client address instead of for everybody at once. Do not set it on a server that is reachable without the proxy.

## Upgrade

```bash
tar -xzf argus-0.3.0-linux-arm64.tar.gz && cd argus-0.3.0
sudo ./install.sh upgrade          # running ./install.sh from a newer bundle does the same
```

1. Pre-install checks, image load and verification (nothing changed yet).
2. **Compatibility report**: installed version and image, target version, image and revision, direction, and the
   migration pre-check: the NEW binary's `argus migrate --plan` against the live database, which changes nothing and
   lists pending migrations, migrations the database has that the binary does not know (a downgrade), and migrations
   whose file changed after being applied. Then the plain statement of what going back will mean (below). A downgrade
   or a changed migration stops here.
3. **Backup with the service stopped**: server and worker stop (SDKs keep their events and retry), `backup.sh` writes
   `/var/backups/argus/<time>-pre-<version>/`. The backup is exactly the state the old version left.
4. The previous release's files go to `state/previous/`, the new ones are installed, migrations run, the stack starts.
5. Verification (the selftest above).

If step 4 or 5 fails, the installer stops and prints the way back: `sudo /opt/argus/install.sh rollback`.

### Can I go back to the old binary after a migration?

**No — not on the migrated database.** Migrations are forward-only and are not written to be undone. Each runs in its
own transaction, so a failed migration leaves the database at the last one that succeeded, never half-applied. From
this release on, a binary checks the applied migrations as a set: it refuses to serve a database with a migration it
does not know ("applied by a newer binary") and its `migrate` refuses to touch it. (Binaries before this release
compared only the highest number and could start on a newer schema; that is how they behave if you go back to one,
which is why the way back is the backup, not the binary.)

What the upgrade report tells you:

| Migration pre-check | Going back |
|---|---|
| `"action":"none"` — no schema change | the old version runs on the current database; `rollback` only switches the files and image back |
| `"action":"migrate"` — pending migrations | the old version needs the database as it was: `rollback` restores the backup of step 3 |

### Rollback

```bash
sudo /opt/argus/install.sh rollback
```

Checks the pre-upgrade backup's checksums, stops server and worker, and if the upgrade changed the schema: exports the
**deletion requests made since the backup**, restores the database from the backup (blobs are content-addressed and
stay), switches files and image back to the previous release, starts it, **re-applies those deletion requests** (same
ids, tombstone first, then the deletion job — a rollback cannot bring a deleted person back), and verifies.

What is lost: events and other writes made between the upgrade and the rollback (the backup is from before the
upgrade). With the service stopped during the upgrade window, that is only what the new version received while it ran.

## Backup

```bash
sudo /opt/argus/install.sh enable-backups                                   # local, nightly 02:30 UTC
sudo /opt/argus/install.sh enable-backups --s3 s3://my-bucket/argus         # and copied off the machine
sudo /opt/argus/install.sh enable-backups --webhook https://hooks.example/… --disk-alarm-pct 80
```

`enable-backups` installs two systemd timers and runs both once:

- `argus-backup.timer` — nightly `backup.sh`: `argus.pgdump` (custom format), `blobs.tar` (artifact blobs),
  `config.tar` (`.env` and `bootstrap.json`: **it holds the dashboard password and the project keys**; leave it out
  with `BACKUP_INCLUDE_CONFIG=0`, then keep those yourself), `MANIFEST` (version, image, snapshot time and the row
  counts of the dumped snapshot), `SHA256SUMS`; all mode 600. The dump and the counts come from **one exported
  snapshot**, so `MANIFEST` describes exactly what is in the dump. With `--s3` each backup is copied to the bucket
  (the host's aws CLI, else the pinned `amazon/aws-cli` image, with the host's credentials — on EC2 the instance
  role) and local copies are kept 2 days; otherwise 14 (`KEEP_DAYS`). Settings: `/opt/argus/backup.env`.
  The first backup is followed by `restore-drill.sh`.
- `argus-alarm-check.timer` — every 10 minutes, `install.sh alarm-check` (ADR 0027): the filesystem of Docker's data
  root, `/opt/argus` or the backup directory at or above the threshold (85 %, `--disk-alarm-pct`); the backup (the
  last run failed, none ever succeeded, or the newest success is older than 26 h, `ARGUS_BACKUP_MAX_AGE_HOURS`); the
  worker container not running; and `argus alarms` inside the worker (below). An alarm is a warning in the journal
  (`journalctl -t argus`), a failed unit (`systemctl --failed`) and, with `--webhook`, a POST
  `{"text", "host", "kind": "argus.alarm", "firing"}` — sent when the set of firing checks changes, again every 6 h
  while it persists (`ARGUS_ALARM_REPEAT_HOURS`), and once when everything is clear. Installations from before this
  timer had `argus-disk-check.timer`; running `enable-backups` again replaces it.

`sudo /opt/argus/install.sh backup` takes one backup now. `/opt/argus/restore-drill.sh <backup dir>` restores a backup
into a scratch database beside the live one and checks checksums, the row counts against `MANIFEST` and that every
uploaded artifact has its blob; production data is not touched.

## Restore (into another machine)

```bash
# on the new machine: install the same version as the backup, or a newer one
sudo ARGUS_DOMAIN=argus.example.com ./install.sh --install-docker
sudo /opt/argus/install.sh restore /path/to/20261113T023000Z [deletions.csv]
```

Checks the backup's checksums, stops server and worker, replaces the database with the dump and adds the blobs,
migrates if the backup is from an older version (refuses one from a newer version), takes the dashboard login and the
project keys from `config.tar` (this machine keeps its own database passwords and domain), starts, and checks
consistency: the row counts (artifacts, completed deletions, events, issues, projects, tombstones, users) must equal
the backup's `MANIFEST`, and every uploaded artifact must have its blob. Then the selftest runs; `install.sh verify
--check-event <id> --check-set <set> --check-deleted-subject <subject>` checks particular data.

Deleted people: deletion requests and tombstones are in the dump and come back with it; a restored installation keeps
refusing their events. Deletions made **after** the backup are not in it. If the old database is still readable, export
them there with the query in `export_deletions_since` (`install.sh`) and pass the CSV to `restore`; otherwise repeat
those deletion requests through the API after the restore.

DSNs contain the host name: point the old name at the new machine, or update the applications.

## Status

`sudo /opt/argus/install.sh status` — version and image, schema status, containers, backups, timers, disk.
`sudo /opt/argus/install.sh verify` — the end-to-end check, any time.

## Job queue, lanes and dead letters

The worker runs jobs in five lanes, each with slots of its own (ADR 0019): `event` (`ARGUS_WORKER_CONCURRENCY`, 4),
`symbolication` (errors and crashes, `ARGUS_WORKER_SYMBOLICATION_CONCURRENCY`, 2), `alert`
(`ARGUS_WORKER_ALERT_CONCURRENCY`, 2), `triage` (`ARGUS_WORKER_TRIAGE_CONCURRENCY`, 1) and `background`
(`ARGUS_WORKER_BACKGROUND_CONCURRENCY`, 2). A lane set to 0 is left to another worker process. The database pool
(`ARGUS_DB_MAX_CONNECTIONS`, 16) must hold all slots plus three; the worker warns at start when it does not.

```sh
docker compose exec worker argus jobs stats          # queued / due / running / dead per lane
docker compose exec worker argus jobs dead           # dead-lettered jobs with the reason of the last attempt
docker compose exec worker argus jobs rerun 812 813  # queue them again (safe to repeat)
docker compose exec worker argus jobs rerun --kind deliver_alert
```

A project admin sees the project's dead jobs at `GET /api/v1/projects/{p}/jobs/dead` and re-runs one with
`POST /api/v1/projects/{p}/jobs/{id}/rerun`. `/metrics` has `argus_lane_jobs{lane,state}` and
`argus_lane_oldest_due_age_seconds{lane}`: a lane whose due backlog grows while the others drain is short of slots or
stuck. On `docker compose stop` the worker finishes jobs in flight for 8 s, then gives the rest back (queued at once);
after a hard kill their leases expire within 2 min and another worker takes them.

### Job metrics, alarms, capacity (ADR 0027)

```sh
docker compose exec worker argus jobs metrics --minutes 60    # per lane and kind: wait / run p50 p95 p99 max, throughput,
                                                              # failed, timed out, lease lost / expired, dead, busy slots
docker compose exec worker argus alarms                       # every check, ALARM / WARN / ok, with a fix; exit 1 on an alarm
docker compose exec worker argus capacity                     # Markdown; --format json; --profile results.json (below)
```

`argus alarms` checks, over 15 minutes: each lane's oldest due job (event 60 s, symbolication 5 min, alert 2 min,
triage 30 min, background 15 min); failed attempts above 10 % of at least 20; expired or lost leases; jobs
dead-lettered; per project, errors whose symbolication failed or hit an invalid artifact (above 5 %), errors waiting
for an artifact never uploaded (above 50 %, a warning) and artifact files refused at upload; the data directory's
disk. `/metrics` carries the same job numbers for the last five minutes as `argus_job_*_5m{lane,kind}`. A project's
admin sees that project's own job numbers at `GET /api/v1/projects/{p}/jobs/metrics?minutes=60`; installation-wide
numbers are never in a project's answer.

`argus capacity` answers "how much traffic does this server carry and when must it grow" from this installation's own
numbers — events per day and kind, bytes per retained event, the steady state at the configured retention and what
each retention day costs, the date the disk alarm would be reached, each worker lane's busiest minute against its
slots — and, with `--profile`, from a load measurement of the machine shape (`scripts/capacity-load`, below): the
sustained ingest rate and the bytes per event of each kind (what sampling saves). Every statement lists the numbers
it rests on; what was not measured says so.

The measurement itself: `scripts/capacity-load/aws.sh plan` prints what a production-shape run creates (a fresh
t4g.small with the Lite stack and a load generator beside it) and what it costs; `CONFIRM=yes … aws.sh run
<bundle-dir>` runs it and brings back `results.md` and the capacity report. `scripts/capacity-load/local.sh` runs the
same harness on one machine (numbers of that machine only).

## Why does a project not show an error?

`argus diagnose --project <p> [--event <id>] [--release <r>] [--minutes 60]` (read key in `ARGUS_API_KEY`; `--json`
for the `argus.diagnosis` document, docs/protocol/diagnosis-v1.md) walks the path an event takes and names the first
thing that is wrong, with a fix: refused credentials of the project (revoked key, a key of another kind), nothing
arriving, refused or dropped events (with the reason and the newest example), duplicates, a lane whose due jobs are
older than 60 s (no worker, no slots, or a backlog), dead letters, a resolved / merged issue, unresolved symbolication
(with the artifact diagnosis), browser errors whose trace has no server span, problems the SDKs report about
themselves, and client clocks more than 5 minutes off. The same answer is `GET /api/v1/projects/{p}/diagnose` and the
MCP tool `diagnose_integration`. What never reached the server (a wrong DSN host, a CSP / CORS block, no DSN in the
app) is the app side: `argus-build doctor` (docs/setup.md).

## Testing all of this

`deploy/test/install-scenario.sh` is the whole sequence on one machine; it runs as two phases (machine A: check,
fresh install, second run, data, backups and alarm; machine C: install of the previous version, an upgrade that
fails in a migration, rollback, upgrade, rollback of a good upgrade with deletion replay, upgrade again, restore of
A's backup). Drivers:

- `gh workflow run image --ref <branch> -f install_test_prev_run=<image run id>` — builds the image, the bundles, and
  runs both phases on fresh GitHub-hosted VMs, amd64 and arm64 (`.github/workflows/install-test.yml`); evidence is
  kept as `evidence-*` artifacts. The VMs have Docker preinstalled and no public address (internal TLS).
- `deploy/test/aws-install-test.sh run <prev bundles> <next bundles>` — empty EC2 machines (Ubuntu 24.04 arm64,
  Debian 13 amd64), SSM only, every resource tagged and listed in a ledger, `teardown` and `leftovers` to clean up and
  prove it. Opens no ports unless `PUBLIC_TLS=1`.
- `deploy/test/install_test.sh` — the pure parts (version comparison, env file edits, thresholds, the reversibility
  statement, bundle assembly and pinning), in CI on every change.

## Staging (deploy/aws)

The staging host is not installed by `install.sh`: `deploy/aws/provision.sh` + `deploy.sh` push the CI image to the
account's ECR and deploy it with the same `compose.yaml` (`deploy.sh` pulls the image by digest itself, since compose
does not). `deploy/aws/backup.sh` sets up its nightly S3 backups.

## Production with a private dashboard

For an installation nobody but you may open (ADR 0032). The server gets **two hostnames**:

| Hostname | Who uses it | Who can reach it |
|---|---|---|
| `argus-in.example.com` (the **ingest** hostname, `ARGUS_INGEST_DOMAIN`) | your apps and websites: the DSN points here | everyone (phones must reach it). It answers only "store this event" (`/v1/events`) and `/health`; every other address is "404 not found" |
| `argus.example.com` (the **private** hostname, `ARGUS_DOMAIN`) | you in the browser (dashboard); claude.ai's connector and Claude Code (`/mcp`); your builds uploading source maps and symbols (`ARGUS_URL`) | only through Cloudflare. A person logs in to **Cloudflare Access** first (a code sent to your e-mail), then to Argus as before. Machines with their own Argus credential (connector, upload key) pass Access without the code, on their few addresses only |

With `ARGUS_INGEST_PIPELINE=on` the ingest hostname also serves the few addresses a build pipeline (CI, EAS) calls with
the upload key: the uploads, and the release proof and fix-attempt report below ("Apps and builds").

This machine does **not** serve the private hostname on its public ports at all: it is carried by a **Cloudflare
Tunnel**, a connection the server opens outwards (`cloudflared`, part of the stack). Knowing the server's IP address
gives nothing but the ingest hostname. `deploy/routes.tsv` lists which address belongs where; a test fails when the
server gains an address that is not listed there.

### What you need

- The domain's DNS on Cloudflare (the zone, e.g. `example.com`).
- Zero Trust enabled once on the Cloudflare account: dashboard → Zero Trust → choose a team name → Free plan.
- A Cloudflare API token (dashboard → My Profile → API Tokens → Create Token → Custom) with: Zone · Zone · Read and
  Zone · DNS · Edit (your zone); Account · Cloudflare Tunnel · Edit; Account · Access: Apps and Policies · Edit;
  Account · Access: Organizations, Identity Providers, and Groups · Edit. It is only needed while
  `deploy/cloudflare/setup.sh` runs; delete it afterwards if you like.
- The server's public IP (on AWS: the Elastic IP `provision.sh` printed).

### Setting it up (AWS)

```bash
read -rs CLOUDFLARE_API_TOKEN && export CLOUDFLARE_API_TOKEN     # paste the token: not echoed, not saved
CF=(--zone example.com --domain argus.example.com --ingest-domain argus-in.example.com --origin-ip 203.0.113.10
    --email you@example.com --tunnel-token-ssm /argus/argus-prod/tunnel-token --aws-profile you --aws-region eu-central-1)
deploy/cloudflare/setup.sh plan "${CF[@]}"     # reads only: says what it would create
deploy/cloudflare/setup.sh apply "${CF[@]}"    # creates it; running it again changes nothing
AWS_PROFILE=you AWS_REGION=eu-central-1 ARGUS_DOMAIN=argus.example.com ARGUS_INGEST_DOMAIN=argus-in.example.com \
  ARGUS_ADMIN_EMAIL=you@example.com ARGUS_MCP_REMOTE=true deploy/aws/deploy.sh argus-prod
```

`setup.sh apply` creates the tunnel; the DNS records (private hostname → tunnel, proxied; ingest hostname → the IP,
"DNS only", so Caddy gets its own certificate); the one-time PIN login; the Access application for the private
hostname that lets in only the listed e-mail addresses; a second application with a "bypass" rule for the machine
addresses; and it puts the tunnel token into AWS Parameter Store, where the server reads it. It prints what it did,
never the API token or the tunnel token. `deploy.sh` then installs with Caddy serving only ingest on 80/443 and checks
from outside that the ingest hostname refuses everything else, that the IP does not serve the private hostname, and
that the private hostname asks for the Access login. Once a server is split, `deploy.sh` refuses to run without
`ARGUS_INGEST_DOMAIN` (it never quietly makes the dashboard public again).

Without AWS: `setup.sh apply … --tunnel-token-file ./tunnel-token` (instead of `--tunnel-token-ssm`), copy the file to
the server, install with `sudo ARGUS_DOMAIN=… ARGUS_INGEST_DOMAIN=… ARGUS_TUNNEL_TOKEN_FILE=/root/tunnel-token
ARGUS_ADMIN_EMAIL=… ./install.sh`, then delete the file (the token is now in `/opt/argus/.env`, mode 600).
`install.sh verify` checks the same things as `deploy.sh` and runs the selftest through the tunnel's internal
listener (Access stops it outside).

### Logging in

Open `https://argus.example.com`. Cloudflare asks for your e-mail and sends a code; then comes the Argus sign-in
(e-mail + admin password: `aws ssm get-parameter --with-decryption --name /argus/argus-prod/admin-password --query
Parameter.Value --output text`). One Access login lasts 24 hours (`--session` of `setup.sh`).

### Apps and builds

- **DSN** (in the app): `https://<ingest key>@argus-in.example.com`. The `dsn` in `/argus/argus-prod/bootstrap` already
  names the ingest hostname. A web page's Content-Security-Policy needs `connect-src https://argus-in.example.com`.
- **Uploads** (CI, EAS): `ARGUS_URL=https://argus.example.com` and `ARGUS_UPLOAD_KEY`; they pass Access without a
  login. Cloudflare refuses a single request body over **100 MB** (Free and Pro plans): if one file of a build is larger
  (a big dSYM), turn on the pipeline switch below and use `ARGUS_URL=https://argus-in.example.com` in that build
  environment; the upload key still decides.
- **The build pipeline's switch**, `ARGUS_INGEST_PIPELINE=on`: put it in `/opt/argus/.env` and run `docker compose up -d
  caddy` (with AWS: add `ARGUS_INGEST_PIPELINE=on` to the `deploy.sh` line above; `off` turns it off, leaving it out
  keeps what the server has). The ingest hostname then also serves exactly what CI and EAS call with the **upload
  key**, and nothing else of the API: the artifact and commit uploads; the release proof (`argus-build verify
  --release`: registering and reading back a canary, the release's monitoring state, resolve-check); and the
  fix-attempt report (`argus fix-attempt report`, with `ARGUS_URL=https://argus-in.example.com` and the upload key in
  `ARGUS_UPLOAD_KEY`, the same secret the uploads use). Each of them checks the key itself; the upload key reads no issues or events (ADR 0038). CI
  cannot pass the Access login, so without the switch these calls fail there (the release proof says which switch to
  turn on). `ARGUS_INGEST_UPLOADS=on`, the older name, still works and serves the same. Off by default: the ingest
  hostname then serves events and `/health` only.
- **Release proof** (CI after a deploy, EAS after a build): `ARGUS_UPLOAD_KEY` is the only secret (docs/setup.md "Prove
  monitoring on every release"); the probe sends its calls to the DSN host, which is the ingest hostname here, and
  needs the switch above. `ARGUS_URL` can stay the private hostname: it is only asked, and behind Access the two hints
  that need the read API are skipped. Name the project (`ARGUS_PROJECT`).
- `argus-build doctor --dsn … --url https://argus.example.com` checks the network path on the DSN host; its server
  part (read API) says "behind Cloudflare Access" from outside: use the project's Diagnose page in the dashboard.

### claude.ai connector and Claude Code

Turn remote MCP on (`ARGUS_MCP_REMOTE=true`, above). claude.ai: Settings → Connectors → Add custom connector →
`https://argus.example.com/mcp`. claude.ai's servers fetch the discovery documents, register and exchange tokens on
the bypass addresses; the approval page opens in **your browser**, which asks for the Access code once, then for the
Argus sign-in and the project. Claude Code: `claude mcp add --transport http argus https://argus.example.com/mcp` (same
approval in the browser). Keep Cloudflare's "Bot Fight Mode" off for the zone: it can challenge claude.ai's calls.

### A second person

Add their e-mail to Access (all `--email` values together are the list) and give them an Argus login:

```bash
deploy/cloudflare/setup.sh apply "${CF[@]}" --email second@example.com
```

On the server (`aws ssm start-session --target <instance id>`, then `cd /opt/argus`):
`sudo docker compose run --rm -e ARGUS_ADMIN_PASSWORD='<their password, 12+ characters>' bootstrap bootstrap --project
app --admin-email second@example.com`. That also prints a fresh set of project keys you do not need (`sudo docker
compose run --rm bootstrap keys list`, `keys revoke <prefix>`). Removing a person: `apply` without their `--email`, and
`sudo docker compose run --rm bootstrap users remove second@example.com`.

### Rotating the admin password and keys

- Admin password: put the new one into `ARGUS_ADMIN_PASSWORD` in `/opt/argus/.env`, run `sudo docker compose run --rm
  bootstrap bootstrap --project app --admin-email you@example.com` (it sets the password of the existing user, and
  prints new keys as above), then `sudo docker compose run --rm bootstrap users revoke-sessions you@example.com` (signs
  out everywhere), and update `/argus/argus-prod/admin-password` in Parameter Store.
- Project keys: `sudo docker compose run --rm bootstrap keys rotate <prefix> --grace-hours 24` (ADR 0021: an ingest key
  in shipped apps keeps working for the grace period). Upload and read keys: create a new one (`key --project app
  --kind upload`), switch CI to it, `keys revoke` the old one.
- Tunnel token: `setup.sh teardown` then `apply` (new tunnel, new token), then `deploy.sh` again.
- Cloudflare API token: delete it in the Cloudflare dashboard; nothing on the server uses it.

### When Cloudflare Access (or Cloudflare) is down

Apps keep sending: ingest does not go through Cloudflare. The dashboard, uploads and the connector are unreachable
until Cloudflare is back — on purpose: there is no other way in from the internet. If you need the dashboard
meanwhile, use AWS Session Manager (your AWS login, no public port opens): on the host, `sudo docker inspect -f
'{{range .NetworkSettings.Networks}}{{.IPAddress}} {{end}}' argus-caddy-1` gives Caddy's address; then on your machine

```bash
aws ssm start-session --target <instance id> --document-name AWS-StartPortForwardingSessionToRemoteHost \
  --parameters host=<caddy address>,portNumber=8080,localPortNumber=8080
```

and open `http://localhost:8080` (the Argus sign-in as usual; browsers accept its secure cookie on `localhost`). Close
the session when done. This path has not been tried on the production host yet.

### Undoing it

`deploy/cloudflare/setup.sh teardown-plan "${CF[@]}"` shows and `teardown` removes the records, tunnel, applications and
policies it created (the one-time PIN login and the Zero Trust team stay). The private hostname then does not resolve.


**Reproduction runs (ADR 0040).** `argus repro run` in CI calls `GET …/issues/{issue}/repro/tests`, `POST …/issues/{issue}/repro/runs`
and, for queued "run again" requests, `GET …/repro/run-requests`. They are `pipeline` routes (ADR 0038 §6): with
`ARGUS_INGEST_PIPELINE=on` the ingest hostname serves them, and the runner needs only the upload key. Set `ARGUS_UPLOAD_KEY`
and `ARGUS_DSN` (no `ARGUS_API_KEY`): the CLI then sends these calls to the DSN's host. With a fix or admin key in
`ARGUS_API_KEY` it calls `ARGUS_URL` as before, which in the split deployment only works from inside Access.

## Disk and retention

The disk, not the CPU, is the first limit of the Lite profile. Measured (docs/STATUS.md, G16 capacity run on a
t4g.small): about 2 KB per retained event including indexes; with the default retention (session timelines 14 days,
errors 30 days) a **30 GB disk reaches the 85 % alarm at about 7 events/s on average** (≈ 600 000 events a day), long
before the CPU limit (≈ 167 events/s sustained). Decide both numbers at install:

- Retention: `ARGUS_RETENTION_TIMELINE_DAYS` (everything that is not an error) and `ARGUS_RETENTION_ERROR_DAYS`.
  `deploy.sh` takes them from the environment (`ARGUS_RETENTION_TIMELINE_DAYS=7 … deploy.sh argus-prod`; unset keeps
  the server's); with `install.sh`, put them into `/opt/argus/.env` and run `install.sh install` again. Shorter
  timelines free the most.
- Disk: `ARGUS_DISK_GB=60 deploy/aws/provision.sh argus-prod` for a new host. A running host grows online, without a
  restart: the volume id is `aws ec2 describe-instances --filters Name=tag:Name,Values=argus-prod --query
  'Reservations[0].Instances[0].BlockDeviceMappings[0].Ebs.VolumeId' --output text`; `aws ec2 modify-volume
  --volume-id <id> --size 60`; wait until `aws ec2 describe-volumes-modifications --volume-ids <id>` says `optimizing`
  or `completed`; then on the host (Session Manager) `sudo growpart /dev/nvme0n1 1 && sudo xfs_growfs -d /` (Amazon
  Linux's root is XFS; `df -h /` shows the new size). A volume only grows, at most once every six hours.

Read `docker compose exec worker argus capacity` weekly at first: its **disk** lines give the size the database settles
at for the current traffic and these retention values, what one retention day costs, and the date the disk alarm would
be reached. If that date is near, shorten retention or grow the disk before it. Local backups in `/var/backups/argus`
sit on the same disk; `deploy/aws/backup.sh argus-prod` keeps nightly copies in S3.
