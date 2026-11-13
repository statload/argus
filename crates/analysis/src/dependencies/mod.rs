//! Dependency context (P3 F11, docs/adr/0016). See `argus_server::dependencies` for the endpoints.
//!
//! * [`model`] — reading a dependency call event: validated, bounded, SQLSTATEs named. Pure.
//! * [`examine`] — the worker's step inside `link_causal`, and the fold of the SDKs' per-minute
//!   call statistics into the baseline rollup.

pub mod examine;
pub mod model;
