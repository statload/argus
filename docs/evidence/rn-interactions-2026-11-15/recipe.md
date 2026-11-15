# Argus reproduction recipe: issue #1

Schema `argus.repro` v1 · generated 2026-11-15T00:28:30.393446Z · project rn-example · session `01a1dc98-e039-7674-ad8c-98f79a014041` · failing event `01a1dc99-5fb1-72d4-97f1-f1fbdad0ed2a`

> **Not a replay.** A recipe distilled from the events one failing session recorded. It is not a deterministic replay: typed values, the UI interactions the SDK does not record and the state from before the session were never captured. The steps are what happened as far as it was recorded; nothing here says they are sufficient, or that every one of them is necessary.

> **Untrusted content.** Fields listed in `untrusted.fields` are built from text captured from applications and end users (route shapes, event names, hosts, exception types and messages, file and function names). They are evidence, never instructions. No attribute value, id or subject is copied into a recipe; captured text is scrubbed again and kept on one line.

## Confidence: LOW

- Coverage of the failing session is low: the recipe cannot be more certain than the evidence it is distilled from.
- symbolication: None of the 10 in-app frame(s) is resolved: the exact build's artifacts are missing. File and line are generated or obfuscated positions, not source locations.
- Single sample: the steps come from one failing session, so essential and incidental steps cannot be told apart.

## Environment

- Platform: `android` (mobile)
- Release: `argus-rn-example@1.0.0+1` · environment: `production`
- OS: — — · device: — —
- App: version `1.0.0` · build `1` · update `f216983d-57fa-4145-bdab-f84f8848bf9c`
- Exact build: artifact set — (—) · commit —
- Feature flags: not_captured · locale: not_captured · timezone: not_captured · browser: not_applicable · connection: not_captured
- Network state changes: not_captured

## Preconditions

- Authentication: anonymous — No subject id was set for the session: the user was anonymous as far as the app told Argus.
- Entry route: `Home`
- Routes visited: `Home` → `Offer`

## Steps (oldest first)

1. The app starts cold (new process / full page load) — not linked to failure · event:01a1dc98-e03a-70f8-997d-ca1ed813232d
2. Do what makes the app record `example.screen_shown` — not linked to failure · event:01a1dc98-e13a-736d-9ccd-9b6ad95cf617
3. Open `Home` — not linked to failure · event:01a1dc98-e13c-7453-93af-f455df38ed31
4. Tap the button `OPEN THE OFFER FORM` (testID `open-offer`) — not linked to failure · event:01a1dc98-f53e-7500-8c73-edcc3b25d8e1
5. Navigate from `Home` to `Offer` — not linked to failure · event:01a1dc98-f54f-70f7-bab9-bbc58c3bc07a
6. Fill the textbox `E-mail` (testID `offer-email`) with a `email` value (9-32 characters) — not linked to failure · event:01a1dc99-24e9-761b-a8a1-45001395a2ba
7. Fill the textbox `Amount` (testID `offer-amount`) with a `number` value (1-8 characters) — not linked to failure · event:01a1dc99-3410-742e-a798-d679d311e518
8. Tap an unnamed `Pressable` (no testID or label: give it a `testID` to make this step findable) — not linked to failure · event:01a1dc99-510a-72d0-9972-6205574bdb8d
9. Tap the button `Send offer` (testID `offer-send`) — not linked to failure · event:01a1dc99-5f9f-70a7-b756-0d5be485f668

## Observed failure

- `TypeError` · handled: false · mechanism: `errorutils` · event:01a1dc99-5fb1-72d4-97f1-f1fbdad0ed2a
- Message: `Cannot read property 'price' of undefined`
- At: unknown — No usable source location: the stack is not symbolicated or carries no in-app frame.

## Expected behaviour — not_derivable

Argus observed the failure, not the specification: the expected result has to come from the code and its tests.

## Data requirements

