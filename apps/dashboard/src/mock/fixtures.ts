// Fixture data for mock mode (`VITE_ARGUS_MOCK=1`) and the test suite.
//
// Everything here is stored the way the server stores it: wire payloads (docs/protocol/wire-v1.md)
// plus the derived model (crates/domain/src/derived.rs). `handler.ts` shapes responses with the
// same projections the SQL uses, so the UI is exercised against the real response shapes.
//
// Also: Web Vitals per route in every rating, scheduled-job monitors in every state (two with an
// open incident issue) and alert rules on each channel with their delivery history.
//
// Covered on purpose: a symbolicated JS error, a `missing_artifact` Hermes error, an iOS native
// crash, an Android R8 crash, a premapped Node error, a session with SDK drops and sequence gaps,
// and a trace with a missing parent.

import type {
  AlertDelivery, AlertRule, ArtifactSet, CompareIssue, Derived, DerivedFrame, IssueDetail, IssueFingerprint, Monitor, Project, RawEvent, Release, SdkHealth, SessionSummary,
  SymbolicationStatus, VitalName, WebVitalsRoute,
} from '../api/types';

export const NOW = Date.now();
const MIN = 60_000;
const HOUR = 60 * MIN;
const DAY = 24 * HOUR;
/** ISO timestamp `ms` before the moment the fixtures were loaded. */
export const ago = (ms: number): string => new Date(NOW - ms).toISOString();

export const PROJECTS: Project[] = [
  { id: '0193a000-0000-7000-8000-000000000001', slug: 'atlas', name: 'Atlas' },
  { id: '0193a000-0000-7000-8000-000000000002', slug: 'atlas-backoffice', name: 'Atlas Backoffice' },
];
export const MOCK_USER = { email: 'deniz@atlas.example', csrf_token: 'mockcsrf0123456789abcdef01234567' };

// ---- identifiers ------------------------------------------------------------------------------

export const REL = {
  mobile: 'atlas@3.8.0+212',
  mobilePrev: 'atlas@3.7.2+205',
  web: 'web@2.14.0',
  webPrev: 'web@2.13.4',
  api: 'api@2026.11.3',
} as const;

export const SET = {
  web: 'web-2.14.0-9c1e44d0',
  iosOta: 'ios-3.8.0-212-ota-7f3a91c2',
  iosNative: 'ios-3.8.0-212',
  android: 'android-3.8.0-212',
} as const;

export const SESSION = {
  iosDrops: '0193b2c4-1000-7000-8000-00000000a001',
  web: '0193b2c4-1000-7000-8000-00000000a002',
  android: '0193b2c4-1000-7000-8000-00000000a003',
  iosCrash: '0193b2c4-1000-7000-8000-00000000a004',
} as const;

export const TRACE_ID = '4bf92f3577b34da6a3ce929d0e0e4736';
export const TRACE_WEB = '7d1c0a52e9f84b6d8a3e5c1f20b94e67';
export const OPERATION_ID = '0193b2c4-2000-7000-8000-00000000b001';

export const EVENT = {
  webError: '0193b2c4-3000-7000-8000-00000000e001',
  hermesError: '0193b2c4-3000-7000-8000-00000000e002',
  iosCrash: '5f0c9d1e-6a3b-5c7d-9e2f-00000000e003',
  androidCrash: '8a1b7c2d-4e5f-5a6b-8c9d-00000000e004',
  nodeError: '0193b2c4-3000-7000-8000-00000000e005',
  chunkError: '0193b2c4-3000-7000-8000-00000000e006',
} as const;

const RUNTIME = {
  ios: '0193b2c4-4000-7000-8000-00000000c001',
  web: '0193b2c4-4000-7000-8000-00000000c002',
  node: '0193b2c4-4000-7000-8000-00000000c003',
  android: '0193b2c4-4000-7000-8000-00000000c004',
  iosCrash: '0193b2c4-4000-7000-8000-00000000c005',
};

const SHA = {
  appMap: '9b1f6c0d2e7a4b83c5d1e0f9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b9',
  frameworkMap: '1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d',
  dsym: '3e8d0b7a61c94f25b8a7d6c5e4f3021a9b8c7d6e5f4a3b2c1d0e9f8a7b6c5d4e',
  proguard: '7a6b5c4d3e2f1a0b9c8d7e6f5a4b3c2d1e0f9a8b7c6d5e4f3a2b1c0d9e8f7a6b',
  bundle: 'c0ffee11d2e3f4a5b6c7d8e9f0a1b2c3d4e5f6a7b8c9d0e1f2a3b4c5d6e7f8a9',
};

// ---- stored events ----------------------------------------------------------------------------

export interface StoredEvent {
  payload: RawEvent & { event_id: string; kind: string; occurred_at: string };
  received_at: string;
  /** Present for error/crash events (the `error_events` row). */
  error?: {
    derived: Derived | null;
    symbolication_status: SymbolicationStatus;
    issue_id: string | null;
    fingerprint: string | null;
    provisional: boolean;
  };
  processed: boolean;
}

export const ISSUE = {
  webType: '0193b2c4-5000-7000-8000-000000000412',
  hermes: '0193b2c4-5000-7000-8000-000000000409',
  iosCrash: '0193b2c4-5000-7000-8000-000000000398',
  androidCrash: '0193b2c4-5000-7000-8000-000000000391',
  nodeLimit: '0193b2c4-5000-7000-8000-000000000377',
  chunk: '0193b2c4-5000-7000-8000-000000000356',
  anr: '0193b2c4-5000-7000-8000-000000000342',
  timeout: '0193b2c4-5000-7000-8000-000000000331',
  monitorMissed: '0193b2c4-5000-7000-8000-000000000420',
  monitorFailed: '0193b2c4-5000-7000-8000-000000000421',
  outcomeUnmet: '0193b2c4-5000-7000-8000-000000000430',
} as const;

const mobileDefaults = (platform: 'ios' | 'android', runtime: string, session: string): Partial<RawEvent> => ({
  session_id: session,
  runtime_id: runtime,
  release: REL.mobile,
  dist: '212',
  environment: 'production',
  platform,
  artifact_set_id: platform === 'ios' ? SET.iosOta : SET.android,
  subject_id: platform === 'ios' ? 'usr_8f41c2' : 'usr_2b90ae',
  device: platform === 'ios'
    ? { os: 'iOS', os_version: '19.1', model: 'iPhone17,1', arch: 'arm64' }
    : { os: 'Android', os_version: '16', model: 'Pixel 9', arch: 'arm64-v8a', api_level: 36 },
  app: { version: '3.8.0', build: '212', runtime_version: '3.8.0', update_id: platform === 'ios' ? '7f3a91c2-52d1-4b7e-9d1a-3c5e8f2b6a40' : undefined, is_embedded: platform !== 'ios' },
});

const stored: StoredEvent[] = [];
function put(payload: StoredEvent['payload'], error?: StoredEvent['error'], lagMs = 2_400): StoredEvent {
  const s: StoredEvent = { payload, received_at: new Date(Date.parse(payload.occurred_at) + lagMs).toISOString(), error, processed: true };
  stored.push(s);
  return s;
}

// -- session A: iOS, SDK drops + sequence gaps, ends in an unsymbolicated Hermes error ----------

const A0 = 47 * MIN; // session started 47 minutes ago
const a = (seq: number, offsetMs: number, rest: Partial<RawEvent> & { kind: string }): void => {
  put({
    ...mobileDefaults('ios', RUNTIME.ios, SESSION.iosDrops),
    event_id: `0193b2c4-6000-7000-8000-0000000a${String(seq).padStart(4, '0')}`,
    occurred_at: ago(A0 - offsetMs),
    sequence: seq,
    ...rest,
  } as StoredEvent['payload']);
};
a(0, 0, { kind: 'session', name: 'session.start' });
a(1, 40, { kind: 'lifecycle', name: 'app.cold_start', duration_ms: 842, attributes: { js_bundle_load_ms: 311, native_init_ms: 204 } });
a(2, 910, { kind: 'navigation', name: 'navigation', attributes: { from: null, to: 'Home' } });
a(3, 1_020, {
  kind: 'network', name: 'http.client', duration_ms: 184, outcome: 'ok', trace_id: '0af7651916cd43dd8448eb211c80319c', span_id: 'b7ad6b7169203331',
  attributes: { method: 'GET', host: 'api.atlas.example', route: '/api/trpc/catalog.list', status_code: 200 },
});
a(4, 9_300, { kind: 'navigation', name: 'navigation', attributes: { from: 'Home', to: 'OfferDetail' } });
a(5, 9_420, {
  kind: 'network', name: 'http.client', duration_ms: 231, outcome: 'ok', trace_id: '1bf8762a27de54ee9559fc322d91420d', span_id: 'c8be7c827a314442',
  attributes: { method: 'GET', host: 'api.atlas.example', route: '/api/trpc/offer.get', status_code: 200 },
});
// sequences 6–9 never arrived
a(10, 31_800, { kind: 'domain', name: 'offer.form.opened', outcome: 'ok', attributes: { offer_kind: 'counter', draft_restored: false } });
a(11, 44_150, { kind: 'lifecycle', name: 'app.background' });
a(12, 97_600, { kind: 'lifecycle', name: 'app.foreground', attributes: { background_ms: 53450 } });
// sequences 13–15 never arrived
a(16, 121_040, { kind: 'domain', name: 'offer.submit.started', operation_id: OPERATION_ID, outcome: 'ok', attributes: { item_count: 3, currency: 'TRY' } });
a(17, 121_060, {
  kind: 'network', name: 'http.client', duration_ms: 412, outcome: 'error', error_code: 'HTTP_500', trace_id: TRACE_ID, span_id: 'a1a1a1a1a1a1a1a1',
  operation_id: OPERATION_ID, request_id: 'req_01JCM7T4Q2',
  attributes: { method: 'POST', host: 'api.atlas.example', route: '/api/trpc/offer.submit', status_code: 500 },
});
a(18, 121_490, {
  kind: 'domain', name: 'offer.submit.failed', level: 'error', duration_ms: 448, outcome: 'error', error_code: 'OFFER_LIMIT', operation_id: OPERATION_ID, trace_id: TRACE_ID,
  attributes: { item_count: 3, currency: 'TRY', retryable: false, authorization: '[redacted]' },
});

