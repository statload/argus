//! Symbolication: raw collector output → normalized frames → source locations.
//!
//! The crate is synchronous and performs no network or database I/O. The worker:
//!   1. calls [`normalize`] (parses native reports into the canonical exception shape),
//!   2. calls [`plan`] to learn which exact artifacts are needed,
//!   3. resolves them (database + blob store) into local file paths,
//!   4. calls [`symbolicate`] on a blocking thread.
//!
//! Artifact identity is exact. A missing or mismatching artifact never yields a source line; the
//! frame keeps its raw form and carries `missing_artifact` / `invalid_artifact`.

pub mod artifact_check;
pub mod inapp;
mod java;
mod js;
mod native;
pub mod report;
mod tombstone;

use argus_domain::derived::{ArtifactRef, CrashInfo, Derived, DerivedException, DerivedFrame, FrameStatus, SymbolicationStatus};
use argus_domain::wire::{DebugImage, Event, ExceptionValue, StackFormat};
use std::collections::HashMap;
use std::path::PathBuf;

/// Bump when processing logic changes in a way that should invalidate earlier derived output.
pub const PROCESSOR_VERSION: u32 = 2;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArtifactRequest {
    /// Source map of a generated JS file inside an exact artifact set.
    JsMap { artifact_set_id: String, file: String, debug_id: Option<String> },
    /// Native symbols by debug id (Mach-O UUID / ELF build id).
    Native { debug_id: String },
    /// R8/ProGuard mapping of an exact build.
    Proguard { artifact_set_id: String },
}

impl ArtifactRequest {
    pub fn label(&self) -> String {
        match self {
            ArtifactRequest::JsMap { artifact_set_id, file, .. } => format!("set:{artifact_set_id}:{file}"),
            ArtifactRequest::Native { debug_id } => format!("debug_id:{debug_id}"),
            ArtifactRequest::Proguard { artifact_set_id } => format!("proguard:{artifact_set_id}"),
        }
    }

    pub fn kind(&self) -> &'static str {
        match self {
            ArtifactRequest::JsMap { .. } => "sourcemap",
            ArtifactRequest::Native { .. } => "native_symbols",
            ArtifactRequest::Proguard { .. } => "proguard",
        }
    }

    /// Key under which an unresolved event waits for this artifact to arrive.
    pub fn wait_key(&self) -> String {
        match self {
            ArtifactRequest::JsMap { artifact_set_id, .. } | ArtifactRequest::Proguard { artifact_set_id } => {
                format!("set:{artifact_set_id}")
            }
            ArtifactRequest::Native { debug_id } => format!("debug:{debug_id}"),
        }
    }
}

#[derive(Debug, Clone)]
pub enum Resolution {
    Found {
        path: PathBuf,
        sha256: String,
        /// Minified bundle next to a JS map, when uploaded (improves function names).
        bundle_path: Option<PathBuf>,
    },
    Missing,
    NotReady,
    Invalid(String),
}

#[derive(Debug, Clone, Default)]
pub struct Config {
    /// Directory for derived caches (symcaches). Content-addressed, safe to delete.
    pub cache_dir: Option<PathBuf>,
}

/// Canonical input of symbolication, independent of which collector produced it.
#[derive(Debug, Clone, Default)]
pub struct Normalized {
    pub exceptions: Vec<ExceptionValue>,
    pub debug_images: Vec<DebugImage>,
    pub crash: Option<CrashInfo>,
    /// Set when the report format/version is not supported: explicit, never a silent guess.
    pub unsupported: Option<String>,
    /// Main executable name (iOS), used for in-app detection.
    pub main_image: Option<String>,
    /// Caller-frame addresses already point INTO the call instruction (Android tombstones:
    /// libunwindstack reports `rel_pc` adjusted). Raw return addresses (KSCrash) are not, and get
    /// the usual `- 1` before lookup. Applying it twice lands on the previous source line.
    pub caller_addresses_adjusted: bool,
}

