// Node fatal path: an uncaught exception must still terminate the process with Node's own exit code.
import { init } from '@argus-sdk/node';

init({ dsn: process.env.ARGUS_DSN!, release: 'worker@1.0.0', environment: 'e2e', artifactSetId: process.env.ARGUS_WORKER_ARTIFACT_SET_ID, spoolDir: process.env.ARGUS_SPOOL_DIR });

function reconcileLedger(): never {
  throw new Error('ledger reconciliation invariant violated');
}

if (process.env.FATAL === '1') {
  setTimeout(reconcileLedger, 10);
} else {
  // Second start: drains the emergency record written by the crashed run.
  const { flush } = await import('@argus-sdk/node');
  setTimeout(async () => {
    await flush(5000);
    console.log('drained');
    process.exit(0);
  }, 300);
}