const hermesFrame = (fn: string, column: number): DerivedFrame => {
  const raw = { function: fn, file: 'main.jsbundle', line: 1, column, in_app: true };
  return { function: fn, file: 'main.jsbundle', line: 1, column, in_app: true, status: 'missing_artifact', raw };
};
const hermesFrames = [hermesFrame('anonymous', 482113), hermesFrame('a', 481990), hermesFrame('Zt', 127044), hermesFrame('anonymous', 96211), hermesFrame('h', 31877), hermesFrame('flushedQueue', 20145)];
put(
  {
    ...mobileDefaults('ios', RUNTIME.ios, SESSION.iosDrops),
    event_id: EVENT.hermesError, kind: 'error', occurred_at: ago(A0 - 121_530), sequence: 19, level: 'error',
    operation_id: OPERATION_ID, trace_id: TRACE_ID,
    attributes: { screen: 'OfferDetail', offline: false },
    exception: {
      handled: true, fatal: false, mechanism: 'error_boundary', capture_id: '0193b2c4-7000-7000-8000-00000000f002',
      component_stack: '\n    in OfferErrorBanner (at OfferDetailScreen.tsx:118)\n    in OfferDetailScreen (at SceneView.tsx:132)\n    in ErrorBoundary (at App.tsx:41)',
      values: [{
        type: 'TypeError', message: 'undefined is not a function',
        stack: { format: 'hermes', premapped: false, frames: hermesFrames.map((f) => f.raw), raw: 'TypeError: undefined is not a function\n    at anonymous (address at main.jsbundle:1:482113)\n    at a (address at main.jsbundle:1:481990)' },
      }],
    },
  },
  {
    symbolication_status: 'missing_artifact', issue_id: ISSUE.hermes, fingerprint: 'f2b8c14e9a7d5360', provisional: true,
    derived: {
      derived_version: 1, processor_version: 3, status: 'missing_artifact',
      detail: `Artifact set ${SET.iosOta} is registered but main.jsbundle.map has not been uploaded.`,
      exceptions: [{ type: 'TypeError', message: 'undefined is not a function', frames: hermesFrames }],
      artifacts: [{ kind: 'hermes_sourcemap', request: `set:${SET.iosOta}:main.jsbundle`, resolution: 'missing', detail: 'declared in the manifest, never uploaded' }],
      waiting_on: [SET.iosOta],
    },
  },
);
a(20, 150_000, { kind: 'health', name: 'sdk.health', attributes: { queue_depth: 3, dropped: { queue_overflow: 5, sampled: 2 }, last_success_at: ago(A0 - 122_000), capabilities: ['hermes', 'native_crash', 'spool_sqlite'] } });

// -- the backend half of the failed submit (trace with a missing parent) -------------------------

const nodeDefaults: Partial<RawEvent> = { runtime_id: RUNTIME.node, release: REL.api, environment: 'production', platform: 'node', trace_id: TRACE_ID };
const T0 = A0 - 121_060; // the client request starts here
let nodeSeq = 4410;
const n = (id: string, offsetMs: number, rest: Partial<RawEvent> & { kind: string }): StoredEvent =>
  put({ ...nodeDefaults, event_id: `0193b2c4-6000-7000-8000-0000000b${id}`, occurred_at: ago(T0 - offsetMs), sequence: nodeSeq++, ...rest } as StoredEvent['payload'], undefined, 900);
const spanAt = (offsetMs: number, kind: string, status: string) => ({ kind, start: ago(T0 - offsetMs), status });

n('0001', 14, { kind: 'span', name: 'POST /api/trpc/offer.submit', span_id: 'b1b1b1b1b1b1b1b1', parent_span_id: 'a1a1a1a1a1a1a1a1', duration_ms: 388, outcome: 'error', request_id: 'req_01JCM7T4Q2', operation_id: OPERATION_ID, span: spanAt(14, 'server', 'error'), attributes: { 'http.status_code': 500, 'http.route': '/api/trpc/[trpc]' } });
n('0002', 21, { kind: 'span', name: 'trpc.offer.submit', span_id: 'c1c1c1c1c1c1c1c1', parent_span_id: 'b1b1b1b1b1b1b1b1', duration_ms: 371, outcome: 'error', error_code: 'OFFER_LIMIT', operation_id: OPERATION_ID, span: spanAt(21, 'internal', 'error'), attributes: { procedure: 'offer.submit', type: 'mutation' } });
n('0003', 26, { kind: 'span', name: 'db.query offers.select', span_id: 'd1d1d1d1d1d1d1d1', parent_span_id: 'c1c1c1c1c1c1c1c1', duration_ms: 42, outcome: 'ok', span: spanAt(26, 'client', 'ok'), attributes: { 'db.system': 'postgresql', rows: 1 } });
n('0004', 71, { kind: 'span', name: 'pricing.quote', span_id: 'e1e1e1e1e1e1e1e1', parent_span_id: 'c1c1c1c1c1c1c1c1', duration_ms: 246, outcome: 'ok', span: spanAt(71, 'internal', 'ok') });
n('0005', 76, { kind: 'network', name: 'http.client', span_id: 'f1f1f1f1f1f1f1f1', parent_span_id: 'e1e1e1e1e1e1e1e1', duration_ms: 231, outcome: 'ok', attributes: { method: 'POST', host: 'pricing.internal', route: '/v2/quote', status_code: 200 } });
n('0006', 322, { kind: 'span', name: 'db.query offer_limits.select', span_id: 'd2d2d2d2d2d2d2d2', parent_span_id: 'c1c1c1c1c1c1c1c1', duration_ms: 18, outcome: 'ok', span: spanAt(322, 'client', 'ok'), attributes: { 'db.system': 'postgresql', rows: 1 } });
put(
  {
    ...nodeDefaults, event_id: EVENT.nodeError, kind: 'error', occurred_at: ago(T0 - 389), sequence: nodeSeq++, level: 'error',
    span_id: 'c1c1c1c1c1c1c1c1', operation_id: OPERATION_ID, request_id: 'req_01JCM7T4Q2', error_code: 'OFFER_LIMIT',
    attributes: { procedure: 'offer.submit', limit: 5, open_offers: 5 },
    exception: {
      handled: true, fatal: false, mechanism: 'trpc',
      values: [{
        type: 'OfferLimitError', message: 'Open offer limit reached for this buyer (5 of 5)',
        stack: { format: 'js', premapped: true, frames: [
          { function: 'assertWithinLimit', file: '/srv/app/src/server/offers/limits.ts', line: 31, column: 11, in_app: true },
          { function: 'submitOffer', file: '/srv/app/src/server/routers/offer.ts', line: 58, column: 7, in_app: true },
          { function: 'resolveMiddleware', file: '/srv/app/node_modules/@trpc/server/dist/index.js', line: 421, column: 22, in_app: false },
          { function: 'callRecursive', file: '/srv/app/node_modules/@trpc/server/dist/index.js', line: 451, column: 32, in_app: false },
          { function: 'processTicksAndRejections', file: 'node:internal/process/task_queues', line: 105, column: 5, in_app: false },
        ] },
      }],
    },
  },
  {
    symbolication_status: 'premapped', issue_id: ISSUE.nodeLimit, fingerprint: '5d0a3be17c9f2468', provisional: false,
    derived: {
      derived_version: 1, processor_version: 3, status: 'premapped',
      exceptions: [{
        type: 'OfferLimitError', message: 'Open offer limit reached for this buyer (5 of 5)',
        frames: [
          ['assertWithinLimit', '/srv/app/src/server/offers/limits.ts', 31, 11, true],
          ['submitOffer', '/srv/app/src/server/routers/offer.ts', 58, 7, true],
          ['resolveMiddleware', '/srv/app/node_modules/@trpc/server/dist/index.js', 421, 22, false],
          ['callRecursive', '/srv/app/node_modules/@trpc/server/dist/index.js', 451, 32, false],
          ['processTicksAndRejections', 'node:internal/process/task_queues', 105, 5, false],
        ].map(([fn, file, line, column, inApp]) => {
          const raw = { function: fn as string, file: file as string, line: line as number, column: column as number, in_app: inApp as boolean };
          return { function: raw.function, file: raw.file, line: raw.line, column: raw.column, in_app: raw.in_app, status: 'not_applicable', raw } satisfies DerivedFrame;
        }),
      }],
      artifacts: [],
      waiting_on: [],
    },
  },
  900,
);
// A consumer span whose parent (the producer) was never received.
n('0008', 402, { kind: 'span', name: 'queue.process offer-audit', span_id: '0909090909090909', parent_span_id: '9f9f9f9f9f9f9f9f', duration_ms: 12, outcome: 'ok', span: spanAt(402, 'consumer', 'ok'), attributes: { queue: 'offer-audit', attempt: 1 } });

// -- session B: web, complete, ends in a symbolicated JS error -----------------------------------

