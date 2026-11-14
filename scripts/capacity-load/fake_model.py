#!/usr/bin/env python3
"""A stand-in for the Anthropic Messages API, for triage load in a capacity run (docs/adr/0027).

Answers POST /v1/messages after a fixed latency like a real model call: the first call of a run
asks for one evidence tool (the first tool offered), the next one ends the run with a valid
`no_hypothesis` answer. So every triage run does what a real one does to Argus (a model call, an
evidence read through the API, a second call, the result written) without sending anything
anywhere. Token usage is reported so the budget accounting runs.

Bound to loopback only: Argus accepts a plain-http base URL only on loopback.

  python3 -I scripts/capacity-load/fake_model.py --port 56411 --latency 3
  ARGUS_TRIAGE_ANTHROPIC_API_KEY=fake ARGUS_TRIAGE_ANTHROPIC_BASE_URL=http://127.0.0.1:56411 argus all …
"""
import argparse
import json
import threading
import time
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

CALLS = {"n": 0}
LOCK = threading.Lock()


def answer(body):
    has_results = any(isinstance(m.get("content"), list) and any(isinstance(c, dict) and c.get("type") == "tool_result" for c in m["content"])
                      for m in body.get("messages", []) if m.get("role") == "user")
    tools = body.get("tools") or []
    allow_tools = (body.get("tool_choice") or {}).get("type") != "none"
    if not has_results and tools and allow_tools:
        return {"content": [{"type": "text", "text": "Reading the evidence."},
                            {"type": "tool_use", "id": "toolu_" + uuid.uuid4().hex[:20], "name": tools[0]["name"], "input": {}}],
                "stop_reason": "tool_use"}
    final = {"outcome": "no_hypothesis", "summary": "Capacity load run: a stand-in model, no analysis.", "hypotheses": [],
             "no_hypothesis_reason": "load test"}
    return {"content": [{"type": "text", "text": json.dumps(final)}], "stop_reason": "end_turn"}


class Handler(BaseHTTPRequestHandler):
    latency = 3.0

    def log_message(self, *args):
        pass

    def do_POST(self):
        n = int(self.headers.get("content-length") or 0)
        try:
            body = json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            body = {}
        time.sleep(self.latency)
        reply = answer(body)
        reply.update({"id": "msg_" + uuid.uuid4().hex[:20], "type": "message", "role": "assistant", "model": body.get("model", "fake"),
                      "usage": {"input_tokens": 2000, "output_tokens": 300}})
        with LOCK:
            CALLS["n"] += 1
        data = json.dumps(reply).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("request-id", "req_fake")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        data = json.dumps({"calls": CALLS["n"]}).encode()
        self.send_response(200)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--port", type=int, default=56411)
    ap.add_argument("--latency", type=float, default=3.0, help="seconds per model call")
    a = ap.parse_args()
    Handler.latency = a.latency
    srv = ThreadingHTTPServer(("127.0.0.1", a.port), Handler)
    print(f"fake model on http://127.0.0.1:{a.port} (latency {a.latency} s)", flush=True)
    srv.serve_forever()


if __name__ == "__main__":
    main()
