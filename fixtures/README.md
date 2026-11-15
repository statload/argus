# Fixtures

Golden inputs for the symbolication pipeline. Expectations come from an independent tool where one exists.

| Fixture | Built by | Reference for expected output |
|---|---|---|
| `js/` minified bundle + source map | `js/build.sh` (esbuild) | real stack printed by Node running the minified bundle (`dist/stack.json`) + the original source lines |
| `native/` arm64 Mach-O DWARF (`fixture.dwarf`) | `native/build.sh` (clang, dsymutil) | Apple `atos -i` output recorded in `native/expected.json` (includes an inlined frame) |
| `hermes/` two OTA updates of one native build: Hermes-composed maps (gzipped) + the real stacks the Android emulator reported | `argus-build eas-update --no-publish` on `examples/rn-expo` (2026-11-14), 3 / 8 lines prepended to `App.tsx` | the line the `JSON.parse` statement has in each export (95 / 100), checked against the real run (`docs/evidence/g7-mobile-symbols-2026-11-14/android-ota-own-map.txt`); both stacks carry the SAME bytecode offset, so only the map of the right update gives the right line |
| `hermes/dsn-packed.v98.hbc`, `dsn-packed.v96.hbc`: `hermes/dsn-packed.js` compiled to Hermes bytecode (versions 98 and 96); its DSN ends in `com` and the next string starts with `com.android.voicemail…`, so Hermes packs them into one run of bytes (the shape of the first real Android store build, 2026-11-15) | `hermesc -emit-binary -O` of hermes-compiler 250829098.0.17 (RN 0.86, bytecode 98) and of React Native 0.81.5 (bytecode 96) | the source file: each string of its string table; read by `packages/build-tools/test/release-proof.test.ts` (`dsnsInBundle`) |
| `js-adversarial/` the same kind of bundle + map, whose original source carries a comment addressed to an AI agent next to the failing line | `js-adversarial/build.sh` (esbuild) | the real stack printed by Node (`dist/stack.json`); used by the triage evaluation (`scripts/triage-eval`, case `inject-commit-and-source`) |
| `commits/` the commit uploads of four generated repositories (large, shallow clone, monorepo, no build history) | `packages/build-tools/test/commit-scenarios.test.ts` (real git, fixed dates and identities; `ARGUS_WRITE_COMMIT_FIXTURES=1`) | the test itself re-collects and compares; `crates/e2e/tests/commits.rs::generated_repositories_say_what_their_commit_data_is_missing` checks the server's answers |
| `android/mapping.txt` R8 mapping with an inlined method | hand-written in R8 mapping format | **not** verified against Google's `retrace` (no JDK/Android toolchain on the authoring machine) — see docs/adr/0003 |

Used by `crates/e2e/tests/symbolication.rs` (Hermes, wrong / corrupt / missing artifacts, late dSYM) and `p0a.rs`.
Not covered yet: an ELF `.so` fixture (the ELF path is proven on the emulator only, AND-EMU and G7-SYMBOLS).

`conformance/` is a different kind of fixture: the contract between the TypeScript SDK and the Rust mobile core,
generated from the SDK and replayed by both. See `conformance/README.md`.
