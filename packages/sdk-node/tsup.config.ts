import { defineConfig } from 'tsup';

export default defineConfig({
  entry: { index: 'src/index.ts', compat: 'src/compat.ts', next: 'src/next.ts', 'next-edge': 'src/next-edge.ts', trpc: 'src/trpc.ts', bullmq: 'src/bullmq.ts', pg: 'src/pg.ts', postgres: 'src/postgres.ts', redis: 'src/redis.ts', http: 'src/http-client.ts' },
  format: ['esm', 'cjs'],
  dts: true,
  clean: true,
  sourcemap: false,
  target: 'node18',
  platform: 'node',
  splitting: true,
  external: ['@getargus/core'],
  tsconfig: 'tsconfig.build.json',
});
