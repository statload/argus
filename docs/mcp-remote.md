# Remote MCP: connect Claude to your Argus

Argus serves its read-only MCP tools at `https://<your-argus>/mcp` (Streamable HTTP). Each connection reads exactly
one project and can change nothing; every tool call is in the audit log. Design and sources: `docs/adr/0018`.

## Turn it on (server)

1. Installed with the release installer (`docs/operations.md`): install with `ARGUS_MCP_REMOTE=true`, or set it in
   `/opt/argus/.env` and run `sudo /opt/argus/install.sh install` again; its verification then checks the two
   answers of step 3 through the public URL. Without the installer: `.env` next to `deploy/compose.yaml`,
   `ARGUS_MCP_REMOTE=true`. `ARGUS_PUBLIC_URL` is already `https://${ARGUS_DOMAIN}` in compose (outside compose, set
   it yourself: https, no path).
2. Without the installer: `docker compose up -d` (the `migrate` service applies migration 0018 first).
3. Check: `curl -s https://<your-argus>/.well-known/oauth-protected-resource/mcp` shows
   `"resource": "https://<your-argus>/mcp"`. `curl -si -X POST https://<your-argus>/mcp` answers `401` with
   `WWW-Authenticate: Bearer resource_metadata="…"`.
4. claude.ai calls from Anthropic's network (`160.79.104.0/21`): the host must be reachable from the internet. A
   private Argus needs a tunnel (claude.com/docs/connectors/mcp-tunnels/overview). The split deployment of
   `docs/operations.md` ("Production with a private dashboard", ADR 0032) is one: `/mcp` and the OAuth endpoints
   claude.ai's servers call pass Cloudflare Access without its login, the approval page in your browser does not.
5. You need a dashboard user to approve connections (`docker compose run --rm bootstrap` with `ARGUS_ADMIN_EMAIL`). Viewers
   may approve too: the connection is read-only either way.

## (a) Claude Code

### With OAuth (recommended: one project, revocable per person)

```bash
claude mcp add --transport http argus https://<your-argus>/mcp
```

Add `--scope user` to have it in every project, `--scope project` to share it through `.mcp.json`.
Then in a session run `/mcp`, pick `argus`, choose authenticate (or `claude mcp login argus` from the shell).

What you see: a browser tab on your Argus, "Connect to Argus", then **Sign in to connect** (e-mail and password of
the dashboard), then **Allow access to Argus?** with the client's name, a warning that the answer goes to a program
on this computer, and a **Project** list. Pick the project, click **Allow**; the browser hands the code back to Claude Code and
`/mcp` lists `argus` as connected with 27 tools. Claude Code refreshes the token by itself.

### With a read key in a header (no browser)

```bash
docker compose run --rm server key --project <project> --kind read --name claude-code   # prints argus_rk_…
claude mcp add --transport http argus https://<your-argus>/mcp --header "Authorization: Bearer argus_rk_…"
```

Or in `.mcp.json`, keeping the key out of the file:

```json
{ "mcpServers": { "argus": { "type": "http", "url": "https://<your-argus>/mcp",
    "headers": { "Authorization": "Bearer ${ARGUS_READ_KEY}" } } } }
```

Only a `read` key bound to one project works; admin, fix, ingest, upload and tenant-wide keys get `403`. Never put
the key in the URL (`?key=` is refused).

## (b) claude.ai custom connector (also Desktop and mobile)

Free (one connector), Pro, Max, Ultra: **Customize > Connectors > Add > Add custom connector**.
Team / Enterprise: an Owner goes to **Organization settings > Connectors > Add > Custom** (type **Web**); members
then connect from **Customize > Connectors** (label **Custom**).

1. Name: `Argus`. MCP server URL: `https://<your-argus>/mcp` (exactly this; it must match the metadata). **Continue**.
2. Authentication: **Sign in now** (or **Sign in when needed**). OAuth client: **Register automatically** (should be
   marked **Detected**). Do not pick "Use Claude's published identity": Argus does not support it yet. Leave client
   ID and secret empty. **Add**.
3. **Connect**. A window opens on your Argus: **Sign in to connect** → e-mail and password → **Allow access to
   Argus?**, showing `claude.ai` as the destination → pick the **Project** → **Allow**. Back in Claude the connector
   shows as connected with its tools.
4. In a chat: **+ > Connectors**, turn `Argus` on. Ask, for example, "What did release app@1.4.0 break? Use Argus."
   Claude asks before calling a tool unless you allow it.

One connector is one project. For a second project add the connector again (another name) and pick the other
project. Organizations with request-header auth (beta) can instead choose **No sign-in** and add the header
`authorization` = `Bearer argus_rk_…`: that key is then shared by everyone in the organization.

## Revoke, audit

- List: `GET /api/v1/projects/<project>/mcp/connections` (user, client, created, last used, state).
- Revoke one: `DELETE /api/v1/projects/<project>/mcp/connections/<id>` with an admin key or as a dashboard member.
  Immediate. Removing a user from the tenant ends their connections; `argus` key revocation ends a read key.
- Audit log (`audit_log`): `mcp.connect`, `mcp.tool_call` (actor `mcp:<connection id>` or `key:<key id>`, tool,
  outcome), `mcp.revoke`.
- Removing the connector in Claude does not revoke the grant at Argus; revoke it here (or `claude mcp logout argus`
  first in Claude Code).

## Troubleshooting

| Symptom | Cause |
|---|---|
| claude.ai "Couldn't reach the MCP server" | `ARGUS_MCP_REMOTE` not `true`, wrong URL (must end in `/mcp`), or the host is not reachable from `160.79.104.0/21` |
| "Authorization with the MCP server failed" after choosing "published identity" | CIMD is not supported yet; re-add with **Register automatically** |
| `403 Origin not allowed` | a browser page on another origin called `/mcp` (DNS rebinding guard) |
| `429` | more than 2 requests/s sustained (burst 60) or 4 at once on one credential |
| Sign-in page every time | expected after the session cookie expired (12 h) |
