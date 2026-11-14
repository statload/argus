"""Cloudflare side of the split Argus deployment (docs/adr/0032, docs/operations.md "Production with a
private dashboard"). Run through deploy/cloudflare/setup.sh; `--help` lists the options.

NOT YET RUN AGAINST CLOUDFLARE. Written against the documented API v4 (endpoint shapes checked
2026-11-14) and tested against a mock of it (deploy/test/cloudflare_test.py); the first real run is
`setup.sh plan`, then `apply`.

What `apply` makes, idempotently (a second run changes nothing; a changed e-mail list is updated):

  * a remotely managed Cloudflare Tunnel `argus-<label>` whose ingress sends the private hostname to
    Caddy's internal listener (http://caddy:8080). Exactly the machine routes of deploy/routes.tsv
    pass without an Access token; every other path needs a valid Access token, which cloudflared
    checks itself (team + application audience), so a missing or broken Access application fails
    closed instead of open;
  * DNS: the private hostname as a proxied CNAME to the tunnel; the ingest hostname as an A record
    to the origin IP, DNS only (Caddy gets its own Let's Encrypt certificate for it);
  * the one-time PIN login method (if the account has none);
  * two reusable Access policies: allow the given e-mail addresses; bypass for everyone;
  * two Access applications: the private hostname (allow policy, one-time PIN only), and its
    machine paths (bypass policy: /mcp, OAuth discovery / registration / token / revoke, artifact and
    commit uploads, from the `bypass` lines of deploy/routes.tsv);
  * the tunnel token, handed to the server without being printed: into an AWS SSM SecureString
    (--tunnel-token-ssm) or a mode-600 file (--tunnel-token-file).

The API token (CLOUDFLARE_API_TOKEN) is read from the environment only, sent only to the API, never
printed or written. Permissions it needs: Zone > Zone > Read, Zone > DNS > Edit (the zone);
Account > Cloudflare Tunnel > Edit, Account > Access: Apps and Policies > Edit,
Account > Access: Organizations, Identity Providers, and Groups > Edit (the account).
"""

from __future__ import annotations

import argparse
import json
import os
import re
import stat
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass, field
from pathlib import Path
from typing import Any

API = os.environ.get("CLOUDFLARE_API_BASE", "https://api.cloudflare.com/client/v4").rstrip("/")
HERE = Path(__file__).resolve().parent
ROUTES = HERE.parent / "routes.tsv"
ORIGIN_SERVICE = "http://caddy:8080"
OTP_NAME = "One-time PIN"


class Fail(Exception):
    pass


# ------------------------------------------------------------------------------------- routes


@dataclass
class Routes:
    by_class: dict[str, list[tuple[str, str]]] = field(default_factory=dict)
    bypass: list[str] = field(default_factory=list)


def load_routes(path: Path = ROUTES) -> Routes:
    out = Routes()
    for raw in path.read_text().splitlines():
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        parts = line.split()
        if len(parts) != 3:
            raise Fail(f"{path}: cannot read line {raw!r}")
        cls, method, route = parts
        if cls == "bypass":
            out.bypass.append(route)
        else:
            out.by_class.setdefault(cls, []).append((method, route))
    return out


_META = set(".+*?()[]{}|^$\\")


def _literal(s: str) -> str:
    return "".join("\\" + c if c in _META else c for c in s)


# One path segment of a route parameter: no slash, and neither backslash nor semicolon (which some
# servers treat as separators) so a parameter cannot smuggle a second path.
PARAM = "[^/\\\\;]+"


def route_regex(route: str) -> str:
    parts = re.split(r"(\{[a-z0-9_]+\})", route)
    return "".join(PARAM if p.startswith("{") else _literal(p) for p in parts)


def machine_path_regex(routes: Routes) -> str:
    """The cloudflared ingress `path` (Go RE2) that matches exactly the machine routes."""
    alts = sorted({route_regex(r) for _, r in routes.by_class.get("machine", [])})
    if not alts:
        raise Fail("routes.tsv has no machine routes")
    return "^(?:" + "|".join(alts) + ")$"


