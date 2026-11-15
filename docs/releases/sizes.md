# SDK sizes per release

Measured by `scripts/sdk-release/check-tarballs.mjs` and `clean-projects.mjs` (bundle) on the packed tarballs;
the budgets that fail CI are in `scripts/sdk-release/budgets.json` (packages, browser bundle) and ADR 0009 (the
Rust core binaries, `native-core.js report --budget`). Add a row set for every release; a budget is raised only
with a reason in the commit.

## 0.8.1 (cut 2026-11-15, measured 2026-11-15 on macOS, Node 24.22)

`--no-native-core` pack of `0.8.1` (`pack.mjs`, the tarballs the 0.8.1 wire fixtures were recorded from) and of
`0.8.1-rc.1` (the candidate's version string): `@getargus/expo` without the Rust core. Budgets from
`scripts/sdk-release/budgets.json`, unchanged by the cut: every package is within them at both version strings.
`test-packages.mjs --no-native-core` (a pack of `0.8.1-rc.0`) passed all 40 checks.

| Package | Files | Tarball, bytes (budget) | Unpacked, bytes (budget) | Headroom, bytes (tarball / unpacked) | `0.8.1-rc.1`, bytes (tarball / unpacked) |
|---|---:|---:|---:|---:|---:|
| `@getargus/core` | 7 | 163 616 (164 864) | 553 632 (555 008) | 1 248 / 1 376 | 163 641 / 553 657 |
| `@getargus/browser` | 23 | 54 837 (55 296) | 179 646 (184 320) | 459 / 4 674 | 54 850 / 179 676 |
| `@getargus/node` | 69 | 114 240 (114 688) | 393 966 (394 240) | 448 / 274 | 114 290 / 394 006 |
| `@getargus/react-native` | 13 | 115 961 (117 760) | 398 652 (404 480) | 1 799 / 5 828 | 115 987 / 398 700 |
| `@getargus/expo` | 45 | 104 793 (108 544), no Rust core | 331 401 (348 160), no Rust core | 3 751 / 16 759 | 104 830 / 331 431 |
| `@getargus/build-tools` | 28 | 568 869 (573 440) | 2 044 167 (2 048 000) | 4 571 / 3 833 | 568 903 / 2 044 217 |

Against 0.8.0: `@getargus/build-tools` +13 520 unpacked (the Hermes string-table reader), `@getargus/react-native`
+8 126 (fatal flush, capabilities, field kind), `@getargus/core` +726 (`fatal_error_not_kept`); browser, node and
expo sources are unchanged. **Tight now:** `@getargus/node` 234 bytes under its unpacked budget at the candidate's
version string, `@getargus/browser` 446 under its tarball budget, `@getargus/core` 1 351 under its unpacked budget,
`@getargus/build-tools` 3 783 under its unpacked budget: the next addition to any of them needs a budget decision.

Browser bundle (`init` + `captureException`, esbuild 0.27.7, minified, ES2020) of `0.8.1-rc.0`: 97.4 KiB minified,
33.6 KiB gzip under the macOS system zlib 1.2.12 (budget 34.5 KiB = 35 328 bytes); browser sources unchanged since
0.8.0. Importing only `SDK_VERSION`: 63 bytes.

## 0.8.0 (cut 2026-11-15, published as final 2026-11-15; measured 2026-11-15 on macOS, Node 24.22)

`--no-native-core` pack of `0.8.0` (`pack.mjs`, the tarballs the 0.8.0 wire fixtures were recorded from):
`@getargus/expo` without the Rust core. Budgets from `scripts/sdk-release/budgets.json`, unchanged by the cut (they
were raised after the 0.7.0 cut, sections below). `test-packages.mjs --no-native-core` (a pack of `0.8.0-rc.0`)
passed all 40 checks.

| Package | Files | Tarball, bytes (budget) | Unpacked, bytes (budget) | Headroom, bytes (tarball / unpacked) | `0.8.0-rc.0`, bytes (tarball / unpacked) |
|---|---:|---:|---:|---:|---:|
| `@getargus/core` | 7 | 163 380 (164 864) | 552 906 (555 008) | 1 484 / 2 102 | 163 405 / 552 931 |
| `@getargus/browser` | 23 | 54 858 (55 296) | 179 646 (184 320) | 438 / 4 674 | 54 837 / 179 676 |
| `@getargus/node` | 69 | 114 021 (114 688) | 393 966 (394 240) | 667 / 274 | 114 296 / 394 006 |
| `@getargus/react-native` | 13 | 113 398 (117 760) | 390 526 (404 480) | 4 362 / 13 954 | 113 414 / 390 561 |
| `@getargus/expo` | 45 | 104 797 (108 544), no Rust core | 331 401 (348 160), no Rust core | 3 747 / 16 759 | 104 833 / 331 431 |
| `@getargus/build-tools` | 28 | 563 845 (573 440) | 2 030 647 (2 048 000) | 9 595 / 17 353 | 563 908 / 2 030 697 |

A longer version string moves these by a few dozen bytes either way (gzip), up to 275 bytes for the node tarball
(`0.8.0-rc.0`). **`@getargus/node` is 274 bytes under its unpacked budget and 392 under its tarball budget at the
candidate's version string**, and the browser tarball 438 bytes: the next addition to either needs a budget decision.

Browser bundle (`init` + `captureException`, esbuild 0.27.7, minified, ES2020) of `0.8.0-rc.0`: 99 774 bytes
minified, **34 440 bytes gzip** under the macOS system zlib 1.2.12 (budget 35 328: 888 under; about 799 under at the
89 bytes more that the Chromium zlib of CI produced at 0.7.0). Importing only `SDK_VERSION`: 63 bytes.

## 0.7.0 (cut 2026-11-14, published only as the candidate `0.7.0-rc.1`; measured 2026-11-14 on macOS, Node 24.22)

`--no-native-core` pack of `0.7.0` (`pack.mjs`, the tarballs the 0.7.0 wire fixtures were recorded from): `@getargus/expo`
without the Rust core, whose slices are built only by the `mobile-core` job and have their own budget. Budgets from
`scripts/sdk-release/budgets.json`, unchanged by the cut. `test-packages.mjs --no-native-core` (a pack of
`0.7.0-rc.0`) passed all 40 checks with the same figures within 0.2 KiB (the longer version string).

| Package | Files | Tarball (budget) | Unpacked (budget) | Headroom, bytes (tarball / unpacked) | 0.6.0 cut, KiB (tarball / unpacked) |
|---|---:|---:|---:|---:|---:|
| `@getargus/core` | 7 | 158.7 KiB (159) | 537.9 KiB (540) | 324 / 2 200 | 137.1 / 469.7 |
| `@getargus/browser` | 23 | 49.5 KiB (52) | 163.7 KiB (175) | 2 597 / 11 615 | 45.3 / 151.8 |
| `@getargus/node` | 67 | 103.7 KiB (105) | 360.3 KiB (370) | 1 331 / 9 976 | 89.8 / 318.3 |
| `@getargus/react-native` | 13 | 100.4 KiB (105) | 350.2 KiB (370) | 4 718 / 20 293 | 93.3 / 326.7 |
| `@getargus/expo` | 45 | 102.3 KiB (106), no Rust core | 323.6 KiB (340), no Rust core | 3 749 / 16 759 | 102.1 / 322.8 |
| `@getargus/build-tools` | 28 | 495.4 KiB (500) | 1785.9 KiB (1800) | 4 749 / 14 482 | 465.9 / 1684.2 |

The tarball sizes do not depend on the machine: `pnpm pack` (pnpm 12.18.0, pinned by `packageManager`) wrote a
byte-identical `@getargus/core` tarball under Homebrew's Node 24.22.2 (system zlib 1.2.12) and an official Node
22.21.1 build (Chromium zlib 1.3.1), so CI measures what this table says. `@getargus/core` is 324 bytes under its
tarball budget: the next addition to core needs a budget decision.

Browser bundle (esbuild 0.27.7, minified, ES2020, `init` + `captureException`), budget 33 KiB = 33 792 bytes gzip:

| Bundle of | Minified | gzip, zlib 1.2.12 (macOS system zlib, Homebrew Node) | gzip, Chromium zlib 1.3.1 (official Node builds) |
|---|---:|---:|---:|
| `0.7.0` | 96 723 | 33 045 (747 under) | 33 134 (658 under) |
| `0.7.0-rc.1` (the version string twice in the bundle) | 96 733 | 33 053 (739 under) | 33 142 (650 under) |

This gzip size **does** depend on the machine: `clean-projects.mjs` compresses with Node's own `zlib.gzipSync`
(level 9), and the same bytes come out 89 bytes (0.27 %) larger under the Chromium zlib that the official Node
builds bundle — what `actions/setup-node` installs in CI — than under the macOS system zlib that Homebrew's Node
links (`process.versions.zlib`). esbuild is pinned (0.27.7) and gives the same minified bytes everywhere. That is
the earlier CI-only failure (32.1 KiB in CI against a 32 KiB budget, 14 bytes under it locally). Measured with an
official Node 22 build on macOS arm64; CI is Node 24 on Linux x64, whose Chromium zlib was not run here. With
650 bytes left under the larger measurement — seven times the difference between the two zlibs — the bundle
cannot flip on it. Importing only `SDK_VERSION`: 63 bytes.

### Budget change after the 0.7.0 cut, 2026-11-15: `@getargus/node` (outcome expectations, ADR 0039)

`defineOutcome` / `expectOutcome` / `fulfilOutcome` (`packages/sdk-node/src/outcome.ts`, change record
`node-outcome-expectations`) and their README recipe took the `--no-native-core` pack of `@getargus/node` (pnpm
12.18.0, macOS, Node 24.22) to **111 041 bytes tarball / 383 760 unpacked**, over the 107 520 / 378 880 budget that
the cut had left 1 331 / 9 976 bytes under: the module is in both builds (ESM and CJS chunk) and its declarations in
both `.d.ts` flavours, about 4.9 KiB of tarball with the README section. New budget 110 KiB tarball (112 640) and
385 KiB unpacked (394 240), about 1.5 % / 2.7 % over the measurement. Why the budget moves instead of the feature:
the helpers are server-side (they belong in `@getargus/node`, not in `@getargus/core`, whose 219 bytes of tarball
headroom they do not touch) and the declarations carry the doc comments an editor shows at the call site. The
same change costs `@getargus/core` 105 bytes of tarball (the scrubber's identifier entry for an outcome's key:
162 597 of 162 816) and the browser bundle 25 bytes gzip (`init` + `captureException`, esbuild 0.27.7, macOS zlib
1.2.12: 96 790 minified, 33 070 gzip; was 33 045), both within their budgets.

### Budget change after the 0.7.0 cut, 2026-11-15: `@getargus/core` and `@getargus/browser` (ADR 0040, user interactions)

The browser SDK's interaction collector (`src/collectors/interactions.ts`: `ui.click` / `ui.submit` / `ui.input` / `ui.key`
with a value-free target, `:nth-of-type` in the selector, change record `browser-interaction-capture`), its README section,
and core's recorder class `interaction` with `ArgusClient.interaction` and the interactions sent with a failed request
(breadcrumb and mark now share one private `keep`). Measured with `pnpm pack` (pnpm 12.18.0, macOS, Node 24.22, system zlib
1.2.12) of this change rebased on `main` 149798e, and the `init` + `captureException` bundle (esbuild 0.27.7,
minified, ES2020, gzip level 9):

