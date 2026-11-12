# @getargus/core

Platform-neutral core of the Argus SDKs. Zero runtime dependencies, no DOM, no Node built-ins.
Implements `docs/protocol/wire-v1.md`: wire types, scrubber (§10), delivery engine (§7–§9),
exception normalisation, stack parsing and W3C trace helpers.

```ts
import { init, identify, reset, track, captureException, startOperation, flush, getHealth } from '@getargus/core';

init({ dsn: 'https://<ingest key>@ingest.example.com', release: 'app@1.2.0+34', environment: 'production' });
identify('opaque-subject');                       // unverified client claim
track('offer.viewed', { listing: 'L1' });
const op = startOperation('offer.submit', undefined, { critical: true }); // offer.submit.started; critical flows are listed by name in impact
try { await submit(); op.succeed(); }             // offer.submit.completed (outcome, duration_ms)
catch (e) { op.fail('OFFER_LIMIT', e); }          // offer.submit.failed + one error event
reset();                                          // logout: new identity epoch, new session, no leaked scope
await flush(2000);                                // bounded awaited flush
```

## Platform adapters

A platform package passes these in `init(options)` (all optional; defaults are in-memory / system):

| Option | Interface | Purpose |
|---|---|---|
| `spool` | `Spool` | durable queue: `put / peekBatch / ack / delete / size / prune` (async, may reject) |
| `transport` | `Transport` | `send(request) → TransportOutcome` (`response` / `network_error` / `unconfirmed`) |
| `clock` | `Clock` | `now()` wall ms, `monotonic()` ms since runtime start |
| `timers` | `Timers` | `setTimeout / clearTimeout` |
| `ids` | `IdGenerator` | `uuid()` (UUIDv7 included), `traceId()`, `spanId()` |
| `lifecycle` | `Lifecycle` | `onBackground / onForeground / onOnline` |
| `sessionStore` | `SessionStore` | sync `load / save` so a session survives a runtime restart |
| `contextProvider` | `() => AmbientContext` | per-request/job context (AsyncLocalStorage on Node) |
| `flushLock` | `FlushLock` | single flusher across tabs/processes sharing a spool |
| `fetch`, `gzip` | | un-instrumented fetch and optional gzip for the built-in transport |

Helpers for adapter authors: `MemorySpool`, `FallbackSpool` (degrade to memory on storage
failure), `planPrune` (TTL + drop priority), `createFetchTransport`, `createIdGenerator`.

## Guarantees

* Scrubbing runs before an event reaches the spool; identifier fields are validated, never rewritten.
* A record leaves the spool only on server ACK (`accepted`/`duplicate`), terminal rejection, TTL
  or capacity eviction — every drop is counted by reason in `getHealth().dropped`.
* `event_id` never changes across retries; a retried identical batch keeps its `batch_id`.
* The same `Error` instance (or its cause chain) captured through several paths yields one event
  and one `capture_id`.
* SDK failures never throw into the host app; they increment `sdk_errors`.
