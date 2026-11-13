//! Trace completeness and coverage scoring (P3 F8, docs/adr/0014).
//!
//! How much of the truth was actually observed for an investigation, as eight independent
//! dimensions with a status each, and one explainable ordinal score.
//!
//! * [`model`] — the dimensions, the gap table with the cap of every gap, the score. Pure.
//! * [`linkage`] — backend linkage facts, asked of the causal graph engine.
//! * [`load`] — gathers the facts of one assessment through the shared read layer.
//! * [`api`] — the endpoints, and the entry point of the bundle, the handoff and the recipe.

pub mod api;
pub mod linkage;
pub mod load;
pub mod model;