const B0 = 3 * HOUR + 12 * MIN;
const webDefaults: Partial<RawEvent> = {
  session_id: SESSION.web, runtime_id: RUNTIME.web, release: REL.web, environment: 'production', platform: 'web', artifact_set_id: SET.web, subject_id: 'usr_5c77d0',
  device: { os: 'macOS', os_version: '15.1', model: 'Chrome 131' },
};
const b = (seq: number, offsetMs: number, rest: Partial<RawEvent> & { kind: string }): void => {
  put({ ...webDefaults, event_id: `0193b2c4-6000-7000-8000-0000000c${String(seq).padStart(4, '0')}`, occurred_at: ago(B0 - offsetMs), sequence: seq, ...rest } as StoredEvent['payload'], undefined, 1_100);
};
b(0, 0, { kind: 'session', name: 'session.start' });
b(1, 120, { kind: 'navigation', name: 'navigation', attributes: { from: null, to: '/offers' } });
b(2, 260, { kind: 'network', name: 'http.client', duration_ms: 96, outcome: 'ok', attributes: { method: 'GET', host: 'app.atlas.example', route: '/api/trpc/offer.list', status_code: 200 } });
b(3, 14_800, { kind: 'navigation', name: 'navigation', attributes: { from: '/offers', to: '/offers/:id' } });
b(4, 14_930, { kind: 'network', name: 'http.client', duration_ms: 1_840, outcome: 'timeout', error_code: 'TIMEOUT', trace_id: TRACE_WEB, span_id: '2a2a2a2a2a2a2a2a', attributes: { method: 'GET', host: 'app.atlas.example', route: '/api/trpc/offer.get', status_code: 0 } });
b(5, 16_790, { kind: 'domain', name: 'offer.draft.load_failed', level: 'warning', outcome: 'error', error_code: 'TIMEOUT', attributes: { fallback: 'empty_form' } });
b(6, 42_300, { kind: 'domain', name: 'offer.submit.started', outcome: 'ok', attributes: { item_count: 1 } });

const chunk = 'https://app.atlas.example/_next/static/chunks/app-4f1c9a.js';
const reactChunk = 'https://app.atlas.example/_next/static/chunks/framework-a1b2c3.js';
const webFrames: DerivedFrame[] = [
  {
    function: 'submitOffer', file: 'src/features/offer/OfferForm.tsx', line: 87, column: 23, in_app: true, status: 'symbolicated', artifact: SHA.appMap,
    context: {
      pre: ['  const draft = useOfferDraft(offerId);', '', '  async function submitOffer(values: OfferValues) {', '    const items = values.items.map((item) => ({'],
      line: '      unitPrice: draft.pricing[item.sku].price,',
      post: ['      quantity: item.quantity,', '    }));', '    await submit.mutateAsync({ offerId, items });'],
    },
    raw: { function: 'x', file: chunk, line: 1, column: 53211, in_app: true },
  },
  {
    function: 'handleSubmit', file: 'src/features/offer/OfferForm.tsx', line: 132, column: 9, in_app: true, status: 'symbolicated', inlined: true, artifact: SHA.appMap,
    raw: { function: 'x', file: chunk, line: 1, column: 53211, in_app: true },
  },
  {
    function: 'onClick', file: 'src/components/Button.tsx', line: 41, column: 7, in_app: true, status: 'symbolicated', artifact: SHA.appMap,
    context: { pre: ['  const onClick = useCallback((event: MouseEvent) => {', '    if (disabled || loading) return;'], line: '    props.onPress?.(event);', post: ['  }, [disabled, loading, props.onPress]);'] },
    raw: { function: 'k', file: chunk, line: 1, column: 18834, in_app: true },
  },
  { function: 'callCallback', file: 'node_modules/react-dom/cjs/react-dom.production.min.js', line: 4164, column: 14, in_app: false, status: 'symbolicated', artifact: SHA.frameworkMap, raw: { function: 'Xe', file: reactChunk, line: 1, column: 40122 } },
  { function: 'invokeGuardedCallbackImpl', file: 'node_modules/react-dom/cjs/react-dom.production.min.js', line: 4213, column: 16, in_app: false, status: 'symbolicated', artifact: SHA.frameworkMap, raw: { function: 'Ye', file: reactChunk, line: 1, column: 40391 } },
  { function: 'executeDispatch', file: 'node_modules/react-dom/cjs/react-dom.production.min.js', line: 9041, column: 3, in_app: false, status: 'symbolicated', artifact: SHA.frameworkMap, raw: { function: 'Cr', file: reactChunk, line: 1, column: 88104 } },
  { function: 'dispatchEvent', file: 'node_modules/react-dom/cjs/react-dom.production.min.js', line: 6457, column: 5, in_app: false, status: 'symbolicated', artifact: SHA.frameworkMap, raw: { function: 'Pn', file: reactChunk, line: 1, column: 61877 } },
  { function: 'e', file: 'https://app.atlas.example/_next/static/chunks/webpack-77e0.js', line: 1, column: 902, in_app: false, status: 'unmapped', raw: { function: 'e', file: 'https://app.atlas.example/_next/static/chunks/webpack-77e0.js', line: 1, column: 902 } },
];
const webCauseFrames: DerivedFrame[] = [
  { function: 'useOfferDraft', file: 'src/features/offer/useOfferDraft.ts', line: 24, column: 13, in_app: true, status: 'symbolicated', artifact: SHA.appMap, raw: { function: 'q', file: chunk, line: 1, column: 49820, in_app: true } },
];
const webErrorPayload = (eventId: string, occurredAt: string, seq: number): StoredEvent['payload'] => ({
  ...webDefaults, event_id: eventId, kind: 'error', occurred_at: occurredAt, sequence: seq, level: 'error', trace_id: TRACE_WEB,
  attributes: { route: '/offers/:id', feature_flags: { new_pricing: true }, note: 'see https://app.atlas.example/offers/:id', user_note: '<img src=x onerror=alert(1)>' },
  exception: {
    handled: false, fatal: false, mechanism: 'onerror', capture_id: '0193b2c4-7000-7000-8000-00000000f001',
    component_stack: '\n    at OfferForm (app-4f1c9a.js:1:52010)\n    at OfferPage (app-4f1c9a.js:1:60233)\n    at Layout (layout-0c1d.js:1:1820)',
    values: [
      { type: 'TypeError', message: "Cannot read properties of undefined (reading 'price')", stack: { format: 'js', premapped: false, frames: webFrames.filter((f) => !f.inlined).map((f) => f.raw) } },
      { type: 'Error', message: 'Offer draft was not loaded (request timed out)', stack: { format: 'js', premapped: false, frames: webCauseFrames.map((f) => f.raw) } },
    ],
  },
});
const webDerived: Derived = {
  derived_version: 2, processor_version: 3, status: 'symbolicated',
  exceptions: [
    { type: 'TypeError', message: "Cannot read properties of undefined (reading 'price')", frames: webFrames },
    { type: 'Error', message: 'Offer draft was not loaded (request timed out)', frames: webCauseFrames },
  ],
  artifacts: [
    { kind: 'sourcemap', request: `set:${SET.web}:app-4f1c9a.js`, resolution: 'resolved', sha256: SHA.appMap },
    { kind: 'sourcemap', request: `set:${SET.web}:framework-a1b2c3.js`, resolution: 'resolved', sha256: SHA.frameworkMap },
    { kind: 'sourcemap', request: `set:${SET.web}:webpack-77e0.js`, resolution: 'resolved', sha256: SHA.bundle, detail: 'no mapping for 1:902' },
  ],
  waiting_on: [],
};
put(webErrorPayload(EVENT.webError, ago(B0 - 42_410), 7), { derived: webDerived, symbolication_status: 'symbolicated', issue_id: ISSUE.webType, fingerprint: 'a41c7e02b96d8f13', provisional: false }, 1_100);

// -- session C: Android, R8-obfuscated crash, deobfuscated ---------------------------------------

const C0 = 5 * HOUR + 40 * MIN;
const c = (seq: number, offsetMs: number, rest: Partial<RawEvent> & { kind: string }): void => {
  put({ ...mobileDefaults('android', RUNTIME.android, SESSION.android), event_id: `0193b2c4-6000-7000-8000-0000000d${String(seq).padStart(4, '0')}`, occurred_at: ago(C0 - offsetMs), sequence: seq, ...rest } as StoredEvent['payload']);
};
c(0, 0, { kind: 'session', name: 'session.start' });
c(1, 60, { kind: 'lifecycle', name: 'app.cold_start', duration_ms: 1_204 });
c(2, 1_400, { kind: 'navigation', name: 'navigation', attributes: { from: null, to: 'Cart' } });
c(3, 18_200, { kind: 'navigation', name: 'navigation', attributes: { from: 'Cart', to: 'Checkout' } });
c(4, 26_900, { kind: 'domain', name: 'payment.sheet.presented', outcome: 'ok', attributes: { provider: 'iyzico', three_ds: true } });
c(5, 61_300, { kind: 'lifecycle', name: 'app.background' });

