"""deploy/cloudflare/setup.sh against a mock of the Cloudflare API v4 (the endpoints it uses, with the
documented request and response shapes): the request sequence of plan / apply / a second apply /
a changed e-mail list / teardown, what the tunnel and Access are told, and that neither the API token
nor the tunnel token is ever printed.

The mock is not Cloudflare: it proves the script's logic and the shapes it sends, not that the real
API accepts them (docs/VERIFICATION.md, "not run against Cloudflare").

    python3 -I deploy/test/cloudflare_test.py
"""

from __future__ import annotations

import json
import os
import re
import stat
import subprocess
import sys
import tempfile
import threading
import unittest
import urllib.parse
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

DEPLOY = Path(__file__).resolve().parent.parent
SETUP = DEPLOY / "cloudflare" / "setup.sh"
PORT = int(os.environ.get("ARGUS_TEST_CF_PORT", "57291"))
API_TOKEN = "cf-test-api-token-" + uuid.uuid4().hex
TUNNEL_TOKEN = "eyJ0dW5uZWwiOiJ0ZXN0In0" + uuid.uuid4().hex
ZONE, ACCOUNT = "zone0001", "acct0001"


class FakeCloudflare:
    def __init__(self) -> None:
        self.log: list[tuple[str, str]] = []
        self.zones = [{"id": ZONE, "name": "example.com", "account": {"id": ACCOUNT}}]
        self.org = {"auth_domain": "argusteam.cloudflareaccess.com", "name": "argusteam"}
        self.idps: list[dict] = [{"id": "idp-google", "type": "google", "name": "Google"}]
        self.tunnels: list[dict] = []
        self.configs: dict[str, dict] = {}
        self.policies: list[dict] = []
        self.apps: list[dict] = []
        self.dns: list[dict] = [{"id": "dns-other", "type": "TXT", "name": "example.com", "content": "v=spf1 -all"}]

    @property
    def writes(self) -> list[tuple[str, str]]:
        return [(m, p) for m, p in self.log if m != "GET"]

    def handle(self, method: str, path: str, query: dict[str, str], body: dict | None) -> tuple[int, dict]:
        self.log.append((method, path))
        ok = lambda result, info=None: (200, {"success": True, "errors": [], "messages": [], "result": result, **({"result_info": info} if info else {})})  # noqa: E731
        missing = (404, {"success": False, "errors": [{"code": 1001, "message": "not found"}], "messages": [], "result": None})
        a = f"/accounts/{ACCOUNT}"
        if method == "GET" and path == "/zones":
            return ok([z for z in self.zones if z["name"] == query.get("name")], {"page": 1, "total_pages": 1})
        if method == "GET" and path == f"{a}/access/organizations":
            return ok(self.org)
        if path == f"{a}/access/identity_providers":
            if method == "GET":
                return ok(self.idps, {"page": 1, "total_pages": 1})
            idp = {"id": "idp-" + uuid.uuid4().hex[:8], **(body or {})}
            self.idps.append(idp)
            return ok(idp)
        if path == f"{a}/cfd_tunnel":
            if method == "GET":
                found = [t for t in self.tunnels if t["name"] == query.get("name", t["name"]) and (query.get("is_deleted") != "false" or not t.get("deleted_at"))]
                return ok(found, {"page": 1, "total_pages": 1})
            assert body and body.get("config_src") == "cloudflare", body
            t = {"id": str(uuid.uuid4()), "name": body["name"], "config_src": "cloudflare"}
            self.tunnels.append(t)
            return ok(t)
        m = re.fullmatch(rf"{a}/cfd_tunnel/([^/]+)(/configurations|/token|/connections)?", path)
        if m:
            tid, sub = m.group(1), m.group(2)
            if not any(t["id"] == tid for t in self.tunnels):
                return missing
            if sub == "/configurations":
                if method == "PUT":
                    self.configs[tid] = body or {}
                return ok({"tunnel_id": tid, "config": (self.configs.get(tid) or {}).get("config")})
            if sub == "/token":
                return ok(TUNNEL_TOKEN)
            if sub == "/connections" and method == "DELETE":
                return ok(None)
            if sub is None and method == "DELETE":
                self.tunnels = [t for t in self.tunnels if t["id"] != tid]
                return ok({"id": tid})
        for coll, base in ((self.policies, f"{a}/access/policies"), (self.apps, f"{a}/access/apps")):
            if path == base:
                if method == "GET":
                    return ok(coll, {"page": 1, "total_pages": 1})
                item = {"id": str(uuid.uuid4()), **(body or {})}
                if coll is self.apps:
                    item["aud"] = uuid.uuid4().hex
                    item["policies"] = [{"id": p["id"], "precedence": p["precedence"], "decision": "x"} for p in body.get("policies", [])]
                coll.append(item)
                return ok(item)
            m = re.fullmatch(rf"{base}/([^/]+)", path)
            if m:
                i = next((x for x in coll if x["id"] == m.group(1)), None)
                if i is None:
                    return missing
                if method == "PUT":
                    keep = {k: i[k] for k in ("id", "aud") if k in i}
                    i.clear()
                    i.update({**(body or {}), **keep})
                    if coll is self.apps:
                        i["policies"] = [{"id": p["id"], "precedence": p["precedence"]} for p in (body or {}).get("policies", [])]
                    return ok(i)
                if method == "DELETE":
                    coll.remove(i)
                    return ok({"id": i["id"]})
        if path == f"/zones/{ZONE}/dns_records":
            if method == "GET":
                return ok([r for r in self.dns if r["name"] == query.get("name", r["name"])], {"page": 1, "total_pages": 1})
            r = {"id": "dns-" + uuid.uuid4().hex[:8], **(body or {})}
            self.dns.append(r)
            return ok(r)
        m = re.fullmatch(rf"/zones/{ZONE}/dns_records/([^/]+)", path)
        if m:
            r = next((x for x in self.dns if x["id"] == m.group(1)), None)
            if r is None:
                return missing
            if method == "PUT":
                r.update(body or {})
                return ok(r)
            if method == "DELETE":
                self.dns.remove(r)
                return ok({"id": r["id"]})
        return (400, {"success": False, "errors": [{"code": 7003, "message": f"mock: no route {method} {path}"}], "messages": [], "result": None})


