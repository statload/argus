---
packages: [expo]
type: fix
wire: false
commits: []
---
`@getargus/expo` now points `main`, `react-native` and `types` at its compiled `build/index.js` and `build/index.d.ts`. 0.3.0 pointed them at `src/index.ts`, so an app's TypeScript checked the package's source under the app's own compiler options (strictness flags the package was never written for), and `skipLibCheck` could not skip it. The TypeScript source is no longer in the tarball.

Upgrade: nothing to change. Imports stay `@getargus/expo`; Metro resolves the compiled entry.
