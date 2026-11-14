# ADR 0032 — Production with a private dashboard: a public ingest hostname, the rest behind a Cloudflare Tunnel and Access

Status: accepted · 2026-11-14 · Scope: first production installation (owner's requirement: "people must not be able
to reach it") · Builds on ADR 0017 (releases, install), ADR 0018 (remote MCP), ADR 0021 (credentials) · No migration,
no server change · Code: `deploy/routes.tsv`, `deploy/Caddyfile.split`, `deploy/compose.yaml` (`cloudflared`,
profile `tunnel`), `deploy/install.sh`, `deploy/aws/deploy.sh`, `deploy/cloudflare/{setup.sh,cloudflare.py}`,
`packages/build-tools/src/setup/{verify,doctor}.ts` · Tests: `deploy/test/routes_test.py`,
`deploy/test/split_caddy_test.sh`, `deploy/test/cloudflare_test.py`, `deploy/test/deploy_remote_test.sh`,
`deploy/test/install_test.sh` (split section), `packages/build-tools/test/doctor.test.ts` (two hostnames)

## The requirement

Phones and browsers must be able to send events from anywhere, so something has to be public. Nobody but the owner may
reach the dashboard, the read / admin API or the OAuth sign-in pages. Three kinds of machine client must still pass
without a person logging in, each holding its own Argus credential: claude.ai's custom connector (`/mcp` and the OAuth
endpoints it calls), Claude Code, and CI / EAS builds uploading artifacts and commits with an upload key.

## Decision

Two hostnames on the one machine:

| Hostname | Reached how | Serves |
|---|---|---|
| `argus-in.<domain>` (`ARGUS_INGEST_DOMAIN`) | DNS-only A record to the Elastic IP; Caddy on 80/443 with its own Let's Encrypt certificate | the **ingest** routes only; every other path is Caddy's own 404 |
| `argus.<domain>` (`ARGUS_DOMAIN`) | proxied CNAME to a **Cloudflare Tunnel**; `cloudflared` in compose dials out; Caddy serves the hostname only on an unpublished `:8080` inside the compose network | Cloudflare Access in front (one-time PIN to the owner's e-mail); the **machine** routes pass Access without its login |

Every server route has one class in `deploy/routes.tsv`; `routes_test.py` fails when a route in `crates/server/src`
has no class (or the file names one the server does not serve) and keeps the file equal to the isolation inventory of
`security_isolation.rs`, so a new route cannot ship unclassified.

| Class | Routes | Where |
|---|---|---|
| ingest | `POST`/`OPTIONS /v1/events`, `GET /health` | public hostname (also reachable on the private one, behind Access) |
| machine | `/mcp`; `GET /.well-known/oauth-protected-resource[/mcp]`, `/.well-known/oauth-authorization-server`; `POST /oauth/register`, `/oauth/token`, `/oauth/revoke`; `/v1/artifact-sets…` (4 routes); `GET`/`POST /v1/releases/{release}/commits` | private hostname, Access bypass; tunnel lets exactly these paths through without an Access token |
| private | `GET /oauth/authorize`, `GET`/`POST /oauth/consent`, `POST /oauth/login`, all of `/api/v1/…` (79 routes), the dashboard's static pages | private hostname, Access login, and the tunnel itself requires a valid Access token |
| internal | `GET /ready`, `GET /metrics` | nowhere public (404 on both hostnames) |

The OAuth pages a person sees (authorize, sign-in, consent) are private on purpose: the person approving a claude.ai
connection is the owner in a browser, who passes Access once (cookie `SameSite=Lax`, so the top-level navigation from
claude.ai carries it). Only the endpoints claude.ai's backend calls itself (discovery, registration, token, revoke,
`/mcp`) bypass Access. The password form is therefore never exposed to the internet.

### Why a tunnel (and not Cloudflare IP allow-listing or Authenticated Origin Pulls)

A proxied record alone hides nothing: the origin IP is public (the ingest record names it) and answers any `Host`.
Three ways to make the private hostname unreachable around Cloudflare were weighed:

| Option | What it takes | Failure modes for a non-developer owner |
|---|---|---|
| Caddy accepts the private hostname only from Cloudflare's IP ranges, and checks `Cf-Access-Jwt-Assertion` | a Caddy build with a JWT plugin (the shipped image is stock Caddy, pinned by digest) or JWT checking in the server; Cloudflare's IP list kept current; a certificate for the private name (ACME through the proxy) | the IP list drifts; anyone else's Cloudflare zone pointed at the IP is also "from Cloudflare"; a missed JWT check opens the dashboard |
| Authenticated Origin Pulls (mTLS) on the private hostname | a per-zone client certificate uploaded and rotated (the global one is shared by every Cloudflare customer), Caddy `client_auth` for that site, a certificate for the private name | certificate expiry and rotation; the global certificate proves only "some Cloudflare zone"; proves the hop, not the Access login |
| **Cloudflare Tunnel** | `cloudflared` in compose with one token; ingress rules in Cloudflare | Cloudflare down = dashboard down (true of all three) |

