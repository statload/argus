//! Value shapes of the Argus scrubber (wire-v1 §10 rules 3, 4, 7 and 8, ADR 0031) and its key
//! splitting, shared by the mobile SDK core (`crates/mobile-core`, linked into apps) and the server
//! (`crates/domain`): one Rust implementation, replayed against the TypeScript SDK through
//! `fixtures/conformance`. No platform dependency, no `unsafe`.
#![forbid(unsafe_code)]

pub mod keys;
pub mod shapes;
