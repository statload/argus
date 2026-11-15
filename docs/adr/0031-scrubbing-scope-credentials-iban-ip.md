# ADR 0031 — Scrubbing scope: credentials, secrets after their name, IBANs and IP addresses

Status: accepted · 2026-11-14 · Scope: P4 G17 (`docs/scope/p4-saglamlastirma-kapsam.md` §G17), owner decision of
2026-11-14 ("do it as recommended") · Builds on wire-v1 §10, ADR 0009 (mobile Rust core)
Code: `packages/sdk-core/src/shapes.ts` (`CREDENTIAL_RULES`, `maskCredentials`, `maskNamedSecrets`, `maskIbans`,
`maskIps`), `packages/sdk-core/src/scrub.ts` (`isVersionKey`, the walk), `crates/scrub-shapes` (`shapes.rs`, `keys.rs`: the
same rules in Rust), `crates/mobile-core/src/scrub.rs`, `crates/domain/src/scrub.rs` and `validate.rs` (the server calls `argus-scrub-shapes`, not
the mobile core), `scripts/sdk-release/content-scan.mjs` (imports `CREDENTIAL_RULES` and the IBAN rule)
Proof: `packages/sdk-core/test/scrub-shapes.test.ts`, `fixtures/conformance/scrub.json` (replayed by
`packages/sdk-core/test/conformance.test.ts` and `crates/mobile-core/tests/conformance.rs`), `crates/domain`
`scrub::tests::ascii_text_is_scrubbed_exactly_as_the_sdks_scrub_it` and
`validate::tests::credentials_ibans_and_ip_addresses_are_masked_whatever_the_client_sent`,
`crates/e2e/tests/security_scrub.rs`, `scripts/sdk-release/content-scan.test.mjs`

## The problem

Wire-v1 §10 masked cards, e-mail, Turkish phones and identity numbers, JWTs, Bearer tokens and URL queries. IBANs, API
key shapes, a password written into an error message and IP addresses reached every output (`security_scrub.rs`
measured them on the API, MCP, bundle, handoff, triage prompts, alerts, tables and logs). A real-phone run of the
full stack (`scripts/fullstack-matrix`, scenario `privacy`) found `token …` and `password …` of an app's own error
message stored as written. The owner decided: IBANs, credential shapes and secrets written after their name are
always masked; IP addresses are never stored in full.

## Decision