const r8 = (cls: string, method: string, file: string, line: number, rawCls: string, rawMethod: string, rawLine: number, extra: Partial<DerivedFrame> = {}): DerivedFrame => ({
  module: cls, function: method, file, line, in_app: true, status: 'symbolicated', artifact: SHA.proguard,
  raw: { module: rawCls, function: rawMethod, file: 'SourceFile', line: rawLine }, ...extra,
});
const lib = (cls: string, method: string, file: string, line: number): DerivedFrame => {
  const raw = { module: cls, function: method, file, line };
  return { ...raw, in_app: false, status: 'not_applicable', raw };
};
const androidFrames: DerivedFrame[] = [
  r8('com.atlas.checkout.PaymentSheetFragment', 'showResult', 'PaymentSheetFragment.kt', 142, 'a.b.c', 'd', 12),
  r8('com.atlas.checkout.PaymentSheetFragment', 'access$showResult', 'PaymentSheetFragment.kt', 38, 'a.b.c', 'd', 12, { inlined: true }),
  r8('com.atlas.checkout.PaymentSheetFragment$onResult$1', 'invokeSuspend', 'PaymentSheetFragment.kt', 97, 'a.b.c$a', 'k', 31),
  lib('kotlin.coroutines.jvm.internal.BaseContinuationImpl', 'resumeWith', 'ContinuationImpl.kt', 33),
  lib('kotlinx.coroutines.DispatchedTask', 'run', 'DispatchedTask.kt', 104),
  lib('android.os.Handler', 'handleCallback', 'Handler.java', 995),
  lib('android.os.Looper', 'loopOnce', 'Looper.java', 288),
  lib('android.app.ActivityThread', 'main', 'ActivityThread.java', 8982),
];
put(
  {
    ...mobileDefaults('android', RUNTIME.android, SESSION.android),
    event_id: EVENT.androidCrash, kind: 'crash', occurred_at: ago(C0 - 61_900), sequence: 6, level: 'fatal', process_run_id: '0193b2c4-8000-7000-8000-00000000d004',
    exception: {
      handled: false, fatal: true, mechanism: 'native_android',
      values: [{ type: 'java.lang.IllegalStateException', message: 'Fragment c{4a1f2b0} not attached to a context.', stack: { format: 'java', frames: androidFrames.filter((f) => !f.inlined).map((f) => f.raw) } }],
    },
    report: {
      format: 'argus_android_uncaught', version: '1',
      payload: { thread: { name: 'main', id: 2 }, pid: 18422, process_name: 'com.atlas.app', timestamp_ms: NOW - (C0 - 61_900), exceptions: [{ class: 'java.lang.IllegalStateException', message: 'Fragment c{4a1f2b0} not attached to a context.', frames: [{ class: 'a.b.c', method: 'd', file: 'SourceFile', line: 12 }] }] },
    },
    crash_context: { context_revision: 42, context_persisted_at: ago(C0 - 61_310), identity_epoch: 1, collector_report_id: 'uncaught-18422-1', installation_id: '6d2f0a1c-91be-4e0d-8c11-7b3a5e9f0d21', uncertain: false },
  },
  {
    symbolication_status: 'symbolicated', issue_id: ISSUE.androidCrash, fingerprint: '0c93e7ab51d2f684', provisional: false,
    derived: {
      derived_version: 1, processor_version: 3, status: 'symbolicated',
      exceptions: [{ type: 'java.lang.IllegalStateException', message: 'Fragment PaymentSheetFragment{4a1f2b0} not attached to a context.', frames: androidFrames }],
      artifacts: [{ kind: 'proguard', request: `proguard:${SET.android}`, resolution: 'resolved', sha256: SHA.proguard }],
      crash: { thread: 'main', classification: 'crash', exit_reason: 'CRASH' },
      waiting_on: [],
    },
  },
  38 * MIN, // delivered on the next launch
);

// -- session D: iOS native crash -----------------------------------------------------------------

const D0 = 26 * HOUR;
const d = (seq: number, offsetMs: number, rest: Partial<RawEvent> & { kind: string }): void => {
  put({ ...mobileDefaults('ios', RUNTIME.iosCrash, SESSION.iosCrash), artifact_set_id: SET.iosNative, subject_id: undefined, event_id: `0193b2c4-6000-7000-8000-0000000e${String(seq).padStart(4, '0')}`, occurred_at: ago(D0 - offsetMs), sequence: seq, ...rest } as StoredEvent['payload']);
};
d(0, 0, { kind: 'session', name: 'session.start' });
d(1, 800, { kind: 'navigation', name: 'navigation', attributes: { from: null, to: 'Gallery' } });
d(2, 6_100, { kind: 'domain', name: 'gallery.image.opened', outcome: 'ok', attributes: { megapixels: 48, format: 'heic' } });

const native = (fn: string | undefined, file: string | undefined, line: number | undefined, addr: string, pkg: string, extra: Partial<DerivedFrame>): DerivedFrame => ({
  function: fn, file, line, in_app: false, status: 'symbolicated',
  raw: { instruction_addr: addr, image_addr: pkg === 'Atlas' ? '0x104200000' : '0x18f3a0000', image_uuid: pkg === 'Atlas' ? 'E5B0A378-4C1D-3F2A-9B6E-0D1C2B3A4F5E' : '2F7A1C9E-0B3D-3E5F-8A6C-4D2E1F0B9C8A', package: pkg },
  ...extra,
});
const iosFrames: DerivedFrame[] = [
  native('ImageDecoder.decodeTile(_:)', 'Sources/Media/ImageDecoder.swift', 214, '0x1042a4f10', 'Atlas', {
    in_app: true, artifact: SHA.dsym, column: 31,
    context: { pre: ['        let stride = tile.bytesPerRow', '        buffer.withUnsafeMutableBytes { raw in'], line: '            vImageCopyBuffer(&tile.source, &dest, pixelSize, flags)', post: ['        }', '        return CGImage.make(from: dest, colorSpace: space)'] },
  }),
  native('closure #1 in ImagePipeline.process(_:)', 'Sources/Media/ImagePipeline.swift', 88, '0x1042a31c8', 'Atlas', { in_app: true, inlined: true, artifact: SHA.dsym }),
  native('ImagePipeline.process(_:)', 'Sources/Media/ImagePipeline.swift', 71, '0x1042a31c8', 'Atlas', { in_app: true, artifact: SHA.dsym }),
  native('_dispatch_call_block_and_release', undefined, undefined, '0x18f3a2b40', 'libdispatch.dylib', { status: 'missing_artifact' }),
  native('_dispatch_client_callout', undefined, undefined, '0x18f3a4764', 'libdispatch.dylib', { status: 'missing_artifact' }),
  native(undefined, undefined, undefined, '0x18f3b6f08', 'libdispatch.dylib', { status: 'missing_artifact' }),
  native(undefined, undefined, undefined, '0x1e21c8e04', 'libsystem_pthread.dylib', { status: 'missing_artifact' }),
];
put(
  {
    ...mobileDefaults('ios', RUNTIME.iosCrash, SESSION.iosCrash),
    artifact_set_id: SET.iosNative, subject_id: undefined,
    event_id: EVENT.iosCrash, kind: 'crash', occurred_at: ago(D0 - 7_420), level: 'fatal', process_run_id: '0193b2c4-8000-7000-8000-00000000d003',
    exception: {
      handled: false, fatal: true, mechanism: 'native_ios',
      debug_images: [
        { type: 'macho', uuid: 'E5B0A378-4C1D-3F2A-9B6E-0D1C2B3A4F5E', arch: 'arm64', image_addr: '0x104200000', image_size: 18_432_000, name: 'Atlas' },
        { type: 'macho', uuid: '2F7A1C9E-0B3D-3E5F-8A6C-4D2E1F0B9C8A', arch: 'arm64e', image_addr: '0x18f3a0000', image_size: 286_720, name: 'libdispatch.dylib' },
      ],
    },
    report: { format: 'kscrash_json', version: '2.0.0', payload: { report: { id: 'A1F0C2D4-77B1-4E0F-9C3A-5D2B8E6F1A90', type: 'standard' }, crash: { error: { type: 'mach', mach: { exception_name: 'EXC_BAD_ACCESS', code_name: 'KERN_INVALID_ADDRESS' }, signal: { name: 'SIGSEGV' }, address: 16 } } } },
    crash_context: { context_revision: 17, context_persisted_at: ago(D0 - 6_120), identity_epoch: 3, collector_report_id: 'A1F0C2D4-77B1-4E0F-9C3A-5D2B8E6F1A90', installation_id: '9b7e2c40-1f3a-4d5e-8a6b-0c1d2e3f4a5b', uncertain: true },
  },
  {
    symbolication_status: 'symbolicated', issue_id: ISSUE.iosCrash, fingerprint: '7e15b0c9d3a2f846', provisional: false,
    derived: {
      derived_version: 3, processor_version: 3, status: 'symbolicated',
      exceptions: [{ type: 'EXC_BAD_ACCESS', message: 'Attempted to dereference garbage pointer 0x10', frames: iosFrames }],
      artifacts: [
        { kind: 'dsym', request: 'debug_id:E5B0A378-4C1D-3F2A-9B6E-0D1C2B3A4F5E', resolution: 'resolved', sha256: SHA.dsym },
        { kind: 'dsym', request: 'debug_id:2F7A1C9E-0B3D-3E5F-8A6C-4D2E1F0B9C8A', resolution: 'missing', detail: 'system image; no symbols uploaded for this debug id' },
      ],
      crash: { signal: 'SIGSEGV', code: 'KERN_INVALID_ADDRESS', address: '0x0000000000000010', thread: 'com.atlas.image-decode (7)', classification: 'crash' },
      waiting_on: [],
    },
  },
  6 * HOUR, // delivered when the app was opened again
);

export const STORED_EVENTS: readonly StoredEvent[] = stored;

// ---- sessions ---------------------------------------------------------------------------------

