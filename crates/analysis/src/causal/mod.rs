//! Causal graph engine (P3 F1, docs/adr/0011). See `argus_server::causal` for the endpoints.
//!
//! * [`rules`] — every edge rule, its kind and its fixed strength. The only place that decides
//!   whether two events are linked.
//! * [`graph`] — builds the graph from loaded events and reads it. Pure.
//! * [`load`] — the bounded neighbourhood of an event, through the shared read layer.
//! * [`link`] — the worker's per-error job that stores error-to-error links.

pub mod graph;
pub mod link;
pub mod load;
pub mod rules;