/// Parses a native report if present, otherwise takes the collector's exception as is.
pub fn normalize(event: &Event) -> Normalized {
    if let Some(report) = &event.report {
        let mut n = report::parse(report);
        if n.exceptions.is_empty()
            && let Some(exc) = &event.exception
        {
            n.exceptions = exc.values.clone();
            n.debug_images = exc.debug_images.clone();
        }
        return n;
    }
    match &event.exception {
        Some(exc) => Normalized { exceptions: exc.values.clone(), debug_images: exc.debug_images.clone(), ..Default::default() },
        None => Normalized::default(),
    }
}

/// Which artifacts are needed, in deterministic order and without duplicates.
pub fn plan(event: &Event, n: &Normalized) -> Vec<ArtifactRequest> {
    let mut out: Vec<ArtifactRequest> = Vec::new();
    let mut push = |r: ArtifactRequest| {
        if !out.contains(&r) {
            out.push(r);
        }
    };
    for exc in &n.exceptions {
        let Some(stack) = &exc.stack else { continue };
        if stack.premapped {
            continue;
        }
        match stack.format {
            StackFormat::Js | StackFormat::Hermes => {
                let Some(set) = &event.artifact_set_id else { continue };
                for f in &stack.frames {
                    if let Some(file) = f.file.as_deref().filter(|f| js::is_mappable_file(f)) {
                        push(ArtifactRequest::JsMap {
                            artifact_set_id: set.clone(),
                            file: file.to_string(),
                            debug_id: f.debug_id.as_deref().map(argus_domain::normalize_debug_id),
                        });
                    }
                }
            }
            StackFormat::Java => {
                if let Some(set) = &event.artifact_set_id {
                    push(ArtifactRequest::Proguard { artifact_set_id: set.clone() });
                }
            }
            StackFormat::Native => {
                for f in &stack.frames {
                    if let Some(id) = native::frame_debug_id(f, &n.debug_images) {
                        push(ArtifactRequest::Native { debug_id: id });
                    }
                }
            }
        }
    }
    out
}

/// Candidate spellings of a frame's file for matching `bundle_name` in a manifest.
pub fn js_file_candidates(file: &str) -> Vec<String> {
    js::file_candidates(file)
}

pub(crate) struct Ctx<'a> {
    pub event: &'a Event,
    pub resolved: &'a HashMap<ArtifactRequest, Resolution>,
    pub config: &'a Config,
    pub artifacts: Vec<ArtifactRef>,
    pub waiting_on: Vec<String>,
}

impl Ctx<'_> {
    /// Records how a request was resolved (once) and returns the frame status to use when it is
    /// not usable.
    pub(crate) fn note(&mut self, req: &ArtifactRequest) -> Option<(&Resolution, FrameStatus)> {
        let res = self.resolved.get(req);
        let (resolution, sha, detail, status) = match res {
            Some(Resolution::Found { sha256, .. }) => ("resolved", Some(sha256.clone()), None, FrameStatus::Symbolicated),
            Some(Resolution::NotReady) => ("not_ready", None, None, FrameStatus::MissingArtifact),
            Some(Resolution::Invalid(d)) => ("invalid", None, Some(d.clone()), FrameStatus::InvalidArtifact),
            Some(Resolution::Missing) | None => ("missing", None, None, FrameStatus::MissingArtifact),
        };
        let label = req.label();
        if !self.artifacts.iter().any(|a| a.request == label) {
            self.artifacts.push(ArtifactRef { kind: req.kind().into(), request: label, resolution: resolution.into(), sha256: sha, detail });
            if matches!(status, FrameStatus::MissingArtifact) {
                let key = req.wait_key();
                if !self.waiting_on.contains(&key) {
                    self.waiting_on.push(key);
                }
            }
        }
        res.map(|r| (r, status))
    }

    /// Downgrades an artifact that resolved but turned out unusable when opened.
    pub(crate) fn mark_invalid(&mut self, req: &ArtifactRequest, detail: &str) {
        let label = req.label();
        if let Some(a) = self.artifacts.iter_mut().find(|a| a.request == label) {
            a.resolution = "invalid".into();
            a.detail = Some(detail.to_string());
        }
    }
}

