#!/usr/bin/env node
// Cost of the flight recorder per recorded entry (ADR 0015), on the built @getargus/core.
//
//   pnpm --filter @getargus/core build && node scripts/recorder-bench.mjs
//
// The same function runs in a browser: `scripts/p1-drive-browser.mjs` loads this file's
// `measure` through the example app's bundle and prints Chrome's numbers during the real run.
// Numbers are wall clock on whatever else the machine is doing; run it a few times.
import { fileURLToPath } from 'node:url';

/** @param core the @getargus/core module @param now a high-resolution clock in ms */
export function measure(core, now = () => performance.now()) {
  const transport = { send: async () => ({ type: 'response', status: 200, response: { schema_version: 1, batch_id: 'b', results: [] } }) };
  const make = (extra = {}) => new core.ArgusClient({ transport, spool: new core.MemorySpool(), sessions: false, healthIntervalMs: 0, platform: 'web', release: 'bench@1', ...extra });
  const attrs = { route: '/checkout/payment', method: 'POST', status_code: 502, order: 'ord_8231', note: 'user tapped pay while offline', retry: 2, flags: { fast: true } };
  const N = 50_000;
  const run = (fn) => {
    for (let i = 0; i < 5000; i++) fn(i);
    let best = Infinity;
    for (let round = 0; round < 5; round++) {
      const t0 = now();
      for (let i = 0; i < N; i++) fn(i);
      best = Math.min(best, ((now() - t0) * 1000) / N);
    }
    return best; // µs per call, best of 5 rounds
  };
  const out = {};
  const rec = make();
  out.breadcrumb = run(() => rec.breadcrumb('checkout.step', attrs));
  const bare = make();
  out.breadcrumb_no_attributes = run(() => bare.breadcrumb('checkout.step'));
  const marks = make();
  out.mark = run(() => marks.mark('connectivity.offline', { type: 'wifi' }));
  // What the ring did before the recorder: build + scrub every entry when it is recorded.
  const eager = make();
  out.breadcrumb_scrubbed_when_recorded = run(() => {
    eager.breadcrumb('checkout.step', attrs);
    eager.getRecorderEntries();
    eager.reset();
  });
  const off = make({ recorder: { enabled: false } });
  out.recorder_off = run(() => off.breadcrumb('checkout.step', attrs));
  // Flush: scrub + tag of entries that were held, per entry.
  const flush = make();
  let total = 0;
  let entries = 0;
  for (let round = 0; round < 200; round++) {
    for (let i = 0; i < 100; i++) flush.breadcrumb('checkout.step', attrs);
    const t0 = now();
    entries += flush.getRecorderEntries().length;
    total += now() - t0;
    flush.reset();
  }
  out.scrub_at_flush = (total * 1000) / entries;
  return out;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  const core = await import(new URL('../packages/sdk-core/dist/index.js', import.meta.url).href);
  const r = measure(core);
  console.log(`flight recorder, node ${process.version} (${process.arch}), µs per call:`);
  for (const [k, v] of Object.entries(r)) console.log(`  ${k.padEnd(36)} ${v.toFixed(3)}`);
}
