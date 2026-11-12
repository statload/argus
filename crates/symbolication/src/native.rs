//! Native frame symbolication (dSYM / ELF) via `symbolic` symcaches.
//!
//! Matching is by exact debug id. Address handling:
//!   relative = instruction_addr - image load address (ASLR slide cancels out);
//!   caller frames (every frame except the crashing one) are return addresses, so the lookup
//!   uses `relative - 1` to land inside the call instruction's line — unless the collector already
//!   adjusted them (Android tombstones). Verified against `atos` (Mach-O) and `llvm-symbolizer` (ELF).

use argus_domain::derived::{DerivedFrame, FrameStatus};
use argus_domain::normalize_debug_id;
use argus_domain::wire::{DebugImage, Frame, Stack};
use std::collections::HashMap;
use std::path::Path;
use symbolic::common::{ByteView, Name};
use symbolic::debuginfo::{Archive, FileFormat, Object};
use symbolic::demangle::{Demangle, DemangleOptions};
use symbolic::symcache::{SymCache, SymCacheConverter};

use crate::{ArtifactRequest, Config, Ctx, Normalized, Resolution, inapp, parse_addr};

/// arm64e return addresses may carry pointer-authentication bits in the upper part.
const ARM64_PAC_MASK: u64 = 0x0000_000f_ffff_ffff;

fn image_id(img: &DebugImage) -> Option<String> {
    img.uuid.as_deref().or(img.build_id.as_deref()).map(normalize_debug_id).filter(|s| !s.is_empty())
}

fn is_system_image(name: Option<&str>) -> bool {
    name.is_some_and(|n| {
        n.starts_with("/System/")
            || n.starts_with("/usr/lib/")
            || n.starts_with("/usr/libexec/")
            || n.contains("/Developer/Platforms/")
            // iOS simulator: OS images live inside the runtime root. The app itself is installed
            // under .../CoreSimulator/Devices/<id>/data/Containers/Bundle/Application/ and is NOT
            // a system image.
            || n.contains("/RuntimeRoot/")
            || n.starts_with("/system/")
            || n.starts_with("/apex/")
            || n.starts_with("/vendor/")
    })
}

/// Collector-side symbol names (dladdr) are mangled; show them readable when no dSYM applies.
fn demangle_raw(name: &str) -> String {
    demangle(Name::from(name))
}

fn find_image<'a>(frame: &Frame, images: &'a [DebugImage]) -> Option<&'a DebugImage> {
    if let Some(id) = frame.image_uuid.as_deref().map(normalize_debug_id).filter(|s| !s.is_empty())
        && let Some(img) = images.iter().find(|i| image_id(i).as_deref() == Some(id.as_str()))
    {
        return Some(img);
    }
    let addr = frame.instruction_addr.as_deref().and_then(parse_addr)?;
    let contains = |a: u64| {
        images.iter().find(|i| {
            let (Some(base), Some(size)) = (i.image_addr.as_deref().and_then(parse_addr), i.image_size) else { return false };
            a >= base && a < base.saturating_add(size)
        })
    };
    contains(addr).or_else(|| contains(addr & ARM64_PAC_MASK))
}

/// Debug id a frame needs, or `None` when nothing should be requested (system image, no image).
pub(crate) fn frame_debug_id(frame: &Frame, images: &[DebugImage]) -> Option<String> {
    let img = find_image(frame, images)?;
    if is_system_image(img.name.as_deref()) {
        return None;
    }
    image_id(img)
}

fn object_matches(object: &Object<'_>, debug_id: &str) -> bool {
    if normalize_debug_id(&object.debug_id().uuid().simple().to_string()) == debug_id {
        return true;
    }
    object.code_id().is_some_and(|c| normalize_debug_id(c.as_str()) == debug_id)
}

