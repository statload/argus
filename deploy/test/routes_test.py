"""The route classes of the split deployment (deploy/routes.tsv) against the server and the proxy:

* every `.route(…)` / `.route_service(…)` in crates/server/src has exactly one class, and routes.tsv
  names no route the server does not serve (the same scan as the isolation inventory, so a new
  route fails here and in crates/e2e/tests/security_isolation.rs until it is classed in both);
* routes.tsv and the isolation inventory list the same routes;
* every machine route lies under an Access bypass path, and nothing else starts with one;
* Caddyfile.split's public @ingest matchers are exactly the ingest class; its @pipeline_* matchers
  (ARGUS_INGEST_PIPELINE=on) are exactly the machine routes under /v1/ plus the pipeline class, per
  method; /metrics and /ready are refused on the private listener; its security headers are those of
  the single-host Caddyfile;
* compose publishes 80/443 only, and only Caddy publishes anything.

    python3 -I deploy/test/routes_test.py
"""

from __future__ import annotations

import re
import sys
import unittest
from pathlib import Path

DEPLOY = Path(__file__).resolve().parent.parent
ROOT = DEPLOY.parent
sys.path.insert(0, str(DEPLOY / "cloudflare"))
import cloudflare  # noqa: E402

METHODS = ["get", "post", "put", "patch", "delete", "options"]


def methods_in(s: str) -> list[str]:
    out = []
    for m in METHODS:
        for hit in re.finditer(rf"{m}\(", s):
            before = s[hit.start() - 1] if hit.start() else ""
            if not (before.isalnum() or before == "_"):
                out.append(m.upper())
    return out


def routes_in_source() -> set[tuple[str, str]]:
    """Mirror of security_isolation.rs::routes_in_source (same mounting rules)."""
    root = ROOT / "crates" / "server" / "src"
    found: set[tuple[str, str]] = set()
    for path in sorted(root.rglob("*.rs")):
        rel = path.relative_to(root).as_posix()
        for line in path.read_text().splitlines():
            for needle, service in ((".route(\"", False), (".route_service(\"", True)):
                rest = line
                while (at := rest.find(needle)) >= 0:
                    after = rest[at + len(needle) :]
                    end = after.index('"')
                    p = after[:end]
                    tail = after[end:]
                    full = p if rel in ("lib.rs", "mcp/oauth.rs", "mcp/mod.rs") or p.startswith("/v1/") else "/api/v1" + p
                    if service:
                        found.add(("*", full))
                    else:
                        nxt = tail.find(".route(")
                        ms = methods_in(tail[: nxt if nxt >= 0 else len(tail)])
                        assert ms, f"no method for {full} in {rel}: {line}"
                        found.update((m, full) for m in ms)
                    rest = after[end:]
    return found


def inventory() -> set[tuple[str, str]]:
    src = (ROOT / "crates" / "e2e" / "tests" / "security_isolation.rs").read_text()
    block = src[src.index("static ROUTES: &[Route] = &[") : src.index("];", src.index("static ROUTES"))]
    return set(re.findall(r'\b[rx]\(\s*"([A-Z*]+)",\s*"([^"]+)"', block))


def classified() -> dict[tuple[str, str], str]:
    routes = cloudflare.load_routes()
    out: dict[tuple[str, str], str] = {}
    for cls, entries in routes.by_class.items():
        for m, p in entries:
            assert (m, p) not in out, f"{m} {p} is listed twice in routes.tsv"
            out[(m, p)] = cls
    return out


