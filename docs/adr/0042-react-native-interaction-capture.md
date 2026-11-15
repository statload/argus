# ADR 0042 — User interactions on React Native: a touch boundary that reads the touch's fiber

Status: accepted · 2026-11-15 · Scope: owner decision "do it for mobile, before the app goes to the store" (ADR 0040,
owner decision 4) · Builds on ADR 0040 (interactions, generated tests, runs), 0036 (reproduction map, followability),
0015 (flight recorder)

Code: `packages/sdk-react-native/src/interactions.ts` (`ArgusTouchBoundary`, `ArgusIgnore`, `describeTouch`),
`packages/sdk-react-native/src/index.ts` (`collect.interactions`), `crates/server/src/repro/{interaction,distill,build,maestro,generate}.rs`,
`crates/cli/src/repro_run.rs`, `examples/rn-expo/App.tsx` (screen `Offer`).
Proof: `packages/sdk-react-native/test/interactions.test.ts`, `crates/server/src/repro/{interaction,maestro}.rs` unit tests,
`crates/e2e/tests/repro.rs` (`a_react_native_session_becomes_taps_a_checklist_and_a_maestro_flow`),
`crates/e2e/tests/security_scrub.rs` (a React Native session in the corpus), and the emulator run in
`docs/evidence/rn-interactions-2026-11-15/`.

## Context

ADR 0040 made the browser record the click that triggered a failure, value-free; a mobile recipe stayed a checklist
without the taps. React Native has no event delegation an SDK can listen to, and what identifies an element for a test
(`testID`, `accessibilityLabel`, `role`) lives in props React holds, not in a native view an SDK can query.

## Options

| Mechanism | What it reads | Against it |
|---|---|---|
| **A. Patch `Pressable` / `Touchable*` / `TextInput`** (wrap their exports, or `React.createElement`) | the props of every press handler | changes the app's components and their identity (refs, memo, `displayName`), misses components imported before the patch and libraries with their own touchables, and has to follow every React Native release's internals of those components. An SDK must never change the app's behaviour. |
| **B. Explicit API only** (`<ArgusPressable>`, `trackTap('offer-send')`) | what the app passes | nothing is captured until every button of the app is rewritten; the failure path nobody instrumented is exactly the one a reproduction needs. |
| **C. Native view hierarchy** (Android `View` tag / iOS `accessibilityIdentifier` from a native touch listener) | `testID`, accessibility label | needs native code in two platforms for each RN release, sees the touched *native* view (a text inside a button) without knowing which component handled the press, and cannot tell a press from a scroll the way React's responder does. |
| **D. A boundary View whose capture listeners read the touch's fiber** (chosen) | `event._targetInst` → `return` / `memoizedProps` / `elementType.displayName` / `child` / `sibling` | reads a React internal. |

## Decision

**D**, built to fail closed. `<ArgusTouchBoundary>` (the app wraps its root once: `app/_layout.tsx` with expo-router)
renders one `View` (`flex: 1`, `pointerEvents="box-none"`, the same as the root view React Native itself renders) with
`onTouchStartCapture`, `onTouchEndCapture`, `onTouchCancelCapture`, `onChangeCapture`, `onEndEditingCapture` and
`onSubmitEditingCapture`. React dispatches touch and text-input events along the **host ancestors of the target's
fiber** (`traverseTwoPhase` in the renderer), so these listeners see every touch of the tree whatever native views
Fabric flattens (a `Modal`'s content is in the same React tree; not exercised on a device).

Why D: it changes nothing in the app (no component is replaced, no handler wrapped, the listeners return nothing React
acts on), sees every pressable — the app's own and its libraries' — and finds the component that *handled* the press
(the nearest ancestor with a function `onPress` / `onLongPress`) with the props the app's code gave it. The internal it
reads is the narrowest available: five field names on the fiber that have been stable since React 16 (`return`,
`child`, `sibling`, `memoizedProps`, `elementType`/`type`) plus the synthetic event's `_targetInst`, read-only.

Fail closed, concretely:

* no `_targetInst`, a value that is not an object, a walk that does not reach **this boundary's own View** (found by
  its listener, not by position) within 2000 ancestors, a cycle, a getter that throws: **nothing is recorded**, nothing
  throws into the app, health counts one `sdk_errors` per installation (not per touch);