| | before (core and bundle: 149798e, the row above; browser tarball: bf27ec0) | after | budget before → after |
|---|---:|---:|---:|
| `@getargus/core` tarball | 162 597 | 163 381 (+784) | 162 816 → 164 864 (161 KiB) |
| `@getargus/core` unpacked | — | 552 906 | 552 960 → 555 008 (542 KiB) |
| `@getargus/browser` tarball | 50 651 | 54 849 (+4 198) | 53 248 → 55 296 (54 KiB) |
| `@getargus/browser` unpacked | — | 179 646 | 179 200 → 184 320 (180 KiB) |
| browser bundle, minified | 96 790 | 99 745 (+2 955) | — |
| browser bundle, gzip (system zlib) | 33 070 | 34 503 (+1 433) | 33 792 → 35 328 (34.5 KiB) |

The browser tarball grows more than the bundle because the collector ships twice (the ESM and the CJS chunk, comments
kept), plus its declarations and the README section on what is recorded. Under the Chromium zlib CI uses the bundle
measured 89 bytes larger before (above), so about 34 592 bytes: 736 under the new budget. A first version (documentation in
the source, five test id attributes) measured 1 400 gzip more than the one shipped; the documentation lives in wire-v1 §9.2
and ADR 0040. The reason the budgets move instead of the feature: the click that triggered a failure was the one thing no
recipe could say (docs/evidence/g14-repro-followability-2026-11-14), and a collector apps must opt into would leave most
failures without it (decision of 2026-11-15: on by default). Headroom after: core 1 483 tarball / 2 102 unpacked, browser
447 / 4 674.

