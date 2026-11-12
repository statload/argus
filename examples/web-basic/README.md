# web-basic

A static page and a small TypeScript entry bundled with esbuild, using `@argus-sdk/browser`.

```sh
pnpm install && pnpm -r build              # once, from the repo root
cd examples/web-basic
ARGUS_DSN='http://<ingest key>@127.0.0.1:8787' pnpm build
pnpm serve                                 # http://127.0.0.1:5173
```

Without a build-time DSN the page also accepts `?dsn=http://<ingest key>@host:port`.

| Button | Event |
|---|---|
| Throw (uncaught) | `error`, `mechanism: onerror` |
| Reject a promise | `error`, `mechanism: unhandledrejection` |
| Handled error | `error`, `handled: true` |
| Fetch → 404 / network error | `network` `http.client` with `route: /api/listings/:id`, `outcome: error` |
| Navigate | `navigation` `from` → `to` (`/listings/:id`) |
| Operation | `offer.submit.started` + `.completed` or `.failed` with one linked `error` |

## Source maps

`build.mjs` shows the whole chain:

1. generate an artifact set id at build start (or take `ARGUS_ARTIFACT_SET_ID`);
2. write `src/generated/artifact-set.js` — a tiny **source** module, imported first by
   `src/main.ts`, so the id is compiled into the bundle (built output is never patched);
3. bundle to `dist/app.js` + `dist/app.js.map` (`sourcemap: 'external'`: the map is not
   referenced from the bundle);
4. print the upload command for exactly that set:

```sh
argus artifacts upload --set-id web-basic-… --platform web --release web-basic@0.0.0 \
  --strip-prefix dist --url-prefix / -- dist/app.js dist/app.js.map
```

`--strip-prefix dist --url-prefix /` names the bundle `/app.js`, which is what a browser stack
frame (`http://host/app.js:1:2345`) is matched against. To upload from the script instead:

```sh
ARGUS_URL=http://127.0.0.1:8787 ARGUS_UPLOAD_KEY=<upload key> ARGUS_ARTIFACT_SET_ID=<id> pnpm upload
```

Do not deploy `dist/app.js.map` to a public server; `serve.mjs` refuses to serve `.map` files.