/// Symbolicates a normalized error with the resolved artifacts.
pub fn symbolicate(event: &Event, n: Normalized, resolved: &HashMap<ArtifactRequest, Resolution>, config: &Config, derived_version: i32) -> Derived {
    let mut ctx = Ctx { event, resolved, config, artifacts: Vec::new(), waiting_on: Vec::new() };
    let mut exceptions = Vec::with_capacity(n.exceptions.len());
    let mut premapped = false;
    let mut detail = n.unsupported.clone();

    for exc in &n.exceptions {
        let mut ty = exc.ty.clone();
        let frames = match &exc.stack {
            None => Vec::new(),
            Some(stack) if stack.premapped => {
                premapped = true;
                stack.frames.iter().map(|f| DerivedFrame::passthrough(f.clone(), FrameStatus::NotApplicable, inapp::js(f.file.as_deref(), f.in_app))).collect()
            }
            Some(stack) => match stack.format {
                StackFormat::Js | StackFormat::Hermes => js::symbolicate(&mut ctx, stack),
                StackFormat::Java => {
                    let (frames, remapped_ty) = java::symbolicate(&mut ctx, stack, ty.as_deref());
                    if remapped_ty.is_some() {
                        ty = remapped_ty;
                    }
                    frames
                }
                StackFormat::Native => native::symbolicate(&mut ctx, stack, &n),
            },
        };
        exceptions.push(DerivedException { ty, message: exc.message.clone(), frames });
    }

    let status = overall_status(&exceptions, premapped, n.unsupported.is_some());
    if status == SymbolicationStatus::MissingArtifact && event.artifact_set_id.is_none() && ctx.artifacts.is_empty() {
        detail = Some("event has no artifact_set_id; the SDK build integration is not configured".into());
    }
    Derived {
        derived_version,
        processor_version: PROCESSOR_VERSION,
        status,
        detail,
        exceptions,
        artifacts: ctx.artifacts,
        crash: n.crash,
        waiting_on: ctx.waiting_on,
    }
}

fn overall_status(exceptions: &[DerivedException], premapped: bool, unsupported: bool) -> SymbolicationStatus {
    if unsupported {
        return SymbolicationStatus::Unsupported;
    }
    let frames: Vec<&DerivedFrame> = exceptions.iter().flat_map(|e| e.frames.iter()).collect();
    let relevant: Vec<&DerivedFrame> = frames.iter().copied().filter(|f| f.status != FrameStatus::NotApplicable).collect();
    if relevant.is_empty() {
        return if premapped { SymbolicationStatus::Premapped } else { SymbolicationStatus::NotApplicable };
    }
    let count = |s: FrameStatus| relevant.iter().filter(|f| f.status == s).count();
    let ok = count(FrameStatus::Symbolicated);
    let invalid = count(FrameStatus::InvalidArtifact);
    let missing = count(FrameStatus::MissingArtifact);
    // What matters for an agent is the code the customer owns: if every in-app frame resolved,
    // unresolved system/library frames do not make the result "partial".
    let in_app: Vec<&&DerivedFrame> = relevant.iter().filter(|f| f.in_app).collect();
    if !in_app.is_empty() && in_app.iter().all(|f| f.status == FrameStatus::Symbolicated) {
        return SymbolicationStatus::Symbolicated;
    }
    if ok == relevant.len() {
        SymbolicationStatus::Symbolicated
    } else if ok > 0 {
        SymbolicationStatus::Partial
    } else if invalid > 0 {
        SymbolicationStatus::InvalidArtifact
    } else if missing > 0 {
        SymbolicationStatus::MissingArtifact
    } else {
        // Artifacts were present and valid but mapped none of the frames.
        SymbolicationStatus::Partial
    }
}

pub(crate) fn parse_addr(s: &str) -> Option<u64> {
    let s = s.trim();
    match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(hex) => u64::from_str_radix(hex, 16).ok(),
        None => s.parse().ok(),
    }
}