# ---------------------------------------------------------------------------------------- API


class Api:
    def __init__(self, token: str, dry_run: bool) -> None:
        self.token = token
        self.dry_run = dry_run
        self.writes: list[str] = []

    def call(self, method: str, path: str, body: Any = None, query: dict[str, Any] | None = None) -> Any:
        url = API + path + ("?" + urllib.parse.urlencode(query) if query else "")
        data = json.dumps(body).encode() if body is not None else None
        req = urllib.request.Request(url, data=data, method=method)
        req.add_header("Authorization", "Bearer " + self.token)
        req.add_header("Content-Type", "application/json")
        req.add_header("User-Agent", "argus-deploy-cloudflare/1")
        try:
            with urllib.request.urlopen(req, timeout=60) as res:
                doc = json.loads(res.read() or b"{}")
        except urllib.error.HTTPError as e:
            try:
                doc = json.loads(e.read() or b"{}")
            except ValueError:
                doc = {}
            errors = "; ".join(f"{x.get('code')}: {x.get('message')}" for x in doc.get("errors", [])) or str(e)
            raise Fail(f"{method} {path} failed ({e.code}): {errors}") from None
        except urllib.error.URLError as e:
            raise Fail(f"{method} {path}: {e.reason}") from None
        if not doc.get("success", False):
            errors = "; ".join(f"{x.get('code')}: {x.get('message')}" for x in doc.get("errors", []))
            raise Fail(f"{method} {path} refused: {errors or doc}")
        return doc

    def get(self, path: str, **query: Any) -> Any:
        return self.call("GET", path, query=query or None)["result"]

    def list(self, path: str, **query: Any) -> list[Any]:
        out: list[Any] = []
        page = 1
        while True:
            doc = self.call("GET", path, query={**query, "page": page, "per_page": 50})
            out.extend(doc.get("result") or [])
            info = doc.get("result_info") or {}
            if page >= int(info.get("total_pages") or 1):
                return out
            page += 1

    def write(self, method: str, path: str, what: str, body: Any = None) -> Any:
        """A change. In `plan` it is only reported; the result is then None."""
        self.writes.append(f"{method} {path}")
        print(("would " if self.dry_run else "") + what)
        if self.dry_run:
            return None
        return self.call(method, path, body)["result"]


# --------------------------------------------------------------------------------------- setup


@dataclass
class Config:
    zone: str
    domain: str
    ingest_domain: str
    origin_ip: str
    emails: list[str]
    label: str
    session: str
    token_file: str | None
    token_ssm: str | None
    aws_profile: str | None
    aws_region: str | None

    @property
    def tunnel_name(self) -> str:
        return f"argus-{self.label}"

    @property
    def app_name(self) -> str:
        return f"Argus {self.domain}"

    @property
    def machine_app_name(self) -> str:
        return f"Argus {self.domain} machine paths"

    @property
    def allow_policy_name(self) -> str:
        return f"Argus {self.domain}: allowed people"

    @property
    def bypass_policy_name(self) -> str:
        return f"Argus {self.domain}: machine clients (Argus credentials)"


def validate(c: Config) -> None:
    host = re.compile(r"^[a-z0-9]([a-z0-9-]*[a-z0-9])?(\.[a-z0-9]([a-z0-9-]*[a-z0-9])?)+$")
    for name, v in (("--zone", c.zone), ("--domain", c.domain), ("--ingest-domain", c.ingest_domain)):
        if not host.match(v):
            raise Fail(f"{name} {v!r} is not a hostname")
    for name, v in (("--domain", c.domain), ("--ingest-domain", c.ingest_domain)):
        if v != c.zone and not v.endswith("." + c.zone):
            raise Fail(f"{name} {v} is not inside the zone {c.zone}")
    if c.domain == c.ingest_domain:
        raise Fail("--domain (private) and --ingest-domain (public) must differ")
    if not re.match(r"^(\d{1,3}\.){3}\d{1,3}$", c.origin_ip) or any(int(x) > 255 for x in c.origin_ip.split(".")):
        raise Fail(f"--origin-ip {c.origin_ip!r} is not an IPv4 address")
    if not c.emails:
        raise Fail("at least one --email (who may open the dashboard)")
    for e in c.emails:
        if not re.match(r"^[^@\s]+@[^@\s]+\.[^@\s]+$", e):
            raise Fail(f"--email {e!r} is not an e-mail address")


