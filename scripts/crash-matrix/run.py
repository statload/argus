#!/usr/bin/env python3
"""G6 crash-capture matrix: runs scripts/crash-matrix/matrix.json on one device and checks Argus.

Entry points: scripts/ios-crash-matrix.sh (booted iOS simulator or a physical iPhone) and
scripts/android-crash-matrix.sh (an emulator or a phone on adb). This script:

  * picks the configurations of the matrix whose build (Rust core off / on) is the installed one;
  * per configuration: reinstalls the app (fresh data), runs every scenario's steps — app launches
    with ARGUS_SCENARIO + ARGUS_CONFIG, network modes of its own test proxy, host actions;
  * attributes server events to scenarios by time window (scenarios run one after another and each
    ends with a delivering launch), reads them from Postgres (observations are not listed by the
    API) and from the API (symbolicated frames, operations);
  * writes a machine-readable result file and a human table.

Env: ARGUS_URL (Argus, e.g. http://127.0.0.1:8796), ARGUS_API_KEY (read key), ARGUS_PROJECT,
ARGUS_DATABASE_URL (the server's Postgres), EXPO_PUBLIC_ARGUS_DSN (the DSN the app was built with:
its port is the proxy port this script listens on). iOS: SIM_UDID (default: booted). Android:
ANDROID_HOME, ANDROID_SERIAL (default: the only device). Optional: ARGUS_WAIT_FACTOR (stretches
every wait), CRASH_MATRIX_OUT (result directory, default .dev/crash-matrix).
"""
from __future__ import annotations

import argparse
import gzip
import http.client
import http.server
import json
import os
import pathlib
import plistlib
import re
import shlex
import socket
import socketserver
import subprocess
import sys
import threading
import time
import urllib.parse
import urllib.request
from datetime import datetime, timezone

ROOT = pathlib.Path(__file__).resolve().parent.parent.parent
APP = ROOT / "examples" / "rn-expo"
MATRIX = pathlib.Path(__file__).resolve().parent / "matrix.json"
BUNDLE = "dev.argus.example.rn"
PSQL = os.environ.get("PSQL") or next((p for p in ("/opt/homebrew/opt/postgresql@18/bin/psql", "/usr/local/bin/psql") if os.path.exists(p)), "psql")


def now() -> float:
    return time.time()


def iso(t: float) -> str:
    return datetime.fromtimestamp(t, timezone.utc).isoformat()


def log(msg: str) -> None:
    print(f"{datetime.now().strftime('%H:%M:%S')} {msg}", flush=True)


# ------------------------------------------------------------------------------------- test proxy


