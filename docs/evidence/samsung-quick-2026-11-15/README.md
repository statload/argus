# Quick crash-matrix subset on a Samsung phone, 2026-11-15

**Samsung Galaxy S21 FE (SM-G990E), Android 16 / API 36, One UI 8**, over USB, not rooted, **battery saver on**
(`low_power=1`), plugged in. One build: `examples/rn-expo` Release, Rust core on (the SDK default), symbols uploaded
by the build. A local Argus (`argus all`, Postgres 18) was reached through `adb reverse`. Configuration `core-nohook`,
started with `scripts/android-crash-matrix.sh --configs core-nohook --any-scenario --scenarios
handled,js_fatal,native,native_lib,anr,force_stop,exit_clean,offline_relaunch,oom`. These files hold no keys or DSNs.

**The run is not a clean result.** From 03:06 local time, before the run started, the touchscreen reported a touch
held down without a break: about 57 `userActivityFromNative : touch` events a minute until the screen was put to
sleep at 03:31. `dumpsys input` showed a pointer down whose tracking id kept changing (it was lifted and pressed again),
at about (689, 1759). Nobody was operating the phone at the time: these were phantom touches. They pressed buttons of
the example app and of system screens. The run was stopped and the phone was put to sleep so that the touches could
not operate anything else.

| File | Result |
|---|---|
| `s21fe-core-on-quick-run1.*` | 5 passed (`handled`, `js_fatal`, `native`, `force_stop`, `oom`), 2 failed (`offline_relaunch`, `exit_clean`, both caused by phantom touches, see below), 2 not_run (`anr`: the harness stopped when the ANR dialog was not found; `native_lib`: it would have run after `anr`) |

## What the failures were

`offline_relaunch` counted 3 crash issues and `exit_clean` counted 1. Read back from the server, every one of these
crashes has its own `process_run_id`, and their messages are "Argus crash lab: Java crash" and "Argus crash lab: pre-JS
crash". Those are the example app's **Android Java crash** and **Arm pre-JS crash for the next launch** buttons. Each
was a real, separate crash that phantom touches triggered in an `idle` / `exit_clean` launch. Argus recorded all of them
correctly: one issue occurrence per crash, and the OS exit record of each as an observation (`CRASH`), not a second
issue. **These failures do not show a product defect.**

`anr`: the main thread was blocked. The OS logged `ANR in dev.argus.example.rn` and showed "Application Not
Responding: dev.argus.example.rn". The focus left that dialog 0.3 s later, because phantom touches had opened the
Digital Wellbeing app timer underneath (started from the app's App info, which a phantom touch on the earlier crash
dialog had opened). The harness found no dialog to answer and stopped, which was the right thing to do. The cell did not
run to its end: `not_run`, not failed.

## What the Samsung showed that the emulator / G510 did not (as far as this run can tell)

1. **The crash dialog is Samsung's own.** After `Showing crash dialog` the system starts
   `com.samsung.android.lool/…iafd…` (`ACTION_START_APP_ERROR_DIALOG`, Device care) as well as the "Application Error:
   <pkg>" window. The harness never found the dialog in focus when it stopped the app, so "crash dialog answered" was
   never logged. Even so, the exit records said **`CRASH`**, not `USER_REQUESTED` as they did on the G510 with an
   unanswered dialog. On this phone, a force-stop while the dialog is up did not turn a crash into a user stop.
2. **Exit reasons** were the standard ones: `CRASH` for Java crashes and the OOM, observations on the server.
3. **Delivery with battery saver on (foreground):** the crash report reached Argus **0.5–0.9 s after the relaunch**
   (`native` 10.3 s, `oom` 15.6 s, `js_fatal` 9.7 s, `handled` 3.4 s from the start of the cell). The G510 core-on run
   (battery saver off) gave 10.5 / 15.7 / 9.2 / 3.8 s. Battery saver made no measurable difference while the app was in
   the foreground. `offline_relaunch` delivered at the first launch after going back online (38.5 s, G510 38.3 s).
4. **Play Protect** did not hold the install on this phone. Its dialog activity started once and needed no answer.
5. In `native`, the OS exit record of the one crashed process was reported twice. Both copies are observations with no
   issue and the cell passed. It is worth watching in a clean rerun.

## Not run

`anr`, `native_lib`. Also the background check: a handled error while offline, the app sent to the background, the
network back while it stays there (does battery saver hold the upload?). These need a rerun with the screen free of
phantom touches: check `dumpsys input` for a pointer that stays down before starting. `scripts/crash-matrix/run.py`
now refuses to tap unless this app has the focus. It cannot tell phantom touches from a person.
