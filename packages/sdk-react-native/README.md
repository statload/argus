# @getargus/react-native

Argus for React Native / Hermes. Wires `@getargus/core` to the platform: SQLite offline queue,
JS error and promise-rejection capture with single ownership, an XHR-based network collector,
navigation and AppState lifecycle, and the bridge to native crash capture (`@getargus/expo`).
No vendor telemetry SDK is used, wrapped or chained to.

> **Status: unit-tested with fakes, never run on a device, in Metro or on a real Hermes
> runtime.** See [Verification status](#verification-status).

```ts
// index.ts — before anything else of the app is imported
import * as Updates from 'expo-updates';
import { init } from '@getargus/react-native';

init({
  dsn: 'https://<ingest key>@ingest.example.com',
  release: 'app@1.2.0+34',                       // human context, not the artifact identity
  app: { version: '1.2.0', build: '34' },
  updates: Updates,                              // runtime_version / update_id / is_embedded
  tracePropagationTargets: ['https://api.example.com'],
});
```

Optional runtime packages, loaded only if installed (each can also be injected through options):
`@getargus/expo` (native crashes), `expo-sqlite` (durable queue), `react-native` (`AppState`,
`Platform`). `react` is needed for `ArgusErrorBoundary`. They are not declared as peer
dependencies yet — add them to the app.

## API

| | |
|---|---|
| `init(options): ArgusClient` | synchronous, never throws; a bad configuration yields a disabled client |
| `ready(): Promise<void>` | native startup finished: run info, context mirror, crash drain, health |
| `identify(subjectId): Promise<boolean>` | sets the subject; resolves `true` once durable in the native pre-crash context |
| `reset(): Promise<void>` | logout: native identity epoch bump is issued first, then the JS scope is cleared synchronously |
| `startOperation(name, attrs?, { critical? })` | core operation handle + `persisted: Promise<boolean>`; `critical` makes the native write durable and marks the operation's events (`attributes.critical`) so impact analysis lists the flow by name |
| `track`, `captureException`, `flush`, `emit`, `getClient` | from core |
| `getHealth()` | core health with freshly merged native capture health (`capabilities.native_*`) |
| `ArgusErrorBoundary` | React error boundary (component stack, shared capture id) |
| `createNavigationTracker(ref?, opts?)` | `{ onReady, onStateChange, track, current }` for React Navigation |
| `trackRoute(pathname, { segments? })` | expo-router: call from an effect with `usePathname()` |
| `close()` | removes every hook; queued events stay queued |

Building blocks are exported too: `SqliteSpool`, `expoSqliteDriver`, `installGlobalErrorHandler`,
`installRejectionTracker`, `installNetworkCollector`, `markOwnRequests`, `AppStateTracker`,
`NativeBridge`, `AckObservingSpool`, `toCrashEvent`, `resolveArtifactSetId`, `resolveAppInfo`.

Options (besides every core option): `persist`, `sqlite`, `databaseName`, `maxSpoolBytes`,
`native`, `nativeContextDebounceMs`, `updates`, `collect.{errors, unhandledRejections, network,
lifecycle, nativeCrashes}`, `networkHosts`, `ignoreUrls`, `requestIdHeader`,
`fatalPersistTimeoutMs`, `runtime.{errorUtils, hermesInternal, rejectionTracking, appState,
networkHost}`.

## Behaviour

**Queue.** SQLite through a two-method driver (`exec`, `query`); pass an opened expo-sqlite
database (use a dedicated one) or let the SDK open `argus-spool.db`. One transaction per put / ack
/ delete / prune, WAL, `synchronous = NORMAL`. Cap 10 MiB of event payload (`maxSpoolBytes`; the
database file itself is somewhat larger), TTL and drop priority from core. Any SQLite failure
degrades to memory and shows up as `storage: memory_fallback`, `capabilities.durable_spool: false`.
`track()` returns when the event is accepted in RAM; it is on disk when the transaction commits —
an event created just before the process dies can be lost.

**JS errors.** One wrapper around the `ErrorUtils` global handler per runtime. It records the
error and **always** calls the previous handler with the same arguments. Non-fatal: synchronously.
Fatal: after the event's spool write settled or `fatalPersistTimeoutMs` (300 ms) passed, whichever
is first — otherwise a fatal error would almost never survive the process ending. Set it to `0`
to chain synchronously.

**Promise rejections.** Hermes' `enablePromiseRejectionTracker` when `HermesInternal` offers it
and Hermes Promise is in use (or an injected `runtime.rejectionTracking` module). Late-handled
rejections are recorded as `argus.rejection_handled`; non-Error values are normalised. The tracker
slot holds one set of callbacks: enabling ours replaces React Native's development warning (a
`console.warn` is kept in `__DEV__`), and anything enabled later replaces ours without notice.
When no tracker API exists, health says `unhandled_rejections: false`,
`rejection_tracker: "unavailable"` — the SDK never claims coverage it does not have.

