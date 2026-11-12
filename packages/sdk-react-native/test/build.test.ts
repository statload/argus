import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const dist = join(__dirname, '..', 'dist');
const built = existsSync(join(dist, 'index.cjs'));

/**
 * About the build output, not the sources: Metro resolves the `react-native` export condition to
 * the CJS files and only bundles what it can see as a literal `require('…')`. Seen on the iOS
 * simulator with the splitting build of 0.4.0: the optional packages hid behind esbuild's
 * `__require` shim, so the app died at start with `Requiring unknown module "expo-sqlite"`.
 * Runs after `pnpm build` (the repo's verify order); skipped when there is no dist yet.
 */
describe.skipIf(!built)('build output as Metro reads it', () => {
  const read = (ext: string): string =>
    readdirSync(dist)
      .filter((f) => f.endsWith(ext))
      .map((f) => readFileSync(join(dist, f), 'utf8'))
      .join('\n');

  it.each(['.cjs', '.js'])('%s: every optional package is required literally, inside a try block', (ext) => {
    const code = read(ext);
    expect(code).not.toMatch(/\b__require\(/);
    for (const id of ['@getargus/expo', 'expo-sqlite', 'react-native']) {
      expect(code).toMatch(new RegExp(`try \\{\\s*return require\\s*\\("${id.replace('/', '\\/')}"\\)`));
    }
  });

  it('index and compat still share one copy of the module state', () => {
    for (const ext of ['.cjs', '.js']) {
      const chunks = readdirSync(dist).filter((f) => f.startsWith('chunk-') && f.endsWith(ext));
      expect(chunks).toHaveLength(1);
      // The module-level `current` slot of src/index.ts exists once, in the shared chunk.
      expect(readFileSync(join(dist, `index${ext}`), 'utf8')).not.toMatch(/function teardownCurrent/);
      expect(readFileSync(join(dist, `compat${ext}`), 'utf8')).not.toMatch(/function teardownCurrent/);
      expect(read(ext).match(/function teardownCurrent/g)).toHaveLength(1);
    }
  });
});
