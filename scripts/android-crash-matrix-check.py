#!/usr/bin/env python3
"""Asserts the result of scripts/android-crash-matrix.sh (RFC §23 P0-B, Android rows).

Env: ARGUS_URL, ARGUS_API_KEY, ARGUS_PROJECT, ARGUS_ARTIFACT_SET_ID_ANDROID, ANDROID_API.
If JAVA_HOME and ANDROID_HOME are set, the Java crash is also retraced with Google's `retrace`
from the same build's mapping.txt and must match Argus' output line for line.
"""
import glob, json, os, pathlib, subprocess, sys, tempfile, urllib.request

ROOT = pathlib.Path(__file__).resolve().parent.parent
APP = ROOT / "examples" / "rn-expo"
BASE, KEY, PROJECT = os.environ["ARGUS_URL"], os.environ["ARGUS_API_KEY"], os.environ["ARGUS_PROJECT"]
SET = os.environ.get("ARGUS_ARTIFACT_SET_ID_ANDROID")
API = int(os.environ.get("ANDROID_API") or 0)


def get(path):
    req = urllib.request.Request(f"{BASE}/api/v1/projects/{PROJECT}{path}", headers={"authorization": f"Bearer {KEY}"})
    return json.load(urllib.request.urlopen(req))


def line_of(rel, needle, nth=1):
    hits = [n for n, l in enumerate((APP / rel).read_text().splitlines(), 1) if needle in l]
    if len(hits) < nth:
        raise SystemExit(f"example changed: {needle!r} not found in {rel}")
    return hits[nth - 1]


failures, rows = [], []


def check(cond, label, detail=""):
    if not cond:
        failures.append(f"{label}: {detail}")
    return bool(cond)


def frames(ev):
    return [f for e in (ev.get("derived") or {}).get("exceptions", []) for f in e.get("frames", [])]


issues = get("/issues?limit=50")["data"]
events = {}
for i in issues:
    evs = [get(f"/events/{o['event_id']}")["data"] for o in get(f"/issues/{i['id']}/events?limit=50")["data"]]
    events[i["id"]] = [e for e in evs if not SET or e["raw"].get("artifact_set_id") == SET]
issues = [i for i in issues if events[i["id"]]]

JS = [
    ("handled error", "JSON Parse error", "explicit", line_of("App.tsx", "JSON.parse('{not json')")),
    ("unhandled rejection", "unhandled rejection", "unhandledrejection", line_of("App.tsx", "Argus example: unhandled rejection")),
    ("render error (boundary)", "render error", "error_boundary", line_of("App.tsx", "Argus example: render error")),
    ("fatal JS error", "Error: Argus example: fatal JS error", "errorutils", line_of("App.tsx", "Argus example: fatal JS error")),
]
matched = set()
for name, title, mech, line in JS:
    hits = [i for i in issues if title in i["title"] and i["platform"] == "android" and "Exception" not in i["title"].split(":")[0]]
    if not check(len(hits) == 1, name, f"expected one issue, found {[i['title'] for i in issues if title in i['title']]}"):
        rows.append((name, "MISSING", ""))
        continue
    i = hits[0]
    matched.add(i["id"])
    evs = events[i["id"]]
    ev = evs[0]
    top = next((f for f in frames(ev) if f.get("in_app")), {})
    check(len(evs) == 1, name, f"occurrences {len(evs)}")
    check(ev["raw"]["exception"].get("mechanism") == mech, name, f"mechanism {ev['raw']['exception'].get('mechanism')}")
    check(ev["symbolication_status"] == "symbolicated", name, f"status {ev['symbolication_status']}")
    check((top.get("file") or "").endswith("App.tsx") and top.get("line") == line, name, f"top frame {top.get('file')}:{top.get('line')}, expected App.tsx:{line}")
    rows.append((name, f"x{len(evs)}", f"{top.get('file')}:{top.get('line')} {top.get('function')}"))

