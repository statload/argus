//! The safe half of the foreign interface: handles, locking and panic containment.
//!
//! A handle is an integer looked up in a registry, not a pointer. Any value is therefore safe to
//! pass: one that was never opened, or was closed, answers `InvalidHandle` instead of being
//! dereferenced. Handles are never reused within a process.
//!
//! Threading: every function may be called from any thread. Calls on one handle are serialized by
//! its lock and block for the duration of the file I/O — callers keep them off the UI thread. A
//! panic never crosses this module: it becomes `Status::Panic`, and the handle it happened on
//! answers `Status::Poisoned` from then on (its lock is poisoned), so a half-applied change is
//! never built upon.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use crate::ops::{self, Core, Failure, Status};

static REGISTRY: LazyLock<Mutex<HashMap<u64, Arc<Mutex<Core>>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT_HANDLE: AtomicU64 = AtomicU64::new(1);

fn contain(f: impl FnOnce() -> Result<String, Failure>) -> (Status, String) {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(Ok(out)) => (Status::Ok, out),
        Ok(Err(failure)) => (failure.status, failure.to_json()),
        Err(_) => (Status::Panic, Failure::new(Status::Panic, "internal error").to_json()),
    }
}

/// Opens a core. Returns the handle (0 on failure) and, on failure, `{"error": …}`.
pub fn open(config: &[u8]) -> (Status, u64, String) {
    let mut handle = 0;
    let (status, out) = contain(|| {
        let core = Core::open(config)?;
        handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
        // The registry holds plain map operations only; a poisoned lock still guards a valid map.
        REGISTRY.lock().unwrap_or_else(PoisonError::into_inner).insert(handle, Arc::new(Mutex::new(core)));
        Ok("{}".to_owned())
    });
    (status, if status == Status::Ok { handle } else { 0 }, out)
}

pub fn call(handle: u64, operation: u32, input: &[u8]) -> (Status, String) {
    contain(|| {
        let core = REGISTRY.lock().unwrap_or_else(PoisonError::into_inner).get(&handle).cloned();
        let Some(core) = core else {
            return Err(Failure::new(Status::InvalidHandle, "unknown or closed handle"));
        };
        let Ok(mut core) = core.lock() else {
            return Err(Failure::new(Status::Poisoned, "an earlier call on this handle failed internally"));
        };
        core.call(operation, input)
    })
}

pub fn invoke(operation: u32, input: &[u8]) -> (Status, String) {
    contain(|| ops::invoke(operation, input))
}

/// Closes a handle: the queue file is released once no call is in flight on it.
pub fn close(handle: u64) -> Status {
    let (status, _) = contain(|| match REGISTRY.lock().unwrap_or_else(PoisonError::into_inner).remove(&handle) {
        Some(_) => Ok(String::new()),
        None => Err(Failure::new(Status::InvalidHandle, "unknown or closed handle")),
    });
    status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_are_checked_not_dereferenced() {
        assert_eq!(call(0, ops::op::QUEUE_SIZE, b"{}").0, Status::InvalidHandle);
        assert_eq!(call(u64::MAX, ops::op::QUEUE_SIZE, b"{}").0, Status::InvalidHandle);
        assert_eq!(close(123_456_789), Status::InvalidHandle);
        let (status, handle, _) = open(br#"{"sdk":{"name":"t","version":"0"}}"#);
        assert_eq!(status, Status::Ok);
        assert_ne!(handle, 0);
        assert_eq!(call(handle, ops::op::QUEUE_SIZE, b"{}"), (Status::Ok, r#"{"count":0,"bytes":0}"#.to_owned()));
        assert_eq!(close(handle), Status::Ok);
        // Use after close and double close are errors, not undefined behaviour.
        assert_eq!(call(handle, ops::op::QUEUE_SIZE, b"{}").0, Status::InvalidHandle);
        assert_eq!(close(handle), Status::InvalidHandle);
    }

    #[test]
    fn a_panic_is_contained_and_poisons_only_its_handle() {
        let (status, out) = invoke(ops::op::SELF_TEST_PANIC, b"{}");
        assert_eq!(status, Status::Panic);
        assert_eq!(out, r#"{"error":"internal error"}"#);

        let (_, broken, _) = open(br#"{"sdk":{"name":"t","version":"0"}}"#);
        let (_, healthy, _) = open(br#"{"sdk":{"name":"t","version":"0"}}"#);
        let core = REGISTRY.lock().unwrap().get(&broken).cloned().unwrap();
        // What a panic inside an operation leaves behind: the handle's lock, poisoned.
        let _ = std::thread::spawn(move || {
            let _guard = core.lock().unwrap();
            panic!("deliberate test panic while holding the handle");
        })
        .join();
        assert_eq!(call(broken, ops::op::QUEUE_SIZE, b"{}").0, Status::Poisoned);
        assert_eq!(call(healthy, ops::op::QUEUE_SIZE, b"{}").0, Status::Ok);
        assert_eq!(close(broken), Status::Ok);
        assert_eq!(close(healthy), Status::Ok);
    }

    #[test]
    fn failures_carry_a_message() {
        let (status, handle, out) = open(b"{}");
        assert_eq!((status, handle), (Status::InvalidArgument, 0));
        assert_eq!(out, r#"{"error":"`sdk` must be {name, version}"}"#);
        assert_eq!(invoke(999, b"{}").0, Status::InvalidArgument);
        assert_eq!(invoke(ops::op::SCRUB_EVENT, b"\xff").0, Status::InvalidUtf8);
        assert_eq!(invoke(ops::op::SCRUB_EVENT, b"{").0, Status::InvalidJson);
        assert_eq!(invoke(ops::op::SCRUB_EVENT, br#"{"event":[]}"#).0, Status::InvalidEvent);
    }
}