export const SESSIONS: SessionSummary[] = [
  { session_id: SESSION.iosDrops, started_at: ago(A0), last_seen_at: ago(A0 - 150_000), platform: 'ios', release: REL.mobile, environment: 'production', subject_id: 'usr_8f41c2', event_count: 14, error_count: 1, crashed: false, sdk_dropped: 7, max_sequence: 20 },
  { session_id: '0193b2c4-1000-7000-8000-00000000a010', started_at: ago(52 * MIN), last_seen_at: ago(8 * MIN), platform: 'web', release: REL.web, environment: 'production', subject_id: 'usr_0d91f3', event_count: 212, error_count: 0, crashed: false, sdk_dropped: 0, max_sequence: 211 },
  { session_id: '0193b2c4-1000-7000-8000-00000000a011', started_at: ago(96 * MIN), last_seen_at: ago(71 * MIN), platform: 'android', release: REL.mobile, environment: 'production', subject_id: null, event_count: 58, error_count: 0, crashed: false, sdk_dropped: 0, max_sequence: 61 },
  { session_id: SESSION.web, started_at: ago(B0), last_seen_at: ago(B0 - 42_410), platform: 'web', release: REL.web, environment: 'production', subject_id: 'usr_5c77d0', event_count: 8, error_count: 1, crashed: false, sdk_dropped: 0, max_sequence: 7 },
  { session_id: SESSION.android, started_at: ago(C0), last_seen_at: ago(C0 - 61_900), platform: 'android', release: REL.mobile, environment: 'production', subject_id: 'usr_2b90ae', event_count: 7, error_count: 1, crashed: true, sdk_dropped: 0, max_sequence: 6 },
  { session_id: '0193b2c4-1000-7000-8000-00000000a012', started_at: ago(9 * HOUR), last_seen_at: ago(8.6 * HOUR), platform: 'ios', release: REL.mobilePrev, environment: 'production', subject_id: 'usr_8f41c2', event_count: 131, error_count: 2, crashed: false, sdk_dropped: 12, max_sequence: 150 },
  { session_id: SESSION.iosCrash, started_at: ago(D0), last_seen_at: ago(D0 - 7_420), platform: 'ios', release: REL.mobile, environment: 'production', subject_id: null, event_count: 4, error_count: 1, crashed: true, sdk_dropped: 0, max_sequence: 2 },
];

// ---- issues -----------------------------------------------------------------------------------

type IssueSeed = Omit<IssueDetail, 'sample_event_ids'> & { primary_event: string | null };

const fp = (fingerprint: string, components: string[], provisional = false, version = 2): IssueFingerprint => ({ fingerprint, grouping_version: version, provisional, components });

export const ISSUES: IssueSeed[] = [
  {
    id: ISSUE.hermes, short_id: 409, title: 'TypeError: undefined is not a function', culprit: 'anonymous (main.jsbundle)', error_type: 'TypeError', level: 'error', platform: 'ios',
    state: 'new', provisional: true, occurrence_count: 318, first_seen_at: ago(19 * HOUR), last_seen_at: ago(A0 - 123_900), first_occurred_at: ago(19 * HOUR + 4_000), last_occurred_at: ago(A0 - 121_530),
    first_release: REL.mobile, last_release: REL.mobile, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 141, subjects_affected: 97,
    fingerprints: [fp('f2b8c14e9a7d5360', ['type:TypeError', 'provisional', 'msg:undefined is not a function', 'frame:anonymous@main.jsbundle', 'frame:a@main.jsbundle', 'platform:ios'], true)],
    releases: [{ release: REL.mobile, count: 318, first: ago(19 * HOUR + 4_000), last: ago(A0 - 121_530) }],
    environments: ['production'], symbolication: { missing_artifact: 318 }, primary_event: EVENT.hermesError,
  },
  {
    id: ISSUE.webType, short_id: 412, title: "TypeError: Cannot read properties of undefined (reading 'price')", culprit: 'submitOffer (src/features/offer/OfferForm.tsx)', error_type: 'TypeError', level: 'error', platform: 'web',
    state: 'new', provisional: false, occurrence_count: 1_284, first_seen_at: ago(2 * DAY + 3 * HOUR), last_seen_at: ago(B0 - 43_500), first_occurred_at: ago(2 * DAY + 3 * HOUR), last_occurred_at: ago(B0 - 42_410),
    first_release: REL.web, last_release: REL.web, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 903, subjects_affected: 611,
    fingerprints: [
      fp('a41c7e02b96d8f13', ['type:TypeError', 'frame:submitOffer@src/features/offer/OfferForm.tsx', 'frame:handleSubmit@src/features/offer/OfferForm.tsx', 'frame:onClick@src/components/Button.tsx', 'platform:web']),
      fp('3b9e0d47a6c1f582', ['type:TypeError', 'provisional', "msg:Cannot read properties of undefined (reading '*')", 'frame:x@app-4f1c9a.js', 'platform:web'], true),
    ],
    releases: [{ release: REL.web, count: 1_270, first: ago(2 * DAY + 3 * HOUR), last: ago(B0 - 42_410) }, { release: null, count: 14, first: ago(2 * DAY), last: ago(30 * HOUR) }],
    environments: ['production', 'staging'], symbolication: { symbolicated: 1_251, partial: 19, missing_artifact: 14 }, primary_event: EVENT.webError,
  },
  {
    id: ISSUE.androidCrash, short_id: 391, title: 'java.lang.IllegalStateException: Fragment not attached to a context', culprit: 'com.atlas.checkout.PaymentSheetFragment.showResult', error_type: 'java.lang.IllegalStateException', level: 'fatal', platform: 'android',
    state: 'acknowledged', provisional: false, occurrence_count: 76, first_seen_at: ago(6 * DAY), last_seen_at: ago(C0 - 38 * MIN), first_occurred_at: ago(6 * DAY), last_occurred_at: ago(C0 - 61_900),
    first_release: REL.mobilePrev, last_release: REL.mobile, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 76, subjects_affected: 58,
    fingerprints: [fp('0c93e7ab51d2f684', ['type:java.lang.IllegalStateException', 'frame:com.atlas.checkout.PaymentSheetFragment.showResult', 'frame:com.atlas.checkout.PaymentSheetFragment$onResult$1.invokeSuspend', 'platform:android'])],
    releases: [{ release: REL.mobile, count: 49, first: ago(40 * HOUR), last: ago(C0 - 61_900) }, { release: REL.mobilePrev, count: 27, first: ago(6 * DAY), last: ago(50 * HOUR) }],
    environments: ['production'], symbolication: { symbolicated: 76 }, primary_event: EVENT.androidCrash,
  },
  {
    id: ISSUE.nodeLimit, short_id: 377, title: 'OfferLimitError: Open offer limit reached for this buyer', culprit: 'assertWithinLimit (/srv/app/src/server/offers/limits.ts)', error_type: 'OfferLimitError', level: 'error', platform: 'node',
    state: 'resolved', provisional: false, occurrence_count: 2_039, first_seen_at: ago(11 * DAY), last_seen_at: ago(T0 - 1_300), first_occurred_at: ago(11 * DAY), last_occurred_at: ago(T0 - 389),
    first_release: 'api@2026.10.4', last_release: REL.api, resolved_at: ago(4 * DAY), resolved_in_release: 'api@2026.11.4', merged_into: null, sessions_affected: 0, subjects_affected: 0,
    fingerprints: [fp('5d0a3be17c9f2468', ['type:OfferLimitError', 'code:OFFER_LIMIT', 'route:trpc.offer.submit', 'platform:node'])],
    releases: [{ release: REL.api, count: 1_422, first: ago(5 * DAY), last: ago(T0 - 389) }, { release: 'api@2026.10.4', count: 617, first: ago(11 * DAY), last: ago(5 * DAY) }],
    environments: ['production'], symbolication: { premapped: 2_039 }, primary_event: EVENT.nodeError,
  },
  {
    id: ISSUE.iosCrash, short_id: 398, title: 'EXC_BAD_ACCESS: Attempted to dereference garbage pointer', culprit: 'ImageDecoder.decodeTile(_:) (Sources/Media/ImageDecoder.swift)', error_type: 'EXC_BAD_ACCESS', level: 'fatal', platform: 'ios',
    state: 'regressed', provisional: false, occurrence_count: 23, first_seen_at: ago(13 * DAY), last_seen_at: ago(D0 - 6 * HOUR), first_occurred_at: ago(13 * DAY), last_occurred_at: ago(D0 - 7_420),
    first_release: 'atlas@3.6.0+188', last_release: REL.mobile, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 23, subjects_affected: 19,
    fingerprints: [fp('7e15b0c9d3a2f846', ['type:EXC_BAD_ACCESS', 'frame:ImageDecoder.decodeTile(_:)', 'frame:ImagePipeline.process(_:)', 'platform:ios'])],
    releases: [{ release: 'atlas@3.6.0+188', count: 14, first: ago(13 * DAY), last: ago(9 * DAY) }, { release: REL.mobile, count: 9, first: ago(38 * HOUR), last: ago(D0 - 7_420) }],
    environments: ['production'], symbolication: { symbolicated: 21, missing_artifact: 2 }, primary_event: EVENT.iosCrash,
  },
  {
    id: ISSUE.anr, short_id: 342, title: 'ANR: Input dispatching timed out (CheckoutActivity)', culprit: 'android_exit_info', error_type: 'ANR', level: 'fatal', platform: 'android',
    state: 'new', provisional: true, occurrence_count: 11, first_seen_at: ago(3 * DAY), last_seen_at: ago(31 * HOUR), first_occurred_at: ago(3 * DAY), last_occurred_at: ago(33 * HOUR),
    first_release: REL.mobile, last_release: REL.mobile, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 11, subjects_affected: 9,
    fingerprints: [fp('be42a09c61d7f305', ['type:ANR', 'provisional', 'exit:ANR', 'platform:android'], true)],
    releases: [{ release: REL.mobile, count: 11, first: ago(3 * DAY), last: ago(33 * HOUR) }],
    environments: ['production'], symbolication: { unsupported: 4, not_applicable: 7 }, primary_event: null,
  },
  {
    id: ISSUE.chunk, short_id: 356, title: 'ChunkLoadError: Loading chunk 4821 failed', culprit: '__webpack_require__.f.j (webpack-77e0.js)', error_type: 'ChunkLoadError', level: 'warning', platform: 'web',
    state: 'acknowledged', provisional: false, occurrence_count: 4_410, first_seen_at: ago(13 * DAY + 5 * HOUR), last_seen_at: ago(2 * DAY + 2 * HOUR), first_occurred_at: ago(13 * DAY + 5 * HOUR), last_occurred_at: ago(2 * DAY + 2 * HOUR),
    first_release: 'web@2.12.0', last_release: REL.webPrev, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 3_912, subjects_affected: 2_204,
    fingerprints: [fp('19f3c6d8a2b7e054', ['type:ChunkLoadError', 'msg:Loading chunk * failed', 'platform:web'], false, 1)],
    releases: [{ release: REL.webPrev, count: 3_102, first: ago(8 * DAY), last: ago(2 * DAY + 2 * HOUR) }, { release: 'web@2.12.0', count: 1_308, first: ago(13 * DAY + 5 * HOUR), last: ago(8 * DAY) }],
    environments: ['production'], symbolication: { symbolicated: 4_398, invalid_artifact: 12 }, primary_event: null,
  },
  {
    id: ISSUE.timeout, short_id: 331, title: 'TRPCClientError: Request timed out after 10000 ms', culprit: 'offer.get', error_type: 'TRPCClientError', level: 'error', platform: 'web',
    state: 'resolved', provisional: false, occurrence_count: 192, first_seen_at: ago(12 * DAY), last_seen_at: ago(7 * DAY), first_occurred_at: ago(12 * DAY), last_occurred_at: ago(7 * DAY),
    first_release: 'web@2.12.0', last_release: REL.webPrev, resolved_at: ago(6 * DAY), resolved_in_release: null, merged_into: null, sessions_affected: 170, subjects_affected: 122,
    fingerprints: [fp('62d1e9f0b3a4c758', ['type:TRPCClientError', 'route:offer.get', 'platform:web'])],
    releases: [{ release: REL.webPrev, count: 150, first: ago(8 * DAY), last: ago(7 * DAY) }, { release: 'web@2.12.0', count: 42, first: ago(12 * DAY), last: ago(8 * DAY) }],
    environments: ['production'], symbolication: { symbolicated: 192 }, primary_event: null,
  },
  // Incidents of scheduled-job monitors (see MONITORS): the worker opens one issue per incident.
  {
    id: ISSUE.monitorMissed, short_id: 420, title: 'Monitor nightly-report: missed check-in', culprit: 'cron 0 3 * * * (Europe/Istanbul)', error_type: 'MonitorMissed', level: 'error', platform: null,
    state: 'new', provisional: false, occurrence_count: 1, first_seen_at: ago(5 * HOUR), last_seen_at: ago(5 * HOUR), first_occurred_at: ago(5 * HOUR), last_occurred_at: ago(5 * HOUR),
    first_release: null, last_release: null, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 0, subjects_affected: 0,
    fingerprints: [fp('9d2c44b1e07a6f35', ['monitor:nightly-report'])],
    releases: [], environments: ['production'], symbolication: { not_applicable: 1 }, primary_event: null,
  },
  {
    id: ISSUE.monitorFailed, short_id: 421, title: 'Monitor mail-digest: run failed', culprit: 'cron */15 * * * * (UTC)', error_type: 'MonitorFailed', level: 'error', platform: null,
    state: 'new', provisional: false, occurrence_count: 2, first_seen_at: ago(24 * MIN), last_seen_at: ago(9 * MIN), first_occurred_at: ago(24 * MIN), last_occurred_at: ago(9 * MIN),
    first_release: null, last_release: null, resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 0, subjects_affected: 0,
    fingerprints: [fp('5a81f3c2d94b0e67', ['monitor:mail-digest'])],
    releases: [], environments: ['production'], symbolication: { not_applicable: 2 }, primary_event: null,
  },
  // An outcome issue (docs/adr/0039): payment.captured did not follow order.paid in time (see mock/outcomes.ts).
  {
    id: ISSUE.outcomeUnmet, short_id: 430, title: 'Outcome payment.captured not met: no fulfilment within 2m', culprit: 'payment.captured', error_type: 'OutcomeUnmet', level: 'error', platform: 'node',
    state: 'new', provisional: false, occurrence_count: 14, first_seen_at: ago(20 * HOUR), last_seen_at: ago(25 * MIN), first_occurred_at: ago(20 * HOUR), last_occurred_at: ago(25 * MIN),
    first_release: 'api@2.4.1', last_release: 'api@2.4.1', resolved_at: null, resolved_in_release: null, merged_into: null, sessions_affected: 0, subjects_affected: 12,
    fingerprints: [fp('7c3e91a0b5d24f68', ['outcome:payment.captured', 'mode:unmet', 'environment:production'])],
    releases: [{ release: 'api@2.4.1', count: 11, first: ago(20 * HOUR), last: ago(25 * MIN) }, { release: 'api@2.4.0', count: 3, first: ago(22 * HOUR), last: ago(21 * HOUR) }],
    environments: ['production'], symbolication: { not_applicable: 14 }, primary_event: null,
  },
];