def zone_and_account(api: Api, c: Config) -> tuple[str, str]:
    zones = api.list("/zones", name=c.zone)
    if len(zones) != 1:
        raise Fail(f"the API token sees {len(zones)} zones named {c.zone} (Zone > Zone > Read on that zone?)")
    return zones[0]["id"], zones[0]["account"]["id"]


def team_name(api: Api, account: str) -> str:
    try:
        org = api.get(f"/accounts/{account}/access/organizations")
    except Fail as e:
        raise Fail(f"{e}\n  Zero Trust is not set up on this account yet: open the Cloudflare dashboard > Zero Trust once, choose a team name and the Free plan, then run again") from None
    auth = (org or {}).get("auth_domain") or ""
    if not auth.endswith(".cloudflareaccess.com"):
        raise Fail(f"unexpected Zero Trust team domain {auth!r}")
    return auth[: -len(".cloudflareaccess.com")]


def ensure_otp(api: Api, account: str) -> str | None:
    for idp in api.list(f"/accounts/{account}/access/identity_providers"):
        if idp.get("type") == "onetimepin":
            print(f"ok     login method: one-time PIN ({idp['id']})")
            return idp["id"]
    r = api.write("POST", f"/accounts/{account}/access/identity_providers", "create  login method: one-time PIN (a code by e-mail)", {"name": OTP_NAME, "type": "onetimepin", "config": {}})
    return r["id"] if r else None


def ensure_tunnel(api: Api, account: str, c: Config) -> str | None:
    found = [t for t in api.list(f"/accounts/{account}/cfd_tunnel", name=c.tunnel_name, is_deleted="false") if t.get("name") == c.tunnel_name]
    if found:
        print(f"ok     tunnel {c.tunnel_name} ({found[0]['id']})")
        return found[0]["id"]
    r = api.write("POST", f"/accounts/{account}/cfd_tunnel", f"create  tunnel {c.tunnel_name} (configured here, not on the server)", {"name": c.tunnel_name, "config_src": "cloudflare"})
    return r["id"] if r else None


def _same(want: dict[str, Any], have: dict[str, Any]) -> bool:
    return all(have.get(k) == v for k, v in want.items())


def ensure_policy(api: Api, account: str, name: str, body: dict[str, Any]) -> str | None:
    want = {"name": name, **body}
    found = [p for p in api.list(f"/accounts/{account}/access/policies") if p.get("name") == name]
    if found:
        have = found[0]
        if _same(want, have):
            print(f"ok     Access policy {name!r}")
        else:
            api.write("PUT", f"/accounts/{account}/access/policies/{have['id']}", f"update  Access policy {name!r}", want)
        return have["id"]
    r = api.write("POST", f"/accounts/{account}/access/policies", f"create  Access policy {name!r}", want)
    return r["id"] if r else None


