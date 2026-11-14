// Full-stack scenarios (scripts/fullstack-matrix): the phone side. Each scenario is what one tap
// on the "Full stack" screen does; the driver starts it with an intent
// (`--es ARGUS_SCENARIO fs.<id> --es ARGUS_CONFIG api=…,tag=…`) so no screen tap is needed.
//
// The backend is a real tRPC 11 server (scripts/fullstack-matrix/backend.mjs) reached over HTTP
// batch with the real @trpc/client. What the app does with a failed call is the policy of a typical
// app (React Query's onError): report it with captureException — at level `warning` when the
// server's code says the answer was expected (validation, auth, a business rule), `error`
// otherwise — and never report a call the user aborted.
//
// Every fact the driver needs about what the APP saw (timings, outcomes) is printed as one
// `FSAPP {json}` line to the device log: it must not depend on Argus delivering anything.
import { createTRPCClient, httpBatchLink, TRPCClientError } from '@trpc/client';
import { breadcrumb, captureException, flush, getDiagnostics, identify, track } from '@getargus/react-native';

// Kept in step with scripts/fullstack-matrix/lib.mjs (SECRETS): none may ever reach Argus.
export const SECRETS = {
  password: 'Hunter2-fs-Pa55w0rd-zq',
  email: 'ayse.yilmaz.fs@example.com',
  phone: '+90 532 418 27 63',
  tckn: '12345678950',
  token: 'tok_fs_9fQ2xLmW7pRt3vKz',
  bearer: 'Bearer sk_fs_live_4hT9wQ2mZ8xY',
  card: '4111 1111 1111 1111',
};

const EXPECTED_CODES = new Set(['BAD_REQUEST', 'UNAUTHORIZED', 'FORBIDDEN', 'NOT_FOUND', 'CONFLICT', 'PRECONDITION_FAILED', 'TOO_MANY_REQUESTS']);
const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

export function fact(o: Record<string, unknown>): void {
  console.log(`FSAPP ${JSON.stringify(o)}`);
}

// eslint-disable-next-line @typescript-eslint/no-explicit-any
type Client = any;

function client(api: string, auth: boolean): Client {
  return createTRPCClient({
    links: [
      httpBatchLink({
        url: `${api}/trpc`,
        headers: () => (auth ? { authorization: SECRETS.bearer, 'x-contact-phone': SECRETS.phone } : {}),
      }),
    ],
  });
}

function codeOf(err: unknown): string | undefined {
  return err instanceof TRPCClientError ? ((err.data as { code?: string } | undefined)?.code ?? undefined) : undefined;
}

/** The app's error policy for a failed call. Returns the capture id (undefined: not reported). */
function report(err: unknown, call: string, signal?: AbortSignal): string | undefined {
  // Expo's native fetch rejects an abort with an IOException-shaped error: the signal decides.
  const aborted = signal?.aborted === true || (err instanceof Error && (err.name === 'AbortError' || (err as { cause?: { name?: string } }).cause?.name === 'AbortError'));
  const code = codeOf(err);
  if (aborted) {
    fact({ call, outcome: 'aborted', reported: false });
    return undefined;
  }
  const level = code && EXPECTED_CODES.has(code) ? 'warning' : 'error';
  const id = captureException(err, { level, ...(code ? { errorCode: code } : {}), attributes: { call } });
  fact({ call, outcome: 'failed', code: code ?? null, message: err instanceof Error ? err.message.slice(0, 120) : String(err), level, capture_id: id ?? null });
  return id;
}

async function call<T>(name: string, run: () => Promise<T>, signal?: AbortSignal): Promise<T | undefined> {
  const t0 = Date.now();
  try {
    const v = await run();
    fact({ call: name, outcome: 'ok', ms: Date.now() - t0 });
    return v;
  } catch (err) {
    report(err, name, signal);
    fact({ call: name, ms: Date.now() - t0 });
    return undefined;
  }
}

