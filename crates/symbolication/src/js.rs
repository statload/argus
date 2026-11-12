//! JavaScript / Hermes source map resolution (`sourcemap` crate adapter).

use argus_domain::derived::{DerivedFrame, FrameStatus, SourceContext};
use argus_domain::wire::{Frame, Stack, StackFormat};
use sourcemap::{DecodedMap, SourceView};
use std::collections::HashMap;

use crate::{ArtifactRequest, Ctx, Resolution, inapp};

const CONTEXT_LINES: u32 = 3;
const MAX_CONTEXT_LINE_LEN: usize = 240;

pub(crate) fn is_mappable_file(file: &str) -> bool {
    !(file.is_empty()
        || file == "native"
        || file == "<anonymous>"
        || file.starts_with("node:")
        || file.contains("[native code]")
        || file.ends_with("InternalBytecode.js"))
}

/// Candidate `bundle_name` spellings for a frame file, most specific first:
/// the file as sent, its URL path, then every path suffix down to the basename.
pub(crate) fn file_candidates(file: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: &str| {
        if !s.is_empty() && !out.iter().any(|o| o == s) {
            out.push(s.to_string());
        }
    };
    push(file);
    let path = match file.split_once("://") {
        Some((_, rest)) => rest.find('/').map_or("", |i| &rest[i..]),
        None => file,
    };
    push(path);
    let trimmed = path.trim_start_matches('/');
    push(&format!("~/{trimmed}"));
    let segments: Vec<&str> = trimmed.split('/').filter(|s| !s.is_empty()).collect();
    // Bounded: the last 8 suffixes are plenty to reach `.next/server/app/page.js` style names.
    let start = segments.len().saturating_sub(8);
    for i in start..segments.len() {
        push(&segments[i..].join("/"));
    }
    out
}

fn clean_source_path(source: &str) -> String {
    let mut s = source;
    if let Some(rest) = s.strip_prefix("webpack://") {
        // webpack://<namespace>/./src/x.ts
        s = rest.split_once('/').map_or(rest, |(_, p)| p);
    } else if let Some(rest) = s.strip_prefix("turbopack://") {
        s = rest.split_once('/').map_or(rest, |(_, p)| p);
    }
    let mut s = s.trim_start_matches("[project]/");
    loop {
        if let Some(r) = s.strip_prefix("./") {
            s = r;
        } else if let Some(r) = s.strip_prefix("../") {
            s = r;
        } else {
            break;
        }
    }
    s.to_string()
}

struct Loaded {
    map: DecodedMap,
    bundle: Option<SourceView>,
    sha256: String,
}

enum Slot {
    Ready(Box<Loaded>),
    Unusable(FrameStatus),
}

fn load(ctx: &mut Ctx<'_>, req: &ArtifactRequest) -> Slot {
    let Some((res, status)) = ctx.note(req).map(|(r, s)| (r.clone(), s)) else {
        return Slot::Unusable(FrameStatus::MissingArtifact);
    };
    let Resolution::Found { path, sha256, bundle_path } = res else {
        return Slot::Unusable(status);
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            ctx.mark_invalid(req, &format!("cannot read artifact: {e}"));
            return Slot::Unusable(FrameStatus::InvalidArtifact);
        }
    };
    let map = match sourcemap::decode_slice(&bytes) {
        Ok(m) => m,
        Err(e) => {
            ctx.mark_invalid(req, &format!("source map does not parse: {e}"));
            return Slot::Unusable(FrameStatus::InvalidArtifact);
        }
    };
    let bundle = bundle_path.and_then(|p| std::fs::read_to_string(p).ok()).map(|s| SourceView::new(s.into()));
    Slot::Ready(Box::new(Loaded { map, bundle, sha256 }))
}

fn context_of(token: &sourcemap::Token<'_>) -> Option<SourceContext> {
    let view = token.get_source_view()?;
    let line = token.get_src_line();
    let get = |n: u32| -> Option<String> {
        view.get_line(n).map(|l| {
            let mut s: String = l.chars().take(MAX_CONTEXT_LINE_LEN).collect();
            if l.len() > s.len() {
                s.push('…');
            }
            s
        })
    };
    let current = get(line)?;
    let pre = (line.saturating_sub(CONTEXT_LINES)..line).filter_map(&get).collect();
    let post = (line + 1..=line + CONTEXT_LINES).filter_map(&get).collect();
    Some(SourceContext { pre, line: current, post })
}

