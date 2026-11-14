#!/usr/bin/env node
// G13 scenario driver (docs/adr/0030): sends the traffic of ONE situation of
// scripts/release-scenarios/scenarios.json to a real Argus server through the real SDK
// (@getargus/core: `ArgusClient`, `startOperation` + `runInOperation` — what `withOperation` is
// made of — and `captureException` inside the run), one client per release, one session id per
// simulated user.
//
// The flow is the shape of a marketplace's "submit an offer": a critical operation on the device
// that fails with a typed code, and an error captured inside it when it fails unexpectedly.
//
// Usage: node drive.mjs <situation> <phase: history|now> <dsn> <out.json>
// Telemetry loss on the device (`sdk_loss`): the client's transport fails while the user's run
// happens and its spool holds only a few events, so the SDK drops what does not fit — the drops
// it then reports in `sdk.health` are the ones the server sees.
import fs from 'node:fs';
import path from 'node:path';
import { fileURLToPath } from 'node:url';
import { randomUUID } from 'node:crypto';

const here = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(here, '../..');
const core = await import(path.join(ROOT, 'packages/sdk-core/dist/index.js'));
const { ArgusClient, runInOperation } = core;

const [situation, phase, dsn, outFile] = process.argv.slice(2);
const spec = JSON.parse(fs.readFileSync(path.join(here, 'scenarios.json'), 'utf8'));
const plan = phase === 'history' ? spec.history : spec.situations[situation]?.now;
if (!plan) {
  console.error(`no ${phase} plan for ${situation}`);
  process.exit(2);
}

class AppError extends Error {
  constructor(code) {
    super(`${code} while submitting the offer`);
    this.name = 'AppError';
    this.code = code;
  }
}

let current = undefined;
let down = false;
const failingFetch = (input, init) => (down ? Promise.reject(new TypeError('fetch failed (ingest unreachable)')) : fetch(input, init));

function client(release, opts) {
  return new ArgusClient({
    dsn,
    release,
    environment: spec.environment,
    platform: spec.platform,
    sessions: false,
    contextProvider: () => current,
    healthIntervalMs: opts.sdkLoss ? 500 : 0,
    fetch: failingFetch,
    ...(opts.sdkLoss ? { delivery: { maxSpoolEvents: opts.sdkLoss.spool } } : {}),
  });
}

/** One user: one session, one run of the flow; fails with `code` when given. */
async function user(c, code, capture, network) {
  current = { session_id: randomUUID() };
  const op = c.startOperation(spec.flow, { listing_kind: 'service' }, { critical: true });
  await Promise.resolve(
    runInOperation(
      op,
      async () => {
        op.track(`${spec.flow}.priced`);
        if (code && network) {
          // The backend is unreachable: the client's own network error, not one of the app's codes.
          const e = new TypeError('fetch failed');
          e.code = code;
          throw e;
        }
        if (code) throw new AppError(code);
        return 'ok';
      },
      { expected: () => !capture },
    ),
  ).catch(() => undefined);
}

const sent = {};
for (const group of plan) {
  const c = client(group.release, { sdkLoss: group.sdk_loss });
  sent[group.release] ??= { users: 0, failed: 0 };
  // Failing users are spread over the group, not sent as one block.
  const every = group.failed > 0 ? group.users / group.failed : Infinity;
  let failed = 0;
  down = Boolean(group.sdk_loss);
  for (let i = 0; i < group.users; i++) {
    const fails = failed < group.failed && i + 1 >= Math.round((failed + 1) * every);
    await user(c, fails ? group.code : undefined, group.capture !== false, group.network === true);
    if (fails) failed++;
    if (!group.sdk_loss && i % 20 === 19) await c.flush({ timeoutMs: 10_000 });
  }
  for (const e of group.extra_errors ?? []) {
    current = { session_id: randomUUID() };
    c.captureException(new AppError(e.code));
  }
  if (group.sdk_loss) {
    // The device gets its connection back: what is still spooled goes out, then the SDK's own
    // account of what it dropped (`sdk.health`, attributed to the last user's session).
    down = false;
    await new Promise((r) => setTimeout(r, 1200));
  }
  await c.flush({ timeoutMs: 15_000 });
  const health = await c.getHealth();
  sent[group.release].users += group.users;
  sent[group.release].failed += failed;
  sent[group.release].sdk_dropped = (sent[group.release].sdk_dropped ?? 0) + Object.values(health?.dropped ?? {}).reduce((a, b) => a + b, 0);
  await c.close?.();
}
fs.writeFileSync(outFile, JSON.stringify({ situation, phase, sent }, null, 2));
console.log(`${situation}/${phase}: ${JSON.stringify(sent)}`);