export async function runFullstack(id: string, cfg: Record<string, string>): Promise<void> {
  const api = cfg.api ?? 'http://127.0.0.1:56610';
  const tag = cfg.tag ?? 'x';
  const t = client(api, cfg.auth !== '0');
  await identify(cfg.user ?? 'user-fs-1');
  fact({ scenario: id, tag, api, started: Date.now() });
  switch (id) {
    // ---- tRPC
    case 'trpc_validation':
      await call('profile.update', () => t.profile.update.mutate({ email: SECRETS.email, phone: SECRETS.phone, tckn: SECRETS.tckn, password: SECRETS.password }));
      break;
    case 'trpc_auth':
      await call('account.me', () => client(api, false).account.me.query());
      break;
    case 'trpc_business':
      await call('order.place', () => t.order.place.mutate({ listing: 2, qty: 5 }));
      break;
    case 'trpc_unexpected':
      await call('report.build', () => t.report.build.query());
      break;
    case 'trpc_batch':
      // One tick: httpBatchLink sends these five calls as ONE request.
      await Promise.all([
        call('listing.get', () => t.listing.get.query({ id: 1 })),
        call('order.place', () => t.order.place.mutate({ listing: 2, qty: 5 })),
        call('report.build', () => t.report.build.query()),
        call('db.timeout', () => t.db.timeout.query()),
        call('profile.update', () => t.profile.update.mutate({ email: 'not-an-email', phone: '1', tckn: '1', password: 'short' })),
      ]);
      break;
    case 'trpc_retry': {
      // The app's retry (React Query style): 3 attempts, the third succeeds. Nothing is reported.
      for (let attempt = 1; attempt <= 3; attempt++) {
        try {
          await t.flaky.ping.query({ key: tag, fail: 2 });
          fact({ call: 'flaky.ping', outcome: 'ok', attempt });
          break;
        } catch (err) {
          fact({ call: 'flaky.ping', outcome: 'retry', attempt, code: codeOf(err) ?? null });
          await sleep(300);
        }
      }
      break;
    }
    case 'trpc_abort': {
      const ac = new AbortController();
      setTimeout(() => ac.abort(), 400);
      await call('slow.wait', () => t.slow.wait.query({ ms: 5000 }, { signal: ac.signal }), ac.signal);
      break;
    }
    // ---- backend dependencies
    case 'dep_pg_timeout':
      await call('db.timeout', () => t.db.timeout.query());
      break;
    case 'dep_pg_unique':
      await call('db.unique', () => t.db.unique.mutate());
      break;
    case 'dep_pg_lost':
      await call('db.lost', () => t.db.lost.query());
      break;
    case 'dep_redis_wrongtype':
      await call('cache.wrongtype', () => t.cache.wrongtype.mutate());
      break;
    case 'dep_redis_outage':
      await call('cache.read', () => t.cache.read.query());
      break;
    case 'dep_http':
      await call('partner.quote', () => t.partner.quote.query({ mode: cfg.mode ?? '503' }));
      break;
    // ---- BullMQ: the tap starts a job; the app polls its state
    case 'job': {
      const kind = cfg.kind ?? 'retry_ok';
      const started = (await call('job.start', () => t.job.start.mutate({ kind, tag }))) as { id: string } | undefined;
      if (!started || cfg.poll === '0') break;
      const until = Date.now() + Number(cfg.poll_ms ?? 30000);
      let last: { state: string; failedReason: string | null } | undefined;
      while (Date.now() < until) {
        last = (await t.job.status.query({ id: started.id }).catch(() => undefined)) as typeof last;
        if (last && (last.state === 'completed' || last.state === 'failed')) break;
        await sleep(700);
      }
      fact({ job: started.id, state: last?.state ?? null });
      if (last?.state === 'failed') captureException(new Error(`job ${kind} failed: ${last.failedReason ?? '?'}`), { attributes: { job_kind: kind } });
      break;
    }
    // ---- requests that never arrive (api points at a dead port, a bad host or a fault server)
    case 'net': {
      const timeout = cfg.timeout_ms ? Number(cfg.timeout_ms) : undefined;
      await call(`net.${cfg.what ?? 'call'}`, () => t.listing.get.query({ id: 1 }, timeout ? { signal: AbortSignal.timeout(timeout) } : undefined));
      break;
    }
    case 'slow_call':
      // The driver kills the app while this is in flight.
      fact({ call: 'slow.wait', outcome: 'started' });
      await call('slow.wait', () => t.slow.wait.query({ ms: 20000 }));
      break;
    case 'offline_errors': {
      // While offline: numbered handled errors (they stay queued), each with its own number.
      const from = Number(cfg.from ?? 1);
      const n = Number(cfg.n ?? 2);
      for (let i = from; i < from + n; i++) {
        const capture = captureException(new Error(`fs offline error #${i}`), { attributes: { seq: i } });
        fact({ offline_error: i, capture_id: capture ?? null });
        await sleep(50);
      }
      break;
    }
    // ---- privacy: personal data in inputs, headers, URLs, messages, breadcrumbs and attributes
    case 'privacy': {
      breadcrumb('checkout.contact', { email: SECRETS.email, phone: SECRETS.phone, tckn: SECRETS.tckn, password: SECRETS.password });
      track('fs.profile_opened', { contact: SECRETS.email, token: SECRETS.token, note: `call ${SECRETS.phone}` });
      await call('search.find', () => t.search.find.query({ q: `${SECRETS.email} ${SECRETS.tckn}` }));
      await call('profile.update', () => t.profile.update.mutate({ email: SECRETS.email, phone: SECRETS.phone, tckn: SECRETS.tckn, password: SECRETS.password }));
      await call('db.timeout', () => t.db.timeout.query());
      try {
        await fetch(`${api}/trpc/listing.get?token=${SECRETS.token}&email=${encodeURIComponent(SECRETS.email)}`, { headers: { authorization: SECRETS.bearer } });
      } catch {
        /* the answer does not matter */
      }
      captureException(
        new Error(`payment failed for ${SECRETS.email} (tel ${SECRETS.phone}, TCKN ${SECRETS.tckn}, card ${SECRETS.card}, token ${SECRETS.token}, password ${SECRETS.password})`),
        { attributes: { customer_email: SECRETS.email, customer_phone: SECRETS.phone, national_id: SECRETS.tckn } },
      );
      break;
    }
    // ---- Argus unavailable: steady traffic; every call's latency is printed for the driver
    case 'burst': {
      const n = Number(cfg.n ?? 20);
      for (let i = 0; i < n; i++) {
        const t0 = Date.now();
        await t.listing.get.query({ id: 1 }).catch(() => undefined);
        const okMs = Date.now() - t0;
        await t.report.build.query().catch((e: unknown) => report(e, 'report.build'));
        track('fs.burst', { i });
        fact({ burst: i, ms: okMs });
        await sleep(Number(cfg.gap_ms ?? 200));
      }
      break;
    }
    // ---- the SDK's own diagnosis, for `argus-build doctor --diagnostics`
    case 'diagnostics': {
      await sleep(Number(cfg.after_ms ?? 4000));
      console.log(`ARGUS_DIAGNOSTICS ${JSON.stringify(await getDiagnostics())}`);
      break;
    }
    default:
      fact({ scenario: id, error: 'unknown scenario' });
  }
  await flush(5000);
  fact({ scenario: id, done: Date.now() });
}