FAKE = FakeCloudflare()


class Handler(BaseHTTPRequestHandler):
    def _go(self) -> None:
        url = urllib.parse.urlsplit(self.path)
        path = url.path.removeprefix("/client/v4")
        query = dict(urllib.parse.parse_qsl(url.query))
        length = int(self.headers.get("content-length") or 0)
        body = json.loads(self.rfile.read(length)) if length else None
        if self.headers.get("authorization") != f"Bearer {API_TOKEN}":
            status, doc = 403, {"success": False, "errors": [{"code": 10000, "message": "Authentication error"}], "messages": [], "result": None}
        else:
            status, doc = FAKE.handle(self.command, path, query, body)
        data = json.dumps(doc).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    do_GET = do_POST = do_PUT = do_DELETE = do_PATCH = _go

    def log_message(self, *args: object) -> None:
        pass


def run(*args: str, token: str = API_TOKEN) -> subprocess.CompletedProcess[str]:
    env = {**os.environ, "CLOUDFLARE_API_TOKEN": token, "CLOUDFLARE_API_BASE": f"http://127.0.0.1:{PORT}/client/v4"}
    return subprocess.run([str(SETUP), *args], env=env, capture_output=True, text=True, timeout=60, check=False)


class SetupScript(unittest.TestCase):
    server: ThreadingHTTPServer
    tmp: tempfile.TemporaryDirectory[str]

    @classmethod
    def setUpClass(cls) -> None:
        cls.server = ThreadingHTTPServer(("127.0.0.1", PORT), Handler)
        threading.Thread(target=cls.server.serve_forever, daemon=True).start()
        cls.tmp = tempfile.TemporaryDirectory()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.server.shutdown()
        cls.tmp.cleanup()

    def common(self, *emails: str) -> list[str]:
        out = ["--zone", "example.com", "--domain", "argus.example.com", "--ingest-domain", "argus-in.example.com", "--origin-ip", "18.184.191.70", "--tunnel-token-file", f"{self.tmp.name}/tunnel-token"]
        for e in emails or ("owner@example.com",):
            out += ["--email", e]
        return out

    def assert_no_secret(self, r: subprocess.CompletedProcess[str]) -> None:
        for secret in (API_TOKEN, TUNNEL_TOKEN):
            self.assertNotIn(secret, r.stdout + r.stderr)

    def test_sequence(self) -> None:
        sys.path.insert(0, str(DEPLOY / "cloudflare"))
        import cloudflare  # noqa: PLC0415

        routes = cloudflare.load_routes()

        # 1. plan on an empty account reads only.
        r = run("plan", *self.common())
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(FAKE.writes, [])
        self.assertIn("nothing was changed", r.stdout)
        self.assertIn("would create  tunnel argus-argus", r.stdout)
        self.assert_no_secret(r)

        # 2. apply creates everything.
        r = run("apply", *self.common())
        self.assertEqual(r.returncode, 0, r.stderr + r.stdout)
        self.assert_no_secret(r)
        a = f"/accounts/{ACCOUNT}"
        writes = FAKE.writes
        self.assertEqual(
            [w[0] + " " + re.sub(r"[0-9a-f-]{36}", "<id>", w[1]) for w in writes],
            [
                f"POST {a}/access/identity_providers",
                f"POST {a}/cfd_tunnel",
                f"POST {a}/access/policies",
                f"POST {a}/access/policies",
                f"POST {a}/access/apps",
                f"POST {a}/access/apps",
                f"PUT {a}/cfd_tunnel/<id>/configurations",
                f"POST /zones/{ZONE}/dns_records",
                f"POST /zones/{ZONE}/dns_records",
            ],
        )
        (tunnel,) = FAKE.tunnels
        otp = next(i for i in FAKE.idps if i["type"] == "onetimepin")
        allow = next(p for p in FAKE.policies if p["decision"] == "allow")
        bypass = next(p for p in FAKE.policies if p["decision"] == "bypass")
        self.assertEqual(allow["include"], [{"email": {"email": "owner@example.com"}}])
        self.assertEqual(bypass["include"], [{"everyone": {}}])
        app = next(x for x in FAKE.apps if x["domain"] == "argus.example.com")
        machine = next(x for x in FAKE.apps if x is not app)
        self.assertEqual(app["type"], "self_hosted")
        self.assertEqual(app["allowed_idps"], [otp["id"]])
        self.assertTrue(app["auto_redirect_to_identity"])
        self.assertEqual([p["id"] for p in app["policies"]], [allow["id"]])
        self.assertEqual([d["uri"] for d in machine["destinations"]], ["argus.example.com" + p for p in routes.bypass])
        self.assertEqual([p["id"] for p in machine["policies"]], [bypass["id"]])
        # The private app protects the whole hostname, the machine app only the bypass paths.
        self.assertEqual(app["destinations"], [{"type": "public", "uri": "argus.example.com"}])

        ingress = FAKE.configs[tunnel["id"]]["config"]["ingress"]
        self.assertEqual(len(ingress), 3)
        open_rule, guarded, last = ingress
        self.assertEqual((open_rule["hostname"], open_rule["service"]), ("argus.example.com", "http://caddy:8080"))
        self.assertNotIn("originRequest", open_rule)
        self.assertEqual(guarded["hostname"], "argus.example.com")
        self.assertEqual(guarded["originRequest"]["access"], {"required": True, "teamName": "argusteam", "audTag": [app["aud"]]})
        self.assertEqual(last, {"service": "http_status:404"})
        rx = re.compile(open_rule["path"])
        fill = lambda p: re.sub(r"\{[a-z0-9_]+\}", "x-1.2", p)  # noqa: E731
        for _, path in routes.by_class["machine"]:
            self.assertTrue(rx.search(fill(path)), path)
        for cls in ("private", "pipeline", "ingest", "internal"):
            for _, path in routes.by_class[cls]:
                self.assertFalse(rx.search(fill(path)), f"{cls} {path} must need an Access token")
        for sneaky in ["/", "/mcp/x", "/mcpx", "/oauth/authorize", "/oauth/consent", "/v1/releases/a/b/commits", "/v1/artifact-sets/a;b/finalize",
                       "/v1/artifact-sets/a\\..\\api/finalize", "/api/v1/projects", "/v1/artifact-sets/x/files/y/z", "/assets/index.js"]:
            self.assertFalse(rx.search(sneaky), sneaky)

        cname = next(d for d in FAKE.dns if d["name"] == "argus.example.com")
        self.assertEqual((cname["type"], cname["content"], cname["proxied"]), ("CNAME", f"{tunnel['id']}.cfargotunnel.com", True))
        ingest = next(d for d in FAKE.dns if d["name"] == "argus-in.example.com")
        self.assertEqual((ingest["type"], ingest["content"], ingest["proxied"]), ("A", "18.184.191.70", False))
        token_file = Path(self.tmp.name) / "tunnel-token"
        self.assertEqual(token_file.read_text().strip(), TUNNEL_TOKEN)
        self.assertEqual(stat.S_IMODE(token_file.stat().st_mode), 0o600)

        # 3. a second apply changes nothing.
        before = len(FAKE.log)
        r = run("apply", *self.common())
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([w for w in FAKE.log[before:] if w[0] != "GET"], [])
        self.assertIn("apply: 0 change(s)", r.stdout)

        # 4. a second person: only the allow policy changes.
        before = len(FAKE.log)
        r = run("apply", *self.common("owner@example.com", "Second@Example.com"))
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([w for w in FAKE.log[before:] if w[0] != "GET"], [("PUT", f"{a}/access/policies/{allow['id']}")])
        self.assertEqual(next(p for p in FAKE.policies if p["id"] == allow["id"])["include"], [{"email": {"email": "owner@example.com"}}, {"email": {"email": "second@example.com"}}])

        # 5. a wrong API token: refused, nothing printed of it.
        r = run("plan", *self.common(), token="wrong-token-value")
        self.assertEqual(r.returncode, 1)
        self.assertIn("Authentication error", r.stderr)
        self.assertNotIn("wrong-token-value", r.stdout + r.stderr)

        # 6. teardown-plan writes nothing; teardown removes what apply made and nothing else.
        before = len(FAKE.log)
        r = run("teardown-plan", *self.common())
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([w for w in FAKE.log[before:] if w[0] != "GET"], [])
        r = run("teardown", *self.common())
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(FAKE.tunnels, [])
        self.assertEqual(FAKE.apps, [])
        self.assertEqual(FAKE.policies, [])
        self.assertEqual([d["id"] for d in FAKE.dns], ["dns-other"])
        self.assertTrue(any(i["type"] == "onetimepin" for i in FAKE.idps), "the login method stays")
        self.assert_no_secret(r)

    def test_refuses_foreign_records_and_bad_input(self) -> None:
        FAKE.dns.append({"id": "dns-foreign", "type": "A", "name": "argus.example.com", "content": "198.51.100.1", "proxied": False})
        try:
            r = run("plan", *self.common())
            self.assertEqual(r.returncode, 1)
            self.assertIn("already has other address records", r.stderr)
        finally:
            FAKE.dns = [d for d in FAKE.dns if d["id"] != "dns-foreign"]
        r = run("plan", "--zone", "example.com", "--domain", "argus.example.com", "--ingest-domain", "argus.example.com", "--origin-ip", "18.184.191.70", "--email", "o@example.com")
        self.assertEqual(r.returncode, 1)
        self.assertIn("must differ", r.stderr)
        r = run("plan", "--zone", "example.com", "--domain", "argus.other.org", "--ingest-domain", "argus-in.example.com", "--origin-ip", "18.184.191.70", "--email", "o@example.com")
        self.assertEqual(r.returncode, 1)
        self.assertIn("not inside the zone", r.stderr)
        r = run("plan", *self.common(), token="")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("CLOUDFLARE_API_TOKEN", r.stderr)


if __name__ == "__main__":
    unittest.main()
