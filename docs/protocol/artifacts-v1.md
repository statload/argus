# Argus artifact protocol v1

Artifacts (source maps, dSYMs, R8 mappings, ELF symbols) are uploaded per **artifact set**: one immutable manifest
per build or OTA update. Events reference the set through `artifact_set_id`; native images additionally resolve by
debug id (Mach-O UUID / ELF build id) inside the project.

Auth: `Authorization: Bearer <upload key>` (kind `upload`; never the public ingest key).

## 1. Identity rules

* `artifact_set_id` is generated at build start (`argus artifacts new-id` or the build plugin), embedded in the app
  at build time and written to the manifest. ≤ 128 chars, `[A-Za-z0-9._:-]`.
* `release` / `dist` are human context, not identity. Several OTA updates share one release.
* The resolver matches **exactly**: `artifact_set_id` + file name (JS) or debug id + arch (native) or
  `artifact_set_id` (R8). It never guesses a "close" release.
* JS frames are matched by generated file name (`bundle_name`). Exception: a set that contains exactly **one** source
  map describes one bundle (a React Native build, an OTA update); every JS frame of an event carrying that
  `artifact_set_id` resolves through it, whatever path the device loaded the bundle from.
* A set is immutable once created. Re-posting an identical manifest is idempotent; a different manifest for the
  same id returns `409 manifest_conflict`. An id therefore belongs to exactly one build.
* A set belongs to one platform. For mobile events the resolver refuses a set of the other mobile platform
  (`invalid_artifact`, detail `wrong_platform: …`): an iOS stack is never mapped through an Android build's map.

## 2. Manifest — `POST /v1/artifact-sets`

```jsonc
{
  "schema_version": 1,
  "artifact_set_id": "ios-1.2.0-34-ota-7f3a…",
  "platform": "ios",                 // ios | android | web | node
  "release": "app@1.2.0+34",
  "dist": "34",
  "native_release": "1.2.0",
  "native_build": "34",
  "runtime_version": "1.2.0",
  "update_id": "uuid-or-null",       // OTA update id
  "is_embedded": true,
  "git_sha": "784ad52a…",
  "parent_artifact_set_id": "…",     // OTA → the native build's set (native symbols are looked up there too)
  "files": [
    { "kind": "sourcemap",           // sourcemap | hermes_sourcemap | js_bundle | dsym | proguard | elf
      "name": "main.jsbundle.map",   // path/name as produced by the build
      "bundle_name": "main.jsbundle",// sourcemap kinds: the generated file name frames will reference
      "sha256": "hex", "size": 1234,
      "debug_id": "uuid-optional",   // JS Debug ID if present
      "debug_ids": [ { "debug_id": "E5B0A378-…", "arch": "arm64" } ] // dsym / elf: declared ids (verified by server)
    }
  ]
}
```

A `dsym` / `elf` / `proguard` file whose sha256 this project already stored and verified as the same kind starts as
`uploaded` (with the debug ids found in it then), unless the manifest declares a debug id that verification did not
find; the client skips its PUT. JavaScript files are always uploaded.

Response `201` (or `200` when identical manifest already exists):

```jsonc
{ "artifact_set_id": "…", "status": "pending",
  "files": [ { "sha256": "…", "name": "…", "state": "missing" } ] }  // missing | uploaded | invalid | evicted
```

A file whose exact bytes the project already stored and verified as the same kind (same declared JS debug id, every
declared native debug id found in it then) is `uploaded` at once: the client sends nothing for it. Within one
project only: another project's stored bytes are never reused (`security_isolation.rs` §0).

## 3. Blob — `PUT /v1/artifact-sets/{artifact_set_id}/files/{sha256}`

Raw bytes, `Content-Type: application/octet-stream`, optional `Content-Encoding: gzip`.
Limit 512 MiB decompressed per file. The server:

1. streams to a temp file, verifies size + SHA-256 (mismatch → `422 hash_mismatch`);
2. validates by kind (bounded CPU/memory/time):
   * `sourcemap` / `hermes_sourcemap`: parses; rejects index maps with remote sections; never fetches `sources` URLs;
   * `dsym` / `elf`: parses object(s), extracts debug ids, must cover every declared `debug_ids` (else `422 debug_id_mismatch`);
   * `proguard`: parses; must contain line info, unsupported mapping → `422 unsupported_mapping`;
3. stores content-addressed (`sha256`) in the private blob store.

Blobs already present for the project are deduplicated (one copy per sha256 and project); the PUT is idempotent.

**Storage quota** (ADR 0034 §3). A project's distinct stored files take at most its quota (`artifact_storage.quota_bytes`
in the project's ingest settings, default 20 GiB). A PUT whose new bytes would pass it first evicts whole builds
(artifact sets), in this order: builds not in use, oldest first — their release received no event in the last
`protect_active_days` (default 30), or they name no release, **and** no error of any release named them in that window;
then builds in use, oldest first. A build a newer release still runs (the same image deployed for a later commit, a
rollback, a promotion under another name; ADR 0038 §10) is in use although the release it was uploaded for is gone.
Never the set being uploaded, never a file another stored build still uses. The answer says what went
(`release_active`: the build was in use):