### Budget change after the 0.7.0 cut, 2026-11-15: `@getargus/node` (tRPC unknown procedure, incoming routes)

The fixes for what the first real deployment found (change record `node-trpc-unknown-procedure`: one issue for every
path no procedure has, the other tRPC answers that quote the client, `:token` / `OTHER` in incoming request routes,
the shared `route.ts` chunk) took the `--no-native-core` pack of `@getargus/node` (pnpm 12.18.0, macOS, Node 24.22)
to **113 058 bytes tarball** (was 111 041) and 390 413 unpacked (budget 394 240, unchanged), 418 bytes over the
112 640 tarball budget. It is code, not comments (esbuild drops those from the build): about 1 KiB per module
format, ESM and CJS. New tarball budget 112 KiB (114 688), 1.4 % over the measurement. Why the budget moves
instead of the fix: each part closes a way for text a client chose to reach an issue title, a fingerprint or a
route (a scanner opening issues without a key, a token in a URL), and the code is server-side; `@getargus/core`,
`@getargus/browser` and the browser bundle are untouched by it (measured on `main` 149798e, before the interaction
collector above).

### Budget change after the 0.7.0 cut, 2026-11-15: `@getargus/react-native` (ADR 0042, user interactions)

`<ArgusTouchBoundary>` (`packages/sdk-react-native/src/interactions.ts`: taps, committed text fields and the return
key read from the touch's fiber, `ArgusIgnore`, `describeTouch`; change record `react-native-interaction-capture`) and
its README section. `npm pack --dry-run` of `main` 06a60a2's package against this change, then the `pnpm pack` of
`pack.mjs --no-native-core` (pnpm 12.18.0, macOS, Node 24.22):

| | before (`main` 06a60a2, npm) | after (npm) | after (`pack.mjs`) | budget before → after |
|---|---:|---:|---:|---:|
| tarball | 101 645 | 112 122 (+10 477) | 113 402 | 107 520 → 117 760 (115 KiB) |
| unpacked | 358 600 | 390 539 (+31 939) | 390 526 | 378 880 → 404 480 (395 KiB) |

The module ships four times over (the ESM and the CJS chunk, and both declaration flavours with their doc comments),
which is why 12 KiB of source is 32 KiB unpacked. `@getargus/core` is unchanged (the recorder class and
`ArgusClient.interaction` came with ADR 0040). Why the budget moves instead of the feature: a mobile recipe could not
name a single tap before this, and the owner asked for it before the app ships; an opt-in package entry would cost
the same bytes for every app that uses it. Headroom after: 4 358 tarball / 13 954 unpacked (`pack.mjs`).

## 0.6.0 (cut 2026-11-14, published only as the candidate `0.6.0-rc.2`; measured 2026-11-14 on macOS, Node 24.22)

`--no-native-core` pack of `0.6.0-rc.0` (`test-packages.mjs --no-native-core`): `@getargus/expo` without the Rust
core, whose slices are built only by the `mobile-core` job and have their own budget. Budgets from
`scripts/sdk-release/budgets.json`.

| Package | Files | Tarball (budget) | Unpacked (budget) | Published predecessor, unpacked |
|---|---:|---:|---:|---:|
| `@getargus/core` | 7 | 137.1 KiB (138) | 469.7 KiB (470) | 0.4.0: 647.1 KiB |
| `@getargus/browser` | 23 | 45.3 KiB (52) | 151.8 KiB (175) | 0.3.0: 276.6 KiB |
| `@getargus/node` | 65 | 89.8 KiB (92) | 318.3 KiB (330) | 0.3.0: 351.9 KiB |
| `@getargus/react-native` | 13 | 93.3 KiB (105) | 326.7 KiB (370) | 0.3.0: 412.5 KiB |
| `@getargus/expo` | 45 | 102.1 KiB (106), no Rust core | 322.8 KiB (340), no Rust core | 0.3.0: 275.5 KiB (no Rust core) |
| `@getargus/build-tools` | 28 | 465.9 KiB (480) | 1684.2 KiB (1760) | 0.3.0: 1111.6 KiB |

`@getargus/core` is within 1 KiB of both budgets (tarball 140 372 of 141 312 bytes, unpacked 481 016 of 481 280):
the next addition to core needs a budget decision.

Browser bundle (esbuild 0.27.7, minified, ES2020, `init` + `captureException`): 81.2 KiB, **27.1 KiB gzip**
(budget 30 KiB). Importing only `SDK_VERSION`: 63 bytes.

### Budget change after the 0.6.0 cut, 2026-11-14: the browser bundle (G14, reproduction context)

The browser SDK's reproduction context (`src/device.ts`: language tag, IANA time zone, browser family and major version
from the user agent, effective connection type, on `device`; ADR 0036, change record `browser-reproduction-context`)
took the `init` + `captureException` bundle (esbuild 0.27.7, minified, ES2020) from 32 716 to 33 083 bytes gzip, over
the 32 KiB budget main had left 52 bytes under. Smaller than a first version (33 262) that also read
`navigator.userAgentData`: the user-agent string still carries the major version after user-agent reduction. New
budget 33 KiB (33 792 bytes), about 2 % over the measurement. The reason the budget moves instead of the feature:
locale, time zone and browser are what a reproduction recipe asked for and every browser exposes without a prompt.

