// Shared SDK setup for both scripts.
import { fileURLToPath } from 'node:url';
import { init } from '@argus-sdk/node';

export function setup() {
  const dsn = process.env.ARGUS_DSN;
  if (!dsn) {
    console.error('Set ARGUS_DSN, e.g. ARGUS_DSN=http://<ingest key>@127.0.0.1:8787 pnpm start');
    process.exit(2);
  }
  return init({
    dsn,
    release: process.env.ARGUS_RELEASE ?? 'node-basic@0.0.0',
    environment: process.env.ARGUS_ENVIRONMENT ?? 'development',
    // Set when the code was bundled and its source maps were uploaded (see examples/web-basic).
    artifactSetId: process.env.ARGUS_ARTIFACT_SET_ID,
    // A persistent directory: queued events and the synchronous fatal record survive a crash and
    // are delivered by the next start (with the same event ids).
    spoolDir: fileURLToPath(new URL('../.argus-spool', import.meta.url)),
  });
}
