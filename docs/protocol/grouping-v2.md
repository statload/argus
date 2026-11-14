# Grouping (fingerprint) versions 1 and 2

How Argus turns an error or crash event into an issue identity. Decision and measurements: `docs/adr/0035` (v2),
`docs/adr/0005` (v1). Code: `crates/domain/src/fingerprint.rs`. Nothing here is sent by an SDK beyond the wire-v1
fields it already names (`exception`, `error_code`, `name`, `attributes.route` / `procedure` / `procedure_path` /
`procedure_type`, `platform`, `fingerprint`).

## Inputs

| Input | From |
|---|---|
| exception chain | `derived.exceptions` after symbolication (`values[0]` outermost … last = innermost cause) |
| `pick` | the innermost exception with an in-app frame, else the innermost with frames, else `values[0]` |
| frames | `pick`'s in-app frames (all of its frames when none is in-app), at most 8, as signatures `<last two path segments or module>#<function>`; line and column never |
| `code` | `error_code` |
| `route` | `attributes.route`, else `attributes.procedure` |
| `procedure` (v2) | `attributes.procedure_path`, unless `attributes.procedure_type` is `unknown` |
| `name` | event `name` |
| custom | `fingerprint` (≤ 8 non-blank parts) |

## Components

A fingerprint is the ordered list of components; the issue hash is
`hex(SHA-256("v1\n" + join(components, "\n") + "\n"))[0..16 bytes]` for every version (the salt is a constant, not the
version: identical components mean the identical identity in either version).

| Case | v1 | v2 |
|---|---|---|
| custom `fingerprint` | `custom:<part>`…, `platform:` | same |
| no frame signature (stackless) | `type:`, `code:`, `route:`, `name:`, `msg:<template>`, `exit:` (crash exit reason), `platform:` | same |
| with frames | `type:`, `provisional`, `msg:<template>` only when there is no type, `frame:`…, `platform:` | `type:`, `provisional`, `code:`, `msg:<stack template>`, `procedure:` or `route:` (only when no frame names its code), `frame:`…, `platform:` |

* **template** (`normalize_message`): first line; URL → `<url>`, UUID → `<uuid>`, `0x…` or ≥ 16 hex → `<hex>`, scrubbed
  tags → `<pii>`, quoted text → `<str>`, decimals and numbers of ≥ 5 digits → `<num>`; whitespace collapsed; 300 chars.
* **stack template** (v2, `stack_message_template`): the template, then every placeholder and every token with a digit
  in it (`[A-Za-z0-9_\-./:#]*` around a digit) → `<v>`.
* **v2 message source**: the innermost exception whose type is not a JavaScript engine error (`TypeError`,
  `ReferenceError`, `RangeError`, `SyntaxError`, `URIError`, `EvalError`, `InternalError`) and whose text is not a copy of
  such an error's text.
* **names its code** (v2): an in-app frame whose function, normalized, is not `<anon>`, does not end in `<anonymous>`
  and does not start with `?anon_`.
* **provisional**: built from frames not all symbolicated; an artifact upload regroups the event (ADR 0005). v2
  replaces a provisional file name made only of ≥ 16 hex characters by `<bundle>`.

`title` (`<outer type>: <outer message first line>`, 200 chars) and `culprit` (first frame signature, or the custom
key) are stored on the issue for display and are never part of the hash.

## Versions and transition

* The version an event is grouped with: the one it was grouped with before (`error_events.grouping_version`; NULL with a
  fingerprint = 1), else the project's current version (`GET/PUT /api/v1/projects/{project}/settings/grouping`, newest
  row of `project_grouping_versions`, default 2).
* Under v2, when the v2 fingerprint has no issue and the same event's v1 fingerprint has issue P: P continues (the v2
  fingerprint is attached to P) when P's earliest retained occurrence has the same v2 fingerprint (or, with none
  retained, when no v2 fingerprint is attached to P yet); otherwise a new issue with `predecessor_id = P` is created
  with P's `state`, `resolved_at`, `resolved_in_release`. No `new_issue` alert for it; a regression of it also regresses
  P.
* Issue detail: `grouping_version`, `predecessor {id, short_id, title, state, grouping_version}`, `successors [...]`.
