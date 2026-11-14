---
packages: [node]
type: fix
wire: false
commits: []
---
`@getargus/node/trpc`: a path no procedure has is one issue per app, whatever the client asked for. tRPC answers it
with `No procedure found on path "<path>"`, text the client chose: every mistyped or probed URL (a scanner needs no
key) opened an issue of its own, titled with the path. The event now reads `TRPCError: unknown procedure`, is named
`trpc.unknown`, has `fingerprint: ['trpc', 'unknown_procedure']`, no `procedure_path`, and keeps the path only as
`requested_path` (ids → `:id`, opaque tokens → `:token` per segment, at most 128 characters, scrubbed). It stays
`expected` (warning) like every `NOT_FOUND`, `classify` sees it as `{ path: undefined, type: 'unknown', code:
'NOT_FOUND' }`, and `expectedPerMinute` counts it. Other answers tRPC gives from what the client sent carry a fixed
message on the event: `Unsupported content-type` (the media type as `content_type`), `Invalid URL-encoding in path`,
`Invalid JSON input` (V8's parse error quoted a piece of the input), and a non-standard method in
`METHOD_NOT_SUPPORTED`. Only the event changes: the error the app and the client see is untouched. A call of a batch
that is a real procedure is reported as before; the client's `TRPCClientError` for an unknown path keeps the path
the app's code asked for (`<path> NOT_FOUND`: the app's own bug, one of a bounded set).

Incoming requests (`wrapHttpHandler`, `wrapFetchHandler`) and Next's `onRequestError` `path`: opaque tokens in the
path become `:token` as in outgoing requests (`routeOf`: an unmatched URL is the client's text and may carry a
token), and a method that is not an HTTP method (a fetch `Request` accepts any token) is recorded as `OTHER`.
