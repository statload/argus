---
packages: [node, core]
type: feature
wire: true
commits: []
---
Outcome expectations (docs/adr/0039): catch work that breaks without an exception. `@getargus/node` exports
`defineOutcome<Values, State>(name, { within, states, critical, showKey })` — one typed constant whose
`.expect(key, values)` goes where something happened (a payment callback, a tRPC procedure, after the commit) and
whose `.fulfil(key, values, state)` goes where the consequence is durably done (the BullMQ job, after the row is
written) — and the untyped `expectOutcome(name, { key, within, values, states, critical, showKey })` /
`fulfilOutcome(name, { key, values, state, showKey })`, plus `outcomeWithinMs` and `OUTCOME_EVENT_NAME`. `within`
is milliseconds or `'30s' | '2m' | '6h' | '7d'` (1 s – 7 d). Each call is one `health` event `argus.outcome`
(wire-v1 "Outcomes"): never sampled by `sampleRate`, never refused by a project quota; the server replaces the key
and the values by keyed digests before anything is stored. Each returns whether it was sent; none throws, waits or
changes the app; a disabled SDK sends nothing. Recipe: `@getargus/node` README, "Outcome expectations".

`@getargus/core`: the scrubber leaves the business key of an `argus.outcome` event alone while it reads as an id
(`[\w.:-]{1,128}`), as it does for a check-in id — a numeric order id that passes the card checksum is not rewritten
to `[card]` (which would make every such key equal). Anything else in the key is scrubbed, and the server refuses a
key that carries a scrubber mark.
