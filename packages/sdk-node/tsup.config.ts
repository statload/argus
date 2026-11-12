import { defineConfig } from 'tsup';

export default defineConfig({
  entry: { index: 'src/index.ts', compat: 'src/compat.ts', next: 'src/next.ts', 'next-edge': 'src/next-edge.ts', trpc: 'src/trpc.ts', bullmq: 'src/bullmq.ts' },
  format: ['esm', 'cjs'],
  dts: true,
  clean: true,
  sourcemap: true,
  target: 'node18',
  platform: 'node',
  splitting: true,
  external: ['@argus-sdk/core'],
  tsconfig: 'tsconfig.build.json',
});
