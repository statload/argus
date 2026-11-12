// The generated module defines globalThis.__ARGUS_ARTIFACT_SET_ID__. It is written by build.mjs
// BEFORE bundling, so the id is part of the bundle and of its source map (nothing is patched later).
import './generated/artifact-set.js';
import { captureException, flush, getHealth, init, startOperation, track } from '@argus-sdk/browser';

declare const process: { env: { ARGUS_DSN: string; ARGUS_RELEASE: string } };

const el = <T extends HTMLElement>(id: string): T => document.getElementById(id) as T;
const log = (line: string): void => {
  el('log').textContent += `${new Date().toISOString().slice(11, 23)}  ${line}\n`;
};

// Build-time DSN (ARGUS_DSN=… pnpm build), or ?dsn=… for a quick try without rebuilding.
const dsn = new URLSearchParams(location.search).get('dsn') || process.env.ARGUS_DSN;
const artifactSetId = (globalThis as { __ARGUS_ARTIFACT_SET_ID__?: string }).__ARGUS_ARTIFACT_SET_ID__;

const client = init({
  dsn,
  release: process.env.ARGUS_RELEASE,
  environment: 'development',
  artifactSetId,
  // Only these origins receive `traceparent`; everything else is recorded as [external].
  tracePropagationTargets: [location.origin],
});
el('status').textContent = client.enabled
  ? `Argus enabled · artifact set ${artifactSetId ?? '(none)'}`
  : 'Argus disabled: build with ARGUS_DSN=… or open this page with ?dsn=http://<ingest key>@host:port';

function priceOf(listing: { price?: { amount: number } }): number {
  return listing.price!.amount; // TypeError when price is missing
}

el('throw').onclick = () => {
  log('throwing an uncaught TypeError (see the console)');
  priceOf({});
};

el('reject').onclick = () => {
  log('rejecting a promise nobody handles');
  void Promise.reject(new Error('offer could not be loaded'));
};

el('handled').onclick = () => {
  try {
    JSON.parse('{not json');
  } catch (err) {
    log(`handled error captured: ${captureException(err, { attributes: { where: 'settings.import' } })}`);
  }
};

el('fetch-404').onclick = async () => {
  const res = await fetch('/api/listings/1234?token=never-recorded');
  log(`fetch /api/listings/1234 → ${res.status} (recorded as route /api/listings/:id)`);
};

el('fetch-fail').onclick = async () => {
  try {
    await fetch('http://127.0.0.1:9/unreachable');
  } catch (err) {
    log(`fetch failed: ${(err as Error).message} (a network event with outcome=error; not an error event unless you capture it)`);
  }
};

let page = 0;
el('navigate').onclick = () => {
  history.pushState({}, '', `/listings/${++page}`);
  log(`navigated to ${location.pathname} (recorded as /listings/:id)`);
};

el('operation').onclick = async () => {
  const op = startOperation('offer.submit', { listing: 'L1' });
  await new Promise((r) => setTimeout(r, 150));
  if (Math.random() < 0.5) {
    op.succeed();
    log(`operation ${op.operation_id} completed`);
  } else {
    op.fail('OFFER_LIMIT', new Error('offer above limit'));
    log(`operation ${op.operation_id} failed (OFFER_LIMIT)`);
  }
};

el('flush').onclick = async () => {
  const ok = await flush(3000);
  const h = await getHealth();
  log(`flush ${ok ? 'done' : 'timed out'} · delivered=${h?.delivered} queued=${h?.queue_depth} storage=${h?.storage} last_failure=${h?.last_failure ?? '-'}`);
};

track('example.loaded');
