import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';

const here = path.dirname(fileURLToPath(import.meta.url));

function newest(dir: string): number {
  let t = 0;
  for (const e of fs.readdirSync(dir, { withFileTypes: true })) {
    const p = path.join(dir, e.name);
    t = Math.max(t, e.isDirectory() ? newest(p) : fs.statSync(p).mtimeMs);
  }
  return t;
}

function ensureBuilt(pkgDir: string, entry: string): void {
  const out = path.join(pkgDir, 'dist', entry);
  if (fs.existsSync(out) && fs.statSync(out).mtimeMs >= newest(path.join(pkgDir, 'src'))) return;
  execFileSync('pnpm', ['exec', 'tsup'], { cwd: pkgDir, stdio: 'inherit' });
}

export default function setup(): void {
  ensureBuilt(path.resolve(here, '../../sdk-core'), 'index.cjs');
  ensureBuilt(path.resolve(here, '..'), 'index.cjs');
}
