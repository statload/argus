//! Artifact manifest (see `docs/protocol/artifacts-v1.md`). Shared by server and CLI.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::limits;
use crate::validate::artifact_set_id_valid;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArtifactKind {
    Sourcemap,
    HermesSourcemap,
    JsBundle,
    Dsym,
    Proguard,
    Elf,
}

impl ArtifactKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Sourcemap => "sourcemap",
            Self::HermesSourcemap => "hermes_sourcemap",
            Self::JsBundle => "js_bundle",
            Self::Dsym => "dsym",
            Self::Proguard => "proguard",
            Self::Elf => "elf",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "sourcemap" => Self::Sourcemap,
            "hermes_sourcemap" => Self::HermesSourcemap,
            "js_bundle" => Self::JsBundle,
            "dsym" => Self::Dsym,
            "proguard" => Self::Proguard,
            "elf" => Self::Elf,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeclaredDebugId {
    pub debug_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManifestFile {
    pub kind: ArtifactKind,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bundle_name: Option<String>,
    pub sha256: String,
    pub size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub debug_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub debug_ids: Vec<DeclaredDebugId>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Manifest {
    pub schema_version: u32,
    pub artifact_set_id: String,
    pub platform: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dist: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_release: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub native_build: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub update_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_embedded: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub git_sha: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_artifact_set_id: Option<String>,
    pub files: Vec<ManifestFile>,
}

fn is_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    /// Validates and normalizes (file order, debug id casing) so the same logical manifest
    /// always hashes to the same value.
    pub fn normalize(mut self) -> Result<Self, String> {
        if self.schema_version != 1 {
            return Err(format!("unsupported schema_version {}", self.schema_version));
        }
        if !artifact_set_id_valid(&self.artifact_set_id) {
            return Err("artifact_set_id: 1..128 chars of [A-Za-z0-9._:-]".into());
        }
        if let Some(parent) = &self.parent_artifact_set_id
            && (!artifact_set_id_valid(parent) || *parent == self.artifact_set_id)
        {
            return Err("parent_artifact_set_id invalid".into());
        }
        if !matches!(self.platform.as_str(), "ios" | "android" | "web" | "node") {
            return Err("platform must be ios|android|web|node".into());
        }
        if self.files.is_empty() || self.files.len() > limits::MAX_ARTIFACT_FILES_PER_SET {
            return Err(format!("files: 1..{} entries", limits::MAX_ARTIFACT_FILES_PER_SET));
        }
        let mut names = std::collections::HashSet::new();
        for f in &mut self.files {
            if f.name.is_empty() || f.name.len() > 512 || f.name.contains('\0') || f.name.split('/').any(|s| s == "..") {
                return Err(format!("file name invalid: {:?}", f.name));
            }
            if !names.insert(f.name.clone()) {
                return Err(format!("duplicate file name {:?}", f.name));
            }
            f.sha256 = f.sha256.to_ascii_lowercase();
            if !is_sha256(&f.sha256) {
                return Err(format!("{}: sha256 must be 64 hex chars", f.name));
            }
            if f.size == 0 || f.size > limits::MAX_ARTIFACT_BYTES {
                return Err(format!("{}: size out of range", f.name));
            }
            if let Some(b) = &f.bundle_name
                && (b.is_empty() || b.len() > 512)
            {
                return Err(format!("{}: bundle_name invalid", f.name));
            }
            f.debug_id = f.debug_id.as_deref().map(crate::normalize_debug_id).filter(|s| !s.is_empty());
            for d in &mut f.debug_ids {
                d.debug_id = crate::normalize_debug_id(&d.debug_id);
                if d.debug_id.is_empty() {
                    return Err(format!("{}: empty debug id", f.name));
                }
            }
            f.debug_ids.sort_by(|a, b| a.debug_id.cmp(&b.debug_id));
            if matches!(f.kind, ArtifactKind::Sourcemap | ArtifactKind::HermesSourcemap) && f.bundle_name.is_none() && f.debug_id.is_none() {
                return Err(format!("{}: source maps need bundle_name or debug_id", f.name));
            }
        }
        self.files.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(self)
    }

    /// Content hash of the normalized manifest; identity for idempotent re-posts.
    pub fn digest(&self) -> String {
        let bytes = serde_json::to_vec(self).expect("manifest serializes");
        hex::encode(Sha256::digest(bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(files: Vec<ManifestFile>) -> Manifest {
        Manifest {
            schema_version: 1,
            artifact_set_id: "web-abc123".into(),
            platform: "web".into(),
            release: Some("web@1.0.0".into()),
            dist: None,
            native_release: None,
            native_build: None,
            runtime_version: None,
            update_id: None,
            is_embedded: None,
            git_sha: None,
            parent_artifact_set_id: None,
            files,
        }
    }

    fn file(name: &str) -> ManifestFile {
        ManifestFile {
            kind: ArtifactKind::Sourcemap,
            name: name.into(),
            bundle_name: Some(name.trim_end_matches(".map").into()),
            sha256: "A".repeat(64),
            size: 10,
            debug_id: None,
            debug_ids: vec![],
        }
    }

    #[test]
    fn digest_is_order_independent() {
        let a = manifest(vec![file("a.js.map"), file("b.js.map")]).normalize().unwrap();
        let b = manifest(vec![file("b.js.map"), file("a.js.map")]).normalize().unwrap();
        assert_eq!(a.digest(), b.digest());
        assert_eq!(a.files[0].sha256, "a".repeat(64));
    }

    #[test]
    fn rejects_traversal_and_duplicates() {
        assert!(manifest(vec![file("../x.map")]).normalize().is_err());
        assert!(manifest(vec![file("a.map"), file("a.map")]).normalize().is_err());
        let mut m = manifest(vec![file("a.map")]);
        m.artifact_set_id = "has space".into();
        assert!(m.normalize().is_err());
    }
}
