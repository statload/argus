# ADR 0009 — A Rust core for the mobile SDK

Status: accepted · 2026-11-13 · Scope: P3 E1 (backlog B2) · RFC §5 "Ortak mobil queue/redaction core", "Rust core'u RN'e bağlamak"
Code: `crates/mobile-core` (MIT), `fixtures/conformance`, `scripts/mobile-core-build.sh`,
`packages/expo-observability/{native-core,scripts/native-core.js}` · Opt-in, **off by default**

## Why

Scrubbing (wire-v1 §10), event fitting and limits, the queue rules (order, TTL, size cap, drop priority, upsert by
event id), batch building and delivery state are specified once and were implemented once — in TypeScript. Native
code had none of it: a crash report waits in the collector's store until JavaScript starts, drains it, scrubs it and
queues it. A second and third implementation in Swift and Kotlin would be the usual answer, and three copies of a
PII scrubber drift.

The core is that logic once, callable from Swift, Kotlin and (through the existing native module) JavaScript.

## What moves into the core, and what does not

| In the core | Stays where it is | Why it stays |
|---|---|---|
| scrubbing: key rules, value rules, URL normalisation, per-field rules | **crash capture**: KSCrash on iOS, the `UncaughtExceptionHandler` + `ApplicationExitInfo` on Android | async-signal safety is a property of those collectors; the core allocates and takes locks |
| limits, `fitEvent`, drop priority | the pre-crash context sidecar (`ContextStore`, mmap'd, torn-write safe) | written on the hot path and read after a crash; it has its own crash-safe format |
| the durable queue | **network I/O** (`fetch` in JS; `URLSession` / `HttpURLConnection` natively) | see "HTTP" |
| batch envelope and `defaults` hoisting | clock, timers, random numbers, UUID generation | passed in by the platform; this is what makes every decision replayable |
| delivery state: backoff + jitter, `Retry-After`, circuit breaker, 413 halving, per-event results | JS hooks (`ErrorUtils`, XHR, navigation), `beforeSend`, sampling, sessions, the breadcrumb ring, health events | they need the JS runtime |
| drained native report → `crash` event (`toCrashEvent`) | | |

**No Rust code runs at crash time.** No core function is registered as a crash callback, and the C header says so.
The core is used on the *next launch*, on the native module's serial queue.

## The reference is the TypeScript SDK

`packages/sdk-core` (MIT) defines the behaviour; the core reproduces it **byte for byte**, because serialized size
decides fitting, eviction and batch cuts. That required JS semantics, not just the same rules:

* an own JSON value type: `Object.keys` order (array-index keys first), every number a double printed by
  ECMAScript `Number::toString`, duplicate keys as `JSON.parse` resolves them, `JSON.stringify` escapes;
* limits written against `String.length` are counted in UTF-16 code units;
* patterns compiled with the JS meanings (`\d`, `\b`, `/i` ASCII; `\s` = the JS whitespace set), key segmentation
  by `\p{L}` / `\p{N}`.

**Conformance corpus** — `fixtures/conformance`, 2362 cases (2.1 MB): generated from the TypeScript, checked in,
replayed by `cargo test -p argus-mobile-core` **and** regenerated-and-compared by the vitest suites of
`@getargus/core` and `@getargus/react-native`. A change on either side fails until both agree
(`fixtures/conformance/README.md`). It covers JSON round trips, text measures, timestamps, 1874 scrubbing cases
(364 whole events, random and hand-written, including mistyped fields), 150 fitting cases, queue scenarios
(256 steps, each also against the log file with a close/reopen after every step), batch building, 24 delivery
scenarios (118 steps on a virtual clock with injected jitter and a scripted server) and the crash-event mapping.

Known differences, all outside the corpus on purpose:

| Input | TypeScript | Core |
|---|---|---|
| unpaired UTF-16 surrogate | kept (and the server then refuses the request body) | U+FFFD — it cannot exist in UTF-8 |
| timestamp without a zone / legacy date formats | local time / engine-specific | unparsable → the record's TTL starts "now" |
| a known field of the wrong JSON type where TS does *something* (event not an object, `exception.values` a string) | odd output | `ARGUS_INVALID_EVENT`. Where TS throws, the core errors too — those cases are in the corpus |
| JSON nested deeper than 128 | no limit | parse error (the server accepts 16) |

Found while writing the corpus and fixed in the SDK: `truncateChars` and the cuts in `fitEvent` could end between
the halves of a surrogate pair (an emoji at position 200 of an event name); the lone half made the server refuse
the whole batch. Both implementations now back off one unit.

## Licence

The crate is **MIT** (`crates/mobile-core/LICENSE`), like the SDK packages it is linked into customer apps
through. It is a workspace member (shared `Cargo.lock`, `cargo test --workspace`) but depends on no AGPL crate, and
shares no code with `crates/domain`: it was written against the MIT TypeScript, not the server. No shared
"pure logic" crate was extracted, deliberately — the server scrubber is the *second* line of defence with its own
semantics (byte limits without the `…` marker, no SDK options, serde's number model) and the two must be free to
differ. `THIRD_PARTY.md` lists what is linked into the core in its own section.

Addendum (2026-11-14, ADR 0031): one shared crate exists now, `crates/scrub-shapes` (`argus-scrub-shapes`, **MIT**,
no platform dependency): the scrubber's value shapes (credentials, secrets after their name, IBAN, IP addresses) and
its key splitting, which the server must apply exactly as the SDKs do. The rule above still holds in its form that
matters: nothing AGPL is linked into the core (`scripts/third-party.py` fails on any workspace crate in the core that
is not MIT), and the server depends on the shared crate, never on the core. The rest of the server scrubber keeps its
own semantics. The crate's code ends up in the same fat-LTO object as the core's (`scripts/mobile-core-build.sh`).

Dependencies, exact pins (since ADR 0031 `unicode-properties` comes through `argus-scrub-shapes`, which pins it and
`regex-lite` the same way): `regex-lite =0.1.9` (MIT OR Apache-2.0), `unicode-properties =0.1.5` (general category
tables; (MIT OR Apache-2.0) AND Unicode-3.0), Android only `jni-sys =0.3.0` (declarations, no code). No serde, no
allocator, no async runtime.

## FFI: a small C ABI, JSON in and out

```c
uint32_t argus_core_abi_version(void);
int32_t  argus_core_invoke(uint32_t op, const uint8_t *in, size_t len, ArgusCoreBuffer *out);        // stateless
int32_t  argus_core_open(const uint8_t *config, size_t len, uint64_t *handle, ArgusCoreBuffer *out);
int32_t  argus_core_call(uint64_t handle, uint32_t op, const uint8_t *in, size_t len, ArgusCoreBuffer *out);
int32_t  argus_core_close(uint64_t handle);
void     argus_core_buffer_free(ArgusCoreBuffer buffer);
```

Six functions, 16 numbered operations (`crates/mobile-core/include/ArgusCoreFFI/argus_core.h`, request/response
shapes in `src/ops.rs`). Android gets the same four entry points once more as JNI functions taking `byte[]`
(`src/jni.rs`); no UniFFI, no generated bindings, no JSI glue.

* **JSON, not a binary encoding.** Events are JSON at every caller (`JSONSerialization`, `org.json`, the JS
  bridge) and on the wire; a compact format would add an encoder and a decoder on each side to save a parse that
  costs 25 µs of the 57 µs it takes to scrub a typical 4.4 KB error event (M-series host; `tests/throughput.rs`).
  Scrub + fit + append: 74 µs. A 386 KB crash report, scrub + enqueue: 15 ms — once per crash, off the main thread.
  It also keeps the ABI at six symbols: a new operation is a number, not a new signature.
* **Handles are integers** looked up in a registry, not pointers: an unknown, closed or garbage handle answers
  `ARGUS_INVALID_HANDLE` instead of being dereferenced; double close and use-after-close are errors, not UB.
* **No panic crosses the boundary.** Every entry point runs under `catch_unwind` and returns a status
  (`ARGUS_OK` … `ARGUS_PANIC`); the output buffer then holds `{"error": …}`. A panic on a handle poisons that
  handle only (`ARGUS_POISONED` afterwards) — the native module then behaves as if the core were absent.
  `panic = "unwind"` is therefore part of the build profile. Proven on the shipped binary by
  `ARGUS_OP_SELF_TEST_PANIC` (the build's smoke test) and under hostile input by `tests/ffi.rs`: 40 000 seeded
  calls with random bytes, random and mutated requests, random handles — always a status, never `ARGUS_PANIC`.
  Recursion is bounded (parse depth 128, scrub depth by the wire limits), requests above 2 MiB are refused
  before parsing.
* **Memory**: inputs are borrowed for the call; an output buffer is owned by the caller until
  `argus_core_buffer_free`. **Threads**: any thread; calls on one handle are serialized and do file I/O, so
  callers stay off the UI thread. `unsafe` exists only in `ffi.rs` and `jni.rs`; every other module is
  `#![forbid(unsafe_code)]` (checked by a test).

## Storage: one append-only log file

Measured as stripped `cdylib` for `aarch64-linux-android`, `opt-level = "s"`, fat LTO, `panic = "unwind"`:

| Probe | Size | Over the std-only baseline |
|---|---:|---:|
| std only | 269.5 KB | — |
| + `rusqlite` (bundled SQLite) | 1475.7 KB | **+1206 KB** |

Bundled SQLite would triple the core (the whole core, log included, is 599 KB for this target) and add a C
cross-compile per target to the build. The system SQLite is not
an alternative: Android exposes none to native code, and one engine per platform is the drift this ADR exists to
remove. The queue needs none of SQL: it is ≤ 10 MiB / ≤ 10 000 records, read oldest-first, deleted by id.

```
file   = "ARGUSQ1\n" frame*
frame  = len:u32le crc32:u32le payload[len]
PUT    = 0x01 seq:u64 priority:u8 bytes:u64 created_at:f64 expires_at:f64 kind id event_json
DELETE = 0x02 seq:u64*
```

* A record keeps the `seq` of its first PUT: putting an id again replaces it **in place** in queue order.
* **Crash safety**: recovery replays frames up to the first one that is short or fails its CRC and truncates
  there — a kill in the middle of an append loses that append only (tested at every cut point). Reads re-verify
  the CRC; a damaged record is dropped and counted instead of blocking the head of the queue.
* **Durability claim** = the SQLite spool's (WAL, `synchronous = NORMAL`): an append survives a process kill.
  Errors and crashes are additionally `fsync`ed (`sync: "errors"`, the default). Power loss can cost the tail.
* **Compaction**: when dead bytes ≥ 64 KiB and ≥ live bytes, live frames are written to a new file, fsynced and
  renamed over the log; the file stays ≤ about 2 × the live size. A failed compaction costs disk, never data.
* One handle per file (advisory lock): a second open — another process of the same app — answers `ARGUS_BUSY`
  and that process leaves the queue alone.
* Only record metadata is held in memory; event bodies are read from the file when a batch is built.

## HTTP: the platform sends

The core returns `{action: "send", body, …}` and is told the outcome; it never opens a socket.

* Size: `ureq` + `rustls` adds **+1180 KB** to the same probe — twice the whole core.
* Behaviour: a Rust TLS stack does not go through App Transport Security or Android's network security config,
  does not use the system proxy / VPN / per-app network policy, and brings its own trust store and its own answer
  to certificate pinning. `URLSession` and `HttpURLConnection` get all of that right for free, and JS already
  delivers through `fetch`.

## Binary size budget

| Artefact | Size | Budget (CI fails above) |
|---|---:|---:|
| Android `arm64-v8a` `.so` | 610.8 KiB (584.9 earlier) | 640 KiB |
| Android `armeabi-v7a` `.so` | 470.3 KiB (453.8) | 512 KiB |
| Android `x86_64` `.so` | 667.5 KiB (637.1) | 704 KiB |
| iOS arm64, linked into an image (dead-stripped) | ≈ 550 KiB | (follows from the same code) |
| iOS static archives in the package | 935 KiB device, 1847 KiB simulator (2 architectures; 894 / 1764 earlier) | |

In the example app (`examples/rn-expo`, Release, same sources, core on vs off):

| Build | Without the core | With `rustCore: true` | Difference |
|---|---:|---:|---:|
| Android universal APK (three ABIs, libraries stored uncompressed) | 68 194 474 B | 69 931 341 B | **+1.74 MB** = the three `.so` files (1.72 MB) + 21 KB; one ABI on a device: +0.45 … 0.65 MB |
| iOS simulator app, main executable (arm64, not symbol-stripped) | 5 631 024 B | 6 318 496 B | **+687 KB** |

Measured by `packages/expo-observability/scripts/native-core.js report --budget` after every build (the CI job
prints the table). 270 KB of each binary is the Rust standard library's floor; the patterns cost 67 KB
(`regex-lite`; the `regex` crate would be +1132 KB). Sizes measured 2026-11-14 on macOS (rustc 1.99.1) after the scrubbing
scope of ADR 0031 (credential, named-secret, IBAN and IP rules in `crates/scrub-shapes`, linked into the same LTO
object); the figures in parentheses are the table's earlier ones, before that and the other changes since — the
difference is not split by cause. The arm64 `.so` has 29 KiB left in its budget. `opt-level = "s"`: `"z"` saves 3 % and `3` costs 11 %.
**An app that does not opt in links none of it** (see "Opt-in").

## Platforms

iOS 16.4+ (the podspec's platform): device arm64, simulator arm64 + x86_64. Android API 24+ (the Expo SDK 57 /
React Native 0.86 minimum): arm64-v8a, armeabi-v7a, x86_64, 16 KiB page aligned. There is no 32-bit x86 build: on an
ABI without the library `System.loadLibrary` fails, which is caught, and the module runs exactly as with the core
off.

## Build and shipping

* **Prebuilt, inside the npm package** — `@getargus/expo/native-core/`: `ios/ArgusCore.xcframework` (static) and
  `android/jniLibs/<abi>/libargus_core.so`, plus `manifest.json` (every file's size and sha256, the hash of the
  sources and toolchain they were built from). **A consumer app needs no Rust toolchain.** Building from source
  at app build time was rejected for exactly that reason (and for EAS build minutes).
* **Not committed.** They are build output (4.3 MB per build). `scripts/mobile-core-build.sh` builds them from
  the pinned toolchain; CI builds them on every change (`ci.yml`, job `mobile-core`: size table, budget, upload);
  `publish.yml` builds them from the tagged commit and puts them into the package before packing. `prepack`
  (`native-core.js check`) refuses to pack `@getargus/expo` when they are missing, altered, or built from other
  sources than the checkout — a tarball cannot carry stale binaries.
* **Reproducible**: `[profile.mobile]`, `--locked`, one codegen unit, remapped source paths, one NDK version
  (27.1.12297006), an XCFramework assembled by the script; a rebuild from a clean target directory gives the same
  sha256 for every file (verified on the authoring machine).
* **iOS archive**: a raw Rust `staticlib` is 6.4 MB per architecture (all of `compiler_builtins`, std's DWARF) and
  defines the global `rust_eh_personality`, so a second Rust static library in the same app is a duplicate-symbol
  link error. The build keeps the one LTO object, gives the personality routine a name of our own, makes every
  symbol but the six of the C ABI local and drops debug info; then test-links every slice against its SDK and
  **runs** a host build of the same pipeline through `smoke/smoke.c`. A static library (as the podspec is a static
  framework) rather than a dynamic one: nothing to embed and sign, no extra image at launch.
* The Android library exports exactly the C ABI and the JNI shim (checked by the build).

## Opt-in

Off by default: the shipped behaviour does not change until the core has been verified on devices.

`plugins: [["@getargus/expo", { rustCore: true }]]` (or `ARGUS_RUST_CORE=1` at prebuild) does two things:

1. **build time** — `Podfile.properties.json` `argus.rustCore` and `gradle.properties` `argus.rustCore`: only then
   does the podspec vendor the XCFramework and Gradle package the `.so` files. Off = zero bytes added.
2. **run time** — `ArgusRustCoreEnabled` in Info.plist / `dev.argus.RUST_CORE_ENABLED` in the manifest.

With the core on:

* **One queue.** The core's log (`<app support>/argus/core/queue.log`) is the queue for native crash reports and
  JS events alike. `@getargus/react-native` asks the module during `init()` (`isNativeQueueEnabled()`, synchronous)
  and then uses a `Spool` backed by the bridge instead of SQLite / MMKV; the JS delivery engine and `fetch` stay as
  they are. The answer is final for the run on both sides, so they cannot disagree about who owns the queue.
* **Next launch, before JavaScript** — for an app *without* a `beforeSend` hook: the native module turns every
  pending report of a previous run into a `crash` event, scrubs it and appends it — all in the core — and only
  then deletes it from the collector's store. A report the core did not take (I/O error, core unavailable) stays
  there and is drained by JS as today; one that can never be an event is dropped once, counted.
* **An app with a `beforeSend` hook keeps its contract**: only JavaScript can run the hook, so its crash reports
  stay in the collector's store and go through the SDK's drain (hook → TypeScript scrubber → the same queue). The
  SDK says which it is when it claims the queue (`crashReportsBeforeJs`), and native code remembers the answer in
  a marker file for the launches where it has to decide before JS exists.
* **No claim, no move.** Until a JS SDK that knows the native queue has claimed it once, native code moves
  nothing: an app whose JS bundle predates the feature (OTA, version skew) cannot strand reports in a queue
  nobody reads. Only the app's main process opens the queue.
* If the core cannot be loaded or opened, everything runs as with the core off; health says why
  (`getCaptureHealth().core`).

Limits of this first step, stated plainly:

* **Delivery is still started by JavaScript.** The delivery state machine is in the core, conformance-tested and
  exported (`ARGUS_OP_FLUSH_NEXT` / `_RESULT`), but no native code drives it yet: sending from Swift / Kotlin
  when JS never starts (a crash loop before the bundle loads) needs the ingest key in native config, which the
  config plugin deliberately does not write today. That is a separate decision.
* JS events are still scrubbed and fitted by the TypeScript implementation before they reach the queue (the two
  are proven equal; running the core's scrubber for every JS event would add a bridge round trip per event for
  no change in the result). The core's scrubber runs where there was none: on the native path.
* With the core on, the `sqlite`, `mmkv`, `persist` and `spool` options of the React Native SDK are ignored:
  there is one queue.

## Verified on a simulator and an emulator (2026-11-13)

`examples/rn-expo`, Release builds, iOS 26.4 simulator (arm64) and Android 14 emulator (API 34, arm64-v8a), against a
local Argus. Not run on a physical device.

| Check | iOS simulator | Android emulator |
|---|---|---|
| Crash matrix, core **off** (`scripts/{ios,android}-crash-matrix.sh`) | passes, 6 issues | passes, 7 issues |
| Crash matrix, core **on**, no `beforeSend` hook (native code queues crash reports) | passes, same issues and counts | passes, same issues and counts |
| Crash matrix, core on, **with** the hook (reports go through JS into the native queue) | passes; all 3 crash events carry the hook's mark | — |
| `scripts/mobile-core-device-check.sh`: crash with an e-mail address and a card number → next launch → in the queue file as `[email]` / `[card]`, never seen by JS; queue survives kills while offline; back online delivered once, one occurrence; queue over a 200 KB cap keeps both errors and drops debug telemetry first | passes (flood: 0 of 200 debug, 155 of 200 normal, 2 of 2 errors kept; 199 712 B queued) | passes |
| ACK loss (`scripts/android-ack-loss-test.sh`): server commits, response dropped | — | passes: one occurrence throughout, 11 `duplicate` answers while dropping, nothing re-sent after the ACK |

The queue file on the device is read by `scripts/mobile-core-queue-dump.py`, an independent reader of the format.

## Consequences

* A behaviour change to scrubbing, fitting, queueing or delivery is now made twice (TypeScript and Rust) and is
  proven equal by the corpus — instead of once, or three times unproven.
* The `@getargus/expo` tarball grows from 106 KB to 2.2 MB (4.3 MB unpacked), whether or not an app opts in.
* Publishing `@getargus/expo` needs the artefacts: the publish workflow builds them; a manual `pnpm publish`
  needs `scripts/mobile-core-build.sh` first (rustup, Xcode, an Android NDK), enforced by `prepack`.
