import { defineConfig } from 'tsup';

export default defineConfig({
  entry: { index: 'src/index.ts', compat: 'src/compat.ts' },
  format: ['esm', 'cjs'],
  dts: true,
  clean: true,
  sourcemap: false,
  target: 'es2020',
  platform: 'neutral',
  // index and compat share module state (listener teardown): one chunk, not two copies.
  splitting: true,
  external: ['react', 'react-native', 'expo-sqlite', '@getargus/expo', '@getargus/core'],
  tsconfig: 'tsconfig.build.json',
  plugins: [
    {
      // `splitting` (needed so index and compat share one copy of the module state) makes esbuild
      // emit ESM chunks, and in ESM it turns the guarded `require('expo-sqlite')` of
      // src/optional.ts into `__require('expo-sqlite')`; the CJS files are made from those chunks.
      // Metro only follows a literal `require('…')`: behind the shim the optional packages are
      // never bundled, so the SDK runs without native bridge and AppState, and the lazily required
      // `expo-sqlite` ends the app with "Requiring unknown module" (a require outside module load
      // is fatal in Metro, try / catch or not). Both formats get the literal call back; where no
      // `require` exists (Node ESM) it throws inside its try block, which reads as "not installed".
      // Same length on purpose, so the source maps stay exact.
      name: 'literal-require-for-metro',
      renderChunk(code) {
        const fixed = code.replace(/\b__require\(/g, 'require  (');
        if (/\b__require\(/.test(fixed)) throw new Error('a __require() call survived in the build');
        return fixed === code ? undefined : { code: fixed };
      },
    },
  ],
});
