import { defineConfig } from 'tsup';

export default defineConfig({
  entry: { index: 'src/index.ts', compat: 'src/compat.ts' },
  format: ['esm', 'cjs'],
  dts: true,
  clean: true,
  sourcemap: true,
  target: 'es2020',
  platform: 'neutral',
  // index and compat share module state (listener teardown): one chunk, not two copies.
  splitting: true,
  external: ['react', 'react-native', 'expo-sqlite', '@getargus/expo', '@getargus/core'],
  tsconfig: 'tsconfig.build.json',
});
