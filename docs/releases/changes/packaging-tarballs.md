---
packages: [core, browser, node, react-native, expo, build-tools]
type: fix
wire: false
commits: []
---
The tarballs carry only what runs. No source maps any more (`dist/*.map`, `build/*.map`: about 60 % of the unpacked size of every package; `core` 982 KiB → 405 KiB unpacked, `build-tools` 4.0 MiB → 1.4 MiB). `@getargus/expo` no longer ships its Swift tests (`ios/Tests`), Kotlin tests (`android/src/test`) or the plugin's tests, and its stale compiler output is cleaned before every build. Every tarball is checked before publishing and installed from a registry into clean projects (`scripts/sdk-release/`, CI job `packages`).

Upgrade: stack frames inside the SDK itself now point at the shipped `dist/*.js` / `.cjs` files (readable, not minified) instead of the SDK's TypeScript sources. Your own code's frames are unaffected.
