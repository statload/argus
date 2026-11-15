# SDK releases

How the six SDK packages (`@getargus/core`, `browser`, `node`, `react-native`, `expo`, `build-tools`) get
their versions, what is checked before anything reaches npm, and how a publish is run, resumed and promoted.
The owner's one-page checklist is [PUBLISHING.md](PUBLISHING.md); the changes per version are in
[CHANGELOG.md](CHANGELOG.md).

## One version number, one set of sources

0.5.0 once meant two things: the version was set in `e77f28b`, then 25 commits changed SDK sources without a
version change, and the protocol texts called both states "0.5.0". The rules below make that impossible, and
`scripts/sdk-release/release.mjs check` (CI job `js`) enforces them. (0.5.0 was then cut on 2026-11-13 and never
published; 0.6.0 and 0.7.0 were cut on 2026-11-14 and published only as the release candidates `0.6.0-rc.2` and
`0.7.0-rc.1`; SDK sources changed after all three cuts, and 0.8.0, cut and published as final on 2026-11-15, is the
first final release after `@getargus/core` 0.4.0 / the others 0.3.0: see "A cut that was never published" below.
0.8.1 is an ordinary patch release on top of 0.8.0.)

1. **Lockstep.** All six packages carry one version, and so does every version constant in the code
   (`SDK_VERSION`, `CORE_SDK_VERSION`, the Edge and verify `sdk.version`, the Swift / Kotlin constants and
   `android/build.gradle`; the list is `VERSION_SITES` in `scripts/sdk-release/lib.mjs`). The packages depend on
   each other at exactly that version, so an app always gets one `@getargus/core`.
2. **A cut freezes a version.** `release.mjs cut <x.y.z>` records, for every package, a fingerprint of its
   sources (every tracked file that decides the tarball: code, manifests, build configuration, native code, and
   for `@getargus/expo` the Rust core's source hash; not tests or READMEs; version strings masked) in
   [releases.json](releases.json), writes the version everywhere and turns the pending change records into a
   CHANGELOG section. The cut is one commit.
3. **Every later SDK change carries a change record.** When a package's sources no longer match the fingerprint
   of its current version, CI fails unless a file in [changes/](changes/) names that package. The change is then
   visibly "unreleased" and goes out under the next cut, never under the frozen number.
4. **The publish workflow publishes only a cut.** A tag `sdk-v<x.y.z>[-rc.<n>]` is refused unless the
   checkout is at `<x.y.z>` and every fingerprint equals the recorded one (`release.mjs verify-tag`). npm refuses
   to replace a published version anyway; this rule stops the same number from naming another build *before* it
   is ever published.

### Change records

One Markdown file per user-facing change, in `docs/releases/changes/<slug>.md`, added in the same commit as the
change:

```
---
packages: [node]            # core, browser, node, react-native, expo, build-tools
type: fix                   # feature | fix | breaking
wire: false                 # true when it changes what an SDK sends or what a server must understand
commits: []                 # optional, filled in when known
---
What changed, for someone using the package. Exact option, export and command names.

Upgrade: only when a user must do or know something when upgrading (required for `breaking`).
```

`cut` turns them into the CHANGELOG section (upgrade notes first, then breaking changes, features, fixes, and a
count of wire changes) and deletes them. Release notes for a version: `release.mjs notes <x.y.z>`. A paragraph
above the generated lists (what the release is relative to what is on npm) comes from a file:
`ARGUS_CUT_PREAMBLE=<file> release.mjs cut <x.y.z>`.

### A cut that was never published

A cut is never replaced, published or not: `cut` refuses a version that is already in `releases.json`, and there
is no flag to override it. When SDK sources change after a cut that has not reached npm as a final version (the
change records pile up as usual), that version is **skipped**: cut the next version and publish that one. This
holds whether nothing of the skipped version is on npm or only a release candidate `x.y.z-rc.n` under `next`: the
final `x.y.z` can only be that tested candidate, built from the cut's old sources (the tooling would still publish
it from the cut commit), and putting a build that `main` has moved past on `latest` is what skipping avoids. The new version's CHANGELOG section must say what it contains relative to the last final version on npm —
the sections of the skipped cuts are part of it — and each skipped section says that it was never published as a
final version (and which candidate, if any, carried it). The skipped number stays in `releases.json` and its final
tag is never pushed.

Why not let `cut` replace an unpublished cut: whether a version is "unpublished" is a question to npm at one
moment (a release candidate `x.y.z-rc.n` may already be on `next`, and npm never lets a number be reused even after
an unpublish), and the fingerprints of a cut are the only record of what a number meant. A skipped number costs
nothing; a number that names two sets of sources is what these rules exist to prevent.

This happened three times. 0.5.0 was cut on 2026-11-13, then 15 change records landed before anything was
published. 0.6.0 was cut on 2026-11-14 and published as the candidate `0.6.0-rc.2` (under `next`; `sdk-v0.6.0-rc.1`
stopped before publishing anything), then 24 change records landed before it was promoted. 0.7.0 was cut on
2026-11-14 (`be53a92`) and published as the candidate `0.7.0-rc.1` (under `next`), then 7 change records landed
before it was promoted. 0.8.0 was cut on 2026-11-15 (`6049b8e`), published as `0.8.0-rc.1` and then as final
0.8.0 the same day: the first final release after `@getargus/core` 0.4.0 / the others 0.3.0. `0.6.0-rc.2` and
`0.7.0-rc.1` stay on npm as candidates that are never promoted (`sdk-v0.6.0` and `sdk-v0.7.0` are never tagged). The
release notes of 0.8.0 are `release.mjs notes 0.8.0`, then `notes 0.7.0`, `notes 0.6.0` and `notes 0.5.0`. The
change records that landed after the 0.8.0 cut went into 0.8.1 (cut 2026-11-15, `c6eb522`), the normal case: the
previous cut was published as final, so nothing was skipped.