pub(crate) fn symbolicate(ctx: &mut Ctx<'_>, stack: &Stack) -> Vec<DerivedFrame> {
    let set = ctx.event.artifact_set_id.clone();
    let mut slots: HashMap<ArtifactRequest, Slot> = HashMap::new();
    // Name of the callee as written at each frame's call site (see below).
    let mut callsite_names: Vec<Option<String>> = Vec::with_capacity(stack.frames.len());
    let mut out: Vec<DerivedFrame> = Vec::with_capacity(stack.frames.len());

    for frame in &stack.frames {
        callsite_names.push(None);
        let Some(file) = frame.file.as_deref().filter(|f| is_mappable_file(f)) else {
            out.push(DerivedFrame::passthrough(frame.clone(), FrameStatus::NotApplicable, false));
            continue;
        };
        let Some(set) = &set else {
            out.push(DerivedFrame::passthrough(frame.clone(), FrameStatus::MissingArtifact, inapp::js(Some(file), frame.in_app)));
            continue;
        };
        let req = ArtifactRequest::JsMap {
            artifact_set_id: set.clone(),
            file: file.to_string(),
            debug_id: frame.debug_id.as_deref().map(argus_domain::normalize_debug_id),
        };
        if !slots.contains_key(&req) {
            let slot = load(ctx, &req);
            slots.insert(req.clone(), slot);
        }
        let loaded = match &slots[&req] {
            Slot::Ready(l) => l,
            Slot::Unusable(status) => {
                out.push(DerivedFrame::passthrough(frame.clone(), *status, inapp::js(Some(file), frame.in_app)));
                continue;
            }
        };
        let (derived, callsite) = map_frame(frame, loaded, stack.format);
        *callsite_names.last_mut().expect("pushed above") = callsite;
        out.push(derived);
    }

    // Enclosing-function names: a regular source map only names identifiers at token positions.
    // The token at the *caller's* call site (frame i+1) is the callee's original name, which is
    // the function frame i is executing. Used only where nothing better resolved the name.
    // Indexing on purpose: frame i is renamed from its neighbour i + 1.
    #[allow(clippy::needless_range_loop)]
    for i in 0..out.len() {
        if out[i].status != FrameStatus::Symbolicated || out[i].function != out[i].raw.function {
            continue;
        }
        if let Some(Some(name)) = callsite_names.get(i + 1) {
            out[i].function = Some(name.clone());
        }
    }
    out
}

fn map_frame(frame: &Frame, loaded: &Loaded, format: StackFormat) -> (DerivedFrame, Option<String>) {
    let file = frame.file.as_deref();
    let unmapped = || DerivedFrame::passthrough(frame.clone(), FrameStatus::Unmapped, inapp::js(file, frame.in_app));
    let (Some(line), Some(column)) = (frame.line, frame.column) else {
        return (unmapped(), None);
    };
    if line == 0 {
        return (unmapped(), None);
    }
    // Hermes bytecode frames ("address at file:L:C"): Hermes prints L = segment id + 1 and
    // C = the 0-based virtual bytecode offset (lib/VM/JSError.cpp: `columnNo = bytecodeOffset +
    // virtualOffset`), so the column is used as is. Regular JS engines print 1-based columns.
    let (line0, col0) = match format {
        StackFormat::Hermes => (line - 1, column),
        _ => (line - 1, column.saturating_sub(1)),
    };
    let Some(token) = loaded.map.lookup_token(line0, col0) else {
        return (unmapped(), None);
    };
    // `lookup_token` returns the nearest preceding mapping. A token on another generated line
    // is not a mapping for this location; reporting it would be a confident wrong answer.
    if token.get_dst_line() != line0 {
        return (unmapped(), None);
    }
    let Some(source) = token.get_source() else {
        return (unmapped(), None);
    };
    let source = clean_source_path(source);

    let minified = frame.function.as_deref().filter(|f| !f.contains('.') && !f.contains(' '));
    let function = loaded.map.get_original_function_name(line0, col0, minified, loaded.bundle.as_ref()).map(str::to_string).or_else(|| frame.function.clone());

    let derived = DerivedFrame {
        function,
        module: None,
        in_app: inapp::js(Some(&source), None),
        file: Some(source),
        line: Some(token.get_src_line() + 1),
        column: Some(token.get_src_col() + 1),
        status: FrameStatus::Symbolicated,
        inlined: false,
        artifact: Some(loaded.sha256.clone()),
        context: context_of(&token),
        raw: frame.clone(),
    };
    (derived, token.get_name().map(str::to_string))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn candidates() {
        let c = file_candidates("https://app.example.com/_next/static/chunks/app-1a2b.js");
        assert_eq!(c[0], "https://app.example.com/_next/static/chunks/app-1a2b.js");
        assert!(c.contains(&"/_next/static/chunks/app-1a2b.js".to_string()));
        assert!(c.contains(&"~/_next/static/chunks/app-1a2b.js".to_string()));
        assert_eq!(c.last().unwrap(), "app-1a2b.js");

        let c = file_candidates("/var/containers/Bundle/Application/ABC/MyApp.app/main.jsbundle");
        assert_eq!(c.last().unwrap(), "main.jsbundle");
        let c = file_candidates("index.android.bundle");
        assert_eq!(c[0], "index.android.bundle");
        let c = file_candidates("/srv/app/.next/server/app/page.js");
        assert!(c.contains(&".next/server/app/page.js".to_string()));
    }

    #[test]
    fn source_paths() {
        assert_eq!(clean_source_path("webpack://_N_E/./src/app/page.tsx"), "src/app/page.tsx");
        assert_eq!(clean_source_path("webpack://app/../../node_modules/x/index.js"), "node_modules/x/index.js");
        assert_eq!(clean_source_path("../../src/a.ts"), "src/a.ts");
        assert_eq!(clean_source_path("/Users/ci/app/src/a.ts"), "/Users/ci/app/src/a.ts");
    }

    #[test]
    fn unmappable() {
        assert!(!is_mappable_file("node:internal/process/task_queues"));
        assert!(!is_mappable_file("[native code]"));
        assert!(is_mappable_file("index.android.bundle"));
    }
}
