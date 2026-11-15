---
packages: [react-native]
type: feature
wire: true
commits: []
---
User interactions on React Native, for reproductions (ADR 0042, wire-v1 §9.2): `<ArgusTouchBoundary>` around the
app's root records taps (`ui.click`), committed text-field changes (`ui.input`) and the return key (`ui.key`
`Enter`) in the flight recorder class `interaction` (30 entries / 16 KiB) — the same events and the same value-free
`target` as `@getargus/browser`: the component's `displayName` as `tag` (`Pressable`, `Button`, `TextInput`),
`role` / `accessibilityRole`, `testID` as `test_id`, expo-router's `href` as a route shape, and a `name` only from
developer-written wording (`data-argus-name`, `accessibilityLabel` / `aria-label`, a field's `placeholder`, the text
of a button / tab / menu item / checkbox / radio / switch; never row, card or link text, nothing with a run of three
digits). A field change carries its kind and a length class, never the value; a secure field its kind only. Held in
memory and sent only when something fails. Nothing inside `<ArgusIgnore>` or under a `data-argus-ignore` prop is
recorded; off with `init({ collect: { interactions: false } })`; disabled or with consent withheld the boundary
records nothing. The target is read from React's fiber of the touch (read-only, bounded; nothing is recorded when its
shape is not the expected one). New exports: `ArgusTouchBoundary`, `ArgusIgnore`, `describeTouch`. Health:
`capabilities.interactions`, `capabilities.interaction_boundary`. The server accepts a React Native target (a
component name as `tag`, a tap without test id or name as "an unnamed <kind>"), words its steps as taps, and
generates a Maestro flow for a mobile session's recipe (not run and not judged by Argus).
