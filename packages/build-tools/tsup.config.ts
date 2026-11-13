import { defineConfig } from 'tsup';

export default defineConfig({
  entry: { index: 'src/index.ts', metro: 'src/metro.ts', next: 'src/next.ts', cli: 'src/cli.ts' },
  format: ['esm', 'cjs'],
  dts: true,
  clean: true,
  sourcemap: false,
  target: 'node18',
  platform: 'node',
  splitting: false,
  shims: true,
});