How the skipped versions are named elsewhere (protocol texts, ADRs, code comments): what the 0.5.0 and 0.6.0 cuts
contained was first published in `0.6.0-rc.2` and is final in 0.8.0 ("since 0.6.0-rc.2 (final: 0.8.0)"); what
landed after the 0.6.0 cut was first published in `0.7.0-rc.1` ("since 0.7.0-rc.1 (final: 0.8.0)"); what landed
after the 0.7.0 cut is "since 0.8.0"; what landed after the 0.8.0 cut is "since 0.8.1"; the older behaviour is
that of "published SDKs before 0.6.0-rc.2" (`@getargus/core` 0.4.0, the others 0.3.0). "Before 0.6.0" or "before 0.7.0" is not used: by version order it would
include the candidate. Texts written before the 0.8.0 cut that say "since 0.7.0" mean the 0.7.0 cut, which reached
npm only as `0.7.0-rc.1`.

## Release candidates and promotion

A release is cut once and published twice, from the same commit:

| Step | Tag | What the workflow does | npm afterwards |
|---|---|---|---|
| candidate | `sdk-v0.8.1-rc.1` | stamps `0.8.1-rc.1` into the build, packs, rehearses on a local registry, publishes under `next`, installs `@getargus/*@0.8.1-rc.1` from npm into clean projects | `next` = 0.8.1-rc.1; `latest` unchanged |
| final | `sdk-v0.8.1` | packs 0.8.1, proves each tarball is the tested candidate byte for byte (version strings aside), publishes under `next`, installs `@getargus/*@0.8.1` from npm into clean projects, then moves `latest` | `latest` = `next` = 0.8.1 |

Moving `latest` needs the trusted publisher to allow `npm dist-tag`; the six entries did not for 0.8.0, so that
run stopped at the promotion and `latest` was moved by hand (PUBLISHING.md step 3). A candidate never goes to
`latest` (refused by `publish.mjs`). If a candidate fails its clean-project tests,
fix, cut the next version and start again with its `-rc.1`; the failed candidate stays on `next` until then.

## Safe to repeat

`scripts/sdk-release/publish.mjs` keeps no state of its own: the registry is the state.

* Packages are published in dependency order (`core` first; `expo` before `react-native`).
* Before each publish the registry is asked. The same version with the same content is verified and skipped,
  so a re-run resumes where the last one stopped. The same version with *other* content stops the run: it can
  never be replaced.
* After each publish the package is read back until the registry serves the exact tarball under the tag (a
  stale CDN answer is waited out), and the tarball is downloaded and hashed.
* The first failure stops the run with a report (job summary): published by this run, already there, failed
  and why, not attempted, and how to resume ("Re-run failed jobs" on the same run).
* `promote` checks that every package has the version before any tag moves, skips packages already on
  `latest`, and stops with the same kind of report.

All of it is exercised by `scripts/sdk-release/test-publish-flow.mjs` against a local registry with injected
failures (CI job `packages`).

## What is checked before anything is published

CI job `packages` (every push, `ci.yml`), and the rehearsal step of the publish workflow:

* `pack.mjs`: build and `pnpm pack` exactly as the publish job does, with the Rust core built by the
  `mobile-core` job.
* `check-tarballs.mjs`: no `workspace:` range, our own dependencies at exactly the version, one version for all,
  version constants in the built code equal to it, MIT licence file and README, no source maps, tests, build
  configuration, secrets or paths of the build machine, every `main` / `types` / `exports` / `bin` target in the
  tarball, `types` first in every condition, ESM / CJS declaration flavours right; `@getargus/expo` has every iOS
  slice (device arm64; simulator arm64 + x86_64, read from the Mach-O headers) and Android ABI (arm64-v8a,
  armeabi-v7a, x86_64, read from the ELF headers, 16 KiB aligned) and they match `native-core/manifest.json`;
  sizes against [budgets](../../scripts/sdk-release/budgets.json).
* `registry.mjs` + `publish.mjs`: the tarballs go to a local registry under `next`.
* `clean-projects.mjs`: installed from that registry with npm (no workspace links) into throwaway projects:
  every export by ESM import and CJS require with equal names; the `argus-build` bin; one copy of
  `@getargus/core`; the Node SDK sends the same batches as the monorepo build (ESM and CJS); `tsc` strict
  with `skipLibCheck` off under `moduleResolution` bundler and node16 (ESM and CJS), and without React types;
  an esbuild browser bundle within its size budget and tree-shaken; `examples/rn-expo` bundled by Metro for
  both platforms with the optional modules resolved (the 0.3.0 defect), type-checked, and prebuilt with the
  Rust core off (no switch, the podspec vendors nothing) and on (switch written, the podspec vendors the
  XCFramework).

Sizes per release are in [sizes.md](sizes.md).

## Wire fixtures

`scripts/sdk-release/capture-wire-fixtures.mjs` records what an SDK version really sends into
`fixtures/wire-compat/`; `crates/e2e/tests/wire_compat.rs` posts every recorded batch to the server of the same
commit. The rows and their evidence are `fixtures/wire-compat/compat.json`, rendered into
`docs/VERIFICATION.md` "Protocol compatibility". After a cut, record the new version:

```
node scripts/sdk-release/pack.mjs --out /tmp/packs
node scripts/sdk-release/capture-wire-fixtures.mjs --sdk node --spec x.y.z --tarballs /tmp/packs
node scripts/sdk-release/capture-wire-fixtures.mjs --sdk react-native --spec x.y.z --tarballs /tmp/packs
```
