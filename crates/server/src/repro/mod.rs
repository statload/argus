//! Reproduction recipe (P3 F9, docs/adr/0014, docs/protocol/repro-v1.md).
//!
//! From one failing session: the environment, the preconditions, the ordered steps that led to
//! the failure, the failure itself, what data a reproduction needs — and how sure anyone can
//! be that following it reproduces anything. It is a recipe distilled from recorded events,
//! not a replay: inputs are never captured, and the document never says the steps suffice.
//! "No usable recipe" with the reason is a complete answer.
//!
//! * [`sanitize`] — the one gate for captured text; no attribute value passes it.
//! * [`distill`] — events to steps: merging, de-noising, what was dropped and why. Pure.
//! * [`build`] — the versioned document (`argus.repro` v1). Pure.
//! * [`markdown`] — the Markdown rendering and the test skeleton / manual checklist.
//! * [`api`] — the endpoints; the handoff links to the same document.

pub mod api;
pub mod build;
pub mod distill;
pub mod markdown;
pub mod sanitize;

pub const REPRO_SCHEMA: &str = "argus.repro";
pub const REPRO_SCHEMA_VERSION: u32 = 1;
