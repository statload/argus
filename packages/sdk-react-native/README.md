# @getargus/react-native

Argus for React Native / Hermes. Wires `@getargus/core` to the platform: SQLite offline queue,
JS error and promise-rejection capture with single ownership, an XHR-based network collector,
navigation and AppState lifecycle, and the bridge to native crash capture (`@getargus/expo`).
No vendor telemetry SDK is used, wrapped or chained to.

> **Status:** run in `examples/rn-expo` Release builds (Expo SDK 57, React Native 0.86.3, Hermes) on the iOS 26.4
> simulator, Android API 34 / API 29 emulators and one physical Android phone (API 31); bundled by real Metro from the
> packed tarball (`scripts/rn-metro-bundle-check.sh`). Never on a physical iPhone. Published 0.3.0 does not load its
> optional modules under Metro; fixed since 0.8.0 (on npm since 2026-11-15). Versions and evidence:
> [`docs/VERIFICATION.md`](../../docs/VERIFICATION.md); details below in [Verification status](#verification-status).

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
`@getargus/expo` (native crashes), `expo-sqlite` (durable queue; or pass your MMKV instance, see
[Choosing a queue](#choosing-a-queue)), `react-native` (`AppState`,
`Platform`). They are declared as optional peer dependencies (`@getargus/expo` at exactly this
package's version), so pnpm and Yarn link them when the app has them. `react` is a required peer: the
entry imports it for `ArgusErrorBoundary`.

## API

| | |
|---|---|
| `init(options): ArgusClient` | synchronous, never throws; a bad configuration yields a disabled client |
| `ready(): Promise<void>` | native startup finished: run info, context mirror, crash drain, health |
| `identify(subjectId): Promise<boolean>` | sets the subject; resolves `true` once durable in the native pre-crash context |
| `reset(): Promise<void>` | logout: native identity epoch bump is issued first, then the JS scope is cleared synchronously |
| `startOperation(name, attrs?, { critical? })` | core operation handle + `persisted: Promise<boolean>`; `critical` makes the native write durable and marks the operation's events (`attributes.critical`) so impact analysis lists the flow by name |
| `withOperation(name, fn, { critical?, attributes?, errorCode?, expected? })` | `startOperation` around `fn` (sync or async): completed / failed with `error_code` (error captured once unless `expected`) / cancelled on an `AbortError`; value and error reach the caller unchanged. `fn` gets the handle — `await op.persisted` before work that must not be lost (`withOperation` never waits itself). The user's action is the run: `withOperation('offer.submit', () => api.createOffer(input), { critical: true })` — see the `@getargus/core` README, "Operations" |
| `track`, `captureException`, `flush`, `emit`, `getClient` | from core |
| `setConsent('granted' \| 'withheld'): Promise<boolean>` | the user's telemetry consent (also `init({ consent })`); see "Consent" |
| `getHealth()` | core health with freshly merged native capture health (`capabilities.native_*`) |
| `ArgusErrorBoundary` | React error boundary (component stack, shared capture id) |
| `ArgusTouchBoundary` / `ArgusIgnore` | records taps and committed text fields, value-free, when wrapped around the app's root; `ArgusIgnore` (or a `data-argus-ignore` prop) excludes a subtree — see [User interactions](#user-interactions-on-by-default) |
| `describeTouch(event)` | what the boundary records for a press (`onPress={(e) => console.log(describeTouch(e))}`), or `undefined`; records nothing |
| `createNavigationTracker(ref?, opts?)` | `{ onReady, onStateChange, track, current }` for React Navigation |
| `trackRoute(pathname, { segments?, navigationRef? })` | expo-router: call from an effect with `usePathname()` |
| `markNavigationStart()` / `markFirstScreenReady()` | mobile vitals marks for apps without a React Navigation container ref / without route tracking |
| `close()` | removes every hook; queued events stay queued |

Building blocks are exported too: `SqliteSpool`, `expoSqliteDriver`, `MmkvSpool`, `installGlobalErrorHandler`,
`installRejectionTracker`, `installNetworkCollector`, `markOwnRequests`, `AppStateTracker`, `installMobileVitals`, `rateMobileVital`, `MOBILE_VITAL_THRESHOLDS`,
`NativeBridge`, `AckObservingSpool`, `toCrashEvent`, `resolveArtifactSetId`, `resolveAppInfo`.

Options (besides every core option): `persist`, `sqlite`, `mmkv`, `databaseName`, `maxSpoolBytes`,
`native`, `nativeContextDebounceMs`, `updates`, `collect.{errors, unhandledRejections, network,
lifecycle, nativeCrashes, interactions}`, `networkHosts`, `ignoreUrls`, `requestIdHeader`,
`fatalPersistTimeoutMs`, `mobileVitals`, `runtime.{errorUtils, hermesInternal, rejectionTracking, appState,
networkHost}`.

## Behaviour

**Queue.** SQLite by default (or MMKV, see [Choosing a queue](#choosing-a-queue)), through a
two-method driver (`exec`, `query`); pass an opened expo-sqlite database (use a dedicated one) or
let the SDK open `argus-spool.db`. One transaction per put / ack
/ delete / prune, WAL, `synchronous = NORMAL`. Cap 10 MiB of event payload (`maxSpoolBytes`; the
database file itself is somewhat larger), TTL and drop priority from core. Any SQLite failure
degrades to memory and shows up as `storage: memory_fallback`, `capabilities.durable_spool: false`.
`track()` returns when the event is accepted in RAM; it is on disk when the transaction commits —
an event created just before the process dies can be lost.

**JS errors.** One wrapper around the `ErrorUtils` global handler per runtime. It records the
error and **always** calls the previous handler with the same arguments. Non-fatal: synchronously.
Fatal: after the event's spool write settled or `fatalPersistTimeoutMs` (300 ms) passed, whichever
is first — otherwise a fatal error would almost never survive the process ending. Set it to `0`
to chain synchronously. **With an in-memory queue (`persist: false`, or neither `expo-sqlite` nor
`react-native-mmkv` installed, and no native queue) a fatal JS error is not kept**: the SDK tries
to send it within the same bound and calls the previous handler once that request settled, but
if the request does not complete before the app closes (slow or no network), the error is lost.
Health says so (`fatal_delivery: "best_effort"`, against `"next_start"` for a durable queue) and
`getDiagnostics()` / `argus-build doctor` report the problem `fatal_error_not_kept`. Keep
`persist` on with a storage module for fatal errors to arrive on the next start.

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

**Errors of a failed request.** An error is reported with the trace and span id of the request it
came from, so the server can prove the link through to the backend failure. Linked without setup:
the error a `fetch` rejects with (also wrapped as `{ cause }`), tRPC client errors, errors that hold
the response or the XHR (`error.response`, axios' `error.request`, `{ cause: response }`). For an
error built from a response by hand: `linkErrorToResponse(err, res)` or
`captureException(err, { response: res })`. Object identity only, never timing: an error thrown
right after a failed request, or a cancelled request, is not linked. Requests outside
`tracePropagationTargets` are linked to their errors as well (`trace_propagated: false`).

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

**`beforeSend` and native crashes.** Every drained report — KSCrash, Android uncaught exception,
`ApplicationExitInfo`, tombstone — is passed to the app's `beforeSend` as a `kind: "crash"` event
before it is written to the queue, so app-specific scrubbing applies to native crashes too. Same
contract as for JS events: the hook runs before the SDK's own scrubbing (which still runs after
it); returning `null` drops the report — it is then also deleted from the native store and counted
as `dropped.before_send`; a hook that throws **fails open**: the report is sent exactly as it was
drained (a broken hook must not cost a crash) and `sdk_errors` is incremented. A hook written for
JS events only should start with `if (event.kind === 'crash') …`.

On a crash event the hook receives the ids of the *crashed* run (nothing of the uploading run has
been stamped on yet) and may edit:

| Field | Typical use |
|---|---|
| `report.payload` | string leaves of the raw record: `exceptions[].message` (`argus_android_uncaught`), `description` / `trace_text` (`android_exit_info`), `crash.error.reason`, `user` (`kscrash_json`). Keep the structure: the server parses it. |
| `exception` | when present: `values[].message` |
| `subject_id`, `session_id`, `operation_id` | remove or replace |
| `release`, `dist`, `environment`, `device`, `app`, `attributes`, `fingerprint` | add or correct context, set a grouping key |

It cannot change `event_id`, `kind` or `occurred_at` (they are put back: the id is the server's
dedup key and the key of the native ACK), and a result with neither `report` nor `exception` is
treated like a throw. `report.payload_b64` (`android_tombstone_pb`) is an opaque protobuf: it can
be dropped as a whole, not edited. Leave `report.format`, `report.version`, `crash_context`,
`process_run_id`, `platform` and `artifact_set_id` alone — they decide how the server reads,
symbolicates and attributes the report.

The bridge type has one definition, `NativeBridgeModule` in `@getargus/core` (`NativeModuleLike`
here is an alias). `@getargus/expo` is compiled against it, so the module can be handed over as
it is — `import * as ArgusNative from '@getargus/expo'; init({ dsn, native: ArgusNative })` —
without a cast. Passing it is only needed where the automatic `require` is not wanted.

**Build identity.** `artifact_set_id`: explicit option → `globalThis.__ARGUS_ARTIFACT_SET_ID__`
compiled into the bundle by `@getargus/build-tools` → the native build's id. When an OTA update
is running (updates enabled, `updates.isEmbeddedLaunch === false` and an `updateId`) the native
build's id is never used for JS — an update without its own id sends none and health shows
`artifact_set_source: "missing_ota"`. The JS id is also written to the native context so native
crashes during an update point at the update's set. expo-updates installed but not configured (no
updates URL: an app that ships store builds only) has `isEnabled: false` and reports
`isEmbeddedLaunch: false` although the embedded bundle runs; that launch uses the native build's id
and `app.is_embedded: true`. Health names the case in `updates_launch`: `absent` (no `updates`
passed), `disabled`, `embedded` or `ota`.

Scrubbing: what is masked by default (credentials, secrets after their name, e-mail, cards, phones, identity numbers,
IBANs, IP addresses, URL queries) and how to add your own rules (`scrub`, `beforeSend`) — see `@getargus/core`'s
README, "Scrubbing". The same rules run in this SDK (and in the Rust core, for native crashes it queues itself) before anything is stored and again in the server.

## Choosing a queue

Events wait in a queue until the server confirms them. Where that queue lives decides what
survives the app being closed or killed while offline.

| | `expo-sqlite` (default) | `mmkv` | neither |
|---|---|---|---|
| Set-up | install `expo-sqlite`; nothing to pass | `init({ dsn, mmkv: new MMKV({ id: 'argus-spool' }) })` | — |
| Health | `storage: "sqlite"` | `storage: "mmkv"` | `storage: "memory_fallback"`, `durable_spool: false` |
| Survives app restart / process kill | yes | yes | no |
| A fatal JS error | kept, sent on the next start | kept, sent on the next start | sent only if the request completes before the app closes (`fatal_delivery: "best_effort"`) |
| Order, repeated event id keeps its place | yes | yes | yes |
| Size cap (`maxSpoolBytes`, 10 MiB), TTL, drop priority | yes | yes | yes |
| A batch of several events is written | atomically (one transaction) | one entry at a time: a kill in between keeps the ones already written | — |
| Survives power loss | not claimed (WAL, `synchronous = NORMAL`) | not claimed, and weaker: react-native-mmkv has no fsync | no |
| On failure (disk full, corrupt store) | falls back to memory, health says so | same | — |

Use **MMKV** when the app already ships `react-native-mmkv` and adding `expo-sqlite` is not worth
another native dependency; use **SQLite** otherwise. `mmkv` wins when both are given, and
`expo-sqlite` is then never opened. `react-native-mmkv` is not a dependency of this package: the
instance is typed structurally (`set`, `getString`, `getAllKeys`, and `delete` up to version 3 or
`remove` from version 4).

How the MMKV queue stores things: one entry per event, with everything the queue needs — sequence,
priority, size, expiry, kind, event id — in the **key**, and the event JSON as the value. Opening
the queue is therefore a single `getAllKeys()`; sizes, TTL pruning and eviction never read an
event. Give it its own instance: the file then holds nothing else. A shared instance works too
(entries are under the prefix `argus.spool.v1/`, everything else is left alone), but its
`getAllKeys()` then lists the app's keys as well. For another prefix, build it yourself:
`init({ spool: new FallbackSpool(MmkvSpool.open(storage, { prefix: 'obs/' })) })`.

Limits of the MMKV queue: one writer (a second JS runtime on the same instance and prefix does
not see the first one's entries until it is reopened); MMKV's file is an append log that it
compacts on its own schedule, so the file can be larger than the queued events; an encrypted
instance works unchanged. It is unit-tested against a fake MMKV (order, restart, overwrite, cap,
TTL, torn writes, corrupt entries) and, since G6, run against the real `react-native-mmkv` 4.3.2 in
`examples/rn-expo` on the iOS simulator (crash matrix configuration `mmkv-hook`, see
`docs/VERIFICATION.md` G6-MATRIX); not on a physical device.

### With the Rust core of `@getargus/expo`

An app built with `{ rustCore: true }` in the `@getargus/expo` config plugin has one queue, owned by native code
(`docs/adr/0009-mobile-rust-core.md`). `init()` detects it and uses it instead of everything in the table above:
health shows `storage: "native_core"` and `capabilities.native_queue: true`, and the `sqlite`, `mmkv`, `persist`
and `spool` options are ignored — crash reports that native code queued before JavaScript started are in that
file, and events put anywhere else would leave them behind. Order, TTL, size cap (`maxSpoolBytes`) and drop
priority are the same rules, implemented once in the core and checked against this SDK by a shared corpus.

Whether native code queues crash reports itself depends on what JavaScript has to add to them: with a
`beforeSend` hook, or with the flight recorder mirrored to a store (see "Flight recorder across a native crash";
the default when SQLite or MMKV is available), they are drained by this SDK as always, so the hook runs on them and
the pre-crash context is joined. Without either, native code queues them itself (scrubbed by the core, before JS
starts). If
the native queue fails at run time the SDK falls back to memory (`storage: "memory_fallback"`).

## Consent

`init({ consent })` (`'granted'` by default — the behaviour of an app without a consent flow) and
`setConsent(state)`. While consent is `withheld`:

* every event is dropped before the queue (health `dropped.consent`, capability `consent`) and the queue is
  cleared; nothing captured meanwhile is sent later;
* native crash capture stays installed, but `@getargus/expo` deletes its reports on the device instead of handing
  them out: when consent is withheld now, or was withheld when the crashed run ended. The decision is persisted
  natively and recorded per run (synchronously at native start), so it also holds for a crash before JavaScript
  starts and for the Rust core's before-JavaScript path.

Pass the stored decision to `init` synchronously (e.g. from MMKV): that is what applies to the first events of a
launch and to the drain of the previous run's reports. With an older native module consent is applied to
JavaScript events only (`setConsent` resolves `false`). Design: `docs/adr/0023-mobile-crash-matrix-consent-exits-native-delivery.md`.

With consent withheld at `init` the SDK installs nothing in JavaScript (no ErrorUtils handler, rejection tracker,
network or console hook, AppState listener, timer) and starts no native bridge (no `install`, context mirror or
drain): the decision goes to native code, and the queue file the SDK created itself (`argus-spool.db`) is deleted
without being opened — records in your MMKV instance or your own SQLite connection are deleted. `setConsent('withheld')`
later removes all of it again (Hermes' rejection tracker cannot be switched off: its callbacks become no-ops);
`setConsent('granted')` installs it again.

### User interactions (on by default)

The SDK records what the user pressed, never what they typed or saw — so a reproduction recipe (and a generated
Maestro flow) can name the taps that led to a failure. Wrap the app's root once:

```tsx
// app/_layout.tsx (expo-router) — or the component passed to registerRootComponent
import { ArgusTouchBoundary } from '@getargus/react-native';

export default function RootLayout() {
  return (
    <ArgusTouchBoundary>
      <Stack />
    </ArgusTouchBoundary>
  );
}
```

* **Taps** (`ui.click`) on anything with an `onPress` / `onLongPress` handler that is not disabled — `Pressable`,
  `Button`, the `Touchable*` components, `Text` with `onPress`, your own components built on them. A touch that moved
  more than 12 dp (a scroll), a second finger, a touch into a text field (that is focus) and a tap on nothing
  pressable are not recorded.
* **Text fields** (`ui.input`): one step per committed change — when editing ends, or when the user taps elsewhere
  or presses return after typing. It carries the field's kind (`email`, `tel`, `number`, `url`, `search`, `textarea`,
  `text`, from `keyboardType` / `inputMode` / `textContentType` / `autoComplete`) and a length class (`empty`, `1-8`,
  `9-32`, `33-256`, `257+`). A secure field (`secureTextEntry`, password, one-time code, card number) carries its kind
  only. **The value is never kept**: the SDK reads its length and drops it. The return key is `ui.key` `Enter`.
* **Each target is described by the props your code gave it**: its kind (`displayName`: `Pressable`, `Button`,
  `TextInput`), `role` / `accessibilityRole`, `testID`, expo-router's `href` as a route shape (`/offers/:id`), and a
  name only from developer-written wording: `data-argus-name`, `accessibilityLabel` / `aria-label`, a text field's
  `placeholder`, or the text inside an element whose role is `button`, `tab`, `menuitem`, `checkbox`, `radio`,
  `switch` or `togglebutton` (as the browser SDK uses button text). **Never** the text of a row, a card, a link or any
  other element — user content lives there. At most 48 characters, no run of three digits, no `"` / `\`; the
  scrubber applies on top, and the server re-checks every field and drops (never repairs) what does not fit.
  Give the elements of your important flows a `testID`: it is what a reproduction finds them by (a tap with neither
  `testID` nor name is kept as "an unnamed `Pressable`").
* Held in memory (the flight recorder, class `interaction`, at most 30 entries / 16 KiB) and **sent only when
  something fails**: with an error, or once ahead of a request that got no answer or a 5xx.
* Not recorded: anything inside `<ArgusIgnore>` or an element with a `data-argus-ignore` prop; scrolling, swipes and
  other gestures; native controls without a press handler (`Switch`, sliders, pickers). `init({ collect:
  { interactions: false } })` turns it off; disabled or with consent withheld the boundary records nothing.

How it works, and its cost: `<ArgusTouchBoundary>` renders one `View` (`flex: 1`, `pointerEvents="box-none"`)
whose capture listeners (`onTouchStartCapture`, `onTouchEndCapture`, `onChangeCapture`, `onEndEditingCapture`,
`onSubmitEditingCapture`) see every touch of the tree; they only read, and never return anything React acts on. The
touched component is found through React's fiber of the event target (`event._targetInst`, then `return` /
`memoizedProps` / `displayName`) — a React internal, read-only and bounded. If it is not shaped as expected nothing
is recorded and nothing throws (health counts one `sdk_errors`). Verified on React Native 0.86.3 / React 19.2 (New
Architecture, Hermes, Release build) on an Android emulator — not yet on iOS or a physical device; describing a tap measured 14–35 µs and recording it
11–25 µs there (ADR 0042). A press handler that reports a handled error *synchronously* (`captureException` inside
`onPress`) sends it before its own tap is recorded: the tap is recorded when the touch ends, after the handler ran.
An error thrown by the handler, and anything asynchronous, comes after the tap.

## What the SDK stores on the device and when

For the app's privacy text. Without a DSN or with `enabled: false` the JavaScript SDK **stores nothing** and calls
no native function (no listener, hook, timer or request either). The native module of `@getargus/expo` is the one
exception, by design: it starts at app launch, before JavaScript and whatever `init` gets, so that a crash before
JavaScript is caught — switch it off with the config plugin's `enabled: false` (README of `@getargus/expo`).

| What | Where | Content | Created | Removed |
|---|---|---|---|---|
| Event queue (JS) | SQLite `argus-spool.db` (table `argus_spool_v1`, or `databaseName`), the app's SQLite connection, or keys `argus.spool.v1/…` in the app's MMKV instance | events waiting to be sent, scrubbed; at most 10 MiB (`maxSpoolBytes`) | by the first delivery after `init` with a DSN and consent granted; not with `persist: false` | each event once the server confirmed it, after 72 h (errors 7 days), or over capacity; all of it when consent is withheld (`argus-spool.db` is deleted) |
| Recorder mirror | SQLite `argus-recorder.db` (or the app's connection) / MMKV keys `argus.recorder.v1/…` | per run: the newest flight-recorder entries (scrubbed) and the flag set, for the report of a native crash of that run | by the first write of an active client, only with the native module and a store | when the run's crash report was sent, or by age; not when consent is withheld (open: entries of earlier runs stay until pruned) |
| Native module (`@getargus/expo`) | iOS: `Application Support/argus/`; Android: `noBackupFilesDir/argus/` | `installation_id`, `identity_epoch`, `consent`, per run `runs/<id>/` (run info, the pre-crash context: session, subject id, release, operations), the crash collector's reports (`kscrash/`, Android exit info / tombstones), with the Rust core its queue (`core/queue.log`) | at every app launch (native capture), before JavaScript | reports after the server confirmed them, or unsent when consent is withheld now or was when their run ended; runs by age |

## Flight recorder across a native crash

`breadcrumb()`, `mark()` and sampled-out telemetry are held in memory and sent only with an error (`@getargus/core`
README). A native crash takes JavaScript memory with it, so with the native module the recorder — and the flag set
from `setFlags` — is also mirrored to the device, keyed by the native `process_run_id`:

* in the store the queue already uses: the `mmkv` instance if you pass one, otherwise SQLite (`sqlite`, or
  `expo-sqlite` in its own file `argus-recorder.db`);
* scrubbed before it is written, in batches — at most once a second (`recorder.persistIntervalMs`) or per 32
  entries, at once when the app goes to the background — never per breadcrumb;
* read by the next launch: the entries are sent ahead of the crash report of that run, and the report carries
  `flags` and `recorder` (`recovered: true`, per class what was kept and what had been evicted).

Entries recorded within the last batch interval before the process died are lost. A run that ends without a crash
report leaves nothing behind. `persistRecorder: false` switches the mirror off; `getHealth()` says whether it is on
(`capabilities.recorder_persist`, `recorder_store`). With the Rust core queue the mirror needs SQLite or MMKV, and
crash reports then come through JavaScript (as with a `beforeSend` hook) because that is where the context is
joined. iOS memory warnings are recorded as `memory.warning` state marks.

Verified with a real native crash on the iOS simulator and on an Android emulator
(`scripts/mobile-recorder-crash.sh ios|android`, SQLite store); not on a physical device, and the MMKV store only
against a fake MMKV.

## Mobile vitals

The mobile counterpart of the browser SDK's Web Vitals, **off by default** (opt-in with `mobileVitals: true`)
until its cost on a device is measured: app start, screen
transitions, JS-thread stalls and (with `@getargus/expo`) main-thread hangs. Two compact
`navigation` events — `app_start`, one per start, and `screen_vitals`, one per screen view, sent
when the route changes or the app goes to the background. Every metric is `{ value, rating }`,
tagged with the route name the navigation tracker records (`/offers/[id]`, never ids or params).

```ts
init({ dsn, mobileVitals: true }); // or { sampleRate: 0.25 }: a quarter of sessions. Off when left out

// React Navigation: the container ref gives both ends of a transition.
const ref = createNavigationContainerRef();
const tracker = createNavigationTracker(ref);
<NavigationContainer ref={ref} onReady={tracker.onReady} onStateChange={tracker.onStateChange} />

// expo-router, in the root layout:
const pathname = usePathname(), segments = useSegments(), navigationRef = useNavigationContainerRef();
useEffect(() => trackRoute(pathname, { segments, navigationRef }), [pathname]);
```

| Metric | Event | Definition | good / poor |
|---|---|---|---|
| `cold_start` | `app_start` | kernel process start (iOS `kinfo_proc.p_starttime` via `sysctl`, Android `Process.getStartElapsedRealtime()`) → **first screen ready**: the first route the tracker records, or `markFirstScreenReady()` | ≤ 2 s / > 5 s |
| `js_boot` | `app_start` | `init()` → first screen ready. The only start number without the native module | — |
| `warm_start` | `app_start` | process alive, app returns to the foreground → first frame drawn after it (iOS `willEnterForeground`, Android activity `onCreate` / `onStart`). Measured natively | ≤ 1 s / > 2 s |
| `transition` | `screen_vitals` | navigation dispatch (`__unsafe_action__` of the container ref, or `markNavigationStart()`) → the React commit that shows the destination route | ≤ 250 ms / > 1 s |
| `js_stall` | `screen_vitals` | longest stretch the JS thread did not run a 100 ms timer on time, counted from 250 ms; plus `count`, `severe` (≥ 2 s), `total` | none / a severe one |
| `hang` | `screen_vitals` | the same for the native main thread, from `@getargus/expo` (iOS: gap between two main run-loop activities; Android: lateness of a 100 ms main-looper message) | none / a severe one |

The thresholds are Argus' own (there is no published standard for these as there is for Web
Vitals): 5 s is where Android vitals calls a cold start excessive and 2 s a warm one; 250 ms is
where Apple starts calling a delay a hang and 2 s its bar for a severe one; 1 s is the classic
limit for keeping a user's flow of thought. The reasoning sits next to `MOBILE_VITAL_THRESHOLDS`.

**Starts that are not reported as a number.** A cold start the user did not watch would only
poison the percentile, so it is sent with `excluded: <reason>` and no value: `prewarmed` (iOS 15+
ran the process before the tap; `js_boot` is still reported), `background_launch` (push,
background fetch, receiver, job), `backgrounded` (left the screen before the first screen was
ready), `implausible` (over a minute). A JS reload in a live process reports nothing. The server
counts excluded starts per reason next to the p75.

**Attribution.** Stalls and hangs between a navigation start and its commit are charged to the
destination (rendering it is what blocked); everything else to the screen that was showing.
Nothing is measured in the background: a view ends there and a new one (`view_type: "resume"`)
begins on return.

**Sampling.** `mobileVitals.sampleRate` uses the same deterministic session hash as `sampleRate`,
so the two nest (the effective rate is the smaller one). A sampled-out session starts neither the
JS timer nor the native monitor.

**Cost.** One 100 ms JS timer while the app is in the foreground (a clock read and a compare per
tick), one synchronous native call per screen view and per navigation start, no per-frame work, no
stack capture. Measured in the example app (Release, iOS 26.4 simulator and API 34 emulator on an
Apple-silicon Mac): a synchronous native call costs 15–22 µs; the iOS run-loop observer's work
per activity is about 0.1 µs (benchmarked on macOS, not on a device). CPU and battery impact on a
physical device has not been measured.

Query: `GET /api/v1/projects/{project}/stats/mobile-vitals?hours=24[&platform=ios|android]` → p75
per metric: app starts per platform, screens per platform and route.

Limits worth knowing:

* "First screen ready" is a React passive effect — the commit of the first screen, usually one
  frame before its pixels, and before any data the screen then loads.
* `js_boot` starts at `init()`, not when the bundle starts loading; `cold_start` covers everything.
* A transition ends at the commit, not when the native push animation finishes. A back-swipe
  dispatches only after its gesture completed and reads close to zero. Without a container ref or
  `markNavigationStart()` there is no start, hence no `transition` (the other metrics still are).
* Stall lateness under-reads the real block by up to 100 ms (the timer may have been armed just
  before it) and never over-reads; a block shorter than 250–350 ms can be missed. The same holds
  for `hang` on Android; iOS measures the gap itself.
* `hang` and `js_stall` are different threads, but not independent everywhere. In the example
  app (React Native 0.86, New Architecture) a 1 s main-thread block left JS timers on time on iOS
  and delayed them on Android, where the same freeze is therefore reported as a `hang` *and* a
  `js_stall`.
* The warm start ends at the first *native* frame after the return; React may still be rendering.
  It is collected one second after the return, so a process killed within that second loses it.
* Without `@getargus/expo` (or with a binary built before these functions existed): `js_boot`,
  `transition` and `js_stall` only — `capabilities.mobile_vitals_native_hangs: false`.
* The last view of a session is sent when the app is backgrounded; a process killed in the
  foreground loses that one view.

## Verification status

Verified by unit tests (vitest; fakes for every platform API, real SQLite through
`node:sqlite`): handler chaining and fatal ordering, tracker ownership and late-handled, XHR-only
ownership with a fetch-on-XHR fake, crash drain → ingest → ACK-after-server-ACK including ACK loss
across restarts, logout ordering, native-unavailable degradation, SQLite spool semantics, artifact
set resolution for embedded vs OTA, navigation and lifecycle.

Mobile vitals were additionally run in `examples/rn-expo` (Release builds, iOS 26.4 simulator and
Android API 34 emulator, not a physical device): cold start, a React Navigation transition, a
provoked 1 s main-thread block and 600 ms JS block, background and return. Numbers and what was
not exercised are in `examples/rn-expo/README.md` ("Mobile vitals run").

Metro and the packed tarball: `scripts/rn-metro-bundle-check.sh` installs the example from this
checkout's tarballs, bundles it for iOS and Android with `expo export` and asserts that Metro
picked the CJS build through the `react-native` export condition and resolved the guarded
`require`s of `@getargus/expo`, `expo-sqlite` and `react-native` (the example passes none of them
to `init`). Published 0.3.0 (and an unpublished 0.4.0 build) failed exactly this: their optional `require`s sat behind a
bundler shim (`__require`), so the SDK ran without native bridge, AppState and SQLite — or ended
the app with `Requiring unknown module "expo-sqlite"`. `test/build.test.ts` guards the built files.

Not verified — needs a real app (see `examples/rn-expo`):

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
