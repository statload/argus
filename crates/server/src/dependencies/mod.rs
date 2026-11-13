//! Dependency context (P3 F11, docs/adr/0016): the failing or slow PostgreSQL statement, Redis
//! command or outgoing HTTP request in the same investigation as the error it surfaced in.
//!
//! A dependency call is an ordinary event (a `client` span with `db.system`, or an
//! `http.client` network event of a server runtime); ingest does not treat it specially. What
//! this module adds:
//!
//! * [`model`] — reading such an event: every field validated and bounded, the statement shape
//!   re-checked for literals, SQLSTATEs named. Pure.
//! * [`examine`] — the worker's step inside `link_causal`: the calls on the causal path of an
//!   error occurrence (by the causal engine's own edges — no rule of its own), the ones merely
//!   in its trace, the queue attempt it was reported in; and the fold of the SDKs' per-minute
//!   call statistics into the baseline rollup.
//! * [`api`] — `GET …/issues/{issue}/dependencies`, the per-event section of the event detail,
//!   the summary in the bundle and the handoff. MCP and the triage agent read the same.

pub mod api;
// Moved to `argus-analysis` (the worker runs them too); re-exported under their old paths.
pub use argus_analysis::dependencies::{examine, model};
