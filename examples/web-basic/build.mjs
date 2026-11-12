// Bundles src/main.ts with esbuild into dist/app.js + dist/app.js.map and prints (or, with
// --upload, runs) the matching `argus artifacts upload` command.
import { cpSync, mkdirSync, rmSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { build } from 'esbuild';
import { formatCommand, newArtifactSetId, planFiles, runUploads, uploadArgs, writeArtifactSetModule } from '@argus-sdk/build-tools';

const here = (p) => fileURLToPath(new URL(p, import.meta.url));
const release = process.env.ARGUS_RELEASE ?? 'web-basic@0.0.0';

// 1. Build identity first: generated once per build, compiled into the bundle, used for the upload.
const artifactSetId = process.env.ARGUS_ARTIFACT_SET_ID ?? newArtifactSetId('web-basic');
writeArtifactSetModule({ file: here('./src/generated/artifact-set.js'), artifactSetId });

// 2. Bundle. `external` source maps: the .map file is written but not referenced from app.js,
//    so it can be uploaded to Argus and kept off the public web server.
rmSync(here('./dist'), { recursive: true, force: true });
mkdirSync(here('./dist'), { recursive: true });
await build({
  entryPoints: [here('./src/main.ts')],
  outfile: here('./dist/app.js'),
  bundle: true,
  minify: true,
  sourcemap: 'external',
  format: 'iife',
  target: 'es2020',
  define: {
    'process.env.ARGUS_DSN': JSON.stringify(process.env.ARGUS_DSN ?? ''),
    'process.env.ARGUS_RELEASE': JSON.stringify(release),
  },
  logLevel: 'warning',
  // @argus-sdk/browser's ESM build imports an empty shared chunk; esbuild's note about it is noise here.
  logOverride: { 'ignored-bare-import': 'silent' },
});
cpSync(here('./src/index.html'), here('./dist/index.html'));

// 3. Upload plan: frames will say `http(s)://<host>/app.js`, so the bundle is named `/app.js`.
const plan = planFiles({ artifactSetId, platform: 'web', paths: [here('./dist')], stripPrefix: here('./dist'), urlPrefix: '/', release });
console.log(`built dist/ · artifact set ${artifactSetId}`);
for (const f of plan.files) console.log(`  ${f.kind.padEnd(9)} ${String(f.size).padStart(8)}  ${f.path.slice(here('./').length)}`);

if (process.argv.includes('--upload')) {
  const [result] = await runUploads([plan]);
  process.exit(result?.code ?? 1);
} else {
  console.log('\nUpload the source map (needs ARGUS_UPLOAD_KEY and ARGUS_URL in the environment):\n');
  console.log(`  ${formatCommand('argus', uploadArgs(plan))}\n`);
  console.log('or: ARGUS_ARTIFACT_SET_ID=' + artifactSetId + ' pnpm upload   (rebuilds with the same id, then uploads)');
}