# --- Java/Kotlin crash through the uncaught handler, retraced with the build's R8 mapping ------
KT = "modules/crash-lab/android/src/main/java/dev/argus/example/crashlab/CrashLabModule.kt"
kt_line = line_of(KT, "throw RuntimeException(message")
java = [i for i in issues if "RuntimeException" in i["title"]]
java_events = [e for i in java for e in events[i["id"]]]
matched.update(i["id"] for i in java)
check(len(java_events) == 3, "Java crashes", f"expected 3 occurrences (after JS, pre-JS, inside operation), found {len(java_events)}")
check(len({e["event_id"] for e in java_events}) == len(java_events), "Java crashes", "duplicate event ids")
for ev in java_events:
    raw, fr = ev["raw"], frames(ev)
    top = fr[0] if fr else {}
    cc = raw.get("crash_context") or {}
    kind = "crash inside operation" if raw.get("operation_id") else ("pre-JS crash" if "pre-JS" in json.dumps(raw["report"]["payload"]["exceptions"][0].get("message")) else "Java crash")
    check(raw["report"]["format"] == "argus_android_uncaught", kind, "not an uncaught-handler record")
    check(ev["symbolication_status"] == "symbolicated", kind, f"status {ev['symbolication_status']} ({(ev.get('derived') or {}).get('detail')})")
    check(top.get("module") == "dev.argus.example.crashlab.CrashLab" and top.get("file") == "CrashLabModule.kt" and top.get("line") == kt_line, kind,
          f"top frame {top.get('module')}.{top.get('function')} {top.get('file')}:{top.get('line')}, expected CrashLab … CrashLabModule.kt:{kt_line}")
    types = [e.get("type") for e in ev["derived"]["exceptions"]]
    check(types == ["java.lang.RuntimeException", "java.lang.IllegalStateException"], kind, f"cause chain {types}")
    check(not any(str(f.get("module", "")).split(".")[0] in ("a", "b", "u3") for f in fr), kind, "obfuscated class names left in the retraced stack")
    check(cc.get("uncertain") is False and raw.get("process_run_id"), kind, f"crash context {cc}")
    if kind == "pre-JS crash":
        check(not raw.get("session_id") and raw.get("artifact_set_id"), kind, "pre-JS crash must have no session but the build identity")
    else:
        check(raw.get("session_id"), kind, "no session_id")
    if kind == "crash inside operation":
        check(raw.get("subject_id") == "user-1", kind, f"subject {raw.get('subject_id')!r}, expected the crashed run's user-1")
        check(any(e.get("name") == "checkout.pay.started" for e in get(f"/operations/{raw['operation_id']}")["data"]["events"]), kind, "operation events not linked")
    rows.append((kind, "x1", f"{top.get('file')}:{top.get('line')} {top.get('module')}.{top.get('function')}"))
check(not [e for e in java_events if e["raw"].get("subject_id") == "user-2"], "logout isolation", "the next user's identity leaked into a crash report")

# Reference: Google's retrace on the same mapping must give exactly the same trace.
retrace = glob.glob(os.path.join(os.environ.get("ANDROID_HOME", "/nonexistent"), "cmdline-tools", "*", "bin", "retrace"))
mapping = APP / "android/app/build/outputs/mapping/release/mapping.txt"
ref_ev = next((e for e in java_events if e["raw"].get("operation_id")), None)
if retrace and mapping.exists() and ref_ev and os.environ.get("JAVA_HOME"):
    lines = []
    for n, e in enumerate(ref_ev["raw"]["report"]["payload"]["exceptions"]):
        lines.append(("Caused by: " if n else "") + f"{e['class']}: {e.get('message', '')}")
        lines += [f"\tat {f['class']}.{f['method']}({f.get('file', 'Unknown Source')}:{f.get('line', 0)})" for f in e["frames"]]
    with tempfile.NamedTemporaryFile("w", suffix=".txt", delete=False) as tmp:
        tmp.write("\n".join(lines) + "\n")
    env = dict(os.environ, PATH=os.environ["JAVA_HOME"] + "/bin:" + os.environ["PATH"])
    ref = [l.rstrip() for l in subprocess.run([retrace[0], str(mapping), tmp.name], capture_output=True, text=True, env=env).stdout.splitlines() if l.strip()]
    ours = []
    for n, e in enumerate(ref_ev["derived"]["exceptions"]):
        ours.append(("Caused by: " if n else "") + f"{e['type']}: {e.get('message', '')}")
        ours += [f"\tat {f.get('module')}.{f.get('function')}({f.get('file')}:{f.get('line') or -2})" for f in e["frames"]]
    diff = next(((a, b) for a, b in zip(ours, ref) if a != b), None)
    check(ours == ref, "Google retrace comparison", f"first difference: ours={diff[0] if diff else len(ours)!r} retrace={diff[1] if diff else len(ref)!r}")
    rows.append(("Google retrace comparison", "same" if ours == ref else "DIFF", f"{len(ref)} lines"))