The tunnel is chosen because it removes the problem instead of filtering it: the origin has **no inbound path** to the
private hostname at all — Caddy's 443 has no site and no certificate for it (a TLS handshake for that name fails),
port 80 only redirects, and the `:8080` listener is not published. Nothing has to be kept current on the server (no IP
list, no client certificate), the private hostname's TLS is Cloudflare's edge certificate, and the token is the only
secret. On top, the tunnel's own ingress rule for everything except the machine paths has
`originRequest.access.required` with the team and the application's audience tag: `cloudflared` validates the Access
token itself, so an Access application deleted or misconfigured by mistake makes the dashboard **unreachable**, not
public. The machine-path rule is an anchored regular expression generated from `routes.tsv` (one segment per
parameter, no `/`, `\` or `;` in it), so Access's prefix bypass can never let anything else through unauthenticated:
whatever Access lets past, the tunnel still demands a token unless the path is exactly a machine route.

The ingest hostname stays public by design, beside the tunnel: phones cannot pass Access. It is a plain A record
(DNS only), Caddy gets its certificate with HTTP-01 on port 80, and Caddy forwards only the ingest routes.

### Client address and the rate limiter

The server takes the per-address key (sign-in limiter, OAuth registration limiter) from the last `X-Forwarded-For`
entry when `ARGUS_TRUST_FORWARDED_FOR=true` (compose sets it; the server is reachable only through Caddy).

- Public hostname: Caddy has no `trusted_proxies`, so it **replaces** any `X-Forwarded-For` a client sends with the
  TCP peer. Tested: a request carrying `X-Forwarded-For: 6.6.6.6` and `Cf-Connecting-Ip: 7.7.7.7` reaches the server
  with `X-Forwarded-For: 127.0.0.1` (the test's peer).
- Private listener: only `cloudflared` reaches it, and Cloudflare's edge sets `Cf-Connecting-Ip` itself (a client's
  own value is overwritten). Caddy sets `X-Forwarded-For` to that header (`header_up`), so each visitor of the private
  hostname has its own bucket. Tested: `Cf-Connecting-Ip: 203.0.113.7` + `X-Forwarded-For: 6.6.6.6` reaches the server
  as `203.0.113.7`; without `Cf-Connecting-Ip` the client's `X-Forwarded-For` is not taken over.

### What changes elsewhere

- **DSN** = ingest hostname: `install.sh` and `deploy.sh` run `bootstrap --public-url https://<ingest>`; compose's
  `bootstrap` service gets `ARGUS_PUBLIC_URL=https://${ARGUS_INGEST_DOMAIN:-${ARGUS_DOMAIN}}` for manual runs.
  Server and worker keep `ARGUS_PUBLIC_URL=https://${ARGUS_DOMAIN}`: OAuth metadata (`resource`, issuer, endpoints)
  and alert links name the private hostname, which is right — claude.ai reaches `/mcp` there, and alert links open
  the dashboard behind Access.
- **Uploads**: `ARGUS_URL` = private hostname (Access bypass). Cloudflare refuses request bodies over 100 MB on Free
  and Pro plans; a single artifact file above that (a large dSYM) fails through the tunnel. `ARGUS_INGEST_UPLOADS=on`
  additionally serves the upload routes (only those) on the public hostname, where Caddy's 600 MB limit applies; the
  exposure is the same as through the bypass (anyone can reach them, the upload key decides). Off by default.
  Later (2026-11-15) the switch was renamed `ARGUS_INGEST_PIPELINE=on` (the old name still works) and also serves the
  build pipeline's other calls made with the upload key (canary, release monitoring state, resolve-check, fix-attempt
  report), which CI cannot reach behind the Access login: ADR 0038 "The pipeline routes in the split deployment".
- **argus-build doctor / verify** (`packages/build-tools`): network checks (health, key probe, CORS, CSP
  `connect-src`) use the DSN host; the read API uses `--url` / `ARGUS_URL`; an API host behind Access and an
  ingest-only DSN host are named as such instead of failing obscurely.