1. **Four rules join §10, in this order:** JWT, Bearer, **3 credential shapes**, **4 a secret after its name**, e-mail,
   URL normalisation, **7 IBAN**, **8 IP address**, card, TR phone, TCKN. The exact patterns and the cases each one
   keeps are in wire-v1 §10; the reasons for the choices:
   * credentials: a closed list of shapes with a distinctive prefix (OpenAI / Anthropic `sk-`, GitHub, npm, Slack,
     AWS `AKIA` / `ASIA`, Stripe `sk_` / `rk_` live and test, `whsec_`, Google `AIza`, Argus keys and MCP tokens, PEM
     private key blocks). A bare 40-character secret is masked only next to its AWS key id or its name: alone it is
     also a commit SHA. Publishable keys (`pk_…`, `argus_cl_…`) stay;
   * a secret after its name: the name is kept so that the message still says what failed. An assignment
     (`password=…`, nothing between the name and `=`), a quoted value and an `Authorization` scheme always mask;
     after `:`, a space or a spaced `=` — where a sentence's next word or an SQL expression stands — only a value
     with a digit among four letters and digits, or twenty of them, is masked. So `token expired`, `invalid token`,
     `password is required`, `password: required` stay readable, and so do the SDK's statement shapes (`u.token =
     ?`, `SET token = excluded.token`: `sdk-node` `sql-normalize.test.ts` caught the first version masking `?`); `password letmein` (a
     letters-only bare word) is not caught, deliberately;
   * IBAN: the country's exact registry length and mod 97, uppercase, compact or in groups of four. Taking exactly
     the registry length is what keeps ordinary long alphanumerics (order numbers, hex ids, hashes) out: a candidate
     must also end there. Lowercase is not matched: a 16-character lowercase hex id starting with `be` and two
     digits has the length of a Belgian IBAN and passes mod 97 once in 97;
   * IP: IPv4 loses its last octet, IPv6 keeps its first 48 bits. A dotted quad is an address only standing alone
     (not after a letter or a dot, not before a letter or `.digit`), with octets 0–255 without leading zeros;
     loopback and `0.0.0.0` stay (they identify nobody). **Version strings:** a value under a key whose word segment
     is `version` (`app_version`, `osVersion`, `os.version`, `min_version`, at any depth below the key) is a version
     — rule 8 does not apply there, every other rule does. In free text, `v1.2.3.4` and five-part versions are
     already outside the shape; a four-part version written bare in free text (`build 1.2.3.4 failed`) is read as an
     address and loses its last part: privacy wins where the text cannot tell. The protocol's own version fields
     (`release`, `dist`, `sdk.version`, `app.version` / `build`) are not scrubbed or are identifier positions.
     Private addresses are masked like public ones: on a phone they are the user's own network.
2. **One implementation per language.** The TypeScript SDKs share `shapes.ts`; the tarball scan imports the same file
   (Node strips its types). In Rust the rules and the key splitting live in their own crate,
   `crates/scrub-shapes` (`argus-scrub-shapes`, MIT, no platform dependency, no `unsafe`), which both the mobile core
   and the server's scrubber (`argus-domain`) depend on. The server does not depend on the mobile core: a first
   version did, and pulled the core's Android JNI declarations (`jni-sys`) into the server's dependency tree (CI's
   third-party record caught it); `cargo tree -p argus-cli -i jni-sys` now finds nothing. The crate keeps
   `regex-lite` (the patterns are the ones wire-v1 §10 documents and TypeScript runs; hand-written matchers would
   have to reproduce leftmost-first alternation, lazy repetition and ASCII `\b` for each rule and be proved equal
   again) and `unicode-properties` (JavaScript's case rules of the key splitting) — both already linked into the core,
   both exact pins. The core is built with fat LTO into one object, so `scripts/mobile-core-build.sh` ships the
   crate's code inside the same `argus_core` object as before. The corpus proves TypeScript and the core give byte-identical
   answers; a server test replays the corpus' ASCII text cases against the server's own rules too (its `regex` reads
   `\d`, `\s`, `\b` as Unicode, so non-ASCII cases are left out there, as before).
3. **The server scrubs regardless of the client.** Every position the server scrubs (attributes, `device`, `app`,
   flag variants, exception messages, raw and component stacks, report payloads) applies the four rules; an SDK
   before 0.7.0-rc.1 or any other client gets no exemption. The rules are idempotent: the server re-applying them to an
   SDK's output changes nothing (`203.0.113.0`, `2001:db8::`, `[iban]`, `name=[redacted]` mask to themselves).
4. **The client address.** The server persists no client address: ingest records none, events carry none (no SDK
   sends one; a `user.ip_address` field from another client is not a wire-v1 field and is dropped). Addresses are
   used only in memory, for the login and MCP-registration rate limits (IPv4 in full, IPv6 per /64, as before) —
   rate limiting keeps the full address and nothing of it is written. No feature (geo, unique-user estimates) reads
   an address: unique users are counted by `subject_id`. Caddy writes no access log in the shipped configuration.
5. **Data stored before the change keeps what it had.** No re-scrub job: events go with retention (timeline 14 days,
   errors 30, aggregates 90 by default), and a re-scrub would have to rewrite issue titles and fingerprint
   components, alert payloads, triage results and every derived row — rewriting grouping keys of existing issues
   while the worker runs, for data that retention removes anyway. What has no retention (issue titles / culprits,
   `issue_fingerprints.components`, `alert_deliveries.payload`) is the open "issue-level text" gap of
   `docs/security.md`; on staging (test traffic only) the clean way is to delete the test projects' data.
6. **Not applied** to the positions §10 never scrubs (exception `type`, frame `function` / `module` / `file`, event
   `name`, `error_code`, `fingerprint`, crash context ids, commit subjects): they are identifiers and grouping keys,
   and a credential there is an application bug the rules cannot see without breaking grouping and symbolication.

## Cost

The SDK scrubber runs on every event. `scrubEvent` of a fixed four-event mix (span, domain, network, handled error
with a 12-frame raw stack), CPU time, same process, before / after interleaved: ≈ 4.4 → ≈ 7.6 µs per event on a
heavily loaded development machine; a short attribute string costs ≈ 0.4 µs more, a 1 KB raw stack ≈ 10 µs more.
`scripts/sdk-cost/node.mjs`, three interleaved before / after pairs: emit-only CPU +3 to +6 µs per event, the whole send
path ≈ 5 % (`docs/STATUS.md` "G17: temizleme kapsamı").
Guards that never change a result skip each rule's scan when its necessary literal is absent (a `_` / `-` after a
credential prefix, three dots between digits, a run of seven colons or a `::`). The key verdict cache of the scrubber
(G16) is kept: the version verdict is a second bit of the same cached entry.
