---
packages: [react-native]
type: fix
wire: false
commits: []
---
Interactions (`<ArgusTouchBoundary>`): the kind of a committed text-field change is read from every fiber that
renders the field, from its native view up to the next native view above it: an app's wrapper component that passes
`keyboardType="email-address"` / `textContentType="emailAddress"` / `autoComplete="email"` on with `...rest`, React
Native's `TextInput` and its inner component. 0.8.0 read only the `TextInput` fiber, so such a field was recorded
as kind `text` instead of `email` (found in the first real Android store build, 2026-11-15). The secure-field rule
uses the same fibers and secret wins: a `secureTextEntry` (or password / one-time-code / card) prop on any of them
makes the field secret, so it never gets a length class. Value and length rules are unchanged.