**One error, one event.** The same `Error` seen by the boundary, the global handler, the rejection
tracker or `captureException` yields one event and one `capture_id`.

**Stack format.** `stack.format` is `hermes` only for stacks that contain bytecode frames
(`address at …`); source-mode stacks stay `js`. This is decided by core's parser, not forced here.

**Network.** XHR is the single recorder. React Native's `fetch` runs on XHR, so `fetch` only gets
a marker wrapper: the XHR it sends is tagged `initiator: "fetch"` and no second record exists. If a
`fetch` call is not carried by any XHR (a non-XHR fetch implementation), the wrapper records that
call itself and from then on adds `traceparent` through `init.headers` (the first such call goes
out without it). `traceparent` only for `tracePropagationTargets`; host and normalised route only
for those and `networkHosts`, everything else is `[external]`. Never recorded: bodies, query
strings, header values other than the configured request id. The SDK's own ingest requests are
excluded by an in-flight marker and by URL. Native networking libraries and WebSockets are not
covered.

**Lifecycle.** `app.cold_start` once (after the native run id is known), `app.foreground` /
`app.background` from `AppState` (iOS `inactive` is ignored); backgrounding triggers a best-effort
flush.

**Native bridge.** On `init`: `install()` → `getRunInfo()` (events are stamped with the native
`process_run_id` from then on) → context mirror → `drainReports()` → health. Session, subject,
operation, artifact set and release are mirrored with `persistContext`; `identify` and
`{ critical: true }` operations are durable writes. Every drained report is sent as a
`kind: "crash"` event with the non-wire fields stripped and the ids of the **crashed** run
untouched; the exit-info companion of a tombstone gets `report.payload.matched_event_id`.
`ackReports(ids)` is called only for ids the server answered `accepted` or `duplicate` (observed
through `Spool.ack`). A lost ACK, an offline start or a failed native ACK all end the same way:
the report is drained again with the same `event_id` on the next start. Rejected reports are not
acknowledged natively (they are retried on later starts until the native store prunes them).
Without the native module: `capabilities.native_module: false`, `native_crash_capture: false`,
JS capture unaffected.

**Build identity.** `artifact_set_id`: explicit option → `globalThis.__ARGUS_ARTIFACT_SET_ID__`
compiled into the bundle by `@getargus/build-tools` → the native build's id. When an OTA update
is running (`updates.isEmbeddedLaunch === false`) the native build's id is never used for JS — an
update without its own id sends none and health shows `artifact_set_source: "missing_ota"`. The
JS id is also written to the native context so native crashes during an update point at the
update's set.

## Verification status

Verified by unit tests (vitest, 69 tests; fakes for every platform API, real SQLite through
`node:sqlite`): handler chaining and fatal ordering, tracker ownership and late-handled, XHR-only
ownership with a fetch-on-XHR fake, crash drain → ingest → ACK-after-server-ACK including ACK loss
across restarts, logout ordering, native-unavailable degradation, SQLite spool semantics, artifact
set resolution for embedded vs OTA, navigation and lifecycle.

Not verified — needs a real app (see `examples/rn-expo`):

* Metro resolving the `react-native` export condition to the CJS build and treating the guarded
  `require`s as optional dependencies.
* The exact RN 0.86 / Hermes behaviour: which errors reach `ErrorUtils` under the New
  Architecture, `HermesInternal.enablePromiseRejectionTracker` semantics, real Hermes stack
  strings in release builds.
* That React Native's `fetch` sends its XHR synchronously inside `fetch()` (the ownership marker
  relies on it; if not, the fallback path records the call once, tagged `fetch`, plus the XHR —
  that would be a double record and must be checked on device).
* expo-sqlite's async API with manual `BEGIN IMMEDIATE` / `COMMIT`, WAL on device, timing.
* The real `@getargus/expo` module: argument conversion, timing of `install`, drain on device.
* Whether a fatal JS error reaches the SQLite queue within the 300 ms bound, and how the
  resulting native termination report (iOS `RCTFatal`) relates to the JS error event.
* expo-updates constants on a real OTA launch.
