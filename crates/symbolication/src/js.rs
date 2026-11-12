//! JavaScript / Hermes source map resolution (`sourcemap` crate adapter).

use argus_domain::derived::{DerivedFrame, FrameStatus, SourceContext};
use argus_domain::wire::{Frame, Stack, StackFormat};
use regex::Regex;
use sourcemap::{DecodedMap, SourceView};
use std::collections::HashMap;
use std::sync::LazyLock;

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
    if let Some(rest) = s.strip_prefix("webpack://").or_else(|| s.strip_prefix("turbopack://")) {
        // webpack://<namespace>/./src/x.ts — the namespace is the package name and may itself
        // contain a slash (`@scope/app`), so the path starts at the first `/./` or `/../`.
        s = match (rest.find("/./"), rest.find("/../")) {
            (Some(a), Some(b)) => &rest[a.min(b) + 1..],
            (Some(a), None) | (None, Some(a)) => &rest[a + 1..],
            // `webpack://ns/?abcd`, `webpack://ns/external commonjs "x"`: bundler-internal modules.
            (None, None) => match rest.rfind("/?").or_else(|| rest.find("/external ")).or_else(|| rest.find("/webpack/")) {
                Some(a) => &rest[a + 1..],
                None => rest.split_once('/').map_or(rest, |(_, p)| p),
            },
        };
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

static RE_FUNCTION_DECL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bfunction\s*\*?\s*([A-Za-z_$][\w$]*)\s*[(<]").unwrap());
static RE_ASSIGNED_FN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:\b(?:const|let|var)\s+|^\s*(?:export\s+)?)([A-Za-z_$][\w$]*)\s*(?::[^=]{1,200})?=\s*(?:async\s*)?(?:function\b|\([^()]*\)\s*(?::[^=]{1,100})?=>|[A-Za-z_$][\w$]*\s*=>)").unwrap()
});
static RE_METHOD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^\s*(?:(?:public|private|protected|static|async|override|readonly|get|set)\s+)*([A-Za-z_$#][\w$]*)\s*(?:<[^>]{0,100}>)?\([^()]*\)\s*(?::[^{]{1,200})?\{\s*$").unwrap()
});
static RE_PROPERTY_FN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^\s*([A-Za-z_$][\w$]*)\s*:\s*(?:async\s*)?(?:function\b|\([^()]*\)\s*(?::[^=]{1,100})?=>|[A-Za-z_$][\w$]*\s*=>)").unwrap());
const NOT_FUNCTION_NAMES: &[&str] = &["if", "for", "while", "switch", "catch", "return", "function", "else", "do", "try", "with", "new", "await", "typeof"];

fn declared_function(line: &str) -> Option<&str> {
    let name = RE_FUNCTION_DECL
        .captures(line)
        .or_else(|| RE_ASSIGNED_FN.captures(line))
        .or_else(|| RE_PROPERTY_FN.captures(line))
        .or_else(|| RE_METHOD.captures(line))
        .and_then(|c| c.get(1))
        .map(|m| m.as_str())?;
    (!NOT_FUNCTION_NAMES.contains(&name)).then_some(name)
}

/// Name of the function that lexically encloses `line0` in the ORIGINAL source text.
///
/// A plain source map has no function scopes, and minified names (`e`, `g`) say nothing and
/// change with every build. The original source is in the map (`sourcesContent`), so the name is
/// read from there: walk upwards through lines that are less indented than the current block and
/// take the first function-like declaration. This is indentation-based, not a parser: it returns
/// `None` rather than a guess when it leaves the block structure without finding a declaration.
fn enclosing_function(view: &SourceView, line0: u32) -> Option<String> {
    let indent = |l: &str| l.len() - l.trim_start().len();
    let current = view.get_line(line0)?;
    if let Some(name) = declared_function(current) {
        return Some(name.to_string());
    }
    let mut level = indent(current);
    for n in (line0.saturating_sub(400)..line0).rev() {
        let line = view.get_line(n)?;
        if line.trim().is_empty() {
            continue;
        }
        let i = indent(line);
        if i >= level {
            continue; // sibling statement or a nested block that already closed
        }
        if let Some(name) = declared_function(line) {
            return Some(name.to_string());
        }
        if i == 0 {
            return None; // reached top level: module code, not inside a named function
        }
        level = i;
    }
    None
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
    let mut out: Vec<DerivedFrame> = Vec::with_capacity(stack.frames.len());

    for frame in &stack.frames {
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
        out.push(map_frame(frame, loaded, stack.format));
    }

    out
}

