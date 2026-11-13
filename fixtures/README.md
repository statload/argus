# Fixtures

Golden inputs for the symbolication pipeline. Expectations come from an independent tool where one exists.

| Fixture | Built by | Reference for expected output |
|---|---|---|
| `js/` minified bundle + source map | `js/build.sh` (esbuild) | real stack printed by Node running the minified bundle (`dist/stack.json`) + the original source lines |
| `native/` arm64 Mach-O DWARF (`fixture.dwarf`) | `native/build.sh` (clang, dsymutil) | Apple `atos -i` output recorded in `native/expected.json` (includes an inlined frame) |
| `android/mapping.txt` R8 mapping with an inlined method | hand-written in R8 mapping format | **not** verified against Google's `retrace` (no JDK/Android toolchain on the authoring machine) — see docs/adr/0003 |

Not covered yet: a Hermes bytecode bundle + composed map (needs `hermesc` and a Hermes VM to produce a real stack).

`conformance/` is a different kind of fixture: the contract between the TypeScript SDK and the Rust mobile core,
generated from the SDK and replayed by both. See `conformance/README.md`.