### Budget change after the 0.7.0 cut, 2026-11-14: `@getargus/build-tools` (ADR 0038, the release proof)

`argus-build verify --release <r>` (`src/setup/release-proof.ts`, change record `build-tools-release-proof`): the
canary registration and wait, the arrival / grouping / release / source-line judgement, the check page kept open in
headless Chrome, the mobile build check (compiled-in DSN, a source-map frame decoder, the resolve-check) and the
monitoring read, each with its plain-language cause and fix. `index` re-exports the CLI, so the code is in all four
dist files (about 37 KiB each). `test-packages.mjs --no-native-core` (a pack of `0.7.0-rc.0`): tarball 537.5 KiB over
the 500 KiB budget, unpacked 1934.5 KiB over 1800 KiB. New budgets 560 / 2000 KiB (573 440 / 2 048 000 bytes), about
4 % over the measurement. The SDKs an app ships are unchanged: build-tools runs at build time and in CI only.

### Budget change after the 0.6.0 cut, 2026-11-14: `@getargus/build-tools` unpacked (G8, doctor's headless Chrome on Linux)

`argus-build doctor --browser` now waits for Chrome's exit or its page, reads Chrome's stderr for the reason and retries
once with `--no-sandbox` when the sandbox cannot start (the first CI run of the G8 matrix). The doctor code is bundled
into each of the package's four entry builds: `npm pack` on `main` beee533 without and with it, 491 417 → 493 783 bytes
tarball, 1 796 255 → 1 803 843 unpacked (+7.4 KiB). The `--no-native-core` pack of `0.6.0-rc.0` measures 1761.6 KiB
unpacked, over the 1760 KiB budget. New unpacked budget 1800 KiB (1 843 200 bytes); the tarball budget (490 KiB) is
unchanged.

