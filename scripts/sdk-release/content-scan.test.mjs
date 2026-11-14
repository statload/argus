// node --test scripts/sdk-release/content-scan.test.mjs   (CI job `js`)
//
// The content rules of the tarball check (content-scan.mjs) and check-tarballs.mjs itself: a minimal
// clean package passes, and the same package with one planted .env, token, fixture or personal value
// fails with that problem named. Tarballs are written here (ustar + gzip), no pnpm, no network.
import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import zlib from 'node:zlib';
import { fileURLToPath } from 'node:url';
import { scanEntry, tcknValid } from './content-scan.mjs';

const here = path.dirname(fileURLToPath(import.meta.url));
const scan = (file, text) => scanEntry('@getargus/core', file, Buffer.from(text));

// Values built at run time so this file itself holds no complete secret-shaped literal.
const hex64 = 'ab'.repeat(32);
const planted = {
  argus: `argus_${'pk'}_${hex64}`,
  github: `gh${'p'}_${'A'.repeat(36)}`,
  aws: `AK${'IA'}${'ABCDEFGHIJKLMNOP'}`,
  slack: `xox${'b'}-1234567890-abcdefghij`,
  jwt: `ey${'J'}hbGciOiJIUzI1NiJ9.ey${'J'}zdWIiOiIxMjM0NTY3ODkwIn0.abcdefghijklmnop`,
  pem: `-----BEGIN ${'RSA PRIVATE'} KEY-----`,
  whsec: `whsec_${hex64}`,
  // Shapes the scrubber's list (packages/sdk-core/src/shapes.ts) added to the scan in G17.
  openai: `sk-${'proj'}-${'A'.repeat(40)}`,
  stripeTest: `sk_${'test'}_${'A'.repeat(24)}`,
};

test('forbidden paths', () => {
  for (const f of ['.env', 'dist/.env.production', 'config/.npmrc', '.DS_Store', 'dist/index.js.map', 'test/a.js', 'src/__tests__/x.ts', 'fixtures/user.json', 'dist/a.test.js', 'tsconfig.json', 'tsconfig.tsbuildinfo', 'certs/server.pem', 'keys/signing.key', 'npm-debug.log', '.github/workflows/x.yml', '.vscode/settings.json']) {
    assert.ok(scan(f, '').length > 0, `${f} must be refused`);
  }
  for (const f of ['dist/index.js', 'README.md', 'LICENSE', 'package.json', 'ios/Core/ContextStore.swift', 'dist/environment.js', 'dist/keys.js']) {
    assert.deepEqual(scan(f, ''), [], `${f} must pass`);
  }
});

test('secret-shaped content', () => {
  for (const [what, value] of Object.entries(planted)) {
    assert.ok(scan('dist/index.js', `const x = "${value}";`).length > 0, `${what} must be found`);
  }
  // Prefixes alone (the SDK checks the shape of the key it is given) are not credentials.
  assert.deepEqual(scan('dist/index.js', 'if (!key.startsWith("argus_pk_")) throw new Error("not an ingest key")'), []);
  assert.deepEqual(scan('dist/index.js', 'const RE_JWT = /eyJ[A-Za-z0-9_-]{5,}\\.[A-Za-z0-9_-]{5,}\\.[A-Za-z0-9_-]{5,}/;'), []);
  // The scrubber's own source, which ships in core, describes these shapes without being one.
  const shapes = fs.readFileSync(path.join(here, '../../packages/sdk-core/src/shapes.ts'), 'utf8');
  assert.deepEqual(scan('dist/index.js', shapes), []);
});

