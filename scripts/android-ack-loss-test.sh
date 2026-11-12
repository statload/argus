#!/usr/bin/env bash
# "Server committed, ACK lost" on a device (RFC §23). The app must have been built with a DSN that
# points at the proxy port (ARGUS_PROXY_PORT, default 8792); the proxy forwards to Argus and, while
# the flag file exists, drops the response after Argus committed.
# Expectation: the client keeps re-sending the SAME event ids, Argus answers `duplicate`, there is
# exactly one occurrence, and once an ACK gets through nothing is sent again.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export PATH="$ANDROID_HOME/platform-tools:$PATH"
B=dev.argus.example.rn
PROXY_PORT="${ARGUS_PROXY_PORT:-8792}"
ARGUS_PORT="$(python3 -c "import os,urllib.parse;print(urllib.parse.urlparse(os.environ['ARGUS_URL']).port or 80)")"
W="$ROOT/.dev/ack-loss"; mkdir -p "$W"; rm -f "$W/drop"
node "$ROOT/scripts/ack-loss-proxy.mjs" "$PROXY_PORT" "$ARGUS_PORT" "$W/drop" > "$W/proxy.log" 2>&1 &
PROXY=$!
trap 'kill $PROXY 2>/dev/null || true; wait $PROXY 2>/dev/null || true' EXIT
adb reverse "tcp:$PROXY_PORT" "tcp:$PROXY_PORT" >/dev/null
run() { adb shell am force-stop $B; adb shell am start -n $B/.MainActivity --es ARGUS_SCENARIO "$1" >/dev/null 2>&1; sleep "${2:-12}"; }
occurrences() {
  python3 - <<'PY'
import json, os, urllib.request
def get(p): return json.load(urllib.request.urlopen(urllib.request.Request(f"{os.environ['ARGUS_URL']}/api/v1/projects/{os.environ['ARGUS_PROJECT']}{p}", headers={"authorization": "Bearer " + os.environ["ARGUS_API_KEY"]})))
print(sum(i["occurrence_count"] for i in get("/issues")["data"] if "RuntimeException" in i["title"]))
PY
}
run idle 20                                   # warm-up, everything delivered
BEFORE="$(occurrences)"
touch "$W/drop"; run native 8                 # crash while ACKs are lost
run idle 16; A="$(occurrences)"               # report sent, committed, ACK lost
run idle 16; B2="$(occurrences)"              # resent, still lost
MARK="$(wc -l < "$W/proxy.log")"
rm -f "$W/drop"; run idle 16; C="$(occurrences)"   # ACK gets through
MARK2="$(wc -l < "$W/proxy.log")"
run idle 14; D="$(occurrences)"               # nothing left to resend
adb shell am force-stop $B
DROPPED_DUP="$(head -n "$MARK" "$W/proxy.log" | grep -c "duplicate.*RESPONSE DROPPED" || true)"
HEALED_DUP="$(sed -n "$((MARK + 1)),${MARK2}p" "$W/proxy.log" | grep -c "duplicate.*delivered" || true)"
LATE_DUP="$(tail -n +"$((MARK2 + 1))" "$W/proxy.log" | grep -c "duplicate" || true)"
echo "occurrences: before=$BEFORE lost-ack=$A resent=$B2 healed=$C after=$D"
echo "proxy: duplicates answered while dropping=$DROPPED_DUP, duplicates delivered after healing=$HEALED_DUP, re-sends after the ACK=$LATE_DUP"
EXPECT=$((BEFORE + 1))
[ "$A" = "$EXPECT" ] && [ "$B2" = "$EXPECT" ] && [ "$C" = "$EXPECT" ] && [ "$D" = "$EXPECT" ] || { echo "FAILED: the crash must be exactly one occurrence throughout"; exit 1; }
[ "$DROPPED_DUP" -ge 1 ] || { echo "FAILED: the client never re-sent while ACKs were lost"; exit 1; }
[ "$HEALED_DUP" -ge 1 ] || { echo "FAILED: no duplicate ACK was delivered after healing"; exit 1; }
[ "$LATE_DUP" = 0 ] || { echo "FAILED: the client kept re-sending after it received the ACK"; exit 1; }
echo "OK: ACK loss on device — one occurrence, same event ids re-sent, nothing re-sent after the ACK"