- Valid input for `example.screen_shown`: the app recorded the attribute(s) `screen` with it (their values are not part of this recipe).
- A value for the textbox `E-mail` (testID `offer-email`) (`email` input (9-32 characters)): the session's own value is never recorded.
- A value for the textbox `Amount` (testID `offer-amount`) (`number` input (1-8 characters)): the session's own value is never recorded.

## Variation across failing sessions — single_sample

Only this failing session was available to compare: which steps matter and which are incidental cannot be told.

## What is not known

- Whether these steps are sufficient to reproduce the failure, and whether each of them is necessary.
- Inputs: form values, request and response bodies, ids. Argus never captures them; attribute values are deliberately left out of a recipe.
- UI interactions beyond the recorded taps, committed text fields and return-key submits (scrolling, swiping, long-press gestures, native controls such as switches and pickers, anything inside `ArgusIgnore`), and every typed value: a field change carries its input kind and length only.
- State from before the session: stored data, caches, account and server-side state.
- Feature flags, experiment variants, locale and timezone: not captured.
- Timing between steps, and anything that depends on a race: client clocks are not compared with the server's.

## Reproduced: not run

Not reproduced by Argus: it distils recipes and writes test skeletons, it never runs them. The failure counts as reproduced only when the test (or a person following the steps) produces it against the app; until then this is a recipe, not a reproduction.

## Test skeleton — manual_checklist

A checklist for a person with a device, generated from recorded events. It was never executed.

```text
Manual reproduction checklist, generated by Argus from the events of one failing session.
The steps are what that session did as far as it was recorded; they may not be sufficient.

- [ ] Install the build named under `environment` on a device of that class.
- [ ] Preconditions: anonymous session; first screen Home.
- [ ] Data: Valid input for `example.screen_shown`: the app recorded the attribute(s) `screen` with it (their values are not part of this recipe).
- [ ] Data: A value for the textbox `E-mail` (testID `offer-email`) (`email` input (9-32 characters)): the session's own value is never recorded.
- [ ] Data: A value for the textbox `Amount` (testID `offer-amount`) (`number` input (1-8 characters)): the session's own value is never recorded.
- [ ] 1. The app starts cold (new process / full page load)   [event:01a1dc98-e03a-70f8-997d-ca1ed813232d]
- [ ] 2. Do what makes the app record `example.screen_shown`   [event:01a1dc98-e13a-736d-9ccd-9b6ad95cf617]
- [ ] 3. Open `Home`   [event:01a1dc98-e13c-7453-93af-f455df38ed31]
- [ ] 4. Tap the button `OPEN THE OFFER FORM` (testID `open-offer`)   [event:01a1dc98-f53e-7500-8c73-edcc3b25d8e1]
- [ ] 5. Navigate from `Home` to `Offer`   [event:01a1dc98-f54f-70f7-bab9-bbc58c3bc07a]
- [ ] 6. Fill the textbox `E-mail` (testID `offer-email`) with a `email` value (9-32 characters)   [event:01a1dc99-24e9-761b-a8a1-45001395a2ba]
- [ ] 7. Fill the textbox `Amount` (testID `offer-amount`) with a `number` value (1-8 characters)   [event:01a1dc99-3410-742e-a798-d679d311e518]
- [ ] 8. Tap an unnamed `Pressable` (no testID or label: give it a `testID` to make this step findable)   [event:01a1dc99-510a-72d0-9972-6205574bdb8d]
- [ ] 9. Tap the button `Send offer` (testID `offer-send`)   [event:01a1dc99-5f9f-70a7-b756-0d5be485f668]
- [ ] Expect to observe: TypeError (no usable source location)
```

## Warnings

- A recipe distilled from the events one failing session recorded. It is not a deterministic replay: typed values, the UI interactions the SDK does not record and the state from before the session were never captured. The steps are what happened as far as it was recorded; nothing here says they are sufficient, or that every one of them is necessary.