```jsonc
{ "sha256": "…", "size": 1048576, "state": "uploaded",
  "storage": { "quota_bytes": 21474836480, "used_bytes": 2098822, "added_bytes": 1048576 },
  "evicted": [ { "artifact_set_id": "…", "platform": "web", "release": "web@1.0.0", "created_at": "…",
                 "freed_bytes": 1048576, "release_active": false } ] }
```

A file that does not fit even with every other build evicted is refused with `507 artifact_quota_exceeded` and
nothing is evicted for it. An evicted build's files are `evicted`; its events resolve as `missing_artifact` with the
reason `evicted_by_quota` (§7) and are reprocessed when the same set is uploaded again (the manifest is accepted again,
the evicted files are sent again, finalize makes it `ready`).

## 4. Finalize — `POST /v1/artifact-sets/{artifact_set_id}/finalize`

All files `uploaded` and valid → set becomes `ready` and events waiting on it (`missing_artifact`) are queued for
reprocessing (`reprocess_queued`): at most one queued job per waiting event, so finalizing again queues nothing new.
Otherwise `409 not_ready` with per-file states.

## 5. Status — `GET /v1/artifact-sets/{artifact_set_id}`

```jsonc
{ "artifact_set_id": "…", "status": "ready",  // pending | ready | invalid
  "platform": "ios", "release": "…", "created_at": "…", "ready_at": "…",
  "files": [ { "name": "…", "kind": "…", "sha256": "…", "size": 1, "state": "uploaded", "debug_ids": [] } ] }
```

## 6. Symbolication status (per event)

| status | meaning |
|---|---|
| `pending` | not processed yet |
| `not_applicable` | nothing to symbolicate |
| `symbolicated` | every in-app frame resolved with an exact artifact |
| `partial` | some frames resolved; per-frame status says which |
| `missing_artifact` | required artifact not uploaded/ready; event is reprocessed when it arrives |
| `invalid_artifact` | artifact found but unusable/mismatching (never yields source lines) |
| `unsupported` | report/mapping format not supported |
| `premapped` | runtime already applied source maps; not mapped twice |
| `failed` | processing error (see `detail`) |

Per-frame status: `symbolicated | missing_artifact | invalid_artifact | unmapped | not_applicable`.
Raw frames are immutable; derived frames carry `derived_version`, which increases on reprocess.

## 7. Diagnosis report (read key) — `GET /api/v1/projects/{project}/events/{event_id}/symbolication`

Also `…/issues/{issue}/symbolication` (the issue's newest event), MCP `get_symbolication_report`, `argus-build verify
--event | --issue`. The identities are recomputed with the worker's own planning code:

```jsonc
{ "event_id": "…", "platform": "ios", "artifact_set_id": "ios-1.0.0-1-…", "symbolication_status": "missing_artifact",
  "summary": "1 of 2 lookup(s) unresolved: wrong_id",
  "lookups": [ {
      "kind": "native_symbols",
      "identity": { "type": "macho_uuid", "debug_id": "7b89…", "image": "/…/App.app/App", "arch": "arm64" },  // js_map | macho_uuid | debug_id | r8_mapping | artifact_set_id
      "at_processing": { "resolution": "missing" },        // what the worker found when it processed the event
      "now": { "reason": "wrong_id", "explanation": "…", "found": null,
               "candidates": [ { "artifact_set_id": "…", "name": "App.app.dSYM/Contents/Resources/DWARF/App", "debug_ids": ["0a1b…"] } ] },
      "fix": "Symbols for this binary were uploaded, but for another build …" } ],
  "reprocess": { "waiting_on": ["debug:7b89…"], "queued": false },
  "frames": { "symbolicated": 3, "missing_artifact": 2, "not_applicable": 9 } }
```

`now.reason`: `resolved | not_uploaded | wrong_id | wrong_platform | not_ready | file_not_in_set | no_mapping | corrupt |
too_large | timed_out | unsupported | blob_missing | evicted_by_quota | no_artifact_set_id`. A candidate is shown, never used.

A Node error (`platform: "node"`) without an artifact set id whose stacks are not `premapped` gets no
`no_artifact_set_id` lookup when its in-app frames are the process's own source files: TypeScript files run by a
loader (`tsx`, `ts-node`) wherever they live, or `.js` files outside build output (`dist`, `build`, `out`, `.next`,
`.output`, `.nuxt`, `.svelte-kit`, `.vercel`, `.netlify`, `.serverless`, `.webpack`, `.esbuild`, `.wrangler`), not
minified and not under a `webpack` scheme. No build exists, so nothing can be uploaded; the report says
`"artifacts_not_applicable": { "reason": "node_source_run", "explanation": "…" }` and the summary explains it. A
Next server bundle or a compiled `dist` keeps the lookup, with a fix naming `--enable-source-maps` (frames mapped in the
process, reported `premapped`) or `withArgus` + `artifactSetId`. A bundle written next to the sources cannot be told
apart from them and counts as source.