// ---- releases ---------------------------------------------------------------------------------

export const RELEASES: Release[] = [
  { release: REL.api, first_seen_at: ago(5 * DAY), last_seen_at: ago(2 * MIN), sessions: 0, crashed_sessions: 0, error_occurrences: 1_431 },
  { release: REL.web, first_seen_at: ago(2 * DAY + 3 * HOUR), last_seen_at: ago(4 * MIN), sessions: 18_420, crashed_sessions: 0, error_occurrences: 1_270 },
  { release: REL.mobile, first_seen_at: ago(40 * HOUR), last_seen_at: ago(3 * MIN), sessions: 6_204, crashed_sessions: 61, error_occurrences: 387,
    health: [{ platform: 'ios', environment: 'production', health: { state: 'regressed', reasons: ['issues_introduced'], summary: 'Something is worse in this release than in its baseline.' } }] },
  { release: REL.mobilePrev, first_seen_at: ago(9 * DAY), last_seen_at: ago(5 * HOUR), sessions: 21_877, crashed_sessions: 31, error_occurrences: 214 },
  { release: REL.webPrev, first_seen_at: ago(8 * DAY), last_seen_at: ago(2 * DAY), sessions: 54_033, crashed_sessions: 0, error_occurrences: 3_252 },
];

export const COMPARE_ISSUES: CompareIssue[] = [
  { issue_id: ISSUE.hermes, short_id: 409, title: 'TypeError: undefined is not a function', culprit: 'anonymous (main.jsbundle)', state: 'new', provisional: true, base_count: 0, target_count: 318, base_sessions: 0, target_sessions: 141, classification: 'new_in_target' },
  { issue_id: ISSUE.androidCrash, short_id: 391, title: 'java.lang.IllegalStateException: Fragment not attached to a context', culprit: 'com.atlas.checkout.PaymentSheetFragment.showResult', state: 'acknowledged', provisional: false, base_count: 27, target_count: 49, base_sessions: 27, target_sessions: 49, classification: 'in_both' },
  { issue_id: ISSUE.anr, short_id: 342, title: 'ANR: Input dispatching timed out (CheckoutActivity)', culprit: 'android_exit_info', state: 'new', provisional: true, base_count: 0, target_count: 11, base_sessions: 0, target_sessions: 11, classification: 'new_in_target' },
  { issue_id: ISSUE.iosCrash, short_id: 398, title: 'EXC_BAD_ACCESS: Attempted to dereference garbage pointer', culprit: 'ImageDecoder.decodeTile(_:) (Sources/Media/ImageDecoder.swift)', state: 'regressed', provisional: false, base_count: 0, target_count: 9, base_sessions: 0, target_sessions: 9, classification: 'only_in_target' },
  { issue_id: '0193b2c4-5000-7000-8000-000000000364', short_id: 364, title: 'Error: Keychain item not found (errSecItemNotFound)', culprit: 'SecureStore.getItemAsync', state: 'resolved', provisional: false, base_count: 187, target_count: 0, base_sessions: 163, target_sessions: 0, classification: 'only_in_base' },
];

// ---- artifact sets ----------------------------------------------------------------------------

