#!/usr/bin/env python3
"""Answers Google Play Protect's "Send app for a security check?" for the example app only.

On a physical phone `adb install` of an app Play Protect does not know (every local build of
examples/rn-expo) blocks until someone answers that dialog; an emulator without Play services never
asks. Run by scripts/crash-matrix/run.py (and usable alone) while installing: it taps "Don't send"
when, and only when, the dialog names the example app ("Argus RN Example"). Any other dialog is left
alone. Nothing is sent to Google.

  python3 scripts/android-play-protect.py <adb serial> [--until-pid <pid>] [--seconds N]
"""
from __future__ import annotations

import os
import re
import subprocess
import sys
import time

APP_LABEL = "Argus RN Example"
DIALOG = "com.google.android.finsky.protectdialogs"


def adb(serial: str, *args: str) -> str:
    exe = os.path.join(os.environ.get("ANDROID_HOME", os.path.expanduser("~/Library/Android/sdk")), "platform-tools", "adb")
    return subprocess.run([exe, "-s", serial, *args], capture_output=True, text=True, timeout=30).stdout


def answer_once(serial: str) -> bool:
    """True when the dialog for the example app was answered."""
    if DIALOG not in adb(serial, "shell", "dumpsys window | grep mCurrentFocus"):
        return False
    adb(serial, "shell", "uiautomator dump /sdcard/argus-ui.xml >/dev/null 2>&1")
    xml = adb(serial, "shell", "cat /sdcard/argus-ui.xml")
    if APP_LABEL not in xml:
        return False
    m = re.search(r'text="Don(?:\'|&apos;|’)t send"[^>]*bounds="\[(\d+),(\d+)\]\[(\d+),(\d+)\]"', xml)
    if not m:
        return False
    x1, y1, x2, y2 = map(int, m.groups())
    adb(serial, "shell", f"input tap {(x1 + x2) // 2} {(y1 + y2) // 2}")
    print(f"play-protect: answered 'Don't send' for {APP_LABEL}", file=sys.stderr, flush=True)
    return True


def main() -> int:
    serial = sys.argv[1]
    until_pid = int(sys.argv[sys.argv.index("--until-pid") + 1]) if "--until-pid" in sys.argv else None
    seconds = float(sys.argv[sys.argv.index("--seconds") + 1]) if "--seconds" in sys.argv else 300.0
    deadline = time.time() + seconds
    while time.time() < deadline:
        if until_pid is not None:
            try:
                os.kill(until_pid, 0)
            except OSError:
                return 0
        answer_once(serial)
        time.sleep(2)
    return 0


if __name__ == "__main__":
    sys.exit(main())
