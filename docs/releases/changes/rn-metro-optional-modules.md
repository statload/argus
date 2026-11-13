---
packages: [react-native]
type: fix
wire: false
commits: [f7b7b3c]
---
Under Metro, `@getargus/react-native` 0.3.0 never loaded its optional modules: the built files called `@getargus/expo`, `expo-sqlite` and `react-native` through esbuild's `__require` shim (present in the published `dist/chunk-*.js` / `.cjs`), which Metro does not follow. The SDK ran without the native bridge, without AppState and without the SQLite queue, and opening the queue could end the app with `Requiring unknown module "expo-sqlite"`. The build now emits a literal `require(...)` in both formats, and fails if a `__require(` call survives; the packed tarball is bundled with a real Metro by `scripts/rn-metro-bundle-check.sh`.

Upgrade: apps that worked around this on 0.3.0 by passing `native`, `runtime.appState` and `platform` to `init` by hand and setting `persist: false` can remove those options. With `persist` back on (the default), the offline queue is durable again (SQLite through `expo-sqlite`, or `mmkv`), and the SDK may open its own database file `argus-spool.db` on the device.
