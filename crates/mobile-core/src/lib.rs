//! Argus mobile core (ADR 0009): ONE implementation of what must not drift between the
//! TypeScript SDK and the native modules — scrubbing, event fitting and limits, the durable queue
//! (order, TTL, size cap, drop priority, upsert by event id), batch building and delivery state
//! (backoff, circuit breaker, per-event results).
//!
//! It deliberately does not capture crashes (KSCrash / the Java handler do; nothing here may run
//! in a signal handler), perform network I/O, or own a clock, a timer or a random source — the
//! platform passes those in, which is also what makes every decision replayable in tests.
//!
//! The reference behaviour is the TypeScript SDK (`packages/sdk-core`). `fixtures/conformance` is
//! generated from it and replayed here (`tests/conformance.rs`) and in the SDK's own test suites.
//!
//! `unsafe` exists only in `ffi.rs` and `jni.rs`; every other module forbids it.
#![deny(unsafe_code)]

pub mod api;
pub mod batch;
pub mod crash;
pub mod delivery;
pub mod ffi;
pub mod fit;
#[cfg(target_os = "android")]
pub mod jni;
pub mod json;
pub mod limits;
pub mod ops;
pub mod queue;
pub mod scrub;
/// The value shapes the scrubber shares with the server (`crates/scrub-shapes`, ADR 0031).
pub use argus_scrub_shapes::shapes;
pub mod text;
pub mod time;

/// Version of the C ABI and of the JSON request/response shapes behind it.
pub const ABI_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    /// The promise in the crate docs, checked: `unsafe` can only be written in the two boundary
    /// modules, and the C header declares the same numbers as the Rust side.
    #[test]
    fn unsafe_is_confined_and_the_header_matches() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut checked = 0;
        for entry in std::fs::read_dir(&src).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_str().unwrap().to_owned();
            let text = std::fs::read_to_string(&path).unwrap();
            match name.as_str() {
                "lib.rs" => assert!(text.contains("#![deny(unsafe_code)]")),
                "ffi.rs" | "jni.rs" => assert!(text.contains("#![allow(unsafe_code)]")),
                _ => assert!(text.contains("#![forbid(unsafe_code)]"), "{name} does not forbid unsafe code"),
            }
            checked += 1;
        }
        assert!(checked >= 14);

        let header = std::fs::read_to_string(src.join("../include/ArgusCoreFFI/argus_core.h")).unwrap();
        let defined = |name: &str| -> u32 {
            let line = header.lines().find(|l| l.split_whitespace().nth(1) == Some(name)).unwrap_or_else(|| panic!("{name} is not in the header"));
            line.split_whitespace().nth(2).unwrap().trim_end_matches('u').parse().unwrap()
        };
        use crate::ops::{Status, op};
        assert_eq!(defined("ARGUS_CORE_ABI_VERSION"), crate::ABI_VERSION);
        for (name, value) in [
            ("ARGUS_OK", Status::Ok),
            ("ARGUS_INVALID_ARGUMENT", Status::InvalidArgument),
            ("ARGUS_INVALID_UTF8", Status::InvalidUtf8),
            ("ARGUS_INVALID_JSON", Status::InvalidJson),
            ("ARGUS_INVALID_EVENT", Status::InvalidEvent),
            ("ARGUS_INVALID_HANDLE", Status::InvalidHandle),
            ("ARGUS_IO", Status::Io),
            ("ARGUS_BUSY", Status::Busy),
            ("ARGUS_INPUT_TOO_LARGE", Status::InputTooLarge),
            ("ARGUS_POISONED", Status::Poisoned),
            ("ARGUS_PANIC", Status::Panic),
        ] {
            assert_eq!(defined(name), value as u32, "{name}");
        }
        for (name, value) in [
            ("ARGUS_OP_SCRUB_EVENT", op::SCRUB_EVENT),
            ("ARGUS_OP_FIT_EVENT", op::FIT_EVENT),
            ("ARGUS_OP_CRASH_EVENT", op::CRASH_EVENT),
            ("ARGUS_OP_BUILD_BATCH", op::BUILD_BATCH),
            ("ARGUS_OP_SELF_TEST_PANIC", op::SELF_TEST_PANIC),
            ("ARGUS_OP_ENQUEUE_EVENT", op::ENQUEUE_EVENT),
            ("ARGUS_OP_ENQUEUE_CRASH_REPORT", op::ENQUEUE_CRASH_REPORT),
            ("ARGUS_OP_QUEUE_PUT", op::QUEUE_PUT),
            ("ARGUS_OP_QUEUE_PEEK", op::QUEUE_PEEK),
            ("ARGUS_OP_QUEUE_REMOVE", op::QUEUE_REMOVE),
            ("ARGUS_OP_QUEUE_SIZE", op::QUEUE_SIZE),
            ("ARGUS_OP_QUEUE_PRUNE", op::QUEUE_PRUNE),
            ("ARGUS_OP_FLUSH_NEXT", op::FLUSH_NEXT),
            ("ARGUS_OP_FLUSH_RESULT", op::FLUSH_RESULT),
            ("ARGUS_OP_NOTIFY_ONLINE", op::NOTIFY_ONLINE),
            ("ARGUS_OP_HEALTH", op::HEALTH),
        ] {
            assert_eq!(defined(name), value, "{name}");
        }
        assert_eq!(op::STATELESS.len() + op::STATEFUL.len(), 15);
    }
}