/// Builds (or loads from the content-addressed cache) the symcache for one object of an artifact.
fn load_symcache(path: &Path, sha256: &str, debug_id: &str, config: &Config) -> Result<Vec<u8>, String> {
    let cache_file = config.cache_dir.as_ref().map(|d| d.join("symcache").join(format!("{sha256}-{debug_id}.symc")));
    if let Some(f) = &cache_file
        && let Ok(bytes) = std::fs::read(f)
        && SymCache::parse(&bytes).is_ok()
    {
        return Ok(bytes);
    }
    let view = ByteView::open(path).map_err(|e| format!("cannot open artifact: {e}"))?;
    let archive = Archive::parse(&view).map_err(|e| format!("not a debug file: {e}"))?;
    let mut found = None;
    for object in archive.objects() {
        let object = object.map_err(|e| format!("malformed object: {e}"))?;
        if object_matches(&object, debug_id) {
            found = Some(object);
            break;
        }
    }
    let object = found.ok_or_else(|| format!("artifact contains no object with debug id {debug_id}"))?;
    if !object.has_debug_info() && !object.has_symbols() {
        return Err("object has neither debug info nor symbols".into());
    }
    let mut converter = SymCacheConverter::new();
    converter.process_object(&object).map_err(|e| format!("symcache conversion failed: {e}"))?;
    let mut bytes = Vec::new();
    converter.serialize(&mut std::io::Cursor::new(&mut bytes)).map_err(|e| format!("symcache write failed: {e}"))?;

    if let Some(f) = &cache_file {
        // Best effort, atomic: a concurrent worker either sees the full file or none.
        if let Some(dir) = f.parent() {
            let _ = std::fs::create_dir_all(dir);
            let tmp = dir.join(format!(".{sha256}-{debug_id}.{}.tmp", std::process::id()));
            if std::fs::write(&tmp, &bytes).is_ok() {
                let _ = std::fs::rename(&tmp, f);
            }
        }
    }
    Ok(bytes)
}

fn demangle(name: Name<'_>) -> String {
    name.try_demangle(DemangleOptions::name_only()).into_owned()
}

enum Slot {
    Ready { bytes: Vec<u8>, sha256: String },
    Unusable(FrameStatus),
}

pub(crate) fn symbolicate(ctx: &mut Ctx<'_>, stack: &Stack, n: &Normalized) -> Vec<DerivedFrame> {
    let mut slots: HashMap<String, Slot> = HashMap::new();
    let mut out = Vec::with_capacity(stack.frames.len());

    for (index, frame) in stack.frames.iter().enumerate() {
        let Some(img) = find_image(frame, &n.debug_images) else {
            out.push(DerivedFrame::passthrough(frame.clone(), FrameStatus::Unmapped, false));
            continue;
        };
        let in_app = inapp::native_image(img.name.as_deref(), n.main_image.as_deref());
        let package = img.name.as_deref().map(|p| p.rsplit('/').next().unwrap_or(p).to_string());
        let passthrough = |status: FrameStatus| {
            let mut d = DerivedFrame::passthrough(frame.clone(), status, in_app);
            d.module = package.clone();
            d.function = d.function.as_deref().map(demangle_raw);
            d
        };
        if is_system_image(img.name.as_deref()) {
            // OS images: no dSYM is expected; the collector's on-device symbol name is kept.
            out.push(passthrough(FrameStatus::NotApplicable));
            continue;
        }
        let Some(debug_id) = image_id(img) else {
            out.push(passthrough(FrameStatus::Unmapped));
            continue;
        };
        let (Some(addr), Some(base)) = (frame.instruction_addr.as_deref().and_then(parse_addr), img.image_addr.as_deref().and_then(parse_addr)) else {
            out.push(passthrough(FrameStatus::Unmapped));
            continue;
        };

        if !slots.contains_key(&debug_id) {
            let req = ArtifactRequest::Native { debug_id: debug_id.clone() };
            let slot = match ctx.note(&req).map(|(r, s)| (r.clone(), s)) {
                Some((Resolution::Found { path, sha256, .. }, _)) => match load_symcache(&path, &sha256, &debug_id, ctx.config) {
                    Ok(bytes) => Slot::Ready { bytes, sha256 },
                    Err(e) => {
                        ctx.mark_invalid(&req, &e);
                        Slot::Unusable(FrameStatus::InvalidArtifact)
                    }
                },
                Some((_, status)) => Slot::Unusable(status),
                None => Slot::Unusable(FrameStatus::MissingArtifact),
            };
            slots.insert(debug_id.clone(), slot);
        }
        let (bytes, sha256) = match &slots[&debug_id] {
            Slot::Ready { bytes, sha256 } => (bytes, sha256),
            Slot::Unusable(status) => {
                out.push(passthrough(*status));
                continue;
            }
        };
        let Ok(cache) = SymCache::parse(bytes) else {
            out.push(passthrough(FrameStatus::InvalidArtifact));
            continue;
        };

        let addr = if addr >= base { addr } else { addr & ARM64_PAC_MASK };
        let Some(mut relative) = addr.checked_sub(base) else {
            out.push(passthrough(FrameStatus::Unmapped));
            continue;
        };
        if index > 0 && !n.caller_addresses_adjusted {
            relative = relative.saturating_sub(1);
        }
        let locations: Vec<_> = cache.lookup(relative).collect();
        if locations.is_empty() {
            out.push(passthrough(FrameStatus::Unmapped));
            continue;
        }
        let last = locations.len() - 1;
        for (i, loc) in locations.iter().enumerate() {
            let function = loc.function();
            let file = loc.file().map(|f| f.full_path()).filter(|p| !p.is_empty());
            out.push(DerivedFrame {
                function: Some(demangle(function.name_for_demangling())),
                module: package.clone(),
                file,
                line: Some(loc.line()).filter(|l| *l > 0),
                column: None,
                in_app,
                status: FrameStatus::Symbolicated,
                // Innermost inlinee first; the last location is the real (outermost) function.
                inlined: i < last,
                artifact: Some(sha256.clone()),
                context: None,
                raw: frame.clone(),
            });
        }
    }
    out
}