def ensure_app(api: Api, account: str, name: str, body: dict[str, Any]) -> tuple[str | None, str | None]:
    want = {"name": name, "type": "self_hosted", **body}
    found = [a for a in api.list(f"/accounts/{account}/access/apps") if a.get("name") == name]
    if found:
        have = found[0]
        comparable = {k: v for k, v in want.items() if k != "policies"}
        policies_have = [p.get("id") if isinstance(p, dict) else p for p in have.get("policies") or []]
        policies_want = [p["id"] for p in want.get("policies", [])]
        if _same(comparable, have) and policies_have == policies_want:
            print(f"ok     Access application {name!r}")
        else:
            r = api.write("PUT", f"/accounts/{account}/access/apps/{have['id']}", f"update  Access application {name!r}", want)
            if r:
                return r["id"], r.get("aud")
        return have["id"], have.get("aud")
    r = api.write("POST", f"/accounts/{account}/access/apps", f"create  Access application {name!r}", want)
    return (r["id"], r.get("aud")) if r else (None, None)


def tunnel_ingress(c: Config, routes: Routes, team: str, aud: str | None) -> dict[str, Any]:
    return {
        "config": {
            "ingress": [
                # Machine routes: their own Argus credential, no Access token (Access bypasses them).
                {"hostname": c.domain, "path": machine_path_regex(routes), "service": ORIGIN_SERVICE},
                # Everything else on the private hostname: only with a valid Access token, checked here
                # too, so a deleted or misconfigured Access application fails closed.
                {"hostname": c.domain, "service": ORIGIN_SERVICE, "originRequest": {"access": {"required": True, "teamName": team, "audTag": [aud or "<aud of the new application>"]}}},
                {"service": "http_status:404"},
            ]
        }
    }


def ensure_tunnel_config(api: Api, account: str, tunnel: str | None, want: dict[str, Any]) -> None:
    if tunnel:
        have = api.get(f"/accounts/{account}/cfd_tunnel/{tunnel}/configurations") or {}
        if (have.get("config") or {}).get("ingress") == want["config"]["ingress"]:
            print("ok     tunnel routes (machine paths open, the rest only with an Access token)")
            return
    api.write("PUT", f"/accounts/{account}/cfd_tunnel/{tunnel or '<new>'}/configurations", "set     tunnel routes: machine paths without Access, everything else only with a valid Access token, other hostnames 404", want)


def ensure_record(api: Api, zone: str, name: str, rtype: str, content: str, proxied: bool, why: str) -> None:
    records = api.list(f"/zones/{zone}/dns_records", name=name)
    same_name = [r for r in records if r.get("name") == name]
    want = {"type": rtype, "name": name, "content": content, "proxied": proxied, "ttl": 1, "comment": f"argus: {why}"}
    mine = [r for r in same_name if r.get("type") == rtype]
    others = [r for r in same_name if r.get("type") != rtype and r.get("type") in ("A", "AAAA", "CNAME")]
    if others:
        listing = ", ".join(f"{r['type']} {r.get('content')}" for r in others)
        raise Fail(f"{name} already has other address records ({listing}); remove them in the Cloudflare dashboard first (nothing was changed for {name})")
    if mine:
        have = mine[0]
        if have.get("content") == content and bool(have.get("proxied")) == proxied:
            print(f"ok     DNS {rtype} {name} -> {content}{' (proxied)' if proxied else ' (DNS only)'}")
            return
        api.write("PUT", f"/zones/{zone}/dns_records/{have['id']}", f"update  DNS {rtype} {name}: {have.get('content')} -> {content}{' (proxied)' if proxied else ' (DNS only)'}", want)
        return
    api.write("POST", f"/zones/{zone}/dns_records", f"create  DNS {rtype} {name} -> {content}{' (proxied)' if proxied else ' (DNS only)'}", want)


