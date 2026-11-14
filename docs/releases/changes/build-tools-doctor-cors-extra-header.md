---
packages: [build-tools]
type: fix
wire: false
commits: []
---
`argus-build doctor`'s CORS check asks the ingest preflight for one header more than the SDK sends, as a test
harness, a browser extension or an injected script does when it adds a header to every `fetch` of the page. Argus now
allows any requested header name on ingest (docs/security.md, "Ingest CORS"); a server or a proxy in front of it
that answers with a fixed list is a `warn` that says such a page would lose its events, with the fix (let the
preflight through to Argus, or echo `Access-Control-Request-Headers`).