class RouteClasses(unittest.TestCase):
    def test_every_served_route_has_one_class(self) -> None:
        source = routes_in_source()
        tsv = classified()
        self.assertGreater(len(source), 80)
        missing = sorted(source - tsv.keys())
        stale = sorted(tsv.keys() - source)
        self.assertEqual(missing, [], "served by crates/server but not classed in deploy/routes.tsv (ingest / machine / pipeline / private / internal)")
        self.assertEqual(stale, [], "listed in deploy/routes.tsv but not served")
        self.assertEqual(set(tsv.values()), {"ingest", "machine", "pipeline", "private", "internal"})

    def test_same_routes_as_the_isolation_inventory(self) -> None:
        self.assertEqual(sorted(inventory() ^ classified().keys()), [])

    def test_bypass_paths_cover_exactly_the_machine_routes(self) -> None:
        routes = cloudflare.load_routes()
        under = lambda p, b: p == b or p.startswith(b.rstrip("/") + "/")  # noqa: E731
        for (m, p), cls in classified().items():
            if cls == "machine":
                self.assertTrue(any(under(p, b) for b in routes.bypass), f"machine route {m} {p} is under no Access bypass path: claude.ai / CI would hit the login")
            else:
                # Conservative: Access may match by string prefix.
                hit = [b for b in routes.bypass if p.startswith(b)]
                self.assertEqual(hit, [], f"{cls} route {m} {p} starts with Access bypass path(s) {hit}")
        # The pages a person signs in on stay behind Access.
        for p in ("/oauth/authorize", "/oauth/consent", "/oauth/login"):
            self.assertIn(classified().get(("GET", p)) or classified().get(("POST", p)), ("private",))

    def test_caddy_ingest_matchers_are_the_ingest_class(self) -> None:
        text = (DEPLOY / "Caddyfile.split").read_text()
        public = text[text.index("{$ARGUS_INGEST_DOMAIN} {") : text.index("http://:{$ARGUS_PRIVATE_PORT")]
        private = text[text.index("http://:{$ARGUS_PRIVATE_PORT") :]
        matchers = re.findall(r"@(ingest\w*) \{\s*path ([^\n]+)\n\s*method ([^\n]+)\n", public)
        self.assertTrue(matchers)
        served = set()
        for name, paths, methods in matchers:
            self.assertIn(f"handle @{name} {{", public)
            served.update((m, p) for p in paths.split() for m in methods.split() if m != "HEAD")
        self.assertEqual(served, {k for k, cls in classified().items() if cls == "ingest"})
        # Everything else on the public hostname is Caddy's own 404.
        self.assertIn("handle {\n\t\trespond 404\n\t}", public)
        internal = sorted(p for (_, p), cls in classified().items() if cls == "internal")
        found = re.search(r"@internal path ([^\n]+)\n\trespond @internal 404", private)
        self.assertTrue(found, "the private listener must refuse the internal routes")
        self.assertEqual(sorted(found.group(1).split()), internal)

    def test_caddy_pipeline_matchers_are_the_pipeline_routes(self) -> None:
        text = (DEPLOY / "Caddyfile.split").read_text()
        public = text[text.index("{$ARGUS_INGEST_DOMAIN} {") : text.index("http://:{$ARGUS_PRIVATE_PORT")]
        blocks = re.findall(r"@(pipeline_\w+) \{\n\t\tpath_regexp `([^`]+)`\n\t\tmethod ([A-Z]+)\n\t\texpression ([^\n]+)\n\t\}", public)
        # What a build pipeline calls with its own key: the uploads (machine routes under /v1/) and
        # the pipeline class. Nothing else of the private API.
        want: dict[str, set[str]] = {}
        for (m, p), cls in classified().items():
            if cls == "pipeline" or (cls == "machine" and p.startswith("/v1/")):
                self.assertNotEqual(m, "*", p)
                want.setdefault(m, set()).add(cloudflare.route_regex(p))
        self.assertEqual(sorted(m for _, _, m, _ in blocks), sorted(want))
        switch = '`"{$ARGUS_INGEST_PIPELINE:off}" == "on" || "{$ARGUS_INGEST_UPLOADS:off}" == "on"`'
        for name, rx, method, expr in blocks:
            self.assertEqual(name, f"pipeline_{method.lower()}")
            self.assertEqual(rx, "^(?:" + "|".join(sorted(want[method])) + ")$", f"@{name} must match exactly the {method} pipeline routes of routes.tsv")
            self.assertEqual(expr, switch, f"@{name} must be off unless ARGUS_INGEST_PIPELINE (or the old ARGUS_INGEST_UPLOADS) is on")
            self.assertIn(f"handle @{name} {{\n\t\treverse_proxy {{$ARGUS_UPSTREAM:server:8787}}\n\t}}", public)
            # The expression is anchored and every parameter is one segment: the route regexes do not
            # match a longer path, another route or a traversal.
            compiled = re.compile(rx)
            fill = lambda p: re.sub(r"\{[a-z0-9_]+\}", "x-1.2", p)  # noqa: E731
            for (m, p), cls in classified().items():
                if m in (method, "*") and cls not in ("pipeline",) and not (cls == "machine" and p.startswith("/v1/")):
                    self.assertIsNone(compiled.match(fill(p)), f"@{name} also matches {cls} {m} {p}")
            for sneaky in ["/api/v1/projects/a/b/canaries", "/api/v1/projects/a;b/canaries", "/api/v1/projects/x/canaries/y/z", "/api/v1/projects/x/monitoring",
                           "/api/v1/projects/x/releases/r/monitoring/z", "/api/v1/projects/x/issues/i/fix-attempts", "/v1/artifact-sets/x/files/y/z", "/api/v1/projects"]:
                self.assertIsNone(compiled.match(sneaky), f"@{name} matches {sneaky}")
        self.assertNotIn("@uploads", public)

    def test_security_headers_equal_the_single_host_caddyfile(self) -> None:
        def headers(text: str) -> list[str]:
            block = re.search(r"\theader \{\n(.*?)\n\t\}", text, re.S)
            assert block, "no header block"
            return [line.strip() for line in block.group(1).splitlines() if line.strip() and not line.strip().startswith("#")]

        self.assertEqual(headers((DEPLOY / "Caddyfile.split").read_text()), headers((DEPLOY / "Caddyfile").read_text()))

    def test_compose_publishes_only_80_and_443_on_caddy(self) -> None:
        text = (DEPLOY / "compose.yaml").read_text()
        services = re.split(r"\n  (?=[a-z]+:\n)", text.split("\nservices:\n", 1)[1].split("\nvolumes:\n", 1)[0])
        published = {s.split(":", 1)[0].strip(): re.findall(r"ports: \[([^\]]*)\]", s) for s in services}
        self.assertEqual({k: v for k, v in published.items() if v}, {"caddy": ['"80:80", "443:443"']})
        self.assertIn("cloudflared", published)
        self.assertNotIn("expose:", text)


if __name__ == "__main__":
    unittest.main()
