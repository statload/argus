---
packages: [core, expo]
type: feature
wire: false
commits: []
---
The scrubber masks four more value classes before an event is spooled, in every SDK and in the Rust mobile core
(wire-v1 §10 rules 3, 4, 7, 8; G17, ADR 0031): credential shapes (OpenAI / Anthropic `sk-…`, GitHub, npm, Slack, AWS
key ids and their secret, Stripe secret / restricted keys, `whsec_…`, Google `AIza…`, Argus keys, PEM private key
blocks) → `[credential]` / `[private key]`; a secret written after its name in free text (`password=…`, `"token":
"…"`, `token abc123 rejected`, `şifre: …`; the name stays, `token expired` stays readable) → `[redacted]`; IBANs of
every registry country, compact or in groups of four, with the mod-97 checksum → `[iban]`; IP addresses → IPv4
without its last octet, IPv6 cut to /48 (loopback kept; a value under a `version` key is never read as an address).
The event's shape does not change. Cost: about 3–6 µs more CPU per event (≈ 5 % of the whole send path),
about 0.4 µs per short string (`docs/STATUS.md` "G17: temizleme kapsamı").