### Budget change after the 0.6.0 cut, 2026-11-14: `@getargus/core` and `@getargus/node` tarball (G16, SDK memory)

`SpoolIndex` (a full spool prunes in what it evicts instead of copying and sorting every record on every write), the
scrubber's key-verdict cache and the allocation-free id formatting (change record `core-node-less-allocation-per-event`),
and in `@getargus/node` the file spool that keeps its segment open plus the README's "Memory" section. The
`--no-native-core` pack of `0.6.0-rc.0` with this change measures core 143 927 bytes tarball / 493 650 unpacked (cut:
140 372 / 481 016; budgets 141 312 / 481 280) and node 94 745 bytes tarball (budget 94 208; unpacked 332 357 within
337 920). New budgets: core 146 / 502 KiB (149 504 / 514 048 bytes), node tarball 96 KiB (98 304 bytes), each about 4 %
over the measurement; the node unpacked budget is unchanged. Browser bundle in the same run: 27.9 KiB gzip (budget 30).

### Budget change after the 0.6.0 cut, 2026-11-14: `@getargus/core` and `@getargus/node` (SNK integration findings)

The fixes of the first real integration (SNK) and the real-phone run add code to both packages, and main after G16
had already brought core to its budget (`npm pack --dry-run` of main `b0b38b1` plus these changes: core 149 585 bytes
tarball / 516 317 unpacked against 149 504 / 514 048). Added: in core, the message rewrite along the whole cause chain
(a wrapper that copies a rewritten message), the request link's parent span and the value-free tRPC client error
(`trpc-client.ts`, a privacy fix shared by browser and React Native); in node, the validation error summary
(`validation-errors.ts`), the Drizzle / class-22 text shapes, the tRPC `attributes(error)` / `expectedPerMinute`
options, the opaque-token route rule and `route` option, the BullMQ producer-side trace patch, the G16 cost fixes and
their README sections (node 102 704 / 362 342 against 98 304 / 337 920). New budgets, about 4 % over the measurement:
core 152 / 525 KiB (155 648 / 537 600 bytes), node 105 / 370 KiB (107 520 / 378 880 bytes).
`test-packages.mjs --no-native-core` on the final tree: core 147.6 / 504.2 KiB, node 102.1 / 353.9 KiB,
browser 45.3 / 152.1, react-native 96.9 / 338.2, expo 102.2 / 323.3 (all within budget), and `@getargus/build-tools`
481.4 KiB tarball over its 480 KiB (unpacked 1738.8 of 1760): the discover / doctor fixes of the same findings
(Node middleware and the build's Edge manifest, tRPC onError composition, a worker image's final stage, data clients
instrumented at creation) on top of main's own additions; build-tools is bundled into four dist files, so each
addition counts four times. Its tarball budget is raised to 490 KiB (501 760 bytes); unpacked unchanged.

