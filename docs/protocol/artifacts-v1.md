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
  same id returns `409 manifest_conflict`.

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

Response `201` (or `200` when identical manifest already exists):

```jsonc
{ "artifact_set_id": "…", "status": "pending",
  "files": [ { "sha256": "…", "name": "…", "state": "missing" } ] }  // missing | uploaded | invalid
```

## 3. Blob — `PUT /v1/artifact-sets/{artifact_set_id}/files/{sha256}`

Raw bytes, `Content-Type: application/octet-stream`, optional `Content-Encoding: gzip`.
Limit 512 MiB decompressed per file. The server:

1. streams to a temp file, verifies size + SHA-256 (mismatch → `422 hash_mismatch`);
2. validates by kind (bounded CPU/memory/time):
   * `sourcemap` / `hermes_sourcemap`: parses; rejects index maps with remote sections; never fetches `sources` URLs;
   * `dsym` / `elf`: parses object(s), extracts debug ids, must cover every declared `debug_ids` (else `422 debug_id_mismatch`);
   * `proguard`: parses; must contain line info, unsupported mapping → `422 unsupported_mapping`;
3. stores content-addressed (`sha256`) in the private blob store.

Blobs already present for the project are deduplicated; the PUT is idempotent.

## 4. Finalize — `POST /v1/artifact-sets/{artifact_set_id}/finalize`

All files `uploaded` and valid → set becomes `ready` and events waiting on it (`missing_artifact`) are queued for
reprocessing. Otherwise `409 not_ready` with per-file states.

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