def hand_over_token(api: Api, account: str, tunnel: str | None, c: Config) -> None:
    if not (c.token_file or c.token_ssm):
        print("note   tunnel token not handed over (neither --tunnel-token-ssm nor --tunnel-token-file); run again with one of them")
        return
    where = f"SSM parameter {c.token_ssm}" if c.token_ssm else f"file {c.token_file} (mode 600)"
    if api.dry_run or not tunnel:
        print(f"would  put the tunnel token into {where} (never printed)")
        return
    token = api.get(f"/accounts/{account}/cfd_tunnel/{tunnel}/token")
    if not isinstance(token, str) or not token:
        raise Fail("the API returned no tunnel token")
    if c.token_ssm:
        cmd = ["aws", "ssm", "put-parameter", "--name", c.token_ssm, "--type", "SecureString", "--overwrite", "--value", "file:///dev/stdin"]
        if c.aws_profile:
            cmd += ["--profile", c.aws_profile]
        if c.aws_region:
            cmd += ["--region", c.aws_region]
        res = subprocess.run(cmd, input=token.encode(), stdout=subprocess.DEVNULL, stderr=subprocess.PIPE, check=False)
        if res.returncode != 0:
            raise Fail(f"aws ssm put-parameter {c.token_ssm} failed: {res.stderr.decode(errors='replace').strip()[:300]}")
    else:
        path = Path(c.token_file or "")
        fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, stat.S_IRUSR | stat.S_IWUSR)
        try:
            os.fchmod(fd, stat.S_IRUSR | stat.S_IWUSR)
            os.write(fd, token.encode() + b"\n")
        finally:
            os.close(fd)
    print(f"done   tunnel token put into {where} (not shown)")


def apply(api: Api, c: Config, routes: Routes) -> None:
    zone, account = zone_and_account(api, c)
    print(f"zone   {c.zone} ({zone}), account {account}")
    team = team_name(api, account)
    print(f"team   {team}.cloudflareaccess.com")
    otp = ensure_otp(api, account)
    tunnel = ensure_tunnel(api, account, c)
    allow = ensure_policy(api, account, c.allow_policy_name, {"decision": "allow", "include": [{"email": {"email": e}} for e in c.emails]})
    bypass = ensure_policy(api, account, c.bypass_policy_name, {"decision": "bypass", "include": [{"everyone": {}}]})
    app_common = {"session_duration": c.session, "app_launcher_visible": False, "http_only_cookie_attribute": True, "same_site_cookie_attribute": "lax"}
    _, aud = ensure_app(
        api,
        account,
        c.app_name,
        {
            "domain": c.domain,
            "destinations": [{"type": "public", "uri": c.domain}],
            "allowed_idps": [otp or "<one-time PIN>"],
            "auto_redirect_to_identity": True,
            "policies": [{"id": allow or "<allow policy>", "precedence": 1}],
            **app_common,
        },
    )
    ensure_app(
        api,
        account,
        c.machine_app_name,
        {
            "domain": c.domain + routes.bypass[0],
            "destinations": [{"type": "public", "uri": c.domain + p} for p in routes.bypass],
            "policies": [{"id": bypass or "<bypass policy>", "precedence": 1}],
            **app_common,
        },
    )
    ensure_tunnel_config(api, account, tunnel, tunnel_ingress(c, routes, team, aud))
    ensure_record(api, zone, c.domain, "CNAME", f"{tunnel or '<new tunnel id>'}.cfargotunnel.com", True, "private hostname, through the tunnel and Access")
    ensure_record(api, zone, c.ingest_domain, "A", c.origin_ip, False, "public ingest hostname, straight to the origin (Let's Encrypt)")
    hand_over_token(api, account, tunnel, c)
    if api.dry_run:
        print(f"plan: {len(api.writes)} change(s); nothing was changed")
    else:
        print(f"apply: {len(api.writes)} change(s) made")