### Budget change after the 0.6.0 cut, 2026-11-14: `@getargus/build-tools` (G17, artifact storage quota)

Leaving the emulator-only ABIs out of Android uploads (with the line that names what was left out and the option to
include them) and printing the builds the server's artifact storage quota evicted (ADR 0034 §3, change record
`build-tools-emulator-abis-and-storage-quota`) took the tarball to 491.3 KiB (budget 490) and the unpacked size to
1772.2 KiB (budget 1760); build-tools is bundled into four dist files, so each addition counts four times. New budgets
500 / 1800 KiB (512 000 / 1 843 200 bytes), about 2 % over the measurement.

### Budget change after the 0.6.0 cut, 2026-11-14: `@getargus/core` and the browser bundle (G17, scrubbing scope)

The scrubber's four new rules (credential shapes, a secret after its name, IBAN with the registry lengths of 89
countries, IPv4 / IPv6; `packages/sdk-core/src/shapes.ts`, ADR 0031, change record `core-expo-scrub-credentials-iban-ip`)
and the README's "Scrubbing" section. `shapes.ts` alone is 5.8 KiB minified / 2.7 KiB gzip; core ships it twice
(ESM + CJS) unminified with its comments. Measured on the same machine before the rebase, `main` at `b0b38b1`
against this change: core tarball 147 624 → 156 570 bytes, unpacked 509 945 → 531 149; browser bundle (esbuild
0.27.7, `init` + `captureException`) 28.1 → 30.7 KiB gzip, 84.1 → 90.0 KiB minified. On the final tree (rebased onto `8be7712`: G8's capture-time send and the SNK fixes, core budget there 152 / 525
KiB): core **156.3 / 530.2 KiB**, browser bundle **31.3 KiB gzip** (92.1 KiB minified), `--no-native-core` pack of
`0.6.0-rc.0`, all 40 clean-project checks passed. New budgets: core 159 / 540 KiB (162 816 / 552 960 bytes), browser
bundle 32 KiB gzip (32 768 bytes) — under 2 % / 3 % headroom: the next addition to core or the browser bundle needs a
budget decision. `@getargus/node` (102.7 / 355.4 KiB of 105 / 370) needs no change; its README points to core's
"Scrubbing" in one line.

