# React Native interactions on an Android emulator (2026-11-15, ADR 0042)

`examples/rn-expo` Release build (React Native 0.86.3, React 19.2.3, Expo SDK 57, New Architecture, Hermes, R8),
installed on a fresh Android 14 / API 34 arm64 emulator; a local Argus of this branch (Postgres 18).

| File | What |
|---|---|
| `1-home.png`, `2-offer-filled.png`, `3-after-send.png` | the screens of the driven session (after "Send offer" the root is gone: the `TypeError` is fatal in this RN version) |
| `stored-events.txt` | every domain / navigation / error event Argus stored, with its attributes: session 1 driven by `adb input`, session 2 by the generated Maestro flow |
| `issues.txt` | issue #1 with 2 occurrences |
| `recipe.json`, `recipe.md` | `GET …/issues/1/repro` (JSON, Markdown): the taps and fields as steps, the manual checklist |
| `tests.json`, `argus-repro-1.maestro.yaml`, `argus-repro-1.manifest.json` | `GET …/issues/1/repro/tests`: the Maestro flow and its manifest (`judged: false`) |
| `maestro-run.txt` | the Maestro run of that flow against the emulator |
| `interaction-cost.log` | the in-app measurement: describing a press from its event, recording it, the class at its cap |

Typed in session 1: `ali.veli@example.com`, `1250`, a note in the `ArgusIgnore`d field; tapped: a row showing
"Ayşe Yılmaz · Kadıköy". None of it is in any file here except this paragraph and the screenshots.
