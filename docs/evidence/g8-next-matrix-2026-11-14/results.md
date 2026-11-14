| Build | Engine | Cell | Result | Evidence |
|---|---|---|---|---|
| webpack | - | rsc | passed | lib/server-sites.ts:6 loadRecord |
| webpack | - | ssr | passed | lib/client-sites.ts:20 ssrOnlyRow |
| webpack | - | route | passed | lib/server-sites.ts:10 quoteFee |
| webpack | - | stream | passed | lib/server-sites.ts:21 loadLateSection |
| webpack | - | edge_page | passed | lib/server-sites.ts:30 readEdgeLocale |
| webpack | - | edge_route | passed | lib/server-sites.ts:25 readEdgeRegion |
| webpack | - | edge_capabilities | reported | reported through sdk.health |
| webpack | - | action | passed | lib/server-sites.ts:16 saveDraft |
| webpack | chromium | uncaught | passed | lib/client-sites.ts:25 failOnClick |
| webpack | chromium | rejection | passed | lib/client-sites.ts:29 rejectInBackground |
| webpack | chromium | boundary | passed | lib/client-sites.ts:33 failInBoundary |
| webpack | chromium | global_error | passed | lib/client-sites.ts:41 failInRootLayout |
| webpack | chromium | navigation | passed | lib/client-sites.ts:37 failAfterNavigation |
| webpack | chromium | navigation_server | passed | lib/server-sites.ts:6 loadRecord |
| webpack | chromium | ssr_browser | passed | lib/client-sites.ts:20 ssrOnlyRow |
| webpack | chromium | stream_browser | passed | lib/server-sites.ts:21 loadLateSection |
| webpack | chromium | hydration | passed | no in-app frame |
| webpack | chromium | chunk | passed | app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12 |
| webpack | chromium | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | chromium | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | chromium | close_quit | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | chromium | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| webpack | chromium | revisit | passed | 1 repetition(s), each stored once: 1 sent by the next visit from storage, 0 by the closed tab's own request once back online |
| webpack | chromium | storage_blocked | passed | lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| webpack | chromium | offline | passed | lib/client-sites.ts:54 failWhileOffline |
| webpack | chromium | csp | passed | diagnostics: csp_blocked |
| webpack | chromium | static_page | passed | diagnostics: no_dsn; doctor app:no_dsn fail |
| webpack | chromium | behaviour | passed | click→frame 20.4 / 20.4 ms, navigation median 20.3 / 29.3 ms (off / on), bfcache false/false |
| webpack | firefox | uncaught | passed | lib/client-sites.ts:25 failOnClick (1 of 1 event(s) partial: other frames unresolved) |
| webpack | firefox | rejection | passed | lib/client-sites.ts:29 rejectInBackground (1 of 1 event(s) partial: other frames unresolved) |
| webpack | firefox | boundary | passed | lib/client-sites.ts:33 failInBoundary (1 of 1 event(s) partial: other frames unresolved) |
| webpack | firefox | global_error | passed | lib/client-sites.ts:41 failInRootLayout |
| webpack | firefox | navigation | passed | lib/client-sites.ts:37 failAfterNavigation (1 of 1 event(s) partial: other frames unresolved) |
| webpack | firefox | navigation_server | passed | lib/server-sites.ts:6 loadRecord |
| webpack | firefox | ssr_browser | passed | lib/client-sites.ts:20 ssrOnlyRow |
| webpack | firefox | stream_browser | passed | lib/server-sites.ts:21 loadLateSection |
| webpack | firefox | hydration | passed | no in-app frame |
| webpack | firefox | chunk | passed | app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12 |
| webpack | firefox | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | firefox | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | firefox | close_quit | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | firefox | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| webpack | firefox | revisit | passed | 1 repetition(s), each stored once: 1 sent by the next visit from storage, 0 by the closed tab's own request once back online |
| webpack | firefox | storage_blocked | passed | lib/client-sites.ts:50 failWithStorageBlocked (1 of 1 event(s) partial: other frames unresolved); diagnostics: queue_not_durable |
| webpack | firefox | offline | passed | lib/client-sites.ts:54 failWhileOffline (1 of 1 event(s) partial: other frames unresolved) |
| webpack | firefox | csp | passed | diagnostics: csp_blocked |
| webpack | firefox | static_page | passed | diagnostics: no_dsn |
| webpack | firefox | behaviour | passed | click→frame 20 / 20 ms, navigation median 9 / 10 ms (off / on), bfcache false/false |
| webpack | webkit | uncaught | passed | lib/client-sites.ts:25 failOnClick |
| webpack | webkit | rejection | passed | lib/client-sites.ts:29 rejectInBackground |
| webpack | webkit | boundary | passed | lib/client-sites.ts:33 failInBoundary |
| webpack | webkit | global_error | passed | lib/client-sites.ts:41 failInRootLayout |
| webpack | webkit | navigation | passed | lib/client-sites.ts:37 failAfterNavigation |
| webpack | webkit | navigation_server | passed | lib/server-sites.ts:6 loadRecord |
| webpack | webkit | ssr_browser | passed | lib/client-sites.ts:20 ssrOnlyRow |
| webpack | webkit | stream_browser | passed | lib/server-sites.ts:21 loadLateSection |
| webpack | webkit | hydration | passed | no in-app frame |
| webpack | webkit | chunk | passed | app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12 |
| webpack | webkit | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | webkit | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | webkit | close_quit | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| webpack | webkit | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| webpack | webkit | revisit | passed | 1 repetition(s), each stored once: 1 sent by the next visit from storage, 0 by the closed tab's own request once back online |
| webpack | webkit | storage_blocked | passed | lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| webpack | webkit | offline | passed | lib/client-sites.ts:54 failWhileOffline |
| webpack | webkit | csp | passed | diagnostics: csp_blocked |
| webpack | webkit | static_page | passed | diagnostics: no_dsn |
| webpack | webkit | behaviour | passed | click→frame 20 / 20 ms, navigation median 11 / 13 ms (off / on), bfcache false/false |
| webpack | - | no_duplicates | passed | 33 issue(s), all explained |
| webpack | - | build | passed | browser g8-1794657475-webpack, server g8-1794657475-webpack-node |
| turbopack | firefox | behaviour | failed | drive: page.evaluate: Execution context was destroyed, most likely because of a navigation |
| turbopack | - | rsc | passed | examples/next-matrix/lib/server-sites.ts:6 loadRecord |
| turbopack | - | ssr | passed | examples/next-matrix/lib/client-sites.ts:20 ssrOnlyRow |
| turbopack | - | route | passed | examples/next-matrix/lib/server-sites.ts:10 quoteFee |
| turbopack | - | stream | passed | examples/next-matrix/lib/server-sites.ts:21 loadLateSection |
| turbopack | - | edge_page | passed | examples/next-matrix/lib/server-sites.ts:30 readEdgeLocale |
| turbopack | - | edge_route | passed | examples/next-matrix/lib/server-sites.ts:25 readEdgeRegion |
| turbopack | - | edge_capabilities | reported | reported through sdk.health |
| turbopack | - | action | passed | examples/next-matrix/lib/server-sites.ts:16 saveDraft |
| turbopack | chromium | uncaught | passed | examples/next-matrix/lib/client-sites.ts:25 failOnClick |
| turbopack | chromium | rejection | passed | examples/next-matrix/lib/client-sites.ts:29 rejectInBackground |
| turbopack | chromium | boundary | passed | examples/next-matrix/lib/client-sites.ts:33 failInBoundary |
| turbopack | chromium | global_error | passed | examples/next-matrix/lib/client-sites.ts:41 failInRootLayout |
| turbopack | chromium | navigation | passed | examples/next-matrix/lib/client-sites.ts:37 failAfterNavigation |
| turbopack | chromium | navigation_server | passed | examples/next-matrix/lib/server-sites.ts:6 loadRecord |
| turbopack | chromium | ssr_browser | passed | examples/next-matrix/lib/client-sites.ts:20 ssrOnlyRow |
| turbopack | chromium | stream_browser | passed | examples/next-matrix/lib/server-sites.ts:21 loadLateSection |
| turbopack | chromium | hydration | passed | no in-app frame |
| turbopack | chromium | chunk | passed | no in-app frame, examples/next-matrix/app/(app)/chunk/page.tsx:20, index 0:undefined |
| turbopack | chromium | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | chromium | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | chromium | close_quit | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | chromium | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| turbopack | chromium | revisit | passed | 1 repetition(s), each stored once: 0 sent by the next visit from storage, 1 by the closed tab's own request once back online |
| turbopack | chromium | storage_blocked | passed | examples/next-matrix/lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| turbopack | chromium | offline | passed | examples/next-matrix/lib/client-sites.ts:54 failWhileOffline |
| turbopack | chromium | csp | passed | diagnostics: csp_blocked |
| turbopack | chromium | static_page | passed | diagnostics: no_dsn; doctor app:no_dsn fail |
| turbopack | chromium | behaviour | passed | click→frame 20.5 / 20.4 ms, navigation median 26.7 / 28.2 ms (off / on), bfcache false/false |
| turbopack | firefox | uncaught | passed | examples/next-matrix/lib/client-sites.ts:25 failOnClick |
| turbopack | firefox | rejection | passed | examples/next-matrix/lib/client-sites.ts:29 rejectInBackground |
| turbopack | firefox | boundary | passed | examples/next-matrix/lib/client-sites.ts:33 failInBoundary |
| turbopack | firefox | global_error | passed | examples/next-matrix/lib/client-sites.ts:41 failInRootLayout |
| turbopack | firefox | navigation | passed | examples/next-matrix/lib/client-sites.ts:37 failAfterNavigation |
| turbopack | firefox | navigation_server | passed | examples/next-matrix/lib/server-sites.ts:6 loadRecord |
| turbopack | firefox | ssr_browser | passed | examples/next-matrix/lib/client-sites.ts:20 ssrOnlyRow |
| turbopack | firefox | stream_browser | passed | examples/next-matrix/lib/server-sites.ts:21 loadLateSection |
| turbopack | firefox | hydration | passed | no in-app frame |
| turbopack | firefox | chunk | passed | no in-app frame, examples/next-matrix/app/(app)/chunk/page.tsx:20, index 0:undefined |
| turbopack | firefox | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | firefox | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | firefox | close_quit | passed | 1 repetition(s), each stored once; 0 reached the server more than once (beacon) |
| turbopack | firefox | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| turbopack | firefox | revisit | passed | 1 repetition(s), each stored once: 1 sent by the next visit from storage, 0 by the closed tab's own request once back online |
| turbopack | firefox | storage_blocked | passed | examples/next-matrix/lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| turbopack | firefox | offline | passed | examples/next-matrix/lib/client-sites.ts:54 failWhileOffline |
| turbopack | firefox | csp | passed | diagnostics: csp_blocked |
| turbopack | firefox | static_page | passed | diagnostics: no_dsn |
| turbopack | webkit | uncaught | passed | examples/next-matrix/lib/client-sites.ts:25 failOnClick |
| turbopack | webkit | rejection | passed | examples/next-matrix/lib/client-sites.ts:29 rejectInBackground |
| turbopack | webkit | boundary | passed | examples/next-matrix/lib/client-sites.ts:33 failInBoundary |
| turbopack | webkit | global_error | passed | examples/next-matrix/lib/client-sites.ts:41 failInRootLayout |
| turbopack | webkit | navigation | passed | examples/next-matrix/lib/client-sites.ts:37 failAfterNavigation |
| turbopack | webkit | navigation_server | passed | examples/next-matrix/lib/server-sites.ts:6 loadRecord |
| turbopack | webkit | ssr_browser | passed | examples/next-matrix/lib/client-sites.ts:20 ssrOnlyRow |
| turbopack | webkit | stream_browser | passed | examples/next-matrix/lib/server-sites.ts:21 loadLateSection |
| turbopack | webkit | hydration | passed | no in-app frame |
| turbopack | webkit | chunk | passed | no in-app frame, examples/next-matrix/app/(app)/chunk/page.tsx:20, index 0:undefined |
| turbopack | webkit | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | webkit | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | webkit | close_quit | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| turbopack | webkit | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| turbopack | webkit | revisit | passed | 1 repetition(s), each stored once: 1 sent by the next visit from storage, 0 by the closed tab's own request once back online |
| turbopack | webkit | storage_blocked | passed | examples/next-matrix/lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| turbopack | webkit | offline | passed | examples/next-matrix/lib/client-sites.ts:54 failWhileOffline |
| turbopack | webkit | csp | passed | diagnostics: csp_blocked |
| turbopack | webkit | static_page | passed | diagnostics: no_dsn |
| turbopack | webkit | behaviour | passed | click→frame 20 / 20 ms, navigation median 19 / 13 ms (off / on), bfcache false/false |
| turbopack | - | no_duplicates | passed | 26 issue(s), all explained |
| turbopack | - | build | passed | browser g8-1794657475-turbopack, server g8-1794657475-turbopack-node |
| webpack | chromium | skew | passed | after turbopack replaced it: app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12 |
| standalone | - | rsc | passed | lib/server-sites.ts:6 loadRecord |
| standalone | - | ssr | passed | lib/client-sites.ts:20 ssrOnlyRow |
| standalone | - | route | passed | lib/server-sites.ts:10 quoteFee |
| standalone | - | stream | passed | lib/server-sites.ts:21 loadLateSection |
| standalone | - | edge_page | passed | lib/server-sites.ts:30 readEdgeLocale |
| standalone | - | edge_route | passed | lib/server-sites.ts:25 readEdgeRegion |
| standalone | - | edge_capabilities | reported | reported through sdk.health |
| standalone | - | action | passed | lib/server-sites.ts:16 saveDraft |
| standalone | chromium | uncaught | passed | lib/client-sites.ts:25 failOnClick |
| standalone | chromium | rejection | passed | lib/client-sites.ts:29 rejectInBackground |
| standalone | chromium | boundary | passed | lib/client-sites.ts:33 failInBoundary |
| standalone | chromium | global_error | passed | lib/client-sites.ts:41 failInRootLayout |
| standalone | chromium | navigation | passed | lib/client-sites.ts:37 failAfterNavigation |
| standalone | chromium | navigation_server | passed | lib/server-sites.ts:6 loadRecord |
| standalone | chromium | ssr_browser | passed | lib/client-sites.ts:20 ssrOnlyRow |
| standalone | chromium | stream_browser | passed | lib/server-sites.ts:21 loadLateSection |
| standalone | chromium | hydration | passed | no in-app frame |
| standalone | chromium | chunk | passed | app/(app)/chunk/page.tsx:12 |
| standalone | chromium | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| standalone | chromium | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| standalone | chromium | close_quit | passed | 1 repetition(s), each stored once; 0 reached the server more than once (beacon) |
| standalone | chromium | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| standalone | chromium | revisit | passed | 1 repetition(s), each stored once: 0 sent by the next visit from storage, 1 by the closed tab's own request once back online |
| standalone | chromium | storage_blocked | passed | lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| standalone | chromium | offline | passed | lib/client-sites.ts:54 failWhileOffline |
| standalone | chromium | csp | passed | diagnostics: csp_blocked |
| standalone | chromium | static_page | passed | diagnostics: no_dsn; doctor app:no_dsn fail |
| standalone | chromium | behaviour | passed | click→frame 20.4 / 20.6 ms, navigation median 21.6 / 21.5 ms (off / on), bfcache false/false |
| standalone | - | no_duplicates | passed | 18 issue(s), all explained |
| standalone | - | build | passed | browser g8-1794657475-standalone, server g8-1794657475-standalone-node |
| turbopack | chromium | skew | passed | after standalone replaced it: index 0:undefined, index 0:undefined, no in-app frame, examples/next-matrix/app/(app)/chunk/page.tsx:20 |
| standalone-turbopack | - | rsc | passed | examples/next-matrix/lib/server-sites.ts:6 loadRecord |
| standalone-turbopack | - | ssr | passed | examples/next-matrix/lib/client-sites.ts:20 ssrOnlyRow |
| standalone-turbopack | - | route | passed | examples/next-matrix/lib/server-sites.ts:10 quoteFee |
| standalone-turbopack | - | stream | passed | examples/next-matrix/lib/server-sites.ts:21 loadLateSection |
| standalone-turbopack | - | edge_page | passed | examples/next-matrix/lib/server-sites.ts:30 readEdgeLocale |
| standalone-turbopack | - | edge_route | passed | examples/next-matrix/lib/server-sites.ts:25 readEdgeRegion |
| standalone-turbopack | - | edge_capabilities | reported | reported through sdk.health |
| standalone-turbopack | - | action | passed | examples/next-matrix/lib/server-sites.ts:16 saveDraft |
| standalone-turbopack | chromium | uncaught | passed | examples/next-matrix/lib/client-sites.ts:25 failOnClick |
| standalone-turbopack | chromium | rejection | passed | examples/next-matrix/lib/client-sites.ts:29 rejectInBackground |
| standalone-turbopack | chromium | boundary | passed | examples/next-matrix/lib/client-sites.ts:33 failInBoundary |
| standalone-turbopack | chromium | global_error | passed | examples/next-matrix/lib/client-sites.ts:41 failInRootLayout |
| standalone-turbopack | chromium | navigation | passed | examples/next-matrix/lib/client-sites.ts:37 failAfterNavigation |
| standalone-turbopack | chromium | navigation_server | passed | examples/next-matrix/lib/server-sites.ts:6 loadRecord |
| standalone-turbopack | chromium | ssr_browser | passed | examples/next-matrix/lib/client-sites.ts:20 ssrOnlyRow |
| standalone-turbopack | chromium | stream_browser | passed | examples/next-matrix/lib/server-sites.ts:21 loadLateSection |
| standalone-turbopack | chromium | hydration | passed | no in-app frame |
| standalone-turbopack | chromium | chunk | passed | index 0:undefined |
| standalone-turbopack | chromium | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| standalone-turbopack | chromium | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| standalone-turbopack | chromium | close_quit | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| standalone-turbopack | chromium | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| standalone-turbopack | chromium | revisit | passed | 1 repetition(s), each stored once: 0 sent by the next visit from storage, 1 by the closed tab's own request once back online |
| standalone-turbopack | chromium | storage_blocked | passed | examples/next-matrix/lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| standalone-turbopack | chromium | offline | passed | examples/next-matrix/lib/client-sites.ts:54 failWhileOffline |
| standalone-turbopack | chromium | csp | passed | diagnostics: csp_blocked |
| standalone-turbopack | chromium | static_page | passed | diagnostics: no_dsn; doctor app:no_dsn fail |
| standalone-turbopack | chromium | behaviour | passed | click→frame 20.4 / 20.4 ms, navigation median 25.1 / 22.6 ms (off / on), bfcache false/false |
| standalone-turbopack | - | no_duplicates | passed | 18 issue(s), all explained |
| standalone-turbopack | - | build | passed | browser g8-1794657475-standalone-turbopack, server g8-1794657475-standalone-turbopack-node |
| standalone | chromium | skew | passed | after standalone-turbopack replaced it: app/(app)/chunk/page.tsx:12, app/(app)/chunk/page.tsx:12 |
| external | chromium | skew | not_run | last build of the run: no later build replaces it |
| external | - | rsc | passed | lib/server-sites.ts:6 loadRecord |
| external | - | ssr | passed | lib/client-sites.ts:20 ssrOnlyRow |
| external | - | route | passed | lib/server-sites.ts:10 quoteFee |
| external | - | stream | passed | lib/server-sites.ts:21 loadLateSection |
| external | - | edge_page | passed | lib/server-sites.ts:30 readEdgeLocale |
| external | - | edge_route | passed | lib/server-sites.ts:25 readEdgeRegion |
| external | - | edge_capabilities | reported | reported through sdk.health |
| external | - | action | passed | lib/server-sites.ts:16 saveDraft |
| external | chromium | uncaught | passed | lib/client-sites.ts:25 failOnClick |
| external | chromium | rejection | passed | lib/client-sites.ts:29 rejectInBackground |
| external | chromium | boundary | passed | lib/client-sites.ts:33 failInBoundary |
| external | chromium | global_error | passed | lib/client-sites.ts:41 failInRootLayout |
| external | chromium | navigation | passed | lib/client-sites.ts:37 failAfterNavigation |
| external | chromium | navigation_server | passed | lib/server-sites.ts:6 loadRecord |
| external | chromium | ssr_browser | passed | lib/client-sites.ts:20 ssrOnlyRow |
| external | chromium | stream_browser | passed | lib/server-sites.ts:21 loadLateSection |
| external | chromium | hydration | passed | no in-app frame |
| external | chromium | chunk | passed | app/(app)/chunk/page.tsx:12 |
| external | chromium | unload | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| external | chromium | close | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| external | chromium | close_quit | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon, fetch) |
| external | chromium | beacon | passed | 1 repetition(s), each stored once; 1 reached the server more than once (beacon) |
| external | chromium | revisit | passed | 1 repetition(s), each stored once: 1 sent by the next visit from storage, 0 by the closed tab's own request once back online |
| external | chromium | storage_blocked | passed | lib/client-sites.ts:50 failWithStorageBlocked; diagnostics: queue_not_durable |
| external | chromium | offline | passed | lib/client-sites.ts:54 failWhileOffline |
| external | chromium | csp | passed | diagnostics: csp_blocked |
| external | chromium | static_page | passed | diagnostics: no_dsn; doctor app:no_dsn fail |
| external | chromium | behaviour | passed | click→frame 20.4 / 20.4 ms, navigation median 30.2 / 28.7 ms (off / on), bfcache false/false |
| external | - | no_duplicates | passed | 18 issue(s), all explained |
| external | - | build | passed | browser g8-1794657475-external, server g8-1794657475-external-node |
| standalone-turbopack | chromium | skew | passed | after external replaced it: index 0:undefined, index 0:undefined |
