//! Causal graph engine (P3 F1, docs/adr/0011): evidence of cause and effect between the events
//! of one investigation, with the proof of every edge and the gaps in the chain spelled out.
//!
//! * [`rules`] — every edge rule, its kind and its fixed strength. The only place that decides
//!   whether two events are linked.
//! * [`graph`] — builds the graph from loaded events and reads it: root candidates,
//!   consequences, failures that merely happened nearby. Pure.
//! * [`load`] — the bounded neighbourhood of an event, through the shared read layer.
//! * [`api`] — the two endpoints, the summary embedded in the bundle and the handoff, and the
//!   read path the triage agent and MCP use.
//! * [`link`] — the worker's per-error job that stores error-to-error links, so "issue A is
//!   usually a consequence of issue B" is a lookup, not a scan.

pub mod api;
// Moved to `argus-analysis` (the worker runs them too); re-exported under their old paths.
pub use argus_analysis::causal::{graph, link, load, rules};
