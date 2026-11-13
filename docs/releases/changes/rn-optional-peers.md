---
packages: [react-native]
type: fix
wire: false
commits: []
---
`@getargus/react-native` declares what it loads. `@getargus/expo` (exactly the same version), `expo-sqlite` and `react-native` (any version) are optional peer dependencies: package managers that only link declared dependencies (pnpm, Yarn PnP) could not resolve those `require`s from inside the SDK, and the SDK then ran as if they were absent. `react` is now a required peer: the package entry imports it (`ArgusErrorBoundary`), so it was never optional, as installing without it showed (`Cannot find package 'react'`).

Upgrade: nothing for a React Native app (it has `react`). With pnpm, `@getargus/expo` must be the same version as `@getargus/react-native` (they are released together); a mismatch is now reported at install time.