/** The buttons of the "Full stack" screen: the same scenarios a tap would start. */
export const FULLSTACK_BUTTONS: { id: string; title: string; cfg?: Record<string, string> }[] = [
  { id: 'trpc_validation', title: 'tRPC: validation error' },
  { id: 'trpc_auth', title: 'tRPC: auth error' },
  { id: 'trpc_business', title: 'tRPC: business rule (cause chain)' },
  { id: 'trpc_unexpected', title: 'tRPC: unexpected server error' },
  { id: 'trpc_batch', title: 'tRPC: one batch, several failures' },
  { id: 'trpc_retry', title: 'tRPC: retry then success' },
  { id: 'trpc_abort', title: 'tRPC: abort' },
  { id: 'dep_pg_timeout', title: 'Postgres statement timeout' },
  { id: 'dep_pg_unique', title: 'Postgres unique violation' },
  { id: 'dep_pg_lost', title: 'Postgres connection lost' },
  { id: 'dep_redis_wrongtype', title: 'Redis WRONGTYPE' },
  { id: 'dep_http', title: 'Partner HTTP 503' },
  { id: 'job', title: 'BullMQ job: succeeds after retries', cfg: { kind: 'retry_ok' } },
  { id: 'job', title: 'BullMQ job: exhausts its attempts', cfg: { kind: 'exhaust' } },
  { id: 'privacy', title: 'Personal data everywhere' },
];
