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

## Operations (business flows)

An operation is one run of a flow a user or a job cares about: *submit an offer*, *publish a listing*. The server
counts its runs, failures by `error_code`, abandonment and duration (`GET …/flows`, docs/adr/0013) and lists the
flows an error hurt. `withOperation` is the form to reach for; `startOperation` is the handle for a run that does not
fit one function (it starts on one screen and ends on another).

```ts
const offer = await withOperation('offer.submit', async (op) => {
  op.track('offer.validated');                    // a step: where a stuck run stopped
  return api.createOffer(input);                  // value or error reaches the caller unchanged
}, {
  critical: true,                                 // listed by name in impact analysis
  errorCode: (e) => codeOf(e),                    // default: the error's own string `code` (`ECONNREFUSED`)
  expected: (e) => BUSINESS_RULES.has(codeOf(e)), // failed with its code, but no error event (no issue)
});
```

* Resolve / return → `offer.submit.completed`; throw / reject → `offer.submit.failed` with `error_code` and the error
  captured once (linked by `operation_id`), unless `expected`; an `AbortError` → `offer.submit.cancelled`. A
  synchronous `fn` stays synchronous; the same error object is re-thrown; no rejection is added or swallowed. A
  throwing `errorCode` / `expected` falls back to the defaults. Without a client, `fn` just runs.
