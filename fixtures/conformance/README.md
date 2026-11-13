# Conformance corpus: TypeScript SDK ↔ Rust mobile core

Inputs and the answers of the TypeScript SDK (`packages/sdk-core`, `packages/sdk-react-native`). The Rust mobile core
(`crates/mobile-core`, ADR 0009) must give the same answers, byte for byte.

**Generated — do not edit by hand.** The generators are the test files named below. Both sides replay the corpus on
every test run:

| Side | Test | What it does |
|---|---|---|
| TypeScript | `packages/sdk-core/test/conformance.test.ts`, `packages/sdk-react-native/test/conformance.test.ts` | regenerates every file in memory and compares it with what is checked in |
| Rust | `crates/mobile-core/tests/conformance.rs` | runs every input through the core and compares with the stored output |

So a behaviour change in TypeScript fails `pnpm -r test` until the corpus is regenerated, and the regenerated corpus
fails `cargo test -p argus-mobile-core` until the core makes the same change. To regenerate on purpose:

```sh
ARGUS_UPDATE_CONFORMANCE=1 pnpm --filter @getargus/core --filter @getargus/react-native test
```

## Files

One JSON object per file, `{"cases": [...]}`, one case per line.

| File | Covers | Case shape |
|---|---|---|
| `limits.json` | `LIMITS`, `DEFAULT_DELIVERY_CONFIG`, `DEFAULTABLE_FIELDS` | the three objects |
| `json.json` | `JSON.parse` → `JSON.stringify`: key order, number printing, escapes, rejected texts | `{text, out}` or `{text, throws}` |
| `text.json` | `utf8Length`, `truncateUtf8`, `truncateChars` (never splits a surrogate pair) | `{fn, s, max?, out}` |
| `time.json` | `Date.parse` of the ECMAScript date-time format, `toISOString`, `parseRetryAfter` | `{fn, …, out}` |
| `scrub.json` | wire-v1 §10: key rules, value rules, URL normalisation, attributes, report payloads, whole events (random and hand-written, including fields of the wrong type), `flags` (§3.2: bounds, variant types, value rules, keys that are not secrets) | `{fn, …, out}`; `scrubValue` has `attributes` + `payload`; `scrubEvent` has `{event, options?, out}` or `throws` |
| `fit.json` | `priorityOf`, `maxBytesFor`, `fitEvent`: every shrinking step, the 32 KiB / 512 KiB limits, events that cannot fit | `{name, event, maxBytes?, priority, maxBytesFor, bytes, out}`, `out: null` = cannot fit, or `throws` |
| `queue.json` | spool semantics: upsert in place, oldest-first peek with both bounds, TTL, eviction by drop priority then age | `{name, steps: [{op, …, result, size, queue}]}` |
| `batch.json` | `buildBatch`: hoisting into `defaults`, key order of the envelope | `{name, events, batchId, sdk, sentAt, out}` |
| `delivery.json` | `DeliveryEngine` on a virtual clock with a scripted server: flush timing, batch cuts, batch id reuse, backoff with injected jitter, `Retry-After`, circuit breaker, 413 halving, 400, per-event results, TTL, overflow | `{name, config?, random, script, steps: [{t, …, expect}]}` |
| `crash-events.json` | `toCrashEvent`: drained native report → `crash` event, `flags` and `recorder` included | `{name, report, environment?, out}` |

Conventions:

* An output is the exact `JSON.stringify` text. One larger than 2000 bytes is stored as `{bytes, fnv1a64, head}`
  (FNV-1a 64 of the UTF-8 bytes, first 120 characters).
* Inputs may use `{"$repeat": [unit, n]}` (a string), `{"$concat": [...]}` (a string) and `{"$fill": [value, n]}`
  (an array); both sides expand them before use.
* `throws: true`: the TypeScript throws (the SDK counts an internal error and drops the event); the core must answer
  an error, never an output.
* Delivery `expect` after every step: the requests sent during the step (`mono` = virtual ms since start, `batch_id`,
  `body`), the queue (`queue` ids oldest first, `bytes`), the armed timer (`timer`, monotonic ms or null) and the
  health counters. Script items: `accept`, `results` (per event: `accepted`, `duplicate`, `rejected[:reason]`,
  `retryable[:reason]`, `omit`, any other text as an unknown status, or `{raw}` verbatim), `body` (a 200 with that
  text), `status` (+ `retryAfter` header), `network` (+ `timeout`); when the script is used up the server accepts.

## What is deliberately outside the corpus

These inputs do not behave the same on both sides, by decision (ADR 0009, "Known differences"):

* strings holding an unpaired UTF-16 surrogate: they cannot exist in UTF-8, the core reads `\ud83d` as U+FFFD;
* timestamps without a zone (`2026-11-12T10:00:00`, local time in JS) and engine-specific legacy date formats:
  unparsable for the core, so the record expires relative to "now";
* events whose known fields have the wrong JSON type and where the TypeScript does *something* instead of throwing
  (an event that is not an object, `exception.values` given as a string, …): the core answers an error. The cases
  where the TypeScript throws, or has a defined lenient result, are in `scrub.json` / `fit.json`;
* JSON nested deeper than 128 levels: a parse error for the core.
