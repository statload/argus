#!/usr/bin/env bash
# What the Rust mobile core (ADR 0009) must do on a device, checked on the booted iOS simulator or
# the connected Android device / emulator with examples/rn-expo:
#
#   1. a native crash whose message carries personal data is, on the NEXT launch and BEFORE
#      JavaScript delivers anything, in the core's queue file as a scrubbed `crash` event;
#   2. the queue survives the app being killed while offline (crash + a JS error);
#   3. back online everything is delivered once, and the queue is empty;
#   4. a queue over its size cap drops low-priority telemetry first and keeps the errors.
#
# The app must have been built by scripts/{ios,android}-build-example.sh with
#   ARGUS_RUST_CORE=1  EXPO_PUBLIC_ARGUS_BEFORE_SEND=0  EXPO_PUBLIC_ARGUS_MAX_SPOOL_BYTES=200000
# and a DSN on the proxy port (ARGUS_PROXY_PORT, default 8792): "offline" is the proxy not running.
#
# Usage: scripts/mobile-core-device-check.sh ios|android
# Env:   ARGUS_URL, ARGUS_API_KEY (read key), ARGUS_PROJECT; Android also ANDROID_HOME.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PLATFORM="${1:?usage: $0 ios|android}"
B=dev.argus.example.rn
PROXY_PORT="${ARGUS_PROXY_PORT:-8792}"
ARGUS_PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).port or 80)")"
W="$ROOT/.dev/core-check-$PLATFORM"; rm -rf "$W"; mkdir -p "$W"
DUMP="$ROOT/scripts/mobile-core-queue-dump.py"
PROXY=""

online() {
  node "$ROOT/scripts/ack-loss-proxy.mjs" "$PROXY_PORT" "$ARGUS_PORT" /nonexistent-flag >> "$W/proxy.log" 2>&1 &
  PROXY=$!
  sleep 1
}
offline() { [ -n "$PROXY" ] && { kill "$PROXY" 2>/dev/null || true; wait "$PROXY" 2>/dev/null || true; }; PROXY=""; }
trap offline EXIT

if [ "$PLATFORM" = ios ]; then
  stop() { xcrun simctl terminate booted $B 2>/dev/null || true; }
  run() { stop; SIMCTL_CHILD_ARGUS_SCENARIO="$1" xcrun simctl launch booted $B >/dev/null; sleep "${2:-9}"; }
  pull() { cp "$(xcrun simctl get_app_container booted $B data)/Library/Application Support/argus/core/queue.log" "$1"; }
else
  export PATH="$ANDROID_HOME/platform-tools:$PATH"
  adb reverse "tcp:$PROXY_PORT" "tcp:$PROXY_PORT" >/dev/null
  stop() { adb shell am force-stop $B; }
  run() { stop; adb shell am start -n $B/.MainActivity --es ARGUS_SCENARIO "$1" >/dev/null 2>&1; sleep "${2:-10}"; }
  # The queue is in the app's private no-backup directory; a release build is not debuggable, so
  # the emulator's root shell reads it.
  pull() { adb root >/dev/null 2>&1 || true; sleep 1; adb exec-out cat "/data/user/0/$B/no_backup/argus/core/queue.log" > "$1"; }
fi

