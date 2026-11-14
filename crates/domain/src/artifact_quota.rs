//! Per-project artifact storage quota (G17, docs/adr/0034 §3): source maps, Hermes maps, R8
//! mappings and native symbols of one project take at most `quota_bytes` of the blob store.
//! When an upload would pass it, the oldest builds are evicted first; builds of releases that
//! received events in the last `protect_active_days` go only when nothing older is left.
//!
//! Stored per project in the ingest settings (`projects.settings -> 'ingest' -> 'artifact_storage'`).

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// 20 GiB: about 28 Android builds of the measured React Native example at 713 MB each (all four
/// ABIs, every file a new copy), about 54 with the emulator ABIs left out (377 MB), and many more
/// once unchanged native libraries are stored once (ADR 0034 §3).
pub const DEFAULT_QUOTA_BYTES: u64 = 20 * 1024 * 1024 * 1024;
/// A release that received events within this many days keeps its builds while anything older
/// can go: its events may still be (re)processed against them (error retention is 30 days).
pub const DEFAULT_PROTECT_ACTIVE_DAYS: u32 = 30;
pub const MIN_QUOTA_BYTES: u64 = 1024 * 1024;
pub const MAX_QUOTA_BYTES: u64 = 100 * 1024 * 1024 * 1024 * 1024;
/// `argus alarms` warns at this share of the quota, before an upload has to evict.
pub const WARN_AT_SHARE: f64 = 0.8;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ArtifactStorageSettings {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quota_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protect_active_days: Option<u32>,
}

/// The quota in force.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactQuota {
    pub quota_bytes: u64,
    pub protect_active_days: u32,
}

impl Default for ArtifactQuota {
    fn default() -> Self {
        ArtifactQuota { quota_bytes: DEFAULT_QUOTA_BYTES, protect_active_days: DEFAULT_PROTECT_ACTIVE_DAYS }
    }
}

impl ArtifactStorageSettings {
    pub fn validate(&self) -> Result<(), String> {
        if self.quota_bytes.is_some_and(|q| !(MIN_QUOTA_BYTES..=MAX_QUOTA_BYTES).contains(&q)) {
            return Err(format!("artifact_storage.quota_bytes must be {MIN_QUOTA_BYTES}..={MAX_QUOTA_BYTES} or absent (default 20 GiB)"));
        }
        if self.protect_active_days.is_some_and(|d| d > 365) {
            return Err("artifact_storage.protect_active_days must be 0..=365 or absent (default 30)".into());
        }
        Ok(())
    }

    pub fn quota(&self) -> ArtifactQuota {
        let d = ArtifactQuota::default();
        ArtifactQuota { quota_bytes: self.quota_bytes.unwrap_or(d.quota_bytes), protect_active_days: self.protect_active_days.unwrap_or(d.protect_active_days) }
    }
}

/// The quota of a stored ingest settings object; unreadable values keep the defaults.
pub fn quota_of_ingest_settings(ingest: Option<&Value>) -> ArtifactQuota {
    ingest
        .and_then(|v| v.get("artifact_storage"))
        .filter(|v| !v.is_null())
        .and_then(|v| serde_json::from_value::<ArtifactStorageSettings>(v.clone()).ok())
        .filter(|s| s.validate().is_ok())
        .map(|s| s.quota())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn defaults_and_bounds() {
        assert_eq!(quota_of_ingest_settings(None), ArtifactQuota { quota_bytes: 20 << 30, protect_active_days: 30 });
        let q = quota_of_ingest_settings(Some(&json!({ "artifact_storage": { "quota_bytes": 5_000_000 } })));
        assert_eq!((q.quota_bytes, q.protect_active_days), (5_000_000, 30));
        assert!(ArtifactStorageSettings { quota_bytes: Some(10), ..Default::default() }.validate().is_err());
        assert!(ArtifactStorageSettings { protect_active_days: Some(400), ..Default::default() }.validate().is_err());
        assert_eq!(quota_of_ingest_settings(Some(&json!({ "artifact_storage": { "quota_bytes": 1 } }))), ArtifactQuota::default());
    }
}
