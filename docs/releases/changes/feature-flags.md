---
packages: [core, browser, node, react-native]
type: feature
wire: true
commits: [53a2c19, 85ce5f7]
---
Feature flag and experiment evaluations can be attached to failures: `setFlags(flags)` (replaces the set), `setFlag(key, variant)` (`null` / `undefined` removes it), `clearFlags()`, `getFlags()`, `watchFlags(source)` for a provider with `getAll` and optional `onChange`, and `openFeatureHook(setFlag)` for OpenFeature (`OpenFeature.addHooks(openFeatureHook(setFlag))`); all exported from `@getargus/core`, `@getargus/browser`, `@getargus/node` and `@getargus/react-native`. `captureException(err, { flags })` adds per-error evaluations (for servers, where a process-wide set would be wrong). Errors and crashes carry the set in effect; with sessions, `session.start` and one `session.flags` event after a change declare the session's flags, which gives the server a denominator for flag correlation (`flagExposure`, default true). On React Native the set is also written to the device so a native crash reported at the next launch carries it. A variant is a string (at most 64 characters after scrubbing), a boolean or a finite number; at most 64 flags per event. Flag keys are not matched against the sensitive-key list; string variants are scrubbed. `reset()` (logout) clears the set.

Wire: new `flags` object on `error`, `crash` and `session` events and a new `session` / `session.flags` event (wire-v1 §3.2, §10). The server stores unknown fields as they are, so a server older than this repository's `main` accepts them; the flag read side (`/issues/{issue}/flags`) needs the current server, which rejects an event whose `flags` is not an object.

Upgrade: nothing is sent unless the app sets flags. With flags set and sessions on, expect one extra `session.flags` event per change (changes within one second are one event; at most 20 per session); `flagExposure: false` turns the session declaration off.
