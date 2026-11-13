---
packages: [node, browser]
type: feature
wire: false
commits: [713c8c8]
---
The browser DSN of a Next.js app can be set at run time instead of being inlined at build time, so one build can serve several environments. `@getargus/node/next` and `@getargus/node/next-edge` export `argusBrowserConfig()`, `argusMetaTags()`, `argusMetaHtml()` and `argusConnectSrc()` (plus `ARGUS_META`), which read `ARGUS_BROWSER_DSN`, `ARGUS_ENVIRONMENT` and `ARGUS_RELEASE` when called; `ARGUS_DSN` is used only with `fallbackToServerDsn: true`. `initClient()` from `@getargus/browser/next` resolves the DSN as: explicit option, then the `argus-dsn` meta tag, then the inlined `NEXT_PUBLIC_ARGUS_DSN`; it takes `environment` and `release` from the `argus-environment` / `argus-release` meta tags when the options do not set them, retries the lookup once at `DOMContentLoaded` when the document is still loading, and never throws.

Upgrade: optional. Existing apps that inline `NEXT_PUBLIC_ARGUS_DSN` keep working (it is the last fallback). To switch, render `argusMetaTags()` in the root layout's `<head>`, set `ARGUS_BROWSER_DSN` on the server, and add `argusConnectSrc()` to the CSP `connect-src` if you have one.