/// Debug ids and architectures contained in a native debug file. Used at upload validation.
pub(crate) fn inspect(path: &Path) -> Result<Vec<(String, String, bool)>, String> {
    let view = ByteView::open(path).map_err(|e| format!("cannot open: {e}"))?;
    let archive = Archive::parse(&view).map_err(|e| format!("not a supported debug file: {e}"))?;
    let mut out = Vec::new();
    for object in archive.objects() {
        let object = object.map_err(|e| format!("malformed object: {e}"))?;
        let usable = object.has_debug_info() || object.has_symbols();
        let id = match object.file_format() {
            // Android tombstones identify modules by GNU build id.
            FileFormat::Elf => object.code_id().map(|c| normalize_debug_id(c.as_str())),
            _ => Some(normalize_debug_id(&object.debug_id().uuid().simple().to_string())),
        };
        if let Some(id) = id.filter(|i| !i.is_empty() && i.bytes().any(|b| b != b'0')) {
            out.push((id, object.arch().name().to_string(), usable));
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simulator_app_is_not_a_system_image() {
        let app = "/Users/dev/Library/Developer/CoreSimulator/Devices/3A88/data/Containers/Bundle/Application/F679/MyApp.app/MyApp";
        let os = "/Library/Developer/CoreSimulator/Profiles/Runtimes/iOS 26.4.simruntime/Contents/Resources/RuntimeRoot/usr/lib/libc++.1.dylib";
        assert!(!is_system_image(Some(app)));
        assert!(is_system_image(Some(os)));
        assert!(is_system_image(Some("/usr/lib/system/libsystem_kernel.dylib")));
        assert!(!is_system_image(Some("/var/containers/Bundle/Application/X/MyApp.app/MyApp")));
    }

    #[test]
    fn swift_names_are_demangled() {
        assert_eq!(demangle_raw("$s8CrashLabAAO8crashNowyyFZTf4d_n"), "specialized static CrashLab.crashNow");
        assert_eq!(demangle_raw("main"), "main");
    }
}