export const ARTIFACT_SETS: ArtifactSet[] = [
  {
    artifact_set_id: SET.web, status: 'ready', platform: 'web', release: REL.web, dist: null, runtime_version: null, update_id: null, is_embedded: null, git_sha: '784ad52a9c1e44d0b6f3a8e7c5d4b3a2f1e0d9c8', parent_artifact_set_id: null,
    created_at: ago(2 * DAY + 4 * HOUR), ready_at: ago(2 * DAY + 4 * HOUR - 40_000),
    files: [
      { name: 'static/chunks/app-4f1c9a.js.map', kind: 'sourcemap', bundle_name: 'app-4f1c9a.js', sha256: SHA.appMap, size: 1_482_233, debug_id: null, state: 'uploaded', detail: null, debug_ids: [] },
      { name: 'static/chunks/framework-a1b2c3.js.map', kind: 'sourcemap', bundle_name: 'framework-a1b2c3.js', sha256: SHA.frameworkMap, size: 902_114, debug_id: null, state: 'uploaded', detail: null, debug_ids: [] },
      { name: 'static/chunks/webpack-77e0.js.map', kind: 'sourcemap', bundle_name: 'webpack-77e0.js', sha256: SHA.bundle, size: 9_120, debug_id: null, state: 'uploaded', detail: null, debug_ids: [] },
    ],
  },
  {
    artifact_set_id: SET.iosOta, status: 'pending', platform: 'ios', release: REL.mobile, dist: '212', runtime_version: '3.8.0', update_id: '7f3a91c2-52d1-4b7e-9d1a-3c5e8f2b6a40', is_embedded: false, git_sha: 'c2e5a7719b0d4f38a6c1e2d3f4a5b6c7d8e9f0a1', parent_artifact_set_id: SET.iosNative,
    created_at: ago(20 * HOUR), ready_at: null,
    files: [
      { name: 'main.jsbundle', kind: 'js_bundle', bundle_name: null, sha256: 'ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12cd34ef56ab12', size: 4_812_090, debug_id: null, state: 'uploaded', detail: null, debug_ids: [] },
      { name: 'main.jsbundle.map', kind: 'hermes_sourcemap', bundle_name: 'main.jsbundle', sha256: 'de45fa67bc89de45fa67bc89de45fa67bc89de45fa67bc89de45fa67bc89de45', size: 11_204_771, debug_id: null, state: 'missing', detail: null, debug_ids: [] },
    ],
  },
  {
    artifact_set_id: SET.iosNative, status: 'ready', platform: 'ios', release: REL.mobile, dist: '212', runtime_version: '3.8.0', update_id: null, is_embedded: true, git_sha: 'c2e5a7719b0d4f38a6c1e2d3f4a5b6c7d8e9f0a1', parent_artifact_set_id: null,
    created_at: ago(42 * HOUR), ready_at: ago(42 * HOUR - 90_000),
    files: [{ name: 'Atlas.app.dSYM/Contents/Resources/DWARF/Atlas', kind: 'dsym', bundle_name: null, sha256: SHA.dsym, size: 68_233_114, debug_id: null, state: 'uploaded', detail: null, debug_ids: [{ debug_id: 'E5B0A378-4C1D-3F2A-9B6E-0D1C2B3A4F5E', arch: 'arm64' }] }],
  },
  {
    artifact_set_id: SET.android, status: 'ready', platform: 'android', release: REL.mobile, dist: '212', runtime_version: '3.8.0', update_id: null, is_embedded: true, git_sha: 'c2e5a7719b0d4f38a6c1e2d3f4a5b6c7d8e9f0a1', parent_artifact_set_id: null,
    created_at: ago(42 * HOUR), ready_at: ago(42 * HOUR - 30_000),
    files: [{ name: 'mapping.txt', kind: 'proguard', bundle_name: null, sha256: SHA.proguard, size: 24_771_902, debug_id: null, state: 'uploaded', detail: null, debug_ids: [] }],
  },
];

// ---- SDK health -------------------------------------------------------------------------------

export function sdkHealthFixture(hours: number): SdkHealth {
  return {
    sdk: {
      since: ago(hours * HOUR),
      runtimes_reporting: 200, // the server looks at the latest 200 runtimes at most
      by_platform: [
        { platform: 'web', runtimes: 118, queue_depth_max: 14, last_report_at: ago(40_000) },
        { platform: 'ios', runtimes: 44, queue_depth_max: 187, last_report_at: ago(95_000) },
        { platform: 'android', runtimes: 34, queue_depth_max: 96, last_report_at: ago(2 * MIN) },
        { platform: 'node', runtimes: 4, queue_depth_max: 0, last_report_at: ago(12_000) },
      ],
      drops_by_reason: { queue_overflow: 1_930, sampled: 12_408, 'rejected:too_old': 211, quota: 64, 'rejected:invalid_schema': 3 },
      sessions: { total: 24_624, with_drops: 388, crashed: 92, sdk_dropped: 14_616 },
      symbolication: { symbolicated: 1_411, premapped: 1_422, missing_artifact: 334, partial: 19, not_applicable: 7, unsupported: 4, invalid_artifact: 12 },
      recent_reports: [
        { platform: 'node', release: REL.api, occurred_at: ago(12_000), runtime_id: RUNTIME.node, attributes: { queue_depth: 0, dropped: {}, last_success_at: ago(13_000), capabilities: ['otel_context', 'bullmq', 'trpc'] } },
        { platform: 'web', release: REL.web, occurred_at: ago(40_000), runtime_id: RUNTIME.web, attributes: { queue_depth: 2, dropped: { sampled: 31 }, last_success_at: ago(42_000), capabilities: ['indexeddb_spool', 'beacon'] } },
        { platform: 'ios', release: REL.mobile, occurred_at: ago(95_000), runtime_id: '0193b2c4-4000-7000-8000-00000000c0a1', attributes: { queue_depth: 187, dropped: { queue_overflow: 44 }, last_success_at: ago(3 * HOUR), capabilities: ['hermes', 'native_crash', 'spool_sqlite'] } },
        { platform: 'android', release: REL.mobile, occurred_at: ago(2 * MIN), runtime_id: RUNTIME.android, attributes: { queue_depth: 0, dropped: {}, last_success_at: ago(2 * MIN + 900), capabilities: ['hermes', 'native_crash', 'exit_info', 'spool_sqlite'] } },
        { platform: 'ios', release: REL.mobile, occurred_at: ago(A0 - 150_000), runtime_id: RUNTIME.ios, attributes: { queue_depth: 3, dropped: { queue_overflow: 5, sampled: 2 }, last_success_at: ago(A0 - 122_000), capabilities: ['hermes', 'native_crash', 'spool_sqlite'] } },
      ],
    },
    server: { jobs_queued: 37, jobs_running: 4, jobs_dead: 2, oldest_queued_age_seconds: 48, ingest_backpressure: false },
  };
}

/** Deterministic hourly counts with one spike (the web release going out). */
export function errorSeriesFixture(from: number, to: number): Array<{ hour: string; count: number }> {
  const out: Array<{ hour: string; count: number }> = [];
  const start = Math.floor(from / HOUR) * HOUR;
  const end = Math.floor(to / HOUR) * HOUR;
  const spikeAt = Math.floor((NOW - 9 * HOUR) / HOUR) * HOUR;
  for (let t = start; t <= end; t += HOUR) {
    const h = Math.floor(t / HOUR);
    const noise = ((h * 2654435761) >>> 0) % 23;
    const daily = 18 + Math.round(14 * Math.sin(((h % 24) / 24) * Math.PI * 2 - 1.2));
    const distance = Math.abs(t - spikeAt) / HOUR;
    const spike = distance <= 3 ? Math.round(160 / (1 + distance * distance)) : 0;
    out.push({ hour: new Date(t).toISOString(), count: Math.max(0, daily + noise + spike) });
  }
  return out;
}

// ---- web vitals -------------------------------------------------------------------------------

type VitalSeed = Partial<Record<VitalName, [p75: number, samples: number]>>;
// Per 24 hours. LCP / TTFB / FCP exist only for full page loads, so a route reached mostly by
// client-side navigation has fewer samples of those, or none.
const VITAL_ROUTES: Array<{ route: string; page_views: number; metrics: VitalSeed }> = [
  { route: '/offers/[id]', page_views: 4_812, metrics: { lcp: [2_140.5, 3_630], inp: [168, 3_902], cls: [0.04, 4_410], ttfb: [610, 3_630], fcp: [1_320, 3_630] } },
  { route: '/', page_views: 3_920, metrics: { lcp: [2_890, 3_655], inp: [240, 2_911], cls: [0.12, 3_480], ttfb: [905, 3_655], fcp: [1_950, 3_655] } },
  { route: '/search', page_views: 2_204, metrics: { lcp: [4_310, 1_407], inp: [540, 1_988], cls: [0.31, 2_050], ttfb: [1_920, 1_407], fcp: [3_200, 1_407] } },
  { route: '/checkout', page_views: 1_310, metrics: { lcp: [1_980, 402], inp: [96, 1_255], cls: [0.004, 1_190], ttfb: [420, 402], fcp: [1_100, 402] } },
  { route: '/account/settings', page_views: 402, metrics: { inp: [120, 388], cls: [0.02, 402] } },
  { route: '/legal/terms', page_views: 72, metrics: { lcp: [5_200, 72], ttfb: [300, 72], fcp: [2_100, 72] } },
  { route: '(unknown)', page_views: 57, metrics: { lcp: [2_600, 51], ttfb: [840, 51], fcp: [1_700, 51] } },
];

/** Rows as `web_vitals_by_route` returns them (no rating: the handler adds it, like the server). */
export function webVitalsFixture(hours: number): WebVitalsRoute[] {
  const scale = (n: number) => Math.max(1, Math.round((n * hours) / 24));
  return VITAL_ROUTES.map((r) => ({
    route: r.route,
    page_views: scale(r.page_views),
    metrics: Object.fromEntries(Object.entries(r.metrics).map(([name, [p75, samples]]) => [name, { p75, samples: scale(samples) }])),
  }));
}

// ---- monitors ---------------------------------------------------------------------------------

