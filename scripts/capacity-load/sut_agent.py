#!/usr/bin/env python3
"""Measurement helper on the machine under test of a capacity run (scripts/capacity-load/aws.sh).

The load generator runs on another machine so that it takes no CPU from the server it measures; this
answers the three questions only the server's own host can answer, with fixed commands and no input:

  GET  /memory   memory of every container (`docker stats --no-stream`), as {"name": bytes}
  GET  /disk     `df -Pk` of Docker's data root
  POST /backup   one backup now (`/opt/argus/install.sh backup`); answers its size in bytes

For a throwaway test machine only: it listens on the private address, and the security group lets
only the load generator reach it. Nothing it runs depends on the request.

  sudo python3 -I sut_agent.py --bind 10.0.1.23 --port 56490
"""
import argparse
import json
import subprocess
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

UNITS = {"B": 1, "KiB": 1024, "MiB": 1024 ** 2, "GiB": 1024 ** 3, "kB": 1000, "MB": 1000 ** 2, "GB": 1000 ** 3}


def size(s):
    for u in sorted(UNITS, key=len, reverse=True):
        if s.endswith(u):
            try:
                return int(float(s[: -len(u)]) * UNITS[u])
            except ValueError:
                return None
    return None


def run(cmd, timeout=60):
    r = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    return r.returncode, r.stdout, r.stderr


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, code, obj):
        data = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        if self.path == "/memory":
            _, out, _ = run(["docker", "stats", "--no-stream", "--format", "{{.Name}} {{.MemUsage}}"])
            mem = {}
            for line in out.splitlines():
                parts = line.split()
                if len(parts) >= 2:
                    mem[parts[0]] = size(parts[1])
            return self.reply(200, mem)
        if self.path == "/disk":
            _, root, _ = run(["docker", "info", "-f", "{{.DockerRootDir}}"])
            _, out, _ = run(["df", "-Pk", root.strip() or "/var/lib/docker"])
            return self.reply(200, {"df": out})
        self.reply(404, {})

    def do_POST(self):
        if self.path == "/backup":
            code, _, err = run(["/opt/argus/install.sh", "backup"], timeout=7200)
            if code != 0:
                return self.reply(500, {"error": err[-500:]})
            try:
                with open("/var/backups/argus/.last-success") as f:
                    return self.reply(200, {"bytes": int(f.read().split()[2])})
            except (OSError, IndexError, ValueError) as e:
                return self.reply(500, {"error": str(e)})
        self.reply(404, {})


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bind", required=True)
    ap.add_argument("--port", type=int, default=56490)
    a = ap.parse_args()
    ThreadingHTTPServer((a.bind, a.port), Handler).serve_forever()


if __name__ == "__main__":
    main()