- **install.sh verify** (split): ingest hostname TLS + `/health`; `/api/v1/projects` and `/` there answer 404; this
  machine's 443 refuses a TLS handshake for the private name; `cloudflared` runs; from the machine through Cloudflare
  `https://<private>/` answers with the Access login (a 200 would stop the install with "THE DASHBOARD IS PUBLIC");
  remote MCP discovery and the 401 through the bypass; the selftest runs against `http://caddy:8080` inside the compose
  network (sign-in, upload, ingest, worker, symbolication, deletion), since Access stops it outside.
- **deploy.sh**: a split installation stays split; a later run without `ARGUS_INGEST_DOMAIN` is refused before anything
  changes. The tunnel token is read on the server from SSM (`/argus/<name>/tunnel-token`, instance role
  `ssm:GetParameter` on that one parameter); it never passes the operator's shell or the SSM command.
- **Single-hostname mode is unchanged** (staging): `ARGUS_CADDYFILE` defaults to `Caddyfile`, no `cloudflared`
  without the `tunnel` profile; `deploy_remote_test.sh` asserts the `.env` keys and bootstrap call of a single-host
  deploy are exactly those of before.

## Threat model

| Who | Can reach | Cannot reach |
|---|---|---|
| Anonymous internet user | `argus-in`: `POST`/`OPTIONS /v1/events` (refused without an ingest key), `GET /health`. `argus`: the Access login page; the machine routes (each refuses without its credential: OAuth registration is anonymous by design but rate-limited per address and stores nothing beyond an unused client, ADR 0018) | the dashboard, `/api/v1`, `/oauth/authorize`, the sign-in and consent pages, `/metrics`, `/ready` |
| Someone with the public ingest key (it ships in every app) | send events to that project (quota, rate limit, scrubbing and the subject tombstones as before; ADR 0002 / 0021); the CORS preflight | reading anything: ingest answers only accept / refuse; the key is refused by every other route |
| Someone who knows the origin IP | the same as the anonymous user on `argus-in` (Caddy matches the cleaned path, so `/health/../api/…` is not ingest; tested). Any other `Host` on 443: no TLS handshake for the private name, no site for any other name; port 80 only redirects | the private hostname: no inbound path exists (`:8080` is not published; `routes_test.py` asserts only Caddy publishes ports, and only 80/443) |
| A stolen read key, outside Access | nothing on `/api/v1` (Access, then the tunnel's token check); `/mcp` with the key as bearer reads that one project read-only (ADR 0018: a project-bound read key is an MCP credential) — this is the remaining exposure; revoke the key (`argus key revoke`, ADR 0021) | the dashboard, admin routes, other projects |
| A stolen upload key | upload artifacts / commits for its project (as before) | reading anything |
| A stolen tunnel token | run a connector for the tunnel and receive part of the private hostname's traffic **after** Access (requests from the owner), so it could impersonate the origin to the owner | the server's data: it is not a credential for Argus. Rotate: `setup.sh teardown` + `apply` (new tunnel, new token), or refresh the token in the dashboard |
| Cloudflare itself | everything on the private hostname (TLS ends at its edge) | — (accepted: the owner chose Cloudflare) |

Not covered: the owner's own browser and e-mail (Access one-time PIN goes to that inbox: whoever controls the inbox
passes Access, and then still needs the Argus password); a compromised host (root sees `.env`).

## Not verified until the real run

The Cloudflare side is written against the API documentation and tested against a mock (`cloudflare_test.py`), never
against Cloudflare: the exact acceptance of the request bodies (destinations, reusable policies, `access` in a
remotely managed tunnel's ingress), whether a second `apply` is really change-free against the real API's echo of
those objects, the Access login flow through claude.ai's connector, the claude.ai backend reaching `/mcp` through the
bypass (Bot Fight Mode / WAF must not challenge it), the 100 MB body limit, and `aws ssm put-parameter --value
file:///dev/stdin`. `cloudflared`'s token check (`access.required`) cannot run locally. The first production run is
`setup.sh plan`, `apply`, `deploy.sh`, then the checks in docs/operations.md.

## Alternatives not taken

- **Everything behind Access with service tokens for machines**: claude.ai's connector cannot send custom headers; CI
  could (`CF-Access-Client-Id/Secret`) but `argus-build` and the native upload phases would need changes and a second
  secret per build environment.
- **A second machine for ingest**: twice the cost for a Lite install; the split already separates the surfaces.
- **Restricting `/mcp` to claude.ai's 160.79.104.0/21**: would lock out Claude Code from the owner's laptop. Can be
  added later as an `ip` include on the bypass policy if only claude.ai is used.
