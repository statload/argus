//! Upload-time artifact validation. Artifacts are untrusted input: they are parsed here under
//! the size cap enforced by the upload path, never trusted by declared metadata alone.

use argus_domain::artifact::ArtifactKind;
use serde_json::{Value, json};
use std::path::Path;

#[derive(Debug, Clone, Default, serde::Serialize, serde::Deserialize)]
pub struct Checked {
    /// Debug ids found *inside* the file: (debug_id, arch).
    pub debug_ids: Vec<(String, Option<String>)>,
    pub meta: Value,
}

/// Largest source map / mapping parsed in memory. Bigger files are rejected instead of risking
/// the ingest host's memory.
const MAX_INMEMORY_PARSE: u64 = 256 * 1024 * 1024;

fn read_bounded(path: &Path) -> Result<Vec<u8>, String> {
    let len = std::fs::metadata(path).map_err(|e| e.to_string())?.len();
    if len > MAX_INMEMORY_PARSE {
        return Err(format!("file is {len} bytes; maximum parseable size for this kind is {MAX_INMEMORY_PARSE}"));
    }
    std::fs::read(path).map_err(|e| e.to_string())
}

fn sourcemap_debug_id(bytes: &[u8]) -> Option<String> {
    // Only the top-level keys are needed; avoid materializing `mappings`/`sourcesContent` twice.
    #[derive(serde::Deserialize)]
    struct Head {
        #[serde(default)]
        debug_id: Option<String>,
        #[serde(default, rename = "debugId")]
        debug_id_camel: Option<String>,
    }
    // Some servers prefix maps with the `)]}'` XSSI guard line.
    let body = if bytes.starts_with(b")]}") { bytes.iter().position(|b| *b == b'\n').map_or(bytes, |i| &bytes[i..]) } else { bytes };
    let head: Head = serde_json::from_slice(body).ok()?;
    head.debug_id.or(head.debug_id_camel).map(|d| argus_domain::normalize_debug_id(&d)).filter(|d| !d.is_empty())
}

/// Validates a stored artifact. `declared_debug_id` is the manifest's JS Debug ID, if any.
pub fn check(kind: ArtifactKind, path: &Path, declared_debug_id: Option<&str>) -> Result<Checked, String> {
    match kind {
        ArtifactKind::Sourcemap | ArtifactKind::HermesSourcemap => {
            let bytes = read_bounded(path)?;
            let map = sourcemap::decode_slice(&bytes).map_err(|e| format!("source map does not parse: {e}"))?;
            let (map_type, sources, tokens) = match &map {
                sourcemap::DecodedMap::Regular(m) => ("regular", m.get_source_count(), m.get_token_count()),
                sourcemap::DecodedMap::Hermes(m) => ("hermes", m.get_source_count(), m.get_token_count()),
                sourcemap::DecodedMap::Index(m) => ("index", m.get_section_count(), 0),
            };
            if map_type != "index" && tokens == 0 {
                return Err("source map has no mappings".into());
            }
            let embedded = sourcemap_debug_id(&bytes);
            if let (Some(declared), Some(found)) = (declared_debug_id, &embedded)
                && declared != found
            {
                return Err(format!("debug_id_mismatch: manifest declares {declared}, map contains {found}"));
            }
            Ok(Checked { debug_ids: Vec::new(), meta: json!({ "map_type": map_type, "sources": sources, "tokens": tokens, "embedded_debug_id": embedded }) })
        }
        ArtifactKind::JsBundle => Ok(Checked::default()),
        ArtifactKind::Dsym | ArtifactKind::Elf => {
            let objects = crate::native::inspect(path)?;
            if objects.is_empty() {
                return Err("no object with a debug id found".into());
            }
            if !objects.iter().any(|(_, _, usable)| *usable) {
                return Err("object has neither debug info nor a symbol table".into());
            }
            Ok(Checked {
                meta: json!({ "objects": objects.iter().map(|(id, arch, usable)| json!({"debug_id": id, "arch": arch, "usable": usable})).collect::<Vec<_>>() }),
                debug_ids: objects.into_iter().filter(|(_, _, usable)| *usable).map(|(id, arch, _)| (id, Some(arch))).collect(),
            })
        }
        ArtifactKind::Proguard => {
            let bytes = read_bounded(path)?;
            let mapping = proguard::ProguardMapping::new(&bytes);
            if !mapping.is_valid() {
                return Err("unsupported_mapping: not a valid R8/ProGuard mapping file".into());
            }
            if !mapping.has_line_info() {
                return Err("unsupported_mapping: mapping has no line information".into());
            }
            let summary = mapping.summary();
            Ok(Checked {
                debug_ids: Vec::new(),
                meta: json!({
                    "compiler": summary.compiler(),
                    "compiler_version": summary.compiler_version(),
                    "classes": summary.class_count(),
                    "methods": summary.method_count(),
                    "pg_map_id": crate::java::pg_map_id(&bytes),
                }),
            })
        }
    }
}
