//! R8 / ProGuard retrace through the `proguard` crate. No retrace algorithm of our own: this is
//! artifact selection, canonical frame conversion and honest failure states.

use argus_domain::derived::{DerivedFrame, FrameStatus};
use argus_domain::wire::{Frame, Stack};
use proguard::{ProguardMapper, ProguardMapping, StackFrame};

use crate::{ArtifactRequest, Ctx, Resolution, inapp};

/// R8 writes `# pg_map_id: <id>` into the mapping and (by default in release builds) uses
/// `r8-map-id-<id>` as the SourceFile attribute, so a frame can prove which mapping it needs.
pub(crate) fn pg_map_id(mapping: &[u8]) -> Option<String> {
    for line in mapping.split(|b| *b == b'\n').take(64) {
        let line = std::str::from_utf8(line).ok()?.trim();
        if !line.starts_with('#') {
            break;
        }
        if let Some(id) = line.trim_start_matches('#').trim().strip_prefix("pg_map_id:") {
            return Some(id.trim().to_string());
        }
    }
    None
}

fn frame_map_id(frames: &[Frame]) -> Option<&str> {
    frames.iter().find_map(|f| f.file.as_deref()?.strip_prefix("r8-map-id-"))
}

fn passthrough_all(stack: &Stack, status: FrameStatus) -> Vec<DerivedFrame> {
    stack
        .frames
        .iter()
        .map(|f| {
            let in_app = inapp::java(f.module.as_deref());
            // System classes are never obfuscated by the app's R8 run: nothing is missing there.
            let status = if in_app { status } else { FrameStatus::NotApplicable };
            DerivedFrame::passthrough(f.clone(), status, in_app)
        })
        .collect()
}

pub(crate) fn symbolicate(ctx: &mut Ctx<'_>, stack: &Stack, ty: Option<&str>) -> (Vec<DerivedFrame>, Option<String>) {
    let Some(set) = ctx.event.artifact_set_id.clone() else {
        return (passthrough_all(stack, FrameStatus::MissingArtifact), None);
    };
    let req = ArtifactRequest::Proguard { artifact_set_id: set };
    let Some((res, status)) = ctx.note(&req).map(|(r, s)| (r.clone(), s)) else {
        return (passthrough_all(stack, FrameStatus::MissingArtifact), None);
    };
    let Resolution::Found { path, sha256, .. } = res else {
        return (passthrough_all(stack, status), None);
    };
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            ctx.mark_invalid(&req, &format!("cannot read mapping: {e}"));
            return (passthrough_all(stack, FrameStatus::InvalidArtifact), None);
        }
    };
    let mapping = ProguardMapping::new(&bytes);
    if !mapping.is_valid() {
        ctx.mark_invalid(&req, "not a valid R8/ProGuard mapping");
        return (passthrough_all(stack, FrameStatus::InvalidArtifact), None);
    }
    // Identity proof when both sides carry a map id: a mapping from another build is rejected
    // instead of producing plausible-looking wrong names.
    if let (Some(wanted), Some(have)) = (frame_map_id(&stack.frames), pg_map_id(&bytes))
        && !have.starts_with(wanted)
        && !wanted.starts_with(&have)
    {
        ctx.mark_invalid(&req, &format!("mapping pg_map_id {have} does not match frames (r8-map-id-{wanted})"));
        return (passthrough_all(stack, FrameStatus::InvalidArtifact), None);
    }
    let mapper = ProguardMapper::new(mapping);

    let mut out = Vec::with_capacity(stack.frames.len());
    for frame in &stack.frames {
        let (Some(class), Some(method)) = (frame.module.as_deref(), frame.function.as_deref()) else {
            out.push(DerivedFrame::passthrough(frame.clone(), FrameStatus::NotApplicable, false));
            continue;
        };
        let line = frame.line.unwrap_or(0) as usize;
        let remapped: Vec<StackFrame<'_>> = mapper.remap_frame(&StackFrame::new(class, method, line)).collect();
        if remapped.is_empty() {
            match mapper.remap_class(class) {
                // Class is in the mapping but this method/line is not: partially resolved.
                Some(original) => out.push(DerivedFrame {
                    module: Some(original.to_string()),
                    in_app: inapp::java(Some(original)),
                    status: FrameStatus::Unmapped,
                    artifact: Some(sha256.clone()),
                    ..DerivedFrame::passthrough(frame.clone(), FrameStatus::Unmapped, false)
                }),
                // Not in the mapping at all: a kept (unobfuscated) class such as framework code.
                None => out.push(DerivedFrame::passthrough(frame.clone(), FrameStatus::NotApplicable, inapp::java(Some(class)))),
            }
            continue;
        }
        // Compiler-synthesized frames (R8 lambda bridges such as `$r8$lambda$…` and
        // `…$$ExternalSyntheticLambda0.run`) are not in the source; Google's retrace omits them and
        // so do we. Verified against `retrace` on a real R8 2.2 mapping.
        let remapped: Vec<StackFrame<'_>> = remapped.into_iter().filter(|r| !r.method_synthesized()).collect();
        if remapped.is_empty() {
            continue;
        }
        let last = remapped.len() - 1;
        for (i, r) in remapped.iter().enumerate() {
            out.push(DerivedFrame {
                function: Some(r.method().to_string()),
                module: Some(r.class().to_string()),
                file: r.file().map(str::to_string).or_else(|| frame.file.clone()),
                line: r.line().filter(|l| *l > 0).map(|l| l as u32),
                column: None,
                in_app: inapp::java(Some(r.class())),
                status: FrameStatus::Symbolicated,
                // Frames come top to bottom; all but the outermost were inlined into it.
                inlined: i < last,
                artifact: Some(sha256.clone()),
                context: None,
                raw: frame.clone(),
            });
        }
    }
    let ty = ty.and_then(|t| mapper.remap_class(t)).map(str::to_string);
    (out, ty)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_pg_map_id() {
        let m = b"# compiler: R8\n# compiler_version: 8.7.18\n# pg_map_id: 7e8a9b1\n# pg_map_hash: SHA-256 abc\ncom.example.A -> a.a:\n";
        assert_eq!(pg_map_id(m).as_deref(), Some("7e8a9b1"));
        assert_eq!(pg_map_id(b"com.example.A -> a.a:\n"), None);
    }
}