fn map_frame(frame: &Frame, loaded: &Loaded, format: StackFormat) -> DerivedFrame {
    let file = frame.file.as_deref();
    let unmapped = || DerivedFrame::passthrough(frame.clone(), FrameStatus::Unmapped, inapp::js(file, frame.in_app));
    let (Some(line), Some(column)) = (frame.line, frame.column) else {
        return unmapped();
    };
    if line == 0 {
        return unmapped();
    }
    // Hermes bytecode frames ("address at file:L:C"): Hermes prints L = segment id + 1 and
    // C = the 0-based virtual bytecode offset (lib/VM/JSError.cpp: `columnNo = bytecodeOffset +
    // virtualOffset`), so the column is used as is. Regular JS engines print 1-based columns.
    let (line0, col0) = match format {
        StackFormat::Hermes => (line - 1, column),
        _ => (line - 1, column.saturating_sub(1)),
    };
    let Some(token) = loaded.map.lookup_token(line0, col0) else {
        return unmapped();
    };
    // `lookup_token` returns the nearest preceding mapping. A token on another generated line
    // is not a mapping for this location; reporting it would be a confident wrong answer.
    if token.get_dst_line() != line0 {
        return unmapped();
    }
    let Some(source) = token.get_source() else {
        return unmapped();
    };
    let source = clean_source_path(source);

    // Function name, most trustworthy source first:
    //   1. Hermes function map (exact, produced by the compiler);
    //   2. the enclosing declaration read from the original source text;
    //   3. the `sourcemap` crate's minified-bundle heuristic, when the bundle was uploaded.
    // Otherwise no name: a minified `e` is noise for humans and churn for grouping.
    let minified = frame.function.as_deref().filter(|f| !f.contains('.') && !f.contains(' '));
    let hermes_name = match &loaded.map {
        DecodedMap::Hermes(_) => loaded.map.get_original_function_name(line0, col0, None, None).map(str::to_string),
        _ => None,
    };
    let function = hermes_name
        .or_else(|| token.get_source_view().and_then(|v| enclosing_function(v, token.get_src_line())))
        .or_else(|| loaded.map.get_original_function_name(line0, col0, minified, loaded.bundle.as_ref()).map(str::to_string));

    DerivedFrame {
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
    }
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
    fn webpack_namespaces_with_slashes() {
        assert_eq!(clean_source_path("webpack://@argus-examples/next-trpc/./server/listing.ts"), "server/listing.ts");
        assert_eq!(clean_source_path("webpack://@scope/app/../../packages/db/src/x.ts"), "packages/db/src/x.ts");
        assert_eq!(clean_source_path("webpack://@scope/app/?2004"), "?2004");
        assert!(clean_source_path("webpack://@scope/app/external commonjs \"next/dist/x\"").starts_with("external "));
    }

    #[test]
    fn enclosing_function_from_original_source() {
        let src = r#"import x from "y";

export async function loadListing(id: string): Promise<Listing> {
  await Promise.resolve();
  if (id) {
    throw new Error("nope");
  }
}

const submit = async (offer: Offer) => {
  return persist(offer);
};

class Repo {
  private async save(offer: Offer): Promise<void> {
    for (const o of [offer]) {
      write(o);
    }
  }
}

export const router = t.router({
  submit: procedure.mutation(({ input }) => persist(input)),
  ping: () => "pong",
});
topLevelCall();
"#;
        let view = SourceView::new(src.into());
        let at = |needle: &str| src.lines().position(|l| l.contains(needle)).unwrap() as u32;
        assert_eq!(enclosing_function(&view, at("throw new Error")).as_deref(), Some("loadListing"));
        assert_eq!(enclosing_function(&view, at("return persist")).as_deref(), Some("submit"));
        assert_eq!(enclosing_function(&view, at("write(o)")).as_deref(), Some("save"));
        assert_eq!(enclosing_function(&view, at("ping:")).as_deref(), Some("ping"));
        // Inside an object literal passed to a call: no enclosing named function → no guess.
        assert_eq!(enclosing_function(&view, at("submit: procedure")), None);
        assert_eq!(enclosing_function(&view, at("topLevelCall")), None);
    }

    #[test]
    fn unmappable() {
        assert!(!is_mappable_file("node:internal/process/task_queues"));
        assert!(!is_mappable_file("[native code]"));
        assert!(is_mappable_file("index.android.bundle"));
    }
}
