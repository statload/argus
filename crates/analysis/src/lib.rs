//! Analysis that the server's read API and the worker's jobs share (docs/adr/0019 §9):
//!
//! * [`causal`] — the causal graph engine (docs/adr/0011): edge rules, the graph, its bounded
//!   loading, and the worker's per-error link job;
//! * [`dependencies`] — the dependency context (docs/adr/0016): reading dependency calls and the
//!   worker's examination and statistics fold.
//!
//! The HTTP endpoints that read them stay in `argus-server` (`causal::api`, `dependencies::api`),
//! which re-exports these modules under their old paths.

pub mod causal;
pub mod dependencies;

/// Days the timeline (and so every event a graph or a dependency examination can read) is kept.
pub const TIMELINE_RETENTION_DAYS: i64 = 14;
