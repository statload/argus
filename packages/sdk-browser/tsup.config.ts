import { defineConfig } from 'tsup';

export default defineConfig({
  entry: { index: 'src/index.ts', compat: 'src/compat.ts', react: 'src/react.ts', next: 'src/next.ts' },
  format: ['esm', 'cjs'],
  dts: true,
  clean: true,
  sourcemap: true,
  target: 'es2020',
  platform: 'browser',
  splitting: true,
  external: ['react', '@argus-sdk/core'],
  tsconfig: 'tsconfig.build.json',
});