* the listeners only read; recording is one `client.interaction()` call; a scroll costs a coordinate comparison;
* no capture is installed while the client is disabled, consent is withheld or `collect.interactions` is `false`
  (`capabilities.interactions`); `capabilities.interaction_boundary` says whether a boundary is mounted.

What is recorded (same events, fields and recorder class as the browser, wire-v1 §9.2, so the server grammar applies):

* `ui.click`: a touch that ended within 12 dp of where it started, with one finger, on a pressable that is not
  disabled (`disabled`, `accessibilityState.disabled`, `aria-disabled`); not a touch into a `TextInput` (focus).
* `ui.input`: a text field's committed change — at the end of editing, or when the user taps elsewhere / presses return
  after typing — with `input.kind` from `secureTextEntry` / `textContentType` / `autoComplete` / `keyboardType` /
  `inputMode` and `input.length` from the event's text length (the text is dropped at once). Secure fields (password,
  one-time code, card number) carry their kind only. The return key is `ui.key` `Enter` (React Native has no forms:
  this is the "submit where it has a meaning"). The kind props are read from every fiber of the one field — from the
  native view the event targets up to (not including) the next native view above it: an app's wrapper that passes them
  on with `...rest`, `TextInput`, React Native's `InternalTextInput` — and a secret kind on any of them wins
  (2026-11-15: 0.8.0 read the `TextInput` fiber alone, and the first real Android store build recorded an e-mail field
  behind a wrapper as `text`; `packages/sdk-react-native/test/interactions.test.ts`, "a wrapper component's props").