### Sizes after the 0.6.0 cut, 2026-11-14: a disabled SDK touches nothing (change record `sdk-inert-when-disabled-or-consent-withheld`)

No budget changed. `--no-native-core` pack of `0.6.0-rc.0`, `main` `beee533` (before) against this change rebased onto
`main` `e62dd36` (after; `e62dd36` itself raised the build-tools unpacked budget to 1800 KiB for doctor's Chrome launch):

| Package | Tarball before → after (budget) | Unpacked before → after (budget) |
|---|---:|---:|
| `@getargus/core` | 156.3 → 158.3 KiB (159) | 530.2 → 536.9 KiB (540) |
| `@getargus/browser` | 46.0 → 48.3 KiB (52) | 153.9 → 160.9 KiB (175) |
| `@getargus/node` | 102.7 → 103.8 KiB (105) | 355.4 → 360.3 KiB (370) |
| `@getargus/react-native` | 97.1 → 100.4 KiB (105) | 338.6 → 350.2 KiB (370) |
| `@getargus/build-tools` | 485.8 → 490.0 KiB (490) | 1754.2 → 1767.9 KiB (1800) |

Browser bundle (`init` + `captureException`): 32 090 → **32 754 bytes gzip** (budget 32 768), 94 271 → 96 119 minified.
The fix grows, it does not shrink: what a disabled / consent-withheld client must not do is now code (the queue
opened lazily and deleted through `discard`, `whenActive` installing and removing the collectors, the deletion of an
empty database an older SDK left); written as small as it went (32 772 at first). All 40 clean-project checks passed.
**The browser bundle is 14 bytes and the build-tools tarball 44 bytes under budget**: the next addition to either
needs a budget decision.

## 0.5.0 (cut 2026-11-13, never published; measured 2026-11-14 on macOS, Node 24.22)

| Package | Files | Tarball | Unpacked | Published predecessor, unpacked (`npm view … dist.unpackedSize`) |
|---|---:|---:|---:|---:|
| `@getargus/core` | 7 | 116.2 KiB | 405.1 KiB | 0.4.0: 647.1 KiB |
| `@getargus/browser` | 23 | 44.8 KiB | 150.2 KiB | 0.3.0: 276.6 KiB |
| `@getargus/node` | 57 | 79.6 KiB | 282.4 KiB | 0.3.0: 351.9 KiB |
| `@getargus/react-native` | 13 | 90.8 KiB | 318.4 KiB | 0.3.0: 412.5 KiB |
| `@getargus/expo` | 54 | 2144.0 KiB | 4653.9 KiB, of which 4359.1 KiB the Rust core | 0.3.0: 275.5 KiB (no Rust core) |
| `@getargus/build-tools` | 28 | 381.5 KiB | 1384.5 KiB | 0.3.0: 1111.6 KiB |

The same sources packed with source maps (as 0.3.0 / 0.4.0 were) measured: core 982.6 KiB, browser 351.5 KiB,
node 713.7 KiB, react-native 711.1 KiB, build-tools 4043.7 KiB unpacked.

Rust core inside `@getargus/expo` (ABI 1, rustc 1.99.1): Android `arm64-v8a` 586.8 KiB, `armeabi-v7a` 455.1 KiB,
`x86_64` 639.2 KiB; iOS static archives `ios-arm64` 896.5 KiB, simulator (arm64 + x86_64) 1769.5 KiB. An app that
leaves `rustCore` off links none of it (prebuild writes no switch; the podspec vendors no framework; Gradle adds no
`jniLibs`); the effect on a final app binary was not measured with a native build.

Browser bundle (esbuild 0.27.7, minified, ES2020, `init` + `captureException`): 77.2 KiB, **25.7 KiB gzip**
(budget 30 KiB). Importing only `SDK_VERSION`: 63 bytes (tree shaking holds).

### Budget change 2026-11-14: `@getargus/build-tools` (G5)

`argus-build doctor` (static, network, in-page and server diagnosis) and the SDK diagnosis rules it imports from
`@getargus/core` are bundled into each of the package's four entry builds (`index` / `cli`, ESM and CJS): measured
464.1 KiB tarball, 1676.5 KiB unpacked (`--no-native-core` pack of `0.5.0-rc.0`), over the budgets of 440 / 1600 KiB.
New budgets 480 / 1760 KiB (about 4 % / 5 % over the measurement). The browser bundle is unchanged in kind: init +
capture measured from source 26.3 → 27.2 KiB gzip (budget 30 KiB); `getDiagnostics()` is not part of it.

### Budget change 2026-11-14: `@getargus/core` (G8, the capture-time error send)

The capture-time send of browser errors (`DeliveryEngine`: a token bucket, a one-event `sendBeacon` batch and the
bookkeeping that lets the pagehide send repeat it with the same id) is in the engine, so it is in every build of the
core. Its own delta, `npm pack` of the core on `main` b0b38b1 without and with it: 147 624 → 149 171 bytes tarball
(+1.5 KiB), 509 945 → 515 291 unpacked (+5.2 KiB). The `--no-native-core` pack of `0.6.0-rc.0` with it measures
147.2 KiB tarball / 503.2 KiB unpacked, over the 146 / 502 KiB budgets that `main` alone was just under. New budgets
150 / 512 KiB (153 600 / 524 288 bytes), about 2 % over the measurement.

### Budget change 2026-11-14: `@getargus/core` tarball (G10)

`addMessageRewriter` (Drizzle / PostgreSQL error messages, ADR 0024 §3) adds about 0.8 KiB to the packed core
(`npm pack`: 136 622 → 137 397 bytes tarball, 473 588 → 476 206 unpacked). The `--no-native-core` pack of
`0.5.0-rc.0` measured 135.5 KiB tarball / 465.1 KiB unpacked, over the 135 KiB tarball budget. New tarball budget
138 KiB; the unpacked budget (470 KiB) is unchanged. In the same run `@getargus/expo` measured 102.1 KiB tarball, over
its 100 KiB budget; G10 does not change that package.


### Budget change 2026-11-14: `@getargus/expo` tarball without the Rust core (G6)

G6 added consent (the decision saved per run, crash reports deleted unsent while it is withheld), the OS exit
records and the handling of unreadable reports to the native sources of `@getargus/expo`. The `--no-native-core`
pack of `0.5.0-rc.0` measures 102.1 KiB tarball, over the 100 KiB budget. CI packs with the Rust core, where the
tarball budget is not applied, so the overrun was not seen when G6 was merged. New tarball budget 106 KiB; the
unpacked budget (340 KiB) is unchanged.
