// Argus' own Metro integration (no vendor wrapper). `withArgus` adds one generated polyfill per
// platform that defines globalThis.__ARGUS_ARTIFACT_SET_ID__ — compiled into the bundle before
// Hermes runs, so bundle and source map stay consistent.
//
// The id comes from the environment of the build that creates the bundle:
//   ARGUS_ARTIFACT_SET_ID_IOS / ARGUS_ARTIFACT_SET_ID_ANDROID   (or ARGUS_ARTIFACT_SET_ID for a
//   single-platform build). The @argus-sdk/expo config plugin reads the same variables for the
//   native side, so the embedded bundle and the native binary share one artifact set.
const { getDefaultConfig } = require('expo/metro-config');
const { withArgus } = require('@argus-sdk/build-tools/metro');

module.exports = withArgus(getDefaultConfig(__dirname));