* The target: `tag` = the component's `displayName` (the outermost of the few ancestors sharing the same handler:
  `Button`, not the touchable it renders; never a function's `name`, which a release build minifies), `role` =
  `role` / `accessibilityRole` (`textbox` for a text field), `test_id` = `testID`, `href` = expo-router `Link`'s
  `href` as a route shape. `name` only from developer-written wording: `data-argus-name`, `accessibilityLabel` /
  `aria-label`, a field's `placeholder`, or — **as the browser does for button text** — the text of an element whose
  role is `button`, `tab`, `menuitem`, `checkbox`, `radio`, `switch` or `togglebutton`. The role is the developer's
  statement that the text is a control's wording; a row, card or link (the places user content lives) has no such
  role and its text is never read. 48 characters, no run of three digits, no `"` / `\`, then the scrubber.
* Not recorded: `<ArgusIgnore>` subtrees and anything under a `data-argus-ignore` prop; gestures; native controls
  without a press handler (`Switch`, sliders, pickers).
* Screen changes are the navigation tracker's events (`createNavigationTracker` / `trackRoute`), unchanged: the
  recipe interleaves them with the taps by sequence.

Server: a target from an iOS / Android event keeps a component name as `tag` (alphanumeric token, mixed case) and is
kept with its kind alone ("Tap an unnamed `Pressable` … give it a `testID`"), so a person following the recipe still
knows a tap happened there. Steps read "Tap", and name the testID next to the label (`Tap the button `Send offer`
(testID `offer-send`)`). Every other rule of the grammar is the browser's: what fails is dropped, never repaired.

Generated test: `GET …/repro/tests` gives a mobile session a **Maestro flow** (`argus-repro-<n>.maestro.yaml`,
`tapOn: { id }` / `tapOn: "<label>"`, `inputText` of a placeholder of the recorded kind and length, `pressKey: Enter`)
and a manifest with `layers[0] = { kind: "mobile", framework: "maestro", judged: false }`. It is **not judged**: Argus
does not run it, no run of it is reported (no file with a run role, `test_sha256: null`), and `argus repro run` refuses
it with that reason. A captured string with `$`, `{` or `}` is never written as a selector (Maestro evaluates `${…}`):
that step falls back to the label, else is not driven.

## Measured (docs/evidence/rn-interactions-2026-11-15)

`examples/rn-expo`, Release build (Hermes bytecode, R8), React Native 0.86.3 / React 19.2.3 / Expo SDK 57 — New
Architecture (Fabric, bridgeless), the only architecture React Native 0.82+ ships, so the old one was not built — on
an Android 14 (API 34, arm64) emulator, against a local Argus of this branch:

* Driven by `adb input` (real touches through the platform): open the offer form, type an e-mail and an amount, type
  into an `ArgusIgnore`d note field, tap a row showing a person's name, tap "Send offer" (throws a `TypeError` in its
  press handler). The stored session carries, in order: `ui.click` `Button` `OPEN THE OFFER FORM` (`open-offer`), the
  navigation, `ui.input` `email` `9-32` (`offer-email`), `ui.input` `number` `1-8` (`offer-amount`), `ui.click`
  `Pressable` (the row: kind only), `ui.click` `Send offer` (`offer-send`), then the error (sequence after the tap).
  No typed value, no row text, nothing of the ignored field in the stored events, recipe, Markdown or generated files.
* The recipe of the issue lists exactly those steps; the generated Maestro flow, run with Maestro against the same
  emulator (only the launch argument carrying the DSN added), drove the app to the same failure: issue #1 went to 2
  occurrences, the second session again with its taps. That is the person's judgement this ADR leaves to them: Argus
  did not judge the run.
* Cost on that emulator (Hermes, Release; loaded machine, three measurements of 2000 rounds): describing a press from
  its event (the walk to the boundary and the description) **14.5–35.3 µs**; recording it (`client.interaction`,
  snapshot + recorder) **10.6–24.8 µs**; memory at the class's cap 30 entries / 12 780 bytes. A touch that is a scroll
  costs a subtraction; a keystroke after the first in a field compares one reference.
* Package: `@getargus/react-native` tarball 101 645 → 112 122 bytes, unpacked 358 600 → 390 539 (`npm pack` of
  `main` 06a60a2 and of this change); budgets raised to 115 / 395 KiB with the reason in docs/releases/sizes.md.

## Limits (stated, not hidden)

* The fiber is a React internal. React DevTools and existing React Native touch-breadcrumb boundaries read the same
  fields; if a React release renames them, capture stops (fail closed) and health says so — it does not break the app. Re-run the emulator check on each React Native upgrade.
* A press handler that reports a handled error *synchronously* (`captureException` inside `onPress`) sends that error
  before its own tap is recorded: React dispatches `onPress` (responder release) before the touch-end listeners. An
  error *thrown* by the handler is rethrown after the event batch, so its tap comes first (measured); asynchronous
  failures come after.
* A field the user typed into and never left before the failure is not committed.
* Native controls without a press handler, gestures (swipe, pinch, long-press menus), and `Text` selection are not
  recorded. A `testID` is what makes a step findable; label text in another language than the test device's is not.
* iOS: not run (the same JavaScript; the touch and text events have the same shape in React Native's iOS view
  configs). No physical device.
* The Maestro flow is a starting point for a person or a CI job; it carries no assertion that the failure occurred.

## Owner decisions

1. Capture is on by default once `<ArgusTouchBoundary>` is mounted (as the browser's; `collect.interactions: false`
   turns it off). Mounting it is the app's explicit, one-line opt-in.
2. Reading the fiber (D) versus waiting for an explicit-API-only design (B).
3. The package budget raise (react-native 115 KiB tarball / 395 KiB unpacked).
4. Whether a Maestro run should become reportable and judged by fingerprint (a `argus repro run --maestro` that posts
   the device's observed error): not built.
