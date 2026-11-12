import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vitest/config';

export default defineConfig({
  resolve: { alias: { '@argus-sdk/core': fileURLToPath(new URL('../sdk-core/src/index.ts', import.meta.url)) } },
  test: {
    include: ['test/**/*.test.ts'],
    // Child-process tests run the BUILT package; make sure dist is present and fresh.
    globalSetup: ['test/global-setup.ts'],
    testTimeout: 20_000,
  },
});
