---
packages: [core, browser, node, react-native, build-tools]
type: fix
wire: false
commits: []
---
**A disabled SDK, or one whose consent is withheld, touches nothing.** Found integrating the SNK web apps:
`@getargus/browser`'s `init` opened (and so created) the IndexedDB database `argus-spool-default` before it
checked whether it was enabled, so without a DSN every visitor got an empty database although nothing was ever
written or sent — storage on the visitor's device without a purpose. Now, with no DSN, `enabled: false` or
`consent: 'withheld'`, no SDK opens or creates storage (IndexedDB, `sessionStorage`, SQLite, MMKV, files), adds a
listener (window / document, AppState, `process`), patches a global (fetch, XHR, history, console, ErrorUtils,
`http`), starts a timer or observer, or sends a request: the queue is opened by the first delivery of an active
client. The browser SDK deletes an empty `argus-spool-*` database an older version left behind (where
`indexedDB.databases()` can tell it exists). `@getargus/node`'s `instrumentHttp` / `instrumentPg` /
`instrumentRedis` / `instrumentPostgres` / `instrumentBullmq` / `instrumentWorker` patch nothing after a disabled
`init`, and a disabled `init` removes the patches they made before it.

**Consent.** Withheld at `init`, the collectors (React Native: the JS hooks, the AppState listener and the native
bridge) are not installed and nothing is written except, on React Native, the decision itself to native code;
what an earlier run left in the queue is removed instead of sent (it was sent before), the browser's queue
database is deleted without being opened, and so is React Native's own `argus-spool.db`. `setConsent('withheld')`
after consent was granted removes every listener, patch and timer the SDK installed (Hermes' rejection tracker has
no "off": its callbacks become no-ops), clears the queue (the browser deletes its database and the session and
recorder-tail keys), and nothing recorded while consent is withheld — breadcrumbs, marks, console lines — travels
with an error after consent is granted again (it did). `setConsent('granted')` installs everything again.
`@getargus/browser` now exports `setConsent`. On React Native, `init({ consent: 'withheld' })` no longer starts the
bridge (no `install`, context mirror or drain): native code is told the decision, which deletes the reports of
withheld runs unsent as before. The browser and React Native READMEs have a section "What the SDK stores on the device and when".

`argus-build doctor --app-url` reports, from inside the page, what Argus stored for the origin — "SDK disabled: no
DSN; nothing stored on this device", or a warning when a disabled SDK left storage behind.
