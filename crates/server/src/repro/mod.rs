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
//! * [`settings`] — the project's reproduction map: base URL and a code line per step key, which
//!   turns the test skeleton into a runnable test (docs/adr/0036); selector order and the origins a
//!   "run again" may name (docs/adr/0040).
//! * [`interaction`] — user interactions (wire-v1 §9.2) as steps, checked field by field.
//! * [`generate`] — the tests a project runs and keeps, and their manifest (docs/adr/0040).
//! * [`maestro`] — a mobile session's Maestro flow: driven steps only, never judged (docs/adr/0042).
//! * [`runs`] — what a runner reported, grouped like an occurrence: `reproduced` only on the
//!   issue's own fingerprint.

pub mod api;
pub mod build;
pub mod distill;
pub mod generate;
pub mod interaction;
pub mod maestro;
pub mod markdown;
pub mod runs;
pub mod sanitize;
pub mod settings;

pub const REPRO_SCHEMA: &str = "argus.repro";
pub const REPRO_SCHEMA_VERSION: u32 = 1;
