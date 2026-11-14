//! Argus domain: wire protocol, validation, scrubbing, derived model and grouping rules.
//! No I/O lives here; everything is deterministic and unit-testable.

pub mod artifact;
pub mod artifact_quota;
pub mod canary;
pub mod derived;
pub mod drops;
pub mod fingerprint;
pub mod flags;
pub mod flood;
pub mod flow;
pub mod health;
pub mod limits;
pub mod monitor;
pub mod outcome;
pub mod noise;
pub mod priority;
pub mod regression;
pub mod scrub;
pub mod signal;
pub mod validate;
pub mod wire;

/// Normalizes a debug identifier (Mach-O UUID, ELF build id, JS Debug ID) for storage and
/// lookup: lowercase hex without dashes.
pub fn normalize_debug_id(id: &str) -> String {
    id.chars().filter(|c| c.is_ascii_hexdigit()).map(|c| c.to_ascii_lowercase()).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn debug_id() {
        assert_eq!(super::normalize_debug_id("E5B0A378-2F3D-3B6C-9D8E-0123456789AB"), "e5b0a3782f3d3b6c9d8e0123456789ab");
    }
}