test('personal-data-shaped content, with checksums', () => {
  assert.ok(scan('README.md', 'contact jane.doe@gmail.com').length > 0);
  assert.deepEqual(scan('README.md', 'contact you@example.com or ops@argus.test'), []);
  assert.ok(scan('README.md', 'card 4111 1111 1111 1111').length > 0, 'Luhn-valid card');
  assert.deepEqual(scan('README.md', 'not a card 4111 1111 1111 1112'), [], 'fails Luhn');
  assert.ok(scan('README.md', 'tel +90 532 123 45 67').length > 0);
  assert.ok(tcknValid('10000000146'));
  assert.ok(scan('README.md', 'TCKN 10000000146').length > 0);
  assert.deepEqual(scan('README.md', 'run 43496939271'), [], 'eleven digits without a valid TCKN checksum');
  assert.ok(scan('README.md', 'IBAN TR33 0006 1005 1978 6457 8413 26').length > 0);
  assert.ok(scan('README.md', 'IBAN DE89370400440532013000').length > 0);
  assert.deepEqual(scan('README.md', 'build DE00370400440532013000'), [], 'fails mod 97');
  // UUIDs are identifiers (their last groups can pass Luhn), as in the scrubber.
  assert.deepEqual(scan('dist/index.js', 'const NS = "0193b2c4-0000-7000-8000-000000000003";'), []);
  // Binary files are not read as text.
  assert.deepEqual(scan('native-core/android/jniLibs/x86_64/libargus_core.so', 'jane.doe@gmail.com'), []);
});

// ---- check-tarballs.mjs end to end

function tarball(files) {
  const blocks = [];
  for (const [name, content] of Object.entries(files)) {
    const data = Buffer.from(content);
    const h = Buffer.alloc(512);
    h.write(`package/${name}`, 0, 100, 'utf8');
    h.write('0000644\0', 100);
    h.write('0000000\0', 108);
    h.write('0000000\0', 116);
    h.write(`${data.length.toString(8).padStart(11, '0')}\0`, 124);
    h.write('00000000000\0', 136);
    h.write('        ', 148);
    h.write('0', 156);
    h.write('ustar\0', 257);
    h.write('00', 263);
    let sum = 0;
    for (const b of h) sum += b;
    h.write(`${sum.toString(8).padStart(6, '0')}\0 `, 148);
    blocks.push(h, data, Buffer.alloc((512 - (data.length % 512)) % 512));
  }
  blocks.push(Buffer.alloc(1024));
  return zlib.gzipSync(Buffer.concat(blocks));
}

function pack(extra) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'argus-scan-'));
  const manifest = { name: '@getargus/core', version: '9.9.9', license: 'MIT', main: './dist/index.js', publishConfig: { access: 'public' }, repository: { url: 'git+https://example.com/argus.git' } };
  const files = { 'package.json': JSON.stringify(manifest), LICENSE: 'MIT License\n\nCopyright', 'README.md': '# core\n', 'dist/index.js': 'export const SDK_VERSION = "9.9.9";\n', ...extra };
  const buf = tarball(files);
  fs.writeFileSync(path.join(dir, 'core.tgz'), buf);
  const unpackedSize = Object.values(files).reduce((n, c) => n + Buffer.byteLength(c), 0);
  fs.writeFileSync(path.join(dir, 'packs.json'), JSON.stringify([{ name: '@getargus/core', version: '9.9.9', file: 'core.tgz', size: buf.length, unpackedSize }]));
  return dir;
}

function check(dir) {
  const r = spawnSync(process.execPath, [path.join(here, 'check-tarballs.mjs'), dir], { encoding: 'utf8' });
  fs.rmSync(dir, { recursive: true, force: true });
  return r;
}

test('check-tarballs.mjs: a clean package passes', () => {
  const r = check(pack({}));
  assert.equal(r.status, 0, r.stderr + r.stdout);
});

test('check-tarballs.mjs: planted files and values fail', () => {
  const cases = [
    [{ '.env': 'DATABASE_URL=postgres://u:p@h/db\n' }, 'local file shipped: .env'],
    [{ 'fixtures/users.json': '[]' }, 'test file shipped: fixtures/users.json'],
    [{ 'dist/key.pem': 'x' }, 'key material shipped: dist/key.pem'],
    [{ 'dist/config.js': `export const KEY = "${planted.argus}";` }, 'Argus credential in dist/config.js'],
    [{ 'dist/config.js': `export const T = "${planted.github}";` }, 'GitHub token in dist/config.js'],
    [{ 'README.md': 'Reported by jane.doe@gmail.com' }, 'e-mail address in README.md'],
    [{ 'dist/data.json': '{"tckn":"10000000146"}' }, 'Turkish identity number (TCKN) in dist/data.json'],
  ];
  for (const [extra, expected] of cases) {
    const r = check(pack(extra));
    assert.equal(r.status, 1, `${expected}: expected failure\n${r.stdout}`);
    assert.ok(r.stderr.includes(expected), `expected "${expected}" in:\n${r.stderr}`);
  }
});