/** Stored rows: `state` is the stored status; the list projection reports `disabled` when switched off. */
export const MONITORS: Monitor[] = [
  {
    id: '0193b2c4-6000-7000-8000-00000000f001', slug: 'nightly-report', schedule: { cron: '0 3 * * *', timezone: 'Europe/Istanbul', grace_seconds: 300, max_runtime_seconds: 1_800 },
    enabled: true, state: 'missed', state_changed_at: ago(5 * HOUR), next_expected_at: ago(-19 * HOUR), in_progress_since: null,
    last_check_in: { at: ago(29 * HOUR), status: 'ok', duration_ms: 412_300, environment: 'production' }, issue_id: ISSUE.monitorMissed, created_by: 'sdk', created_at: ago(40 * DAY),
  },
  {
    id: '0193b2c4-6000-7000-8000-00000000f002', slug: 'billing-sync', schedule: { every_seconds: 300, grace_seconds: 60, max_runtime_seconds: 240 },
    enabled: true, state: 'ok', state_changed_at: ago(6 * DAY), next_expected_at: ago(-3 * MIN), in_progress_since: null,
    last_check_in: { at: ago(2 * MIN), status: 'ok', duration_ms: 8_420, environment: 'production' }, issue_id: null, created_by: 'sdk', created_at: ago(40 * DAY),
  },
  {
    id: '0193b2c4-6000-7000-8000-00000000f003', slug: 'mail-digest', schedule: { cron: '*/15 * * * *', timezone: 'UTC', grace_seconds: 60, max_runtime_seconds: 600 },
    enabled: true, state: 'failed', state_changed_at: ago(24 * MIN), next_expected_at: ago(-6 * MIN), in_progress_since: null,
    last_check_in: { at: ago(9 * MIN), status: 'error', duration_ms: 1_930, environment: 'production' }, issue_id: ISSUE.monitorFailed, created_by: 'sdk', created_at: ago(12 * DAY),
  },
  {
    id: '0193b2c4-6000-7000-8000-00000000f004', slug: 'cache-warmup', schedule: { every_seconds: 3_600, grace_seconds: 60, max_runtime_seconds: 1_800 },
    enabled: true, state: 'pending', state_changed_at: ago(20 * MIN), next_expected_at: ago(-40 * MIN), in_progress_since: null,
    last_check_in: null, issue_id: null, created_by: `user:${MOCK_USER.email}`, created_at: ago(20 * MIN),
  },
  {
    id: '0193b2c4-6000-7000-8000-00000000f005', slug: 'legacy-export', schedule: { cron: '30 1 * * 1', timezone: 'UTC', grace_seconds: 600, max_runtime_seconds: 7_200 },
    enabled: false, state: 'ok', state_changed_at: ago(90 * DAY), next_expected_at: ago(-2 * DAY), in_progress_since: null,
    last_check_in: { at: ago(20 * DAY), status: 'ok', duration_ms: 1_204_000, environment: null }, issue_id: null, created_by: 'sdk', created_at: ago(200 * DAY),
  },
];

// ---- alert rules ------------------------------------------------------------------------------

/** A rule as stored: with the full target, which read APIs never return. */
export type StoredAlertRule = Omit<AlertRule, 'webhook_host' | 'email_to' | 'deliveries'> & { webhook_url: string | null; email_to: string[] | null; signing_secret: string | null };

export const RULE = {
  webhook: '0193b2c4-7000-7000-8000-0000000000a1',
  slack: '0193b2c4-7000-7000-8000-0000000000a2',
  email: '0193b2c4-7000-7000-8000-0000000000a3',
  disabled: '0193b2c4-7000-7000-8000-0000000000a4',
} as const;

const admin = `user:${MOCK_USER.email}`;
export const ALERT_RULES: StoredAlertRule[] = [
  { id: RULE.webhook, name: 'New issues to the on-call hook', trigger: 'new_issue', environment: null, min_level: 'error', cooldown_secs: 3_600, enabled: true, created_by: admin, created_at: ago(60 * DAY), channel: 'webhook', webhook_url: 'https://hooks.atlas.example/argus/7f3a91c2d4', email_to: null, signing_secret: 'whsec_fixture0000000000000000000000000000000000000000000000000000000000' },
  { id: RULE.slack, name: 'Regressions to #mobile', trigger: 'regression', environment: 'production', min_level: 'warning', cooldown_secs: 900, enabled: true, created_by: admin, created_at: ago(31 * DAY), channel: 'slack', webhook_url: 'https://hooks.slack.com/services/T0000/B0000/fixturefixturefixture', email_to: null, signing_secret: null },
  { id: RULE.email, name: 'Job incidents to ops', trigger: 'monitor', environment: null, min_level: 'error', cooldown_secs: 3_600, enabled: true, created_by: admin, created_at: ago(9 * DAY), channel: 'email', webhook_url: null, email_to: ['deniz@atlas.example', 'ops@atlas.example'], signing_secret: null },
  { id: RULE.disabled, name: 'Old pager hook', trigger: 'new_issue', environment: 'staging', min_level: 'fatal', cooldown_secs: 86_400, enabled: false, created_by: 'key:0193a000-0000-7000-8000-00000000c001', created_at: ago(200 * DAY), channel: 'webhook', webhook_url: 'https://pager.atlas.example/v1/hook', email_to: null, signing_secret: 'whsec_fixture1111111111111111111111111111111111111111111111111111111111' },
];

const delivery = (n: number, rest: Omit<AlertDelivery, 'id'>): AlertDelivery => ({ id: `0193b2c4-8000-7000-8000-${String(n).padStart(12, '0')}`, ...rest });
export const ALERT_DELIVERIES: Record<string, AlertDelivery[]> = {
  [RULE.webhook]: [
    delivery(1, { issue_id: ISSUE.hermes, trigger: 'new_issue', state: 'sent', attempts: 1, response_status: 200, last_error: null, created_at: ago(19 * HOUR), sent_at: ago(19 * HOUR - 1_200) }),
    delivery(2, { issue_id: ISSUE.webType, trigger: 'new_issue', state: 'sent', attempts: 2, response_status: 204, last_error: null, created_at: ago(2 * DAY + 3 * HOUR), sent_at: ago(2 * DAY + 3 * HOUR - 31_000) }),
    delivery(3, { issue_id: ISSUE.androidCrash, trigger: 'new_issue', state: 'dead', attempts: 5, response_status: 500, last_error: 'endpoint answered HTTP 500', created_at: ago(4 * DAY), sent_at: null }),
    delivery(4, { issue_id: ISSUE.monitorMissed, trigger: 'new_issue', state: 'sent', attempts: 1, response_status: 200, last_error: null, created_at: ago(5 * HOUR), sent_at: ago(5 * HOUR - 900) }),
  ],
  [RULE.slack]: [
    delivery(11, { issue_id: ISSUE.iosCrash, trigger: 'regression', state: 'retry', attempts: 2, response_status: null, last_error: 'connection timed out', created_at: ago(26 * MIN), sent_at: null }),
    delivery(12, { issue_id: ISSUE.anr, trigger: 'regression', state: 'sent', attempts: 1, response_status: 200, last_error: null, created_at: ago(6 * DAY), sent_at: ago(6 * DAY - 800) }),
  ],
  [RULE.email]: [
    delivery(21, { issue_id: ISSUE.monitorFailed, trigger: 'monitor', state: 'pending', attempts: 0, response_status: null, last_error: null, created_at: ago(9 * MIN), sent_at: null }),
    delivery(22, { issue_id: ISSUE.monitorFailed, trigger: 'monitor', state: 'sent', attempts: 1, response_status: null, last_error: null, created_at: ago(24 * MIN), sent_at: ago(24 * MIN - 2_000) }),
    delivery(23, { issue_id: ISSUE.monitorMissed, trigger: 'monitor', state: 'sent', attempts: 1, response_status: null, last_error: null, created_at: ago(5 * HOUR), sent_at: ago(5 * HOUR - 3_100) }),
  ],
};

// ---- dependencies -----------------------------------------------------------------------------

/** `dp1` + 32 letters a–p, like the server's call fingerprints. */
export const DEP = {
  offersSelect: 'dp1abcdefghijklmnopabcdefghijklmnop',
  redisSession: 'dp1ppppoooonnnnmmmmllllkkkkjjjjiiii',
  pricingHttp: 'dp1aaaabbbbccccddddeeeeffffgggghhhh',
} as const;
export const DEP_FIRING_RULE = '0193b2c4-7000-7000-8000-0000000000d1';
/** Captured text that must render as text, never as markup. */
export const HOSTILE_SHAPE = 'GET session:<img src=x onerror=alert(1)>';

/** One call shape as stored for the 24h window; other windows are scaled from it. */
interface DepSeed {
  fingerprint: string; system: string; operation: string | null; target: string | null; shape: string | null;
  calls: number; errors: number; p50_ms: number | null; p95_ms: number | null;
  firing: boolean; issues: Array<{ id: string; occurrences: number }>; alertIssue: string | null;
}

export const DEPENDENCIES: DepSeed[] = [
  {
    fingerprint: DEP.offersSelect, system: 'postgresql', operation: 'SELECT', target: 'offers', shape: 'SELECT … FROM offers WHERE id = ?',
    calls: 1_200, errors: 420, p50_ms: 4.1, p95_ms: 5_003, firing: true,
    issues: [{ id: ISSUE.nodeLimit, occurrences: 9 }, { id: ISSUE.timeout, occurrences: 3 }], alertIssue: ISSUE.monitorFailed,
  },
  {
    fingerprint: DEP.redisSession, system: 'redis', operation: 'GET', target: 'session:*', shape: HOSTILE_SHAPE,
    calls: 9_000, errors: 3, p50_ms: 0.4, p95_ms: 1.2, firing: false, issues: [], alertIssue: null,
  },
  {
    fingerprint: DEP.pricingHttp, system: 'http', operation: 'POST', target: 'pricing.internal /v2/quote', shape: null,
    calls: 640, errors: 0, p50_ms: 120, p95_ms: 231, firing: false, issues: [], alertIssue: null,
  },
];

export const DEP_WINDOW_SCALE: Record<string, number> = { '1h': 1 / 20, '24h': 1, '7d': 6 };