* A failure that is *returned* rather than thrown: call `op.fail('CODE')` inside `fn` — the first result wins.
* Every start and result event carries `attributes.operation_started_at` (the run's start), so a run whose start
  event was lost still has an exact window.

### Recipe: one flow across device → API → worker

| Where | What to record | Name |
|---|---|---|
| Device (the user's action) | `withOperation` around the whole action, `critical: true` for money / sign-up / the core flow | `offer.submit`, `listing.publish` |
| API (tRPC / HTTP) | nothing extra: the request / procedure span measures it, keyed by `route` (`offers.create`); classify business rejections `expected` | — |
| API, a business step it owns | `withOperation` only where the server decides something the device never sees (a balance debit, a payout) | `balance.debit` |
| Worker (BullMQ job) | `withOperation` in the processor when the job *is* a business step; one run per attempt | `offer.notify` |

Rules: a name is a flow, never an instance — no ids, no user text (`offer.submit`, not `offer.submit.8812`); a code
goes in `error_code`, not the name; a business rejection (insufficient balance, expired listing, already sent) is
`expected` on the device and `expected` in the tRPC `classify`; each tier has its own name, because a run is one
`operation_id` on one platform. Do not: start an operation per request or per function (spans already measure
those); catch the error inside `fn` to report it (let it throw — `withOperation` reports and re-throws); use an error
*message* as `error_code` unless the message is a code; name steps `*.started | completed | failed | cancelled`.

## Flight recorder

What happened before an error, kept in memory and sent **only** if an error follows (wire-v1 §9.1).

```ts
breadcrumb('cart.opened', { items: 2 });          // class `breadcrumb`: 100 entries / 64 KiB
mark('network.offline');                     // class `state`: connectivity, memory, auth state — never who
init({ recorder: { classes: { network: { maxEntries: 80 } }, console: ['error'] } }); // budgets per class; console is opt-in
getRecorder();                                    // { entries, bytes, classes: { network: { count, bytes, evicted, maxEntries, maxBytes }, … } }
```

Seven classes (`navigation`, `network`, `operation`, `dependency`, `breadcrumb`, `state`, `console`), each with its own budget in
entries and bytes: a chatty class evicts only its own oldest entries. An error flushes the recorder in creation
order and carries `recorder` — per class what was sent and what had been evicted. Recording costs about a
microsecond: an entry is a bounded copy of what you passed, and `beforeSend` + the scrubber run when it leaves
memory (flush, a `RecorderStore`, `getRecorderEntries()`), never later than that. `ringSize` is still the total cap.

## Feature flags

```ts
setFlags({ checkout_v2: 'on', new_nav: true });   // replaces the set; ≤ 64 flags, variants string | boolean | number
setFlag('pricing', 'variant-b');                  // one flag; null removes it
watchFlags({ getAll: () => provider.allFlags(), onChange: (cb) => provider.on('change', cb) });
OpenFeature.addHooks(openFeatureHook(setFlag));   // or: every OpenFeature evaluation
captureException(err, { flags: { pricing: 'b' } }); // servers: flags of this request only
```

The set in effect travels on error and crash events, and once per session (`session.start`, one `session.flags`
after a change) so the server knows how many sessions had each variant — without that it answers
`exposure_unknown`. Flag keys are configuration names and are not treated as sensitive keys; string variants are
scrubbed. `GET …/issues/{issue}/flags` says which variants an issue is over-represented in.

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
| `recorder.store` | `RecorderStore` | crash-safe mirror of the flight recorder, keyed by run: `write / list / read / delete` |
| `fetch`, `gzip` | | un-instrumented fetch and optional gzip for the built-in transport |

Helpers for adapter authors: `MemorySpool`, `FallbackSpool` (degrade to memory on storage
failure), `planPrune` (TTL + drop priority), `createFetchTransport`, `createIdGenerator`.

A disabled client, or one whose consent is withheld, must touch nothing: the core then calls no `spool` method
(pass `new FallbackSpool(() => open(), { discard })` so the storage is opened by the first delivery and deleted
unopened on withdrawal), subscribes to no `lifecycle` hook, reads or writes no `sessionStore` and arms no timer.
Install collectors with `client.whenActive(() => { …; return undo })`: it runs while `client.active` (enabled, not
closed, consent granted) — now or when consent is granted — and `undo` runs on withdrawal and on `close()`.

## Scrubbing

Before an event is spooled (wire-v1 §10; the server applies the same rules again):

* **values of sensitive keys** (`password`, `token`, `secret`, `authorization`, `cookie`, `api_key`, `session_id`,
  card fields; `pin`, `otp`, `cvv`, `ssn`, `tckn`, `iban` as words) → `[redacted]`;
* **in text:** JWTs, `Bearer` tokens, credential shapes (`sk-…`, `ghp_…`, `xoxb-…`, `AKIA…`, `sk_live_…`, `whsec_…`,
  `AIza…`, Argus keys, PEM private keys) → `[credential]`; a secret after its name (`password=…`, `"token": "…"`,
  `token abc123 rejected`, `şifre: …`) → the name kept, the value `[redacted]`; e-mail addresses; card numbers
  (Luhn); Turkish mobile numbers and identity numbers (checksum); IBANs of every country (checksum, with or without
  spaces) → `[iban]`; IP addresses → IPv4 without its last octet, IPv6 cut to /48; URL query strings, fragments,
  userinfo and id-like path segments.

`1.2.3.4` under a key named `version` (`app_version`, `osVersion`) stays a version. Your own rules: `scrub:
{ extraSensitiveKeys: ['customer_ref'] }` marks more keys sensitive, `scrub: { attributeAllowlist: { 'checkout.failed':
['step', 'code'] } }` keeps only the listed attributes of a `domain` event, and `beforeSend` (runs before the
scrubber) can rewrite or drop anything. The exact patterns: `docs/protocol/wire-v1.md` §10.

## Guarantees

* Scrubbing runs before an event reaches the spool; identifier fields are validated, never rewritten.
* A record leaves the spool only on server ACK (`accepted`/`duplicate`), terminal rejection, TTL
  or capacity eviction — every drop is counted by reason in `getHealth().dropped`.
* `event_id` never changes across retries; a retried identical batch keeps its `batch_id`.
* The same `Error` instance (or its cause chain) captured through several paths yields one event
  and one `capture_id`.
* SDK failures never throw into the host app; they increment `sdk_errors`.
