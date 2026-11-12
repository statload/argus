#!/usr/bin/env bash
# Runs the P0-B crash matrix of examples/rn-expo on the booted iOS simulator (app installed by
# scripts/ios-build-example.sh), then asserts what Argus recorded (scripts/ios-crash-matrix-check.py).
# Each scenario is one app launch selected by the ARGUS_SCENARIO launch environment variable;
# after every crash the app is launched again, because native reports are sent by the next launch.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
B=dev.argus.example.rn
run() { xcrun simctl terminate booted $B 2>/dev/null || true; SIMCTL_CHILD_ARGUS_SCENARIO="$1" xcrun simctl launch booted $B >/dev/null; sleep "${2:-9}"; }

run handled 10
run rejection 10
run render 10
run js_fatal 6;  run idle 10           # fatal JS error terminates the app; relaunch delivers what is left
run native 6;    run idle 10           # native crash after JS started
run prejs_arm 8; run idle 5; run idle 10   # armed → next launch dies BEFORE JS → the launch after reports it
run op_native 8                        # identify('user-1') + critical operation, then native crash
run logout_identify 10                 # the reporting launch logs out and identifies ANOTHER user
run idle 8
xcrun simctl terminate booted $B 2>/dev/null || true
sleep 3
ARGUS_ARTIFACT_SET_ID_IOS="${ARGUS_ARTIFACT_SET_ID_IOS:-$(cat "$ROOT/.dev/ios-set-id" 2>/dev/null || true)}" python3 "$ROOT/scripts/ios-crash-matrix-check.py"
