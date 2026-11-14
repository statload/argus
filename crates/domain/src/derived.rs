//! Derived (processed) view of an error/crash event. Raw payloads are immutable; this is what
//! symbolication produces and what reprocessing replaces under a higher `derived_version`.

use serde::{Deserialize, Serialize};

use crate::wire::Frame;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SymbolicationStatus {
    Pending,
    NotApplicable,
    Symbolicated,
    Partial,
    MissingArtifact,
    InvalidArtifact,
    Unsupported,
    Premapped,
    Failed,
}

impl SymbolicationStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::NotApplicable => "not_applicable",
            Self::Symbolicated => "symbolicated",
            Self::Partial => "partial",
            Self::MissingArtifact => "missing_artifact",
            Self::InvalidArtifact => "invalid_artifact",
            Self::Unsupported => "unsupported",
            Self::Premapped => "premapped",
            Self::Failed => "failed",
        }
    }

    /// Grouping done on this status is provisional: a later artifact upload may change frames.
    pub fn is_provisional(self) -> bool {
        matches!(self, Self::Pending | Self::MissingArtifact | Self::InvalidArtifact | Self::Partial | Self::Failed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FrameStatus {
    Symbolicated,
    MissingArtifact,
    InvalidArtifact,
    /// Artifact was found and valid but has no mapping for this location.
    Unmapped,
    NotApplicable,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SourceContext {
    pub pre: Vec<String>,
    pub line: String,
    pub post: Vec<String>,
    /// The lines (1-based, inclusive) of the function that encloses the frame's line in the
    /// original source, where the source map carries that source and its block structure could
    /// be read (JavaScript / TypeScript). Used to tell a change to the failing function from a
    /// change that is merely nearby (suspect commits, docs/adr/0036). Absent: not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function_lines: Option<LineRange>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineRange {
    pub start: u32,
    pub end: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DerivedFrame {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub function: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub module: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    pub in_app: bool,
    pub status: FrameStatus,
    /// True for frames synthesized from inlining information (they share `raw` with their parent).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inlined: bool,
    /// SHA-256 of the artifact that produced this frame. Evidence for "which map resolved this".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<SourceContext>,
    pub raw: Frame,
}

impl DerivedFrame {
    pub fn passthrough(raw: Frame, status: FrameStatus, in_app: bool) -> Self {
        DerivedFrame {
            function: raw.function.clone(),
            module: raw.module.clone(),
            file: raw.file.clone(),
            line: raw.line,
            column: raw.column,
            in_app,
            status,
            inlined: false,
            artifact: None,
            context: None,
            raw,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct DerivedException {
    #[serde(default, rename = "type", skip_serializing_if = "Option::is_none")]
    pub ty: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default)]
    pub frames: Vec<DerivedFrame>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub kind: String,
    /// What was asked for: `set:<artifact_set_id>:<file>` / `debug_id:<id>` / `proguard:<set>`.
    pub request: String,
    /// `resolved | missing | not_ready | invalid`
    pub resolution: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CrashInfo {
    /// e.g. `SIGSEGV`, `EXC_BAD_ACCESS`, `CRASH_NATIVE`, `ANR`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread: Option<String>,
    /// `crash` when a crash is proven; `observation` for exit records that are not provably crashes
    /// (OS kill, low memory, user stop) or cannot be tied to a captured crash.
    pub classification: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_reason: Option<String>,
    /// How the process ended, one vocabulary for every platform: `crash`, `anr`, `low_memory_kill`,
    /// `resource_kill`, `signal_kill`, `initialization_failure`, `user_stop`, `self_exit`,
    /// `package_update`, `other_kill`. Absent for events processed before it existed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_kind: Option<String>,
    /// What the classification rests on: `in_process_handler` (the app's own crash handler saw it
    /// happen), `os_exit_record` (Android `ApplicationExitInfo`, written by the OS afterwards),
    /// `os_tombstone`, or `heuristic` (inferred, never a proven crash). Absent for older events.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence: Option<String>,
    /// Set when the report carries no stack, with the reason in plain words.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stack_unavailable: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Derived {
    pub derived_version: i32,
    pub processor_version: u32,
    pub status: SymbolicationStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default)]
    pub exceptions: Vec<DerivedException>,
    #[serde(default)]
    pub artifacts: Vec<ArtifactRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crash: Option<CrashInfo>,
    /// Debug ids / artifact sets whose arrival should trigger a reprocess.
    #[serde(default)]
    pub waiting_on: Vec<String>,
}
