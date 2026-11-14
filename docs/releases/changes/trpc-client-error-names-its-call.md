---
packages: [core, browser, react-native, node]
type: feature
wire: true
commits: []
---
A tRPC client error that the SDK stamps with its request (it holds the batch `Response`) now also carries
`attributes.procedure_path`: the call of the HTTP batch it is about, from the error shape the server sent for that call
(`data.path`). The server uses it to link the error to that call's backend failure and not to the other calls of the
same batch (rule `procedure_call`, ADR 0024). An attribute of the same name set by the application wins; nothing else
of the response is read.
