import { defineConfig } from 'vitest/config';

const SERVER = process.env.ARGUS_SERVER ?? 'http://127.0.0.1:8787';

// The dashboard is a static SPA served by the Rust server (`--dashboard-dir apps/dashboard/dist`).
// No React plugin on purpose: esbuild's automatic JSX runtime is enough and keeps the
// dependency tree small (the cost is a full reload instead of fast refresh in dev).
export default defineConfig({
  base: '/',
  esbuild: { jsx: 'automatic' },
  server: {
    proxy: {
      '/api': { target: SERVER, changeOrigin: false },
      '/v1': { target: SERVER, changeOrigin: false },
    },
  },
  build: { outDir: 'dist', emptyOutDir: true, sourcemap: false, target: 'es2022' },
  test: {
    environment: 'happy-dom',
    setupFiles: ['src/test/setup.ts'],
    css: false,
    restoreMocks: true,
  },
});
