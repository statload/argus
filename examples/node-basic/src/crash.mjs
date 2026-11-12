// Dies from an uncaught exception. The SDK does not keep the process alive and does not change
// the exit code: Node prints the error and exits with 1. A fatal record is written synchronously
// and is delivered by the NEXT start of either script (same event_id) — run `pnpm start` after this.
import { track } from '@argus-sdk/node';
import { setup } from './setup.mjs';

setup();
track('example.about_to_crash');

function loadConfig() {
  const config = undefined;
  return config.database.url; // TypeError: Cannot read properties of undefined
}

setTimeout(() => loadConfig(), 50);
