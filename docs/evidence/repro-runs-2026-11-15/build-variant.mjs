// Builds examples/web-basic with one source change, for the controls of the measurement (the repository
// is not touched): `node build-variant.mjs <name> <release>`; NAME = fixed | different.
// fixed: priceOf guards a missing price; different: the Throw button raises another error.
import { cpSync, mkdirSync, readFileSync, rmSync } from 'node:fs';
import { createRequire } from 'node:module';
const WB = new URL('../../../examples/web-basic/', import.meta.url).pathname;
const require = createRequire(WB + 'package.json');
const { build } = require('esbuild');
const tools = await import(require.resolve('@getargus/build-tools'));
const [name, release] = process.argv.slice(2);
const out = `<scratch>/variants/${name}`;
const patch = {
  fixed: (s) => s.replace('return listing.price!.amount; // TypeError when price is missing', 'return listing.price?.amount ?? 0;'),
  different: (s) => s.replace("log('throwing an uncaught TypeError (see the console)');", "log('throwing'); throw new RangeError('offer amount out of range');"),
}[name];
const artifactSetId = tools.newArtifactSetId(`web-basic-${name}`);
tools.writeArtifactSetModule({ file: WB + 'src/generated/artifact-set.js', artifactSetId });
rmSync(out, { recursive: true, force: true });
mkdirSync(out, { recursive: true });
await build({
  entryPoints: [WB + 'src/main.ts'],
  outfile: out + '/app.js',
  bundle: true,
  minify: true,
  sourcemap: 'external',
  format: 'iife',
  target: 'es2020',
  define: { 'process.env.ARGUS_DSN': JSON.stringify(process.env.ARGUS_DSN ?? ''), 'process.env.ARGUS_RELEASE': JSON.stringify(release) },
  logLevel: 'warning',
  logOverride: { 'ignored-bare-import': 'silent' },
  plugins: [{ name: 'variant', setup(b) { b.onLoad({ filter: /src[\\/]main\.ts$/ }, (a) => { const s = readFileSync(a.path, 'utf8'); const p = patch(s); if (p === s) throw new Error('patch did not apply'); return { contents: p, loader: 'ts' }; }); } }],
});
cpSync(WB + 'src/index.html', out + '/index.html');
const plan = tools.planFiles({ artifactSetId, platform: 'web', paths: [out], stripPrefix: out, urlPrefix: '/', release });
const [result] = await tools.runUploads([plan]);
console.log(`${name}: ${artifactSetId} upload exit ${result?.code}`);