class Proxy:
    """Forwards the app's ingest to Argus; the network mode decides what the app experiences.

    online: forwarded. offline: the connection is reset, nothing reaches Argus. drop_acks: forwarded
    and committed, the response is thrown away (reset). hold: forwarded and committed, the response
    is held back for `hold_s` (the app is killed meanwhile). flaky: every second request is reset
    before it reaches Argus.
    """

    def __init__(self, listen: int, upstream: int):
        self.listen, self.upstream = listen, upstream
        self.mode = "online"
        self.hold_s = 25.0
        self.n = 0
        self.entries: list[dict] = []
        self.lock = threading.Lock()
        proxy = self

        class Handler(http.server.BaseHTTPRequestHandler):
            protocol_version = "HTTP/1.1"

            def log_message(self, *a):  # quiet
                pass

            def _reset(self):
                try:
                    self.connection.setsockopt(socket.SOL_SOCKET, socket.SO_LINGER, b"\x01\x00\x00\x00\x00\x00\x00\x00")
                except OSError:
                    pass
                self.close_connection = True
                try:
                    self.connection.close()
                except OSError:
                    pass

            def _handle(self):
                length = int(self.headers.get("content-length") or 0)
                body = self.rfile.read(length) if length else b""
                with proxy.lock:
                    proxy.n += 1
                    n, mode = proxy.n, proxy.mode
                ingest = self.path.startswith("/v1/events") and self.command == "POST"
                ids, kinds = proxy.event_ids(body, self.headers.get("content-encoding")) if ingest else ([], [])
                if mode == "hold" and "crash" not in kinds:
                    mode = "online"  # hold only the upload of a crash report: that is the send being killed
                entry = {"t": now(), "mode": mode, "path": self.path.split("?")[0], "ids": ids, "kinds": kinds, "outcome": None, "statuses": {}}
                cap = os.environ.get("CRASH_MATRIX_CAPTURE_DIR")
                if ingest and cap:
                    # What the SDK really sent (for wire-compat fixtures): the batch as it left the app.
                    try:
                        raw = gzip.decompress(body) if "gzip" in (self.headers.get("content-encoding") or "") else body
                        pathlib.Path(cap).mkdir(parents=True, exist_ok=True)
                        (pathlib.Path(cap) / f"batch-{n:04d}-{int(entry['t'] * 1000)}.json").write_bytes(raw)
                    except Exception:
                        pass
                if ingest and (mode == "offline" or (mode == "flaky" and n % 2 == 1)):
                    entry["outcome"] = "reset_before_upstream"
                    proxy.record(entry)
                    return self._reset()
                try:
                    conn = http.client.HTTPConnection("127.0.0.1", proxy.upstream, timeout=30)
                    headers = {k: v for k, v in self.headers.items() if k.lower() not in ("host", "connection")}
                    conn.request(self.command, self.path, body=body or None, headers=headers)
                    res = conn.getresponse()
                    data = res.read()
                    status, rheaders = res.status, res.getheaders()
                    conn.close()
                except Exception as e:  # upstream down
                    entry["outcome"] = f"upstream_error {e}"
                    proxy.record(entry)
                    self.send_response(502)
                    self.send_header("content-length", "0")
                    self.end_headers()
                    return
                if ingest:
                    entry["http"] = status
                    entry["statuses"] = proxy.statuses(data)
                if ingest and mode == "drop_acks":
                    entry["outcome"] = "committed_response_dropped"
                    proxy.record(entry)
                    return self._reset()
                if ingest and mode == "hold":
                    entry["outcome"] = "committed_response_held"
                    proxy.record(entry)
                    time.sleep(proxy.hold_s)
                    return self._reset()
                entry["outcome"] = "delivered" if ingest else "passthrough"
                if ingest:
                    proxy.record(entry)
                self.send_response(status)
                for k, v in rheaders:
                    if k.lower() not in ("transfer-encoding", "connection", "content-length"):
                        self.send_header(k, v)
                self.send_header("content-length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

            do_POST = _handle
            do_GET = _handle
            do_OPTIONS = _handle

        class Server(socketserver.ThreadingMixIn, http.server.HTTPServer):
            daemon_threads = True
            allow_reuse_address = True

        self.server = Server(("127.0.0.1", listen), Handler)
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    @staticmethod
    def event_ids(body: bytes, encoding: str | None) -> tuple[list[str], list[str]]:
        try:
            if encoding and "gzip" in encoding:
                body = gzip.decompress(body)
            batch = json.loads(body)
            events = [e for e in batch.get("events", []) if isinstance(e, dict)]
            kind = (batch.get("defaults") or {}).get("kind")
            return [e.get("event_id") for e in events], [e.get("kind") or kind for e in events]
        except Exception:
            return [], []

    @staticmethod
    def statuses(data: bytes) -> dict:
        try:
            doc = json.loads(data)
            return {r.get("event_id"): r.get("status") for r in doc.get("results", []) if isinstance(r, dict)}
        except Exception:
            return {}

    def record(self, entry: dict) -> None:
        with self.lock:
            self.entries.append(entry)

    def set(self, mode: str) -> None:
        with self.lock:
            self.mode, self.n = mode, 0
        log(f"  network → {mode}")

    def close(self) -> None:
        self.server.shutdown()
        self.server.server_close()


# ------------------------------------------------------------------------------------- devices


def sh(cmd: list[str] | str, check=True, capture=True, timeout=120, env=None) -> str:
    res = subprocess.run(cmd, shell=isinstance(cmd, str), check=False, capture_output=capture, text=True, timeout=timeout, env=env)
    if check and res.returncode != 0:
        raise RuntimeError(f"{cmd!r} failed ({res.returncode}): {res.stderr.strip()[:400]}")
    return (res.stdout or "") if capture else ""


class Ios:
    platform = "ios"

    def __init__(self, app_path: str | None):
        self.udid = os.environ.get("SIM_UDID") or "booted"
        self.app_path = app_path or str(APP / "ios/build/Build/Products/Release-iphonesimulator/ArgusRNExample.app")
        self.api = None
        self.physical = False

    def describe(self) -> dict:
        info = json.loads(sh(["xcrun", "simctl", "list", "devices", "--json"]))
        for runtime, devices in info["devices"].items():
            for d in devices:
                if d["udid"] == self.udid or (self.udid == "booted" and d["state"] == "Booted"):
                    return {"class": "ios-simulator", "model": d["name"], "os": runtime.rsplit(".", 1)[-1], "udid": d["udid"]}
        return {"class": "ios-simulator"}

    def build_core(self) -> bool:
        with open(os.path.join(self.app_path, "Info.plist"), "rb") as f:
            return bool(plistlib.load(f).get("ArgusRustCoreEnabled", False))

    def artifact_set_id(self) -> str | None:
        with open(os.path.join(self.app_path, "Info.plist"), "rb") as f:
            return plistlib.load(f).get("ArgusArtifactSetId")

    def install_fresh(self) -> None:
        self.terminate()
        sh(["xcrun", "simctl", "uninstall", self.udid, BUNDLE], check=False)
        sh(["xcrun", "simctl", "install", self.udid, self.app_path])

    def reinstall(self) -> None:
        sh(["xcrun", "simctl", "install", self.udid, self.app_path])

    def launch(self, scenario: str, config: str) -> None:
        env = dict(os.environ, SIMCTL_CHILD_ARGUS_SCENARIO=scenario, SIMCTL_CHILD_ARGUS_CONFIG=config)
        # SpringBoard refuses a launch for a moment after an install or a crash: retry.
        for attempt in range(6):
            try:
                sh(["xcrun", "simctl", "launch", self.udid, BUNDLE], env=env)
                return
            except RuntimeError as e:
                if "did launch, but has since exited or crashed" in str(e):
                    return  # a launch that dies early (crash scenarios, pre-JS crash) did launch
                if attempt == 5:
                    raise
                time.sleep(3)

    def terminate(self) -> None:
        sh(["xcrun", "simctl", "terminate", self.udid, BUNDLE], check=False)

    def sigkill(self) -> None:
        # Simulator apps are host processes; the container path names this device only.
        container = sh(["xcrun", "simctl", "get_app_container", self.udid, BUNDLE]).strip()
        sh(f"pkill -9 -f {shlex.quote(container + '/ArgusRNExample')}", check=False)

    def data_dir(self) -> pathlib.Path:
        return pathlib.Path(sh(["xcrun", "simctl", "get_app_container", self.udid, BUNDLE, "data"]).strip())

    def local_reports(self) -> dict:
        """What is still stored on the device: crash reports and crash events in the core queue."""
        try:
            root = self.data_dir() / "Library/Application Support/argus"
        except RuntimeError:
            return {"reports": None}
        reports = list((root / "kscrash/Reports").glob("*.json")) if (root / "kscrash/Reports").is_dir() else []
        out = {"reports": len(reports)}
        q = root / "core/queue.log"
        if q.is_file():
            out["core_crash_records"] = core_crash_records(q.read_bytes())
        return out

    def anr_close(self) -> None:
        # iOS has no ANR dialog and the simulator no watchdog: the blocked app is simply left
        # alone for as long as Android would need, then the next launch terminates it.
        log("  (iOS: no ANR mechanism; the main thread stays blocked)")
        time.sleep(30)


class Android:
    platform = "android"

    def __init__(self, apk: str | None):
        self.adb = [os.path.join(os.environ.get("ANDROID_HOME", ""), "platform-tools", "adb")]
        if os.environ.get("ANDROID_SERIAL"):
            self.adb += ["-s", os.environ["ANDROID_SERIAL"]]
        self.apk = apk or str(APP / "android/app/build/outputs/apk/release/app-release.apk")
        self.api = int(self.shell("getprop ro.build.version.sdk").strip() or 0)
        self.physical = self.shell("getprop ro.kernel.qemu").strip() != "1" and "emulator" not in self.serial()
        self.rooted = False

    def serial(self) -> str:
        return sh(self.adb + ["get-serialno"]).strip()

    def shell(self, cmd: str, check=False) -> str:
        return sh(self.adb + ["shell", cmd], check=check)

    def describe(self) -> dict:
        p = lambda k: self.shell(f"getprop {k}").strip()
        return {"class": "android-device" if self.physical else "android-emulator", "manufacturer": p("ro.product.manufacturer"), "model": p("ro.product.model"),
                "os": f"Android {p('ro.build.version.release')} (API {self.api})", "serial": self.serial()}

    def build_core(self) -> bool:
        if os.environ.get("ARGUS_BUILD_CORE") in ("on", "off"):
            return os.environ["ARGUS_BUILD_CORE"] == "on"
        props = APP / "android/gradle.properties"
        return props.is_file() and re.search(r"^argus\.rustCore\s*=\s*true", props.read_text(), re.M) is not None

    def artifact_set_id(self) -> str | None:
        rec = APP / ".argus/builds/android.json"
        if rec.is_file():
            return json.loads(rec.read_text()).get("artifact_set_id") or json.loads(rec.read_text()).get("setId")
        return None

    def reverse(self, *ports: int) -> None:
        for port in ports:
            sh(self.adb + ["reverse", f"tcp:{port}", f"tcp:{port}"])

    def install_fresh(self) -> None:
        sh(self.adb + ["uninstall", BUNDLE], check=False)
        self._install()

    def reinstall(self) -> None:
        self._install()

    def _install(self) -> None:
        """`adb install`; on a phone, Play Protect holds an unknown APK until its dialog is answered
        ("Send app for a security check?"): scripts/android-play-protect.py answers it for this app."""
        watcher = None
        if self.physical:
            watcher = subprocess.Popen([sys.executable, str(ROOT / "scripts/android-play-protect.py"), self.serial(), "--seconds", "300"])
        try:
            sh(self.adb + ["install", "-r", self.apk], timeout=300)
        finally:
            if watcher:
                watcher.terminate()

    def launch(self, scenario: str, config: str) -> None:
        self.shell(f"am start -n {BUNDLE}/.MainActivity --es ARGUS_SCENARIO {shlex.quote(scenario)} --es ARGUS_CONFIG {shlex.quote(config)}")

    def terminate(self) -> None:
        if self.physical:
            self.close_crash_dialog()
        self.shell(f"am force-stop {BUNDLE}")

    def focus(self) -> str:
        return self.shell("dumpsys window | grep mCurrentFocus").strip()

    def screen_usable(self) -> bool:
        """A phone must be awake and unlocked: the harness never unlocks one."""
        power = self.shell("dumpsys power | grep mWakefulness=")
        keyguard = self.shell("dumpsys window | grep isKeyguardShowing")
        return "Awake" in power and "isKeyguardShowing=true" not in keyguard

    def tap_in_app(self, x: int, y: int) -> bool:
        """Input into the blocked app — only while this app's own activity has the focus, so a
        fixed coordinate can never land on anything else on a phone."""
        if not self.physical:
            self.shell(f"input tap {x} {y}")
            return True
        if f"{BUNDLE}/" not in self.focus() or not self.screen_usable():
            return False
        self.shell(f"input tap {x} {y}")
        return True

    def dialog_button(self, window_title: str, button_id: str, label: str) -> tuple[int, int] | None:
        """The centre of a system dialog's button, found in a uiautomator dump — only when the
        focused window is that dialog FOR THIS APP (AOSP and One UI name it the same:
        "Application Error: <pkg>" / "Application Not Responding: <pkg>"). Matched by the AOSP
        resource id (android:id/aerr_close, kept by Samsung) or, failing that, its label."""
        if f"{window_title}: {BUNDLE}" not in self.focus():
            return None
        self.shell("uiautomator dump /sdcard/argus-ui.xml >/dev/null 2>&1")
        xml = self.shell("cat /sdcard/argus-ui.xml")
        for node in re.findall(r"<node [^>]*>", xml):
            if f'resource-id="{button_id}"' in node or f'text="{label}"' in node:
                if 'package="android"' not in node:
                    continue  # the dialog is drawn by the system; never a button of another app
                m = re.search(r'bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"', node)
                if m:
                    x1, y1, x2, y2 = map(int, m.groups())
                    return (x1 + x2) // 2, (y1 + y2) // 2
        return None

    def close_crash_dialog(self) -> bool:
        """A phone shows "<app> has stopped / keeps stopping" after a crash, and the crashed process
        stays alive until it is answered. A force-stop in that state makes the OS record the exit as
        USER_REQUESTED instead of CRASH — so the exit record no longer says the app crashed. A user
        taps "Close app": so does the harness (only for this app's dialog), and waits for the exit."""
        at = self.dialog_button("Application Error", "android:id/aerr_close", "Close app")
        if not at:
            return False
        self.shell(f"input tap {at[0]} {at[1]}")
        deadline = now() + 10
        while now() < deadline and self.shell(f"pidof {BUNDLE}").strip():
            time.sleep(0.5)
        log("  crash dialog answered: Close app")
        return True

    def root(self) -> bool:
        if not self.rooted and not self.physical:
            sh(self.adb + ["root"], check=False)
            time.sleep(2)
            sh(self.adb + ["wait-for-device"], check=False)
            self.rooted = self.shell("id -u").strip() == "0"
        return self.rooted

    def sigkill(self) -> None:
        if not self.root():
            raise RuntimeError("SIGKILL needs adb root")
        pid = self.shell(f"pidof {BUNDLE}").strip()
        if pid:
            self.shell(f"kill -9 {pid}")

    def local_reports(self) -> dict:
        if not self.root():
            return {"reports": None}
        base = f"/data/user/0/{BUNDLE}/no_backup/argus"
        uncaught = [l for l in self.shell(f"find {base}/runs -name uncaught.rec -size +0c 2>/dev/null").split() if l]
        pending = [l for l in self.shell(f"ls {base}/exit/pending 2>/dev/null").split() if l.endswith(".json")]
        out = {"reports": len(uncaught) + len(pending), "uncaught": len(uncaught), "exit_pending": len(pending)}
        q = subprocess.run(self.adb + ["exec-out", f"cat {base}/core/queue.log 2>/dev/null"], capture_output=True, timeout=60).stdout
        if q:
            out["core_crash_records"] = core_crash_records(q)
        return out

    def anr_close(self) -> None:
        """Input while the main thread is blocked → ANR → the system kills the app (REASON_ANR).

        Emulator: with `hide_error_dialogs` the system kills an ANR'd app itself instead of showing
        the dialog (AppErrors: no dialog → kill at the user's request), which is deterministic. A
        phone keeps its settings: the dialog is answered with 'Close app' instead."""
        time.sleep(6)  # the scenario blocks the main thread once the JS bundle ran
        if not self.physical:
            before = self.shell("settings get global hide_error_dialogs").strip()
            self.shell("settings put global hide_error_dialogs 1")
            for _ in range(3):
                self.shell("input tap 540 1200")
                time.sleep(1.0)
            time.sleep(15)
            self.shell(f"settings put global hide_error_dialogs {before if before in ('0', '1') else 0}")
            log("  ANR: input sent, the system ended the app (dialogs hidden on this emulator)")
            return
        size = re.search(r"(\d+)x(\d+)", self.shell("wm size"))
        x, y = (int(size.group(1)) // 2, int(size.group(2)) // 2) if size else (540, 1200)
        sent = 0
        for _ in range(4):
            sent += self.tap_in_app(x, y)
            time.sleep(1.0)
        if not sent:
            raise RuntimeError(f"ANR: the app did not have the focus, no input sent ({self.focus()})")
        deadline = now() + 25
        while now() < deadline:
            at = self.dialog_button("Application Not Responding", "android:id/aerr_close", "Close app")
            if at:
                self.shell(f"input tap {at[0]} {at[1]}")
                log("  ANR dialog answered: Close app")
                time.sleep(3)
                return
            time.sleep(2)
        raise RuntimeError(f"no ANR dialog appeared (focus: {self.focus()})")


def core_crash_records(data: bytes) -> int:
    """Crash events still in the Rust core's queue file (independent reader, see mobile-core-queue-dump.py)."""
    import tempfile
    try:
        with tempfile.NamedTemporaryFile(suffix=".log", delete=False) as tmp:
            tmp.write(data)
        res = subprocess.run([sys.executable, str(ROOT / "scripts/mobile-core-queue-dump.py"), tmp.name], capture_output=True, timeout=60)
        os.unlink(tmp.name)
        if res.returncode != 0:
            return -1
        return sum(1 for l in res.stdout.decode().splitlines() if l.strip() and json.loads(l).get("kind") == "crash")
    except Exception:
        return -1


# ------------------------------------------------------------------------------------- server


class Server:
    def __init__(self):
        self.base = os.environ["ARGUS_URL"].rstrip("/")
        self.key = os.environ["ARGUS_API_KEY"]
        self.project = os.environ["ARGUS_PROJECT"]
        self.db = os.environ["ARGUS_DATABASE_URL"]

    def get(self, path: str):
        req = urllib.request.Request(f"{self.base}/api/v1/projects/{self.project}{path}", headers={"authorization": f"Bearer {self.key}"})
        return json.load(urllib.request.urlopen(req, timeout=30))

    def sql(self, query: str) -> list:
        out = sh([PSQL, self.db, "-At", "-v", "ON_ERROR_STOP=1", "-c", f"SELECT COALESCE(json_agg(t), '[]') FROM ({query}) t"])
        return json.loads(out.strip() or "[]")

    def project_id(self) -> str:
        rows = self.sql(f"SELECT id FROM projects WHERE slug = '{self.project}'")
        return rows[0]["id"]

    def settle(self, timeout=90) -> None:
        """Waits until the worker has no queued / running job for this project."""
        pid = self.project_id()
        deadline = now() + timeout
        while now() < deadline:
            rows = self.sql(f"SELECT count(*) AS n FROM jobs WHERE project_id = '{pid}' AND state IN ('queued', 'running') AND kind = 'process_event'")
            if rows[0]["n"] == 0:
                return
            time.sleep(2)
        log("  (worker did not settle in time)")

    def events_between(self, t0: float, t1: float) -> list:
        pid = self.project_id()
        return self.sql(
            "SELECT e.event_id, e.kind, e.received_at, e.issue_id, e.symbolication_status, e.subject_id, e.derived, e.payload, i.title AS issue_title "
            f"FROM error_events e LEFT JOIN issues i ON i.id = e.issue_id WHERE e.project_id = '{pid}' "
            f"AND e.received_at >= '{iso(t0)}' AND e.received_at < '{iso(t1)}' ORDER BY e.received_at")

    def all_events_count(self, t0: float, t1: float) -> int:
        pid = self.project_id()
        return self.sql(f"SELECT count(*) AS n FROM events WHERE project_id = '{pid}' AND received_at >= '{iso(t0)}' AND received_at < '{iso(t1)}'")[0]["n"]

    def health_reports(self, t0: float, t1: float) -> list:
        """`example.health` events the example sends after each scenario launch (its SDK health)."""
        pid = self.project_id()
        rows = self.sql(f"SELECT payload->'attributes' AS a FROM events WHERE project_id = '{pid}' AND name = 'example.health' "
                        f"AND received_at >= '{iso(t0)}' AND received_at < '{iso(t1)}' ORDER BY received_at")
        return [r["a"] for r in rows]

    def event(self, event_id: str) -> dict:
        return self.get(f"/events/{event_id}")["data"]


# ------------------------------------------------------------------------------------- matrix


def load_matrix() -> dict:
    return json.loads(MATRIX.read_text())


def line_of(rel: str, needle: str, nth: int = 1) -> int:
    hits = [n for n, l in enumerate((APP / rel).read_text().splitlines(), 1) if needle in l]
    if len(hits) < nth:
        raise SystemExit(f"example changed: {needle!r} not found {nth}x in {rel}")
    return hits[nth - 1]


def support_cell(matrix: dict, scenario: str, platform: str, build: str, storage: str, api: int | None, physical: bool, native_path: str | None = None) -> str | None:
    for s in matrix["support"]:
        if "native_path" in s and s["native_path"] != native_path:
            continue
        if s["scenario"] != scenario:
            continue
        if "platform" in s and s["platform"] != platform:
            continue
        if "build" in s and s["build"] != build:
            continue
        if "storage" in s and s["storage"] != storage:
            continue
        if "api_below" in s and (platform != "android" or api is None or api >= s["api_below"]):
            continue
        if "device" in s and not (s["device"] == "physical" and physical):
            continue
        return s["cell"] if s.get("run", True) else "not_supported_unrun:" + s["cell"].split(":", 1)[1]
    return None


def platform_expect(sc: dict, platform: str) -> dict:
    e = dict(sc["expect"])
    over = e.pop("platform", {}).get(platform)
    if over:
        e.update(over)
        if over.get("captured"):
            e.pop("reason", None)
    return e


def config_string(cfg: dict, overrides: dict, env: str) -> str:
    c = {"env": env, "hook": {"present": "1", "absent": "0", "drops_crashes": "drop"}[cfg["before_send"]], "consent": cfg["consent"]}
    if os.environ.get("CRASH_MATRIX_LAUNCH_DSN"):
        # An installed build made for another project (e.g. the full-stack matrix's): its DSN is
        # replaced per launch (src/argus.ts `dsn=`), so the matrix proxy still sees every upload.
        c["dsn"] = os.environ["CRASH_MATRIX_LAUNCH_DSN"]
    if cfg["storage"] in ("sqlite", "mmkv"):
        c["storage"] = cfg["storage"]
    if cfg.get("recorder_store") == "off":
        c["recorder"] = "0"
    c.update(overrides)
    return ",".join(f"{k}={v}" for k, v in c.items() if v is not None)


class Run:
    def __init__(self, device, server: Server, proxy: Proxy, factor: float):
        self.d, self.s, self.p, self.f = device, server, proxy, factor

    def step(self, st: dict, cfg: dict, sc: dict, env: str, marks: dict) -> None:
        if "network" in st:
            self.p.set(st["network"])
            marks.setdefault("network", []).append((now(), st["network"]))
        if st.get("kill"):
            self.d.terminate()
            log("  app killed")
        if "host" in st:
            log(f"  host: {st['host']}")
            getattr(self.d, {"sigkill": "sigkill", "reinstall": "reinstall", "anr_close": "anr_close"}[st["host"]])()
        if "launch" in st:
            overrides = {**sc.get("config", {}), **st.get("config", {})}
            self.d.terminate()
            time.sleep(1)
            marks.setdefault("launches", []).append((now(), st["launch"]))
            log(f"  launch {st['launch']}")
            before = self.d.local_reports().get("reports") if st.get("dies") else None
            self.d.launch(st["launch"], config_string(cfg, overrides, env))
            time.sleep(st.get("wait", 10) * self.f)
            if st.get("dies") and before is not None:
                after = self.d.local_reports().get("reports")
                if after is not None and after <= before:
                    # A slow launch of the arming step can leave nothing armed: say so instead of
                    # reporting a lost crash.
                    marks.setdefault("harness", []).append(f"launch {st['launch']} was expected to crash but left no new report")
                    log(f"  HARNESS: {st['launch']} did not crash")


# ------------------------------------------------------------------------------------- checks


def google_retrace(ev: dict):
    """Android: Argus' retraced Java stack must equal Google's `retrace` on the same build's mapping."""
    import glob
    import tempfile
    retrace = glob.glob(os.path.join(os.environ.get("ANDROID_HOME", "/nonexistent"), "cmdline-tools", "*", "bin", "retrace"))
    mapping = APP / "android/app/build/outputs/mapping/release/mapping.txt"
    payload = ((ev.get("raw") or {}).get("report") or {}).get("payload") or {}
    if not (retrace and mapping.exists() and os.environ.get("JAVA_HOME") and payload.get("exceptions")):
        return None
    lines = []
    for n, e in enumerate(payload["exceptions"]):
        lines.append(("Caused by: " if n else "") + f"{e['class']}: {e.get('message', '')}")
        lines += [f"\tat {f['class']}.{f['method']}({f.get('file', 'Unknown Source')}:{f.get('line', 0)})" for f in e["frames"]]
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as tmp:
        tmp.write("\n".join(lines) + "\n")
    env = dict(os.environ, PATH=os.environ["JAVA_HOME"] + "/bin:" + os.environ["PATH"])
    ref = [l.rstrip() for l in subprocess.run([retrace[0], str(mapping), tmp.name], capture_output=True, text=True, env=env).stdout.splitlines() if l.strip()]
    os.unlink(tmp.name)
    ours = []
    for n, e in enumerate((ev.get("derived") or {}).get("exceptions", [])):
        ours.append(("Caused by: " if n else "") + f"{e['type']}: {e.get('message', '')}")
        ours += [f"\tat {f.get('module')}.{f.get('function')}({f.get('file')}:{f.get('line') or -2})" for f in e["frames"]]
    diff = next(((a, b) for a, b in zip(ours, ref) if a != b), None)
    return ours == ref, (f"{len(ref)} lines equal" if ours == ref else f"first difference: ours={diff[0] if diff else len(ours)!r} retrace={diff[1] if diff else len(ref)!r}")


def frames(ev: dict) -> list:
    return [f for e in (ev.get("derived") or {}).get("exceptions", []) for f in e.get("frames", [])]


def text_of(row: dict) -> str:
    d = row.get("derived") or {}
    exc = d.get("exceptions") or [{}]
    return " ".join(str(x) for x in (row.get("issue_title"), exc[0].get("type"), exc[0].get("message")) if x)


def classification(row: dict) -> str | None:
    return ((row.get("derived") or {}).get("crash") or {}).get("classification")


def is_native(row: dict) -> bool:
    return row["kind"] == "crash"


def wraps_js(row: dict) -> bool:
    t = (((row.get("derived") or {}).get("exceptions") or [{}])[0].get("type") or "")
    return t.startswith("RCTFatalException") or t == "com.facebook.react.common.JavascriptException"


def check_cell(ctx: dict, matrix: dict, sc: dict, cfg: dict, expect: dict, rows: list, marks: dict, device, server: Server, proxy: Proxy, t0: float, t1: float) -> dict:
    platform = device.platform
    failures: list[str] = []
    notes: list[str] = []

    def need(cond, what):
        if not cond:
            failures.append(what)
        return bool(cond)

    counted = [r for r in rows if r["issue_id"]]
    crash_issues = [r for r in counted if r["kind"] == "crash" and classification(r) == "crash"]
    observed = sorted({f"{r['kind']}:{classification(r) or '-'}:{((r.get('derived') or {}).get('crash') or {}).get('exit_reason') or '-'}" for r in rows})

    def matching(spec: dict) -> list:
        out = []
        for r in rows:
            if spec.get("kind") and r["kind"] != spec["kind"]:
                continue
            if spec.get("title") and spec["title"] not in text_of(r) and spec["title"] not in json.dumps(r.get("payload")):
                continue
            if spec.get("native") and not is_native(r):
                continue
            if spec.get("classification") and classification(r) not in (spec["classification"], None if spec["kind"] == "error" else "__"):
                continue
            if wraps_js(r) and not spec.get("title"):
                continue  # a native wrapper of a fatal JS error is never "the native crash"
            out.append(r)
        return out

    if expect.get("captured") is False:
        reason = expect.get("reason", "")
        if expect.get("nothing_received"):
            n = server.all_events_count(t0, t1)
            need(n == 0, f"{n} events reached the server while consent was withheld")
        if expect.get("nothing_crash_received"):
            crashes = [r for r in rows if r["kind"] == "crash" and classification(r) != "observation"]
            need(not crashes, f"unexpected crash events {[text_of(r)[:60] for r in crashes]}")
        if expect.get("no_issue") or expect.get("nothing_crash_received"):
            need(not crash_issues, f"became a crash issue: {[text_of(r)[:60] for r in crash_issues]}")
        if expect.get("observation"):
            obs = [r for r in rows if classification(r) == "observation" and ((r.get("derived") or {}).get("crash") or {}).get("exit_reason") == expect["observation"]]
            need(len(obs) == 1 and not obs[0]["issue_id"], f"expected one observation {expect['observation']} without an issue, found {observed}")
        if not expect.get("nothing_received") and not expect.get("nothing_crash_received") and not expect.get("observation"):
            native = [r for r in crash_issues if not wraps_js(r)]
            need(not native, f"captured although it must not be: {[text_of(r)[:60] for r in native]}")
        for spec in expect.get("also", []):
            hits = [r for r in matching(spec) if r["issue_id"]]
            need(len(hits) == spec.get("occurrences", 1), f"also {spec}: found {len(hits)}")
        result = {"result": "passed" if not failures else "failed", "captured": False, "reason": reason}
    else:
        primary = [r for r in matching(expect) if r["issue_id"]]
        need(len(primary) == expect.get("occurrences", 1), f"expected {expect.get('occurrences', 1)} occurrence(s) of {expect.get('title') or expect['kind']}, found {len(primary)}; observed {observed}")
        result = {"result": None, "captured": True}
        if primary:
            row = primary[0]
            ev = server.event(row["event_id"])
            raw = ev["raw"]
            result["event_id"] = row["event_id"]
            result["classification"] = classification(row) or ("error" if row["kind"] == "error" else None)
            result["exit_reason"] = ((row.get("derived") or {}).get("crash") or {}).get("exit_reason")
            if row["kind"] == "crash":
                # Read back through the API: the server's derived classification of the stored event.
                api_crash = (ev.get("derived") or {}).get("crash") or {}
                result["exit_kind"] = api_crash.get("exit_kind")
                result["evidence"] = api_crash.get("evidence")
                if api_crash.get("stack_unavailable"):
                    result["stack_unavailable"] = api_crash["stack_unavailable"]
                need(result["exit_kind"] and result["evidence"], f"the API shows no exit_kind / evidence: {api_crash}")
            result["symbolication"] = ev.get("symbolication_status")
            for k in ("mechanism", "fatal"):
                if k in expect:
                    need((raw.get("exception") or {}).get(k) == expect[k], f"{k} {(raw.get('exception') or {}).get(k)!r}, expected {expect[k]!r}")
            if expect.get("classification") and expect["kind"] == "crash":
                need(classification(row) == expect["classification"], f"classification {classification(row)}, expected {expect['classification']}")
            if expect.get("exit_reason"):
                need(result["exit_reason"] == expect["exit_reason"], f"exit_reason {result['exit_reason']}")
            for field in expect.get("identity", []):
                need(raw.get(field), f"identity: no {field}")
            for field in expect.get("absent", []):
                need(not raw.get(field), f"{field} must be absent, is {raw.get(field)!r}")
            result["identity"] = {k: raw.get(k) for k in ("process_run_id", "session_id", "subject_id", "operation_id", "release", "artifact_set_id") if raw.get(k)}
            ota = (raw.get("app") or {}).get("update_id") or (raw.get("app") or {}).get("ota_update_id")
            if ota:
                result["identity"]["update_id"] = ota
            if "subject" in expect:
                need(raw.get("subject_id") == expect["subject"], f"subject {raw.get('subject_id')!r}, expected {expect['subject']!r}")
            for other in expect.get("never_subject", []):
                leaked = [r["event_id"] for r in rows if r["kind"] == "crash" and r.get("subject_id") == other]
                need(not leaked, f"identity of {other} attached to a crash report {leaked}")
            if expect.get("certain_context"):
                cc = raw.get("crash_context") or {}
                need(cc.get("uncertain") is False, f"crash_context {cc}")
            if expect.get("operation_event") and raw.get("operation_id"):
                ops = server.get(f"/operations/{raw['operation_id']}")["data"]["events"]
                need(any(e.get("name") == expect["operation_event"] for e in ops), "the operation's own events are not linked")
            if cfg.get("native_path") == "before_js" and expect.get("native") and row["kind"] == "crash":
                hs = server.health_reports(t0, t1)
                moved = [h.get("core_moved") for h in hs]
                result["core_moved"] = moved
                need(any(m not in (None, "", "0") for m in moved), f"native code did not queue the report before JavaScript (moved_reports {moved})")
            mark = expect.get("before_send_mark")
            if mark == "per_config":
                want = cfg["before_send"] == "present"
                has = bool((raw.get("attributes") or {}).get("example_before_send"))
                need(has == want, f"beforeSend mark {has}, expected {want} (hook {cfg['before_send']})")
            for s in expect.get("scrubbed", []):
                need(s in json.dumps(raw, ensure_ascii=False), f"not scrubbed: {s} missing")
            for s in expect.get("never_contains", []):
                need(s not in json.dumps(raw, ensure_ascii=False) and s not in json.dumps(ev.get("derived"), ensure_ascii=False), f"personal data on the server: {s}")
            if expect.get("tombstone"):
                need((raw.get("report") or {}).get("format") == "android_tombstone_pb", f"format {(raw.get('report') or {}).get('format')}")
            if expect.get("exit_record_fallback"):
                need((raw.get("report") or {}).get("format") == "android_exit_info", f"format {(raw.get('report') or {}).get('format')}, expected the exit record")
                result["stack"] = "not_available: the uncaught record was unreadable; the OS exit record has no stack"
            if expect.get("stack") == "os_trace_text":
                has = bool(((raw.get("report") or {}).get("payload") or {}).get("trace_text"))
                result["stack"] = "os_trace_text" if has else "not_available: the OS attached no trace"
                notes.append(f"stack: {result['stack']}")
            if expect.get("prejs"):
                fr = frames(ev)
                if platform == "ios":
                    need(any("CrashLabAppDelegateSubscriber.swift" in str(f.get("file", "")) for f in fr), "the stack does not show application start")
                else:
                    need("pre-JS" in json.dumps(raw.get("report")), "not the pre-JS crash")
            spec = expect.get("frame")
            if isinstance(spec, dict):
                spec = spec.get(platform)
            if spec:
                fd = matrix["frames"][spec]
                want_line = line_of(fd["file"], fd["needle"], fd.get("nth", 1))
                want_file = fd["file"].split("/")[-1]
                fr = frames(ev)
                top = next((f for f in fr if f.get("in_app")), fr[0] if fr else {})
                if fd.get("function") == "read_through":
                    top = next((f for f in fr if "read_through" in str(f.get("function"))), top)
                got = f"{str(top.get('file') or '').split('/')[-1]}:{top.get('line')}"
                result["frame"] = f"{got} {top.get('function') or ''}".strip()
                need(ev.get("symbolication_status") == "symbolicated", f"symbolication {ev.get('symbolication_status')} ({(ev.get('derived') or {}).get('detail')})")
                need(got == f"{want_file}:{want_line}", f"top in-app frame {got}, expected {want_file}:{want_line}")
            if platform == "android" and sc["id"] == "native" and (raw.get("report") or {}).get("format") == "argus_android_uncaught":
                cmp = google_retrace(ev)
                if cmp is None:
                    notes.append("Google retrace comparison skipped (needs JAVA_HOME, ANDROID_HOME cmdline-tools, the build's mapping.txt)")
                else:
                    need(cmp[0], f"Google retrace comparison: {cmp[1]}")
                    result["retrace"] = cmp[1]
            if expect.get("no_wrapper_issue"):
                wrappers = [r for r in rows if wraps_js(r)]
                need(not [r for r in wrappers if r["issue_id"]], "the native wrapper of the fatal JS error became an issue")
                result["wrapper"] = [f"{classification(r)}/{((r.get('derived') or {}).get('crash') or {}).get('exit_reason')}" for r in wrappers]
            if expect.get("nothing_accepted_while") == "offline":
                online_at = max((t for t, m in marks.get("network", []) if m == "online"), default=None)
                rec = datetime.fromisoformat(row["received_at"]).timestamp()
                need(online_at is not None and rec >= online_at, "received while the network was off")
            ent = [e for e in proxy.entries if t0 <= e["t"] < t1 and row["event_id"] in e["ids"]]
            if expect.get("duplicates_while_dropping"):
                need(any(e["outcome"] == "committed_response_dropped" and e["statuses"].get(row["event_id"]) == "duplicate" for e in ent), "never re-sent while ACKs were lost")
            if expect.get("no_resend_after_ack"):
                first = next((i for i, e in enumerate(ent) if e["outcome"] == "delivered" and e["statuses"].get(row["event_id"]) in ("accepted", "duplicate")), None)
                need(first is not None and first == len(ent) - 1, f"sent {len(ent) - 1 - (first or 0)} more time(s) after the ACK reached the app")
            if expect.get("resent_after_kill"):
                need(any(e["outcome"] == "committed_response_held" for e in ent) and any(e["statuses"].get(row["event_id"]) == "duplicate" for e in ent), "no re-send after the kill")
            if ent:
                result["uploads"] = [f"{e['outcome']}:{e['statuses'].get(row['event_id'], '-')}" for e in ent]
        for spec in expect.get("also", []):
            hits = [r for r in matching(spec) if r["issue_id"]]
            need(len(hits) == spec.get("occurrences", 1), f"also {spec.get('title') or spec.get('kind')}: {len(hits)} occurrence(s)")
        if expect.get("degraded_storage"):
            hs = server.health_reports(t0, t1)
            result["health"] = hs
            need(any(h.get("durable_spool") == "false" or h.get("storage") == "memory_fallback" for h in hs), f"the queue never said it degraded: {hs}")
        for lost in expect.get("lost", []):
            gone = not [r for r in rows if lost["title"] in text_of(r)]
            notes.append(f"{lost['title']}: {'lost' if gone else 'recovered'} ({lost['reason']})")
        if wraps_js_issue := [r for r in counted if wraps_js(r)]:
            need(False, f"a native wrapper of a fatal JS error is an issue: {[text_of(r)[:60] for r in wraps_js_issue]}")
    for h in marks.get("harness", []):
        failures.append(f"harness: {h} (not a product result; rerun the cell)")
    if expect.get("local_empty_after"):
        local = device.local_reports()
        result["local_after"] = local
        if local.get("reports") is not None:
            need(local["reports"] == 0 and local.get("core_crash_records", 0) in (0, -1), f"still on the device: {local}")
        else:
            notes.append("local store not inspected (no access)")
    result["observed"] = observed
    if result["result"] is None:
        result["result"] = "passed" if not failures else "failed"
    elif failures:
        result["result"] = "failed"
    result["failures"] = failures
    if notes:
        result["notes"] = notes
    return result


# ------------------------------------------------------------------------------------- main


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--platform", required=True, choices=["ios", "android"])
    ap.add_argument("--configs", default="", help="comma-separated configuration ids (default: every one of the installed build)")
    ap.add_argument("--scenarios", default="", help="comma-separated scenario ids (default: the configuration's list)")
    ap.add_argument("--app", default=None, help="path of the .app / .apk (default: the example's build output)")
    ap.add_argument("--plan", action="store_true", help="print the cells that would run and exit")
    ap.add_argument("--any-scenario", action="store_true",
                    help="with --scenarios: also run listed scenarios outside a configuration's own list (a quick device check on one build, e.g. anr / oom with the Rust core)")
    args = ap.parse_args()

    matrix = load_matrix()
    device = Ios(args.app) if args.platform == "ios" else Android(args.app)
    build = "core_on" if device.build_core() else "core_off"
    info = device.describe()
    physical = info["class"].endswith("device")
    factor = float(os.environ.get("ARGUS_WAIT_FACTOR", "1"))
    want_cfg = {c for c in args.configs.split(",") if c}
    want_sc = {s for s in args.scenarios.split(",") if s}
    scenarios = {s["id"]: s for s in matrix["scenarios"]}
    configs = [c for c in matrix["configurations"] if c["build"] == build and (not want_cfg or c["id"] in want_cfg)]
    out_dir = pathlib.Path(os.environ.get("CRASH_MATRIX_OUT") or ROOT / ".dev/crash-matrix")
    out_dir.mkdir(parents=True, exist_ok=True)
    stamp = datetime.now().strftime("%Y%m%d-%H%M%S")

    plan = []
    for cfg in configs:
        ids = list(scenarios) if cfg["scenarios"] == "all" else cfg["scenarios"]
        if args.any_scenario and want_sc:
            ids = [s for s in scenarios if s in want_sc]
        for sid in ids:
            if want_sc and sid not in want_sc:
                continue
            plan.append((cfg, scenarios[sid]))
    log(f"{args.platform} {info} build={build}: {len(configs)} configuration(s), {len(plan)} cell(s)")
    if args.plan:
        for cfg, sc in plan:
            cell = support_cell(matrix, sc["id"], args.platform, build, cfg["storage"], device.api, physical, cfg.get("native_path"))
            print(f"  {cfg['id']:<16} {sc['id']:<24} {cell or 'run'}")
        return 0

    server = Server()
    dsn = urllib.parse.urlparse(os.environ["EXPO_PUBLIC_ARGUS_DSN"])
    upstream = urllib.parse.urlparse(server.base).port or 80
    proxy = Proxy(dsn.port, upstream)
    if args.platform == "android":
        # `adb root` restarts adbd, which drops every `adb reverse` mapping: root first (emulator
        # only; a phone stays unrooted and its root-only cells say so), then map the ports.
        device.root()
        device.reverse(dsn.port, upstream)
    run = Run(device, server, proxy, factor)
    results = []
    try:
        for cfg in configs:
            cells = [sc for c, sc in plan if c is cfg]
            if not cells:
                continue
            log(f"== configuration {cfg['id']} ({cfg['storage']}, beforeSend {cfg['before_send']}, consent {cfg['consent']})")
            device.install_fresh()
            proxy.set("online")
            run.step({"launch": "idle", "wait": 20 if args.platform == "android" else 12}, cfg, {"id": "warmup"}, f"{cfg['id']}.warmup", {})
            for sc in cells:
                cell = support_cell(matrix, sc["id"], args.platform, build, cfg["storage"], device.api, physical, cfg.get("native_path"))
                base = {"platform": args.platform, "device": info, "build": build, "configuration": cfg["id"], "scenario": sc["id"], "title": sc["title"]}
                if cell and cell.startswith("not_supported_unrun:"):
                    results.append({**base, "result": "not_supported", "detail": cell.split(":", 1)[1].strip(), "executed": False})
                    log(f"-- {sc['id']}: not_supported (no trigger on this platform; not executed)")
                    continue
                if cell and not cell.startswith("not_supported"):
                    results.append({**base, "result": cell.split(":")[0], "detail": cell})
                    log(f"-- {sc['id']}: {cell.split(':')[0]}")
                    continue
                if device.physical and hasattr(device, "screen_usable") and not device.screen_usable():
                    # Locked or asleep: the harness never unlocks a phone. The cell did not run.
                    results.append({**base, "result": "not_run", "detail": "the phone was locked or its screen off"})
                    log(f"-- {sc['id']}: not_run (phone locked / screen off)")
                    continue
                log(f"-- {sc['id']}: {sc['title']}")
                env = f"{cfg['id']}.{sc['id']}"
                marks: dict = {}
                proxy.set("online")
                t0 = now()
                for st in sc["steps"]:
                    run.step(st, cfg, sc, env, marks)
                device.terminate()
                proxy.set("online")
                time.sleep(3)
                t1 = now()
                server.settle()
                rows = server.events_between(t0, t1)
                expect = platform_expect(sc, args.platform)
                if cell:  # not supported: the run checks that nothing pretends otherwise
                    expect = {"captured": False, "reason": cell, "no_issue": True}
                res = check_cell({}, matrix, sc, cfg, expect, rows, marks, device, server, proxy, t0, t1)
                if cell:
                    res["result"] = "not_supported" if res["result"] == "passed" else "failed"
                    res["detail"] = cell
                results.append({**base, **res, "window": [iso(t0), iso(t1)], "launches": [[iso(t), name] for t, name in marks.get("launches", [])]})
                log(f"   {res['result'].upper()} {'; '.join(res.get('failures', []))}")
    finally:
        device.terminate()
        if args.platform == "android" and device.physical:
            device.shell("rm -f /sdcard/argus-ui.xml")  # leave nothing of the harness on a phone
        proxy.close()
        out = out_dir / f"{args.platform}-{build}-{stamp}.json"
        out.write_text(json.dumps({"platform": args.platform, "device": info, "build": build, "matrix_version": matrix["version"], "started": stamp,
                                   "cells": results, "proxy_log": proxy.entries}, indent=1, default=str))
        table = render(results)
        (out_dir / f"{args.platform}-{build}-{stamp}.md").write_text(table)
        print("\n" + table)
        log(f"results: {out}")
    return 0 if all(r["result"] in ("passed", "not_supported", "not_applicable", "covered_by", "not_run") for r in results) else 1


def render(results: list) -> str:
    lines = ["| configuration | scenario | result | classification | frame / detail |", "|---|---|---|---|---|"]
    for r in results:
        detail = r.get("frame") or r.get("reason") or r.get("detail") or ""
        if r.get("failures"):
            detail = "; ".join(r["failures"])[:300]
        cls = r.get("classification") or ("-" if not r.get("captured") else "")
        if r.get("exit_reason"):
            cls += f" ({r['exit_reason']})"
        lines.append(f"| {r['configuration']} | {r['scenario']} | {r['result']} | {cls} | {detail} |")
    counts: dict = {}
    for r in results:
        counts[r["result"]] = counts.get(r["result"], 0) + 1
    lines.append("")
    lines.append(", ".join(f"{k}: {v}" for k, v in sorted(counts.items())))
    return "\n".join(lines) + "\n"


if __name__ == "__main__":
    sys.exit(main())
