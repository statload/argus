//! Native report parsers → canonical exception shape.
//!
//! Collectors ship raw records; parsing lives here so a parser fix never needs an app release.
//! Unknown formats/versions are reported as `unsupported` (quarantined), never guessed at.

use argus_domain::derived::CrashInfo;
use argus_domain::wire::{DebugImage, ExceptionValue, Frame, Report, Stack, StackFormat};
use serde_json::Value;

use crate::Normalized;

/// KSCrash report schema major versions this parser was written and tested against.
const KSCRASH_SUPPORTED_MAJOR: u64 = 3;

pub fn parse(report: &Report) -> Normalized {
    match report.format.as_str() {
        "kscrash_json" => match &report.payload {
            Some(p) => kscrash(p),
            None => unsupported("kscrash_json report without payload"),
        },
        "argus_android_uncaught" => match &report.payload {
            Some(p) => android_uncaught(p),
            None => unsupported("argus_android_uncaught report without payload"),
        },
        "android_exit_info" => match &report.payload {
            Some(p) => android_exit_info(p),
            None => unsupported("android_exit_info report without payload"),
        },
        "android_tombstone_pb" => match &report.payload_b64 {
            Some(b64) => crate::tombstone::parse_b64(b64),
            None => unsupported("android_tombstone_pb report without payload_b64"),
        },
        other => unsupported(&format!("unknown report format {other:?}")),
    }
}

fn unsupported(why: &str) -> Normalized {
    Normalized { unsupported: Some(why.to_string()), ..Default::default() }
}

fn u64_of(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64().or_else(|| n.as_i64().map(|i| i as u64)),
        Value::String(s) => crate::parse_addr(s),
        _ => None,
    }
}

fn hex(v: u64) -> String {
    format!("0x{v:x}")
}

fn str_of<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str).filter(|s| !s.is_empty())
}

// ---------------------------------------------------------------------------------------------
// KSCrash
// ---------------------------------------------------------------------------------------------

fn macho_arch(cpu_type: u64, cpu_subtype: u64) -> Option<&'static str> {
    const ABI64: u64 = 0x0100_0000;
    let subtype = cpu_subtype & 0x00ff_ffff;
    Some(match cpu_type {
        t if t == (12 | ABI64) => {
            if subtype == 2 {
                "arm64e"
            } else {
                "arm64"
            }
        }
        12 => match subtype {
            9 => "armv7",
            11 => "armv7s",
            12 => "armv7k",
            _ => "arm",
        },
        t if t == (7 | ABI64) => "x86_64",
        7 => "x86",
        _ => return None,
    })
}

fn kscrash_version_major(report: &Value) -> Option<u64> {
    match report.get("report")?.get("version")? {
        Value::String(s) => s.split('.').next()?.parse().ok(),
        // Pre-3.x reports used {"major":2,"minor":0}; deliberately not treated as 3.x.
        Value::Object(o) => o.get("major")?.as_u64(),
        _ => None,
    }
}