def teardown(api: Api, c: Config) -> None:
    zone, account = zone_and_account(api, c)
    # The private hostname's record first: from then on it does not resolve at all.
    for name, rtype in ((c.domain, "CNAME"), (c.ingest_domain, "A")):
        for r in api.list(f"/zones/{zone}/dns_records", name=name):
            if r.get("name") == name and r.get("type") == rtype and str(r.get("comment") or "").startswith("argus:"):
                api.write("DELETE", f"/zones/{zone}/dns_records/{r['id']}", f"delete  DNS {rtype} {name}")
    for t in api.list(f"/accounts/{account}/cfd_tunnel", name=c.tunnel_name, is_deleted="false"):
        if t.get("name") == c.tunnel_name:
            api.write("DELETE", f"/accounts/{account}/cfd_tunnel/{t['id']}/connections", f"disconnect tunnel {c.tunnel_name}")
            api.write("DELETE", f"/accounts/{account}/cfd_tunnel/{t['id']}", f"delete  tunnel {c.tunnel_name}")
    for a in api.list(f"/accounts/{account}/access/apps"):
        if a.get("name") in (c.app_name, c.machine_app_name):
            api.write("DELETE", f"/accounts/{account}/access/apps/{a['id']}", f"delete  Access application {a['name']!r}")
    for p in api.list(f"/accounts/{account}/access/policies"):
        if p.get("name") in (c.allow_policy_name, c.bypass_policy_name):
            api.write("DELETE", f"/accounts/{account}/access/policies/{p['id']}", f"delete  Access policy {p['name']!r}")
    print(f"teardown: {len(api.writes)} change(s){' planned' if api.dry_run else ' made'}; the one-time PIN login method and the Zero Trust team stay")


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(prog="setup.sh", description="Cloudflare side of the split Argus deployment (docs/operations.md). Not yet run against Cloudflare: start with `plan`.")
    ap.add_argument("command", choices=["plan", "apply", "teardown", "teardown-plan", "routes"])
    ap.add_argument("--zone")
    ap.add_argument("--domain", help="private hostname (dashboard, API, uploads, /mcp)")
    ap.add_argument("--ingest-domain", help="public ingest hostname (the DSN host)")
    ap.add_argument("--origin-ip", help="the machine's public IPv4 (Elastic IP)")
    ap.add_argument("--email", action="append", default=[], help="who may open the dashboard (repeat for more people)")
    ap.add_argument("--label", help="tunnel name suffix (default: first label of --domain)")
    ap.add_argument("--session", default="24h", help="how long one Access login lasts (default 24h)")
    ap.add_argument("--tunnel-token-ssm", help="put the tunnel token into this AWS SSM SecureString (e.g. /argus/argus-prod/tunnel-token)")
    ap.add_argument("--tunnel-token-file", help="or write it to this file, mode 600 (for install.sh ARGUS_TUNNEL_TOKEN_FILE)")
    ap.add_argument("--aws-profile")
    ap.add_argument("--aws-region")
    a = ap.parse_args(argv)
    routes = load_routes()
    if a.command == "routes":
        print("machine path rule (tunnel):", machine_path_regex(routes))
        print("Access bypass paths:", " ".join(routes.bypass))
        return 0
    missing = [n for n in ("zone", "domain", "ingest_domain", "origin_ip") if not getattr(a, n)]
    if a.command in ("plan", "apply") and not a.email:
        missing.append("email")
    if missing:
        ap.error("missing --" + ", --".join(m.replace("_", "-") for m in missing))
    if a.tunnel_token_ssm and a.tunnel_token_file:
        ap.error("--tunnel-token-ssm or --tunnel-token-file, not both")
    token = os.environ.get("CLOUDFLARE_API_TOKEN", "")
    if not token:
        ap.error("set CLOUDFLARE_API_TOKEN in the environment (it is never printed or written)")
    c = Config(
        zone=a.zone.lower(), domain=a.domain.lower(), ingest_domain=a.ingest_domain.lower(), origin_ip=a.origin_ip,
        emails=sorted({e.strip().lower() for e in a.email}), label=(a.label or a.domain.split(".")[0]).lower(), session=a.session,
        token_file=a.tunnel_token_file, token_ssm=a.tunnel_token_ssm, aws_profile=a.aws_profile, aws_region=a.aws_region,
    )
    try:
        if a.command in ("plan", "apply"):
            validate(c)
            apply(Api(token, dry_run=a.command == "plan"), c, routes)
        else:
            teardown(Api(token, dry_run=a.command == "teardown-plan"), c)
    except Fail as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
