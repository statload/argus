// Evaluated before src/argus.ts (see index.ts): code that fails here runs before init(), i.e.
// before the JS SDK exists. Only the full-stack matrix scenario `fs.before_init` throws here; the
// native crash handler (installed by @getargus/expo before JavaScript) is the only one that sees it.
import { CrashLab } from './crash-lab';

if (CrashLab?.scenario?.() === 'fs.before_init') {
  throw new Error('Argus example: error before init');
}