fail() { echo "FAILED: $1"; exit 1; }
count() { python3 "$DUMP" "$1" | python3 -c "
import json, sys
kind, needle = sys.argv[1], sys.argv[2]
print(sum(1 for l in sys.stdin if (r := json.loads(l))['kind'] == kind and needle in json.dumps(r['event'], ensure_ascii=False)))" "$2" "$3"; }

echo "== 1. crash with personal data → next launch → scrubbed in the queue before anything is sent"
online
run idle 14                       # JS claims the native queue (no beforeSend hook: native may queue crash reports)
stop; offline
run native_pii 7                  # crash, offline
run idle 8                        # next launch: native code moves the report into the queue; JS cannot send
stop
pull "$W/after-crash.log"
python3 "$DUMP" --summary "$W/after-crash.log" | tee "$W/after-crash.json"
[ "$(count "$W/after-crash.log" crash '[email]')" = 1 ] || fail "no crash event with a scrubbed e-mail address in the queue"
[ "$(count "$W/after-crash.log" crash '[card]')" = 1 ] || fail "the card number was not scrubbed"
[ "$(count "$W/after-crash.log" crash 'qa.person@example.com')" = 0 ] || fail "the e-mail address is in the queue file"
[ "$(count "$W/after-crash.log" crash '4111 1111')" = 0 ] || fail "the card number is in the queue file"
grep -c -a "qa.person@example.com" "$W/after-crash.log" >/dev/null && fail "the raw queue file contains the e-mail address"
# Android queues two records for one crash (the uncaught report and its exit record): every one of them.
[ "$(count "$W/after-crash.log" crash '"environment": "production"')" = "$(count "$W/after-crash.log" crash '')" ] || fail "a crash event does not carry the environment native code was given"
[ "$(count "$W/after-crash.log" crash 'example_before_send')" = 0 ] || fail "the crash event went through JavaScript"
CRASH_ID="$(python3 "$DUMP" "$W/after-crash.log" | python3 -c "import json,sys;print([json.loads(l)['id'] for l in sys.stdin if json.loads(l)['kind']=='crash'][0])")"
echo "   crash event $CRASH_ID is queued, scrubbed, never seen by JavaScript"

echo "== 2. the queue survives an app kill while offline"
run handled 8                     # a JS error, still offline
stop
pull "$W/after-error.log"
[ "$(count "$W/after-error.log" error 'JSON')" -ge 1 ] || fail "the JS error is not in the queue"
run idle 6; stop                  # one more offline start and kill
pull "$W/after-restart.log"
python3 "$DUMP" --summary "$W/after-restart.log" | tee "$W/after-restart.json"
[ "$(count "$W/after-restart.log" crash '[email]')" = 1 ] || fail "the crash event was lost across restarts"
[ "$(count "$W/after-restart.log" error 'JSON')" -ge 1 ] || fail "the JS error was lost across restarts"
ERROR_ID="$(python3 "$DUMP" "$W/after-restart.log" | python3 -c "import json,sys;print([json.loads(l)['id'] for l in sys.stdin if json.loads(l)['kind']=='error'][0])")"

echo "== 3. back online: delivered once, queue empty"
online
run idle 14; run idle 8; stop
pull "$W/after-delivery.log"
python3 "$DUMP" --summary "$W/after-delivery.log" | tee "$W/after-delivery.json"
[ "$(count "$W/after-delivery.log" crash '')" = 0 ] && [ "$(count "$W/after-delivery.log" error '')" = 0 ] || fail "confirmed events are still queued"
CRASH_ID="$CRASH_ID" ERROR_ID="$ERROR_ID" python3 - <<'PY' || fail "the server does not have what was queued"
import json, os, urllib.request
def get(p): return json.load(urllib.request.urlopen(urllib.request.Request(f"{os.environ['ARGUS_URL']}/api/v1/projects/{os.environ['ARGUS_PROJECT']}{p}", headers={"authorization": "Bearer " + os.environ["ARGUS_API_KEY"]})))
ok = True
for name in ("CRASH_ID", "ERROR_ID"):
    e = get(f"/events/{os.environ[name]}")["data"]
    raw = json.dumps(e["raw"], ensure_ascii=False)
    print(f"   server has {name.lower()} {os.environ[name]} kind={e['raw']['kind']}")
    if name == "CRASH_ID":
        ok &= "[email]" in raw and "[card]" in raw and "qa.person" not in raw and "4111 1111" not in raw
issues = [i for i in get("/issues?limit=50")["data"] if "payment failed" in json.dumps(i)]
print(f"   issues for the crash: {[(i['title'][:60], i['occurrence_count']) for i in issues]}")
ok &= len(issues) == 1 and issues[0]["occurrence_count"] == 1
raise SystemExit(0 if ok else 1)
PY

echo "== 4. queue over its size cap: low priority goes first, errors stay"
stop; offline
run flood 14; stop
pull "$W/after-flood.log"
python3 "$DUMP" --summary "$W/after-flood.log" | tee "$W/after-flood.json"
python3 "$DUMP" "$W/after-flood.log" | python3 -c "
import json, sys
records = [json.loads(l) for l in sys.stdin]
ticks = [r for r in records if r['event'].get('name') == 'flood.tick']
low = [r for r in ticks if r['priority'] == 0]
normal = [r for r in ticks if r['priority'] == 1]
errors = [r for r in records if r['kind'] == 'error' and 'inside the flood' in json.dumps(r['event'])]
total = sum(r['bytes'] for r in records)
print(f'   queued: {len(records)} records, {total} bytes; flood ticks kept: {len(low)} debug of 200, {len(normal)} normal of 200; errors kept: {len(errors)} of 2')
assert len(errors) == 2, 'an error was evicted while telemetry was still queued'
assert total <= 200000, 'the queue is over its cap'
assert len(low) + len(normal) < 400, 'nothing was evicted: the scenario did not fill the queue'
assert len(normal) == 200 or len(low) == 0, 'normal telemetry was evicted while debug telemetry was still queued'
kept = [r['event']['attributes']['i'] for r in low]
assert kept == sorted(kept) and (not kept or kept[0] > 1), 'the oldest low-priority events must go first'
" || fail "drop priority"
online
run idle 14; run idle 8; stop
pull "$W/final.log"
python3 "$DUMP" --summary "$W/final.log" | tee "$W/final.json"
python3 - <<'PY' || fail "the server does not show the drops"
import json, os, urllib.request
def get(p): return json.load(urllib.request.urlopen(urllib.request.Request(f"{os.environ['ARGUS_URL']}/api/v1/projects/{os.environ['ARGUS_PROJECT']}{p}", headers={"authorization": "Bearer " + os.environ["ARGUS_API_KEY"]})))
issues = [i for i in get("/issues?limit=50")["data"] if "inside the flood" in i["title"]]
print(f"   flood errors on the server: {sorted((i['title'][-12:], i['occurrence_count']) for i in issues)}")
try:
    health = get("/health/sdk")
    print("   sdk health (server view):", json.dumps(health)[:700])
except Exception as e:  # the summary endpoint is extra evidence, not the assertion
    print("   sdk health endpoint:", e)
raise SystemExit(0 if sum(i["occurrence_count"] for i in issues) == 2 else 1)
PY
echo "OK: mobile core on $PLATFORM — scrubbed before JS, survives kill offline, delivered once, drop priority holds"
