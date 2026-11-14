"""Stand-in for the Argus server behind Caddy in deploy/test/split_caddy_test.sh: answers every
request with 200 and a JSON line naming what reached it (method, raw path, Host, X-Forwarded-For),
so the test can tell "Caddy passed it on" from "Caddy answered itself".

    python3 -I deploy/test/stub_upstream.py <port>
"""

import json
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer


class Echo(BaseHTTPRequestHandler):
    def _answer(self) -> None:
        length = int(self.headers.get("content-length") or 0)
        if length:
            self.rfile.read(length)
        body = json.dumps(
            {
                "upstream": True,
                "method": self.command,
                "path": self.path,
                "host": self.headers.get("host"),
                "xff": self.headers.get_all("x-forwarded-for") or [],
            }
        ).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(body)))
        self.end_headers()
        if self.command != "HEAD":
            self.wfile.write(body)

    do_GET = do_POST = do_PUT = do_PATCH = do_DELETE = do_OPTIONS = do_HEAD = _answer

    def log_message(self, *args: object) -> None:
        pass


if __name__ == "__main__":
    ThreadingHTTPServer(("127.0.0.1", int(sys.argv[1])), Echo).serve_forever()