fn kscrash(payload: &Value) -> Normalized {
    // A crash inside the crash handler produces an outer report that wraps the original,
    // possibly incomplete, report. The original is the crash the user actually hit.
    let (report, recrash) = match payload.get("recrash_report") {
        Some(inner) if inner.get("crash").is_some() => (inner, true),
        _ => (payload, false),
    };
    match kscrash_version_major(report).or_else(|| kscrash_version_major(payload)) {
        Some(KSCRASH_SUPPORTED_MAJOR) => {}
        Some(other) => return unsupported(&format!("KSCrash report schema major version {other} is not supported (expected {KSCRASH_SUPPORTED_MAJOR})")),
        None => return unsupported("KSCrash report has no readable report.version"),
    }
    let Some(crash) = report.get("crash") else {
        return unsupported("KSCrash report has no crash section (truncated report)");
    };
    let error = crash.get("error").cloned().unwrap_or(Value::Null);
    let error_type = str_of(&error, "type").unwrap_or("unknown");

    let images_json = report.get("binary_images").or_else(|| payload.get("binary_images")).and_then(Value::as_array);
    let debug_images: Vec<DebugImage> = images_json
        .map(|imgs| {
            imgs.iter()
                .filter_map(|img| {
                    let addr = img.get("image_addr").and_then(u64_of)?;
                    Some(DebugImage {
                        ty: Some("macho".into()),
                        uuid: str_of(img, "uuid").map(str::to_string),
                        build_id: None,
                        arch: macho_arch(img.get("cpu_type").and_then(u64_of).unwrap_or(0), img.get("cpu_subtype").and_then(u64_of).unwrap_or(0))
                            .map(str::to_string),
                        image_addr: Some(hex(addr)),
                        image_size: img.get("image_size").and_then(u64_of),
                        name: str_of(img, "name").map(str::to_string),
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let threads = crash.get("threads").and_then(Value::as_array);
    let crashed = threads.and_then(|t| t.iter().find(|th| th.get("crashed").and_then(Value::as_bool) == Some(true)));
    let frames: Vec<Frame> = crashed
        .and_then(|t| t.get("backtrace")?.get("contents")?.as_array())
        .map(|contents| {
            contents
                .iter()
                .filter_map(|f| {
                    let instr = f.get("instruction_addr").and_then(u64_of)?;
                    let object_addr = f.get("object_addr").and_then(u64_of);
                    let image = object_addr.and_then(|oa| debug_images.iter().find(|i| i.image_addr.as_deref() == Some(hex(oa).as_str())));
                    Some(Frame {
                        function: str_of(f, "symbol_name").map(str::to_string),
                        instruction_addr: Some(hex(instr)),
                        image_addr: object_addr.map(hex),
                        image_uuid: image.and_then(|i| i.uuid.clone()),
                        symbol_addr: f.get("symbol_addr").and_then(u64_of).map(hex),
                        package: str_of(f, "object_name").map(str::to_string),
                        ..Default::default()
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mach = error.get("mach");
    let signal = error.get("signal");
    let mach_name = mach.and_then(|m| str_of(m, "exception_name"));
    let mach_code = mach.and_then(|m| str_of(m, "code_name"));
    let signal_name = signal.and_then(|s| str_of(s, "name"));
    let address = error.get("address").and_then(u64_of);

    let (ty, message) = match error_type {
        "nsexception" => {
            let ns = error.get("nsexception");
            (
                ns.and_then(|n| str_of(n, "name")).unwrap_or("NSException").to_string(),
                ns.and_then(|n| str_of(n, "reason")).or_else(|| str_of(&error, "reason")).map(str::to_string),
            )
        }
        "cpp_exception" => {
            (error.get("cpp_exception").and_then(|c| str_of(c, "name")).unwrap_or("C++ exception").to_string(), str_of(&error, "reason").map(str::to_string))
        }
        "user" => {
            (error.get("user_reported").and_then(|u| str_of(u, "name")).unwrap_or("UserReported").to_string(), str_of(&error, "reason").map(str::to_string))
        }
        _ => {
            let ty = mach_name.or(signal_name).unwrap_or(error_type).to_string();
            let mut msg = String::new();
            if let Some(code) = mach_code.or_else(|| signal.and_then(|s| str_of(s, "code_name"))) {
                msg.push_str(code);
            }
            if let Some(a) = address {
                if !msg.is_empty() {
                    msg.push(' ');
                }
                msg.push_str(&format!("at {}", hex(a)));
            }
            (ty, str_of(&error, "reason").map(str::to_string).or((!msg.is_empty()).then_some(msg)))
        }
    };

    let classification = match error_type {
        "mach" | "signal" | "nsexception" | "cpp_exception" | "deadlock" | "user" => "crash",
        // Estimates and diagnostics (memory termination guess, hang, profile) are not provable crashes.
        _ => "observation",
    };
    let thread = crashed.and_then(|t| {
        let idx = t.get("index").and_then(Value::as_u64)?;
        Some(match str_of(t, "name").or_else(|| str_of(t, "dispatch_queue")) {
            Some(name) => format!("{idx} ({name})"),
            None => idx.to_string(),
        })
    });

    let mut n = Normalized {
        exceptions: vec![ExceptionValue { ty: Some(ty), message, stack: Some(Stack { format: StackFormat::Native, premapped: false, frames, raw: None }) }],
        debug_images,
        crash: Some(CrashInfo {
            signal: signal_name.or(mach_name).map(str::to_string),
            code: mach_code.map(str::to_string),
            address: address.map(hex),
            thread,
            classification: classification.into(),
            exit_reason: None,
            exit_kind: (classification == "crash").then(|| "crash".into()),
            evidence: Some("in_process_handler".into()),
            stack_unavailable: None,
        }),
        unsupported: None,
        main_image: report.get("system").or_else(|| payload.get("system")).and_then(|s| str_of(s, "CFBundleExecutable")).map(str::to_string),
        // KSCrash records raw return addresses.
        caller_addresses_adjusted: false,
    };
    if recrash && let Some(c) = &mut n.crash {
        c.code = Some(match &c.code {
            Some(code) => format!("{code} (recrash: handler crashed, original report used)"),
            None => "recrash: handler crashed, original report used".into(),
        });
    }
    n
}

// ---------------------------------------------------------------------------------------------
// Android
// ---------------------------------------------------------------------------------------------

fn android_uncaught(payload: &Value) -> Normalized {
    let Some(list) = payload.get("exceptions").and_then(Value::as_array).filter(|l| !l.is_empty()) else {
        return unsupported("argus_android_uncaught payload has no exceptions");
    };
    let exceptions = list
        .iter()
        .map(|e| ExceptionValue {
            ty: str_of(e, "class").map(str::to_string),
            message: str_of(e, "message").map(str::to_string),
            stack: Some(Stack {
                format: StackFormat::Java,
                premapped: false,
                raw: None,
                frames: e
                    .get("frames")
                    .and_then(Value::as_array)
                    .map(|frames| {
                        frames
                            .iter()
                            .map(|f| Frame {
                                module: str_of(f, "class").map(str::to_string),
                                function: str_of(f, "method").map(str::to_string),
                                file: str_of(f, "file").map(str::to_string),
                                line: f.get("line").and_then(Value::as_i64).filter(|l| *l > 0).map(|l| l as u32),
                                ..Default::default()
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
            }),
        })
        .collect();
    Normalized {
        exceptions,
        crash: Some(CrashInfo {
            thread: payload.get("thread").and_then(|t| str_of(t, "name")).map(str::to_string),
            classification: "crash".into(),
            exit_kind: Some("crash".into()),
            evidence: Some("in_process_handler".into()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn android_exit_info(payload: &Value) -> Normalized {
    let reason = str_of(payload, "reason").unwrap_or("UNKNOWN").to_string();
    // Either the uncaught-handler record or a shipped tombstone already represents this crash.
    let matched = ["matched_uncaught_event_id", "matched_event_id"].iter().any(|k| payload.get(*k).is_some_and(|v| !v.is_null()));
    // The module found a plausible but unprovable twin (wire-v1 §5 `match_uncertain`): an
    // observation as well — a crash is never counted twice on a guess.
    let matched = matched || payload.get("match_uncertain").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    // Only exits the OS itself labels as crash/ANR count; kills (low memory, user stop, package
    // update …) are observations. An exit record proven to be the crash our handler already
    // captured is an observation too, so one crash never becomes two occurrences.
    let classification = match reason.as_str() {
        _ if matched => "observation",
        "CRASH" | "CRASH_NATIVE" => "crash",
        "ANR" => "anr",
        _ => "observation",
    };
    let description = str_of(payload, "description").map(str::to_string);
    let has_trace = payload.get("trace_text").and_then(Value::as_str).is_some_and(|t| !t.is_empty());
    let stack_unavailable = match reason.as_str() {
        "ANR" if has_trace => "ANR: the OS attached its thread dump (payload trace_text); it is shown as text, not as resolved frames",
        "ANR" => "ANR: the OS attached no thread dump to this exit record",
        "CRASH" => "the OS exit record carries no stack (the uncaught-exception record of this crash was not available)",
        "CRASH_NATIVE" => "the OS exit record carries no stack (no tombstone was available: API < 31, or it could not be read)",
        "LOW_MEMORY" | "EXCESSIVE_RESOURCE_USAGE" | "SIGNALED" | "USER_REQUESTED" | "USER_STOPPED" | "EXIT_SELF" | "PACKAGE_UPDATED" => {
            "the process was ended from outside or by itself; there is no crashing thread and no stack"
        }
        _ => "the OS exit record carries no stack",
    };
    Normalized {
        exceptions: vec![ExceptionValue { ty: Some(format!("ApplicationExit.{reason}")), message: description, stack: None }],
        crash: Some(CrashInfo {
            signal: payload.get("status").and_then(Value::as_i64).filter(|s| *s != 0 && reason == "CRASH_NATIVE").map(|s| format!("signal {s}")),
            classification: classification.into(),
            exit_kind: Some(exit_kind_of(&reason).into()),
            evidence: Some("os_exit_record".into()),
            stack_unavailable: Some(stack_unavailable.into()),
            exit_reason: Some(reason),
            ..Default::default()
        }),
        ..Default::default()
    }
}

/// `ApplicationExitInfo.REASON_*` → the platform-neutral `exit_kind` (see `CrashInfo`).
fn exit_kind_of(reason: &str) -> &'static str {
    match reason {
        "CRASH" | "CRASH_NATIVE" => "crash",
        "ANR" => "anr",
        "LOW_MEMORY" => "low_memory_kill",
        "EXCESSIVE_RESOURCE_USAGE" | "FREEZER" => "resource_kill",
        "SIGNALED" => "signal_kill",
        "INITIALIZATION_FAILURE" => "initialization_failure",
        "USER_REQUESTED" | "USER_STOPPED" => "user_stop",
        "EXIT_SELF" => "self_exit",
        "PACKAGE_UPDATED" | "PACKAGE_STATE_CHANGE" => "package_update",
        _ => "other_kill",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn report(format: &str, payload: Value) -> Report {
        Report { format: format.into(), version: None, payload: Some(payload), payload_b64: None }
    }

    fn ks() -> Value {
        json!({
            "report": {"id": "R1", "version": "3.9.0", "type": "standard"},
            "system": {"CFBundleExecutable": "MyApp"},
            "binary_images": [
                {"cpu_type": 16777228u64, "cpu_subtype": 0, "image_addr": 4_300_000_000u64, "image_size": 65536,
                 "name": "/var/containers/Bundle/Application/X/MyApp.app/MyApp", "uuid": "E5B0A378-2F3D-3B6C-9D8E-0123456789AB"},
                {"cpu_type": 16777228u64, "cpu_subtype": 2147483650u64, "image_addr": 6_900_000_000u64, "image_size": 4096,
                 "name": "/usr/lib/system/libsystem_kernel.dylib", "uuid": "AAAAAAAA-0000-0000-0000-000000000001"}
            ],
            "crash": {
                "error": {"type": "mach", "address": 16,
                          "mach": {"exception_name": "EXC_BAD_ACCESS", "code_name": "KERN_INVALID_ADDRESS"},
                          "signal": {"name": "SIGSEGV"}},
                "threads": [
                    {"index": 0, "crashed": false, "backtrace": {"contents": []}},
                    {"index": 3, "crashed": true, "dispatch_queue": "com.apple.main-thread", "backtrace": {"contents": [
                        {"instruction_addr": 4_300_001_000u64, "object_addr": 4_300_000_000u64, "object_name": "MyApp", "symbol_addr": 4_300_000_900u64, "symbol_name": "crashNow"},
                        {"instruction_addr": 6_900_000_100u64, "object_addr": 6_900_000_000u64, "object_name": "libsystem_kernel.dylib", "symbol_name": "mach_msg_trap"}
                    ]}}
                ]
            }
        })
    }

    #[test]
    fn kscrash_basic() {
        let n = parse(&report("kscrash_json", ks()));
        assert!(n.unsupported.is_none());
        assert_eq!(n.main_image.as_deref(), Some("MyApp"));
        assert_eq!(n.debug_images.len(), 2);
        assert_eq!(n.debug_images[0].arch.as_deref(), Some("arm64"));
        assert_eq!(n.debug_images[1].arch.as_deref(), Some("arm64e"));
        let e = &n.exceptions[0];
        assert_eq!(e.ty.as_deref(), Some("EXC_BAD_ACCESS"));
        assert_eq!(e.message.as_deref(), Some("KERN_INVALID_ADDRESS at 0x10"));
        let frames = &e.stack.as_ref().unwrap().frames;
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].instruction_addr.as_deref(), Some("0x1004ccee8"));
        assert_eq!(frames[0].image_uuid.as_deref(), Some("E5B0A378-2F3D-3B6C-9D8E-0123456789AB"));
        let c = n.crash.unwrap();
        assert_eq!(c.classification, "crash");
        assert_eq!(c.thread.as_deref(), Some("3 (com.apple.main-thread)"));
    }

    #[test]
    fn kscrash_version_gate_and_truncation() {
        let mut v = ks();
        v["report"]["version"] = json!({"major": 2, "minor": 0});
        assert!(parse(&report("kscrash_json", v)).unsupported.is_some());
        let mut v = ks();
        v["report"]["version"] = json!("4.0.0");
        assert!(parse(&report("kscrash_json", v)).unsupported.is_some());
        let mut v = ks();
        v.as_object_mut().unwrap().remove("crash");
        assert!(parse(&report("kscrash_json", v)).unsupported.is_some());
        // Missing images: frames survive, they just cannot be tied to a debug id.
        let mut v = ks();
        v.as_object_mut().unwrap().remove("binary_images");
        let n = parse(&report("kscrash_json", v));
        assert!(n.unsupported.is_none());
        assert!(n.exceptions[0].stack.as_ref().unwrap().frames[0].image_uuid.is_none());
    }

    #[test]
    fn kscrash_recrash_uses_original() {
        let outer = json!({"report": {"version": "3.9.0"}, "crash": {"error": {"type": "signal", "signal": {"name": "SIGABRT"}}, "threads": []}, "recrash_report": ks()});
        let n = parse(&report("kscrash_json", outer));
        assert_eq!(n.exceptions[0].ty.as_deref(), Some("EXC_BAD_ACCESS"));
        assert!(n.crash.unwrap().code.unwrap().contains("recrash"));
    }

    #[test]
    fn kscrash_nsexception() {
        let mut v = ks();
        v["crash"]["error"] = json!({"type": "nsexception", "nsexception": {"name": "NSInvalidArgumentException", "reason": "unrecognized selector"}, "signal": {"name": "SIGABRT"}});
        let n = parse(&report("kscrash_json", v));
        assert_eq!(n.exceptions[0].ty.as_deref(), Some("NSInvalidArgumentException"));
        assert_eq!(n.exceptions[0].message.as_deref(), Some("unrecognized selector"));
    }

    #[test]
    fn android_uncaught_chain() {
        let n = parse(&report(
            "argus_android_uncaught",
            json!({
                "thread": {"name": "main", "id": 2},
                "exceptions": [
                    {"class": "java.lang.RuntimeException", "message": "wrap", "frames": [{"class": "a.b", "method": "c", "file": "SourceFile", "line": 12}]},
                    {"class": "a.d", "message": "root", "frames": [{"class": "a.e", "method": "f", "file": "SourceFile", "line": -2}]}
                ]
            }),
        ));
        assert_eq!(n.exceptions.len(), 2);
        let f = &n.exceptions[0].stack.as_ref().unwrap().frames[0];
        assert_eq!((f.module.as_deref(), f.function.as_deref(), f.line), (Some("a.b"), Some("c"), Some(12)));
        assert_eq!(n.exceptions[1].stack.as_ref().unwrap().frames[0].line, None);
        assert_eq!(n.crash.unwrap().classification, "crash");
    }

    #[test]
    fn exit_info_classification() {
        let cls = |payload: Value| parse(&report("android_exit_info", payload)).crash.unwrap().classification;
        assert_eq!(cls(json!({"reason": "CRASH_NATIVE", "status": 11})), "crash");
        assert_eq!(cls(json!({"reason": "ANR"})), "anr");
        assert_eq!(cls(json!({"reason": "LOW_MEMORY"})), "observation");
        assert_eq!(cls(json!({"reason": "USER_REQUESTED"})), "observation");
        // Same crash already captured by the uncaught handler: must not count twice.
        assert_eq!(cls(json!({"reason": "CRASH", "matched_uncaught_event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f"})), "observation");
        // Exit record whose tombstone is shipped as its own crash event.
        assert_eq!(cls(json!({"reason": "CRASH_NATIVE", "matched_event_id": "0193b2c4-7e1a-7c3e-9d2f-0a1b2c3d4e5f"})), "observation");
        // Plausibly the captured crash, not provably (the exit came after the strict window, as when
        // a phone's "app has stopped" dialog keeps the process alive): never a second crash.
        assert_eq!(cls(json!({"reason": "CRASH", "matched_uncaught_event_id": null, "match_uncertain": "outside_strict_time_window"})), "observation");
        assert_eq!(cls(json!({"reason": "CRASH", "match_uncertain": ""})), "crash");
    }

    #[test]
    fn every_exit_says_what_it_rests_on_and_why_it_has_no_stack() {
        let info = |payload: Value| parse(&report("android_exit_info", payload)).crash.unwrap();
        for (reason, kind) in [
            ("CRASH", "crash"),
            ("ANR", "anr"),
            ("LOW_MEMORY", "low_memory_kill"),
            ("SIGNALED", "signal_kill"),
            ("USER_REQUESTED", "user_stop"),
            ("EXIT_SELF", "self_exit"),
            ("PACKAGE_UPDATED", "package_update"),
            ("EXCESSIVE_RESOURCE_USAGE", "resource_kill"),
            ("PERMISSION_CHANGE", "other_kill"),
        ] {
            let c = info(json!({ "reason": reason }));
            assert_eq!(c.exit_kind.as_deref(), Some(kind), "{reason}");
            assert_eq!(c.evidence.as_deref(), Some("os_exit_record"), "{reason}");
            assert!(c.stack_unavailable.is_some(), "{reason}: an exit record never has a stack");
        }
        assert!(info(json!({"reason": "ANR", "trace_text": "\"main\" prio=5 tid=1 Sleeping"})).stack_unavailable.unwrap().contains("thread dump"));
        let ks = parse(&report("kscrash_json", ks())).crash.unwrap();
        assert_eq!((ks.exit_kind.as_deref(), ks.evidence.as_deref(), ks.stack_unavailable), (Some("crash"), Some("in_process_handler"), None));
        let java = parse(&report("argus_android_uncaught", json!({"exceptions": [{"class": "a.B", "frames": []}]}))).crash.unwrap();
        assert_eq!((java.exit_kind.as_deref(), java.evidence.as_deref()), (Some("crash"), Some("in_process_handler")));
    }

    #[test]
    fn unknown_formats_are_explicit() {
        assert!(parse(&report("minidump", json!({}))).unsupported.is_some());
        assert!(parse(&Report { format: "android_tombstone_pb".into(), version: None, payload: None, payload_b64: None }).unsupported.is_some());
    }
}