else:
    rows.append(("Google retrace comparison", "skipped", "needs JAVA_HOME, ANDROID_HOME cmdline-tools and the build's mapping.txt"))

# --- Native signal: only what the OS provides (tombstone on API 31+) ----------------------------
# Crash inside the app's OWN shared library: tombstone frames resolved with the unstripped .so.
CPP = "modules/crash-lab/android/src/main/cpp/crashlab.cpp"
lib = [i for i in issues if i["title"].startswith("SIGSEGV") and any("libcrashlab.so" in str(f.get("raw", {}).get("package")) for e in events[i["id"]] for f in frames(e))]
matched.update(i["id"] for i in lib)
if API >= 31:
    if check(len(lib) == 1 and len(events[lib[0]["id"]]) == 1, "crash in own .so (ELF)", f"expected one tombstone from libcrashlab.so, found {len(lib)}"):
        ev = events[lib[0]["id"]][0]
        fr = [f for f in frames(ev) if f.get("in_app")]
        want = [("read_through", line_of(CPP, "return *pointer;")), ("crash_in_native_library", line_of(CPP, "return read_through(pointer) + depth;"))]
        got = [(str(f.get("function")).split("::")[-1], f.get("line")) for f in fr[:2]]
        check(ev["symbolication_status"] == "symbolicated", "crash in own .so (ELF)", f"status {ev['symbolication_status']} {ev['derived'].get('artifacts')}")
        check(got == want and all(str(f.get("file")).endswith("crashlab.cpp") and f.get("artifact") for f in fr[:2]), "crash in own .so (ELF)", f"frames {got}, expected {want}")
        rows.append(("crash in own .so (ELF)", "x1", " ← ".join(f"crashlab.cpp:{l} {n}" for n, l in got)))
else:
    rows.append(("crash in own .so (ELF)", "n/a", f"API {API} < 31: the OS exposes no tombstone"))
issues_wo_lib = [i for i in issues if i["id"] not in {x["id"] for x in lib}]

tomb = [i for i in issues_wo_lib if i["title"].startswith("SIGSEGV")]
matched.update(i["id"] for i in tomb)
if API >= 31:
    if check(len(tomb) == 1 and len(events[tomb[0]["id"]]) == 1, "native signal (OS tombstone)", f"expected one tombstone crash, found {[i['title'] for i in tomb]}"):
        ev = events[tomb[0]["id"]][0]
        crash = (ev.get("derived") or {}).get("crash") or {}
        check(ev["raw"]["report"]["format"] == "android_tombstone_pb", "native signal (OS tombstone)", "not a tombstone report")
        check(crash.get("signal") == "SIGSEGV" and crash.get("exit_reason") == "CRASH_NATIVE" and frames(ev), "native signal (OS tombstone)", f"crash info {crash}")
        rows.append(("native signal (OS tombstone)", "x1", f"{crash.get('signal')} {crash.get('code')} thread={crash.get('thread')} frames={len(frames(ev))}"))
else:
    rows.append(("native signal (OS tombstone)", "n/a", f"API {API} < 31: no tombstone access, by design not counted as coverage"))

# One failure, one issue: exit records of captured crashes, force-stops and the fatal JS wrapper
# must not have become issues of their own.
extra = [i for i in issues if i["id"] not in matched]
check(not extra, "single occurrence policy", f"unexpected issues: {[(i['title'][:70], i['occurrence_count']) for i in extra]}")

w = max(len(r[0]) for r in rows)
for r in rows:
    print(f"  {r[0]:<{w}}  {r[1]:<8} {r[2]}")
print(f"\nAndroid API {API}; {len(issues)} issues for this build")
if failures:
    print(f"\nFAILED ({len(failures)}):")
    for f in failures:
        print("  -", f)
    sys.exit(1)
print("OK: Android crash matrix passed")
