---
packages: [core]
type: fix
wire: false
commits: []
---
A captured `TRPCClientError` (browser, React Native) no longer carries the server's error text, and the client's
tRPC errors no longer fall into one issue. Its message was whatever the server said — a ZodError's issues JSON
for bad input (title `TRPCClientError: [`, submitted values inside), a text built from data — and its stack is the
tRPC client's, the same for every procedure: a real-phone run put ten procedures, warnings and errors, into ONE
issue. Recognised by shape (name `TRPCClientError` with the error shape's `data.code`; nothing is imported), the
error now reads `<procedure path> <code>` (`profile.update BAD_REQUEST`; an application code the server sent as
its message, `ACCOUNT_FROZEN`, is kept after it), and the event carries `fingerprint: ['trpc', <path>, <code>]`,
`error_code` and `attributes.trpc_code` / `procedure_path`: one issue per procedure and code. A fingerprint the
application passes wins. A client error without an answer (network failure, abort) is left as it was.
