---
packages: [core, node]
type: fix
wire: false
commits: []
---
Privacy fix: bind values and submitted input no longer reach Argus through a wrapper error that copies a
rewritten message (found by the first real integration: Next.js + tRPC + Drizzle on postgres.js).

- **The rewrite holds along the whole cause chain** (core `normalizeException`). The chain is rewritten from its
  innermost cause outwards; a wrapper whose message or raw stack repeats a cause's original message gets the
  cause's rewritten text in its place. tRPC's `getTRPCErrorFromUnknown` builds a `TRPCError` with the
  `DrizzleQueryError`'s message and stack: before, the `TRPCError` link still said
  `Failed query: … params: <bind values>`. The same holds for PostgreSQL class-22 messages
  (`invalid input syntax for type uuid: "…"`) and for an application's own wrapper that quotes the message.
- **The text shapes are rewritten without the typed error** (`@getargus/node`): `Failed query: <statement>`
  anywhere in a message becomes the statement's literal-free shape and everything after `params:` is withheld;
  a line that reads like a class-22 data exception (`invalid input syntax for …`, `invalid input value for enum`,
  `value "…" is out of range`, `invalid byte sequence …`, `malformed array literal`, …) gets `"?"` for its quoted
  input and `0x?` for quoted bytes.
- **Validation errors are summarised** (`@getargus/node`, also outside tRPC): a ZodError (Zod 3 or 4, or any error
  with Standard Schema `issues`; nothing is imported from zod) and a message that is its issues JSON become
  `Invalid input` followed by one `path: code` line per issue (at most 10, bounded length; indices `#`, keys that
  are not field names `?`, an application code such as `PHONE_INVALID` kept). No `received`, `input`,
  unrecognised key or custom message text is sent. The tRPC integration groups an input validation error per
  procedure (`fingerprint: ['trpc', <path>, 'invalid_input']`): its title is `TRPCError: Invalid input` instead of
  `TRPCError: [`, and different inputs to one procedure are one issue.

An application `beforeSend` that did this itself (SNK's `argus-temizlik.ts` driver and Zod steps) is no longer
needed for it.
