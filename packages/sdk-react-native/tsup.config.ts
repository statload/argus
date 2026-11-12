import { defineConfig } from 'tsup';

export default defineConfig({
  entry: { index: 'src/index.ts' },
  format: ['esm', 'cjs'],
  dts: true,
  clean: true,
  sourcemap: true,
  target: 'es2020',
  platform: 'neutral',
  external: ['react', 'react-native', 'expo-sqlite', '@argus-sdk/expo', '@argus-sdk/core'],
  tsconfig: 'tsconfig.build.json',
});
