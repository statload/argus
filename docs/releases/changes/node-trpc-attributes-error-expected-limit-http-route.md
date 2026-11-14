---
packages: [node]
type: feature
wire: false
commits: []
---
tRPC and outgoing HTTP options from the first real integration:

- `TrpcOptions.attributes` is called again when a call fails, with `error` and `classification`
  (`TrpcAttributesCall`): an application can attach its own reason code
  (`({ error }) => error?.cause instanceof DomainError ? { reason: error.cause.reason } : undefined`). The result
  goes on the error event and the call's span. The call at the start is unchanged.
- `TrpcOptions.expectedPerMinute`: at most this many `expected` events per tRPC code per minute in the process
  (for example UNAUTHORIZED from expired tokens). Beyond it the call is still on its span, the event is not sent
  and the SDK health counts it as `throttled` (coverage: `sdk_repeats_suppressed`, occurrence counts are lower
  bounds). Default: no limit, as before; `error` events are never limited; `classify` returning `ignore` still
  drops a code entirely.
- `instrumentHttp`: an opaque token as a path segment (a push endpoint's registration token
  `fcm/send/<token>`, a signed key, `cus_…` ids) is reported as `:token` instead of being the route (rule and
  measured rates: `isOpaqueSegment` in http-client.ts), and `route: (url, route) => string | undefined` decides
  the reported route.
