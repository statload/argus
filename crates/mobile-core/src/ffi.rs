//! The C ABI (`include/argus_core.h`). The only module, with `jni.rs`, that contains `unsafe`:
//! it turns `(pointer, length)` pairs into slices and hands owned buffers to the caller. All
//! logic, locking and panic containment is in `api.rs`.
//!
//! Memory ownership:
//!   * inputs are borrowed for the duration of the call and never retained;
//!   * an output buffer is allocated here and owned by the caller, who returns it with
//!     `argus_core_buffer_free` exactly once (a zeroed buffer may be freed any number of times);
//!   * `out` may be NULL when the caller does not want the output.
//!
//! No function unwinds into the caller, and none may be called from a signal handler: they
//! allocate and take locks (ADR 0009 — crash capture itself stays outside Rust).
#![allow(unsafe_code)]

use std::mem::ManuallyDrop;

use crate::api;
use crate::ops::{Failure, MAX_INPUT_BYTES, Status};

/// Bytes allocated by the core. `ptr` is NULL when there is no output.
#[repr(C)]
pub struct ArgusCoreBuffer {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
}

const EMPTY: ArgusCoreBuffer = ArgusCoreBuffer { ptr: std::ptr::null_mut(), len: 0, cap: 0 };

/// # Safety
/// `out` is NULL or points to writable memory for one `ArgusCoreBuffer`.
unsafe fn reset(out: *mut ArgusCoreBuffer) {
    if !out.is_null() {
        // SAFETY: non-null and writable per the contract above; no previous value is read.
        unsafe { out.write(EMPTY) };
    }
}

/// # Safety
/// As `reset`.
unsafe fn give(out: *mut ArgusCoreBuffer, text: String) {
    if out.is_null() || text.is_empty() {
        return;
    }
    let mut bytes = ManuallyDrop::new(text.into_bytes());
    let buffer = ArgusCoreBuffer { ptr: bytes.as_mut_ptr(), len: bytes.len(), cap: bytes.capacity() };
    // SAFETY: as in `reset`. Ownership of the allocation moves to the caller until
    // `argus_core_buffer_free`.
    unsafe { out.write(buffer) };
}

/// # Safety
/// `ptr` is NULL (with any `len`: reported as an error unless `len` is 0) or points to `len`
/// readable bytes that stay unchanged for the duration of the call.
unsafe fn borrow<'a>(ptr: *const u8, len: usize) -> Result<&'a [u8], Failure> {
    if len == 0 {
        return Ok(&[]);
    }
    if ptr.is_null() {
        return Err(Failure::new(Status::InvalidArgument, "input pointer is NULL"));
    }
    if len > MAX_INPUT_BYTES {
        // Refused before a slice is formed, so an absurd length is never trusted.
        return Err(Failure::new(Status::InputTooLarge, "request larger than 2 MiB"));
    }
    // SAFETY: non-null, `len` bytes readable per the contract, and `len` is far below isize::MAX.
    Ok(unsafe { std::slice::from_raw_parts(ptr, len) })
}

/// Version of this ABI. A caller built against another major value must not use the library.
#[unsafe(no_mangle)]
pub extern "C" fn argus_core_abi_version() -> u32 {
    crate::ABI_VERSION
}

/// Runs a stateless operation (`ARGUS_OP_SCRUB_EVENT`, …). Returns an `ARGUS_*` status; `out`
/// receives the JSON response, or `{"error": …}` on failure.
///
/// # Safety
/// `input` / `input_len` as described for `borrow`; `out` is NULL or valid for one write.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn argus_core_invoke(operation: u32, input: *const u8, input_len: usize, out: *mut ArgusCoreBuffer) -> i32 {
    // SAFETY: forwarded caller contract.
    unsafe {
        reset(out);
        let (status, text) = match borrow(input, input_len) {
            Ok(bytes) => api::invoke(operation, bytes),
            Err(f) => (f.status, f.to_json()),
        };
        give(out, text);
        status as i32
    }
}

/// Opens a core from a JSON config. On success `*out_handle` is a non-zero handle.
///
/// # Safety
/// `config` / `config_len` as described for `borrow`; `out_handle` and `out` are NULL or valid
/// for one write each.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn argus_core_open(config: *const u8, config_len: usize, out_handle: *mut u64, out: *mut ArgusCoreBuffer) -> i32 {
    // SAFETY: forwarded caller contract.
    unsafe {
        reset(out);
        if out_handle.is_null() {
            let f = Failure::new(Status::InvalidArgument, "out_handle is NULL");
            give(out, f.to_json());
            return f.status as i32;
        }
        out_handle.write(0);
        let (status, handle, text) = match borrow(config, config_len) {
            Ok(bytes) => api::open(bytes),
            Err(f) => (f.status, 0, f.to_json()),
        };
        out_handle.write(handle);
        give(out, text);
        status as i32
    }
}

/// Runs an operation on an open core.
///
/// # Safety
/// As `argus_core_invoke`. `handle` may be any value.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn argus_core_call(handle: u64, operation: u32, input: *const u8, input_len: usize, out: *mut ArgusCoreBuffer) -> i32 {
    // SAFETY: forwarded caller contract.
    unsafe {
        reset(out);
        let (status, text) = match borrow(input, input_len) {
            Ok(bytes) => api::call(handle, operation, bytes),
            Err(f) => (f.status, f.to_json()),
        };
        give(out, text);
        status as i32
    }
}

/// Closes a handle. Safe with any value; closing twice answers `ARGUS_INVALID_HANDLE`.
#[unsafe(no_mangle)]
pub extern "C" fn argus_core_close(handle: u64) -> i32 {
    api::close(handle) as i32
}

/// Returns a buffer received from this library.
///
/// # Safety
/// `buffer` is exactly a value written by this library that has not been freed, or has a NULL
/// `ptr`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn argus_core_buffer_free(buffer: ArgusCoreBuffer) {
    if buffer.ptr.is_null() {
        return;
    }
    // SAFETY: `ptr`, `len` and `cap` are those of the `Vec<u8>` leaked in `give`.
    drop(unsafe { Vec::from_raw_parts(buffer.ptr, buffer.len, buffer.cap) });
}
