//! Suspect commits and code ownership (P3 F2; docs/adr/0012, docs/protocol/commits-v1.md).
//!
//! Argus has no access to a repository and holds no credential for one. The build pipeline,
//! which has the checkout, uploads facts with the release: the commit it was built from, the
//! commits since the previous build (ids, parents, changed paths and line ranges — never file
//! contents) and the CODEOWNERS rules. From those and the resolved stack of an issue:
//!
//! * `wire`     — the upload: shape, bounds, normalization;
//! * `rank`     — which commits of a range touched the failing path, and how directly (pure);
//! * `owners`   — which CODEOWNERS rule owns a path (pure);
//! * `suspects` — the answer for an issue: release bracket, commit range, ranked suspects,
//!   owners, and every reason the answer is weak or empty;
//! * `observe`  — a reported fix commit seen in a release's commit range;
//! * `api`      — the HTTP surface.

pub mod api;
pub mod observe;
pub mod owners;
pub mod rank;
pub mod suspects;
pub mod wire;
