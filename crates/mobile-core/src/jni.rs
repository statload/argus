//! JNI shim for `dev.argus.observability.core.NativeCore` (Android only).
//!
//! Kotlin cannot call a C ABI directly, so the same four entry points are exported once more with
//! JNI signatures. Everything travels as `byte[]`; a result is
//! `status:i32le [handle:u64le — open only] payload`, so no JNI exception is ever raised and no
//! Java object other than the result array is created. A `null` result means the VM could not
//! allocate that array.
#![allow(unsafe_code)]

use jni_sys::{JNIEnv, jbyte, jbyteArray, jclass, jint, jlong};

use crate::api;
use crate::ops::{Failure, MAX_INPUT_BYTES, Status};

/// # Safety
/// `env` is the JNIEnv of the calling thread and `array` a valid `byte[]` reference or null.
unsafe fn read(env: *mut JNIEnv, array: jbyteArray) -> Result<Vec<u8>, Failure> {
    if array.is_null() {
        return Ok(Vec::new());
    }
    // SAFETY: `env` is valid per the contract; the function table is fully populated by the VM,
    // and a missing entry is reported instead of being called.
    unsafe {
        let (Some(length), Some(region)) = ((**env).GetArrayLength, (**env).GetByteArrayRegion) else {
            return Err(Failure::new(Status::InvalidArgument, "JNI function table is incomplete"));
        };
        let len = length(env, array);
        if len < 0 || len as usize > MAX_INPUT_BYTES {
            return Err(Failure::new(Status::InputTooLarge, "request larger than 2 MiB"));
        }
        let mut bytes = vec![0u8; len as usize];
        // Copies out of the Java heap: nothing is pinned and the array may move afterwards.
        region(env, array, 0, len, bytes.as_mut_ptr().cast::<jbyte>());
        Ok(bytes)
    }
}

/// # Safety
/// As `read`.
unsafe fn reply(env: *mut JNIEnv, status: Status, handle: Option<u64>, payload: &str) -> jbyteArray {
    let mut out = Vec::with_capacity(12 + payload.len());
    out.extend_from_slice(&(status as i32).to_le_bytes());
    if let Some(handle) = handle {
        out.extend_from_slice(&handle.to_le_bytes());
    }
    out.extend_from_slice(payload.as_bytes());
    // SAFETY: `env` is valid; `out` outlives the copy into the new array.
    unsafe {
        let (Some(new_array), Some(set_region)) = ((**env).NewByteArray, (**env).SetByteArrayRegion) else {
            return std::ptr::null_mut();
        };
        let Ok(len) = jint::try_from(out.len()) else {
            return std::ptr::null_mut();
        };
        let array = new_array(env, len);
        if !array.is_null() {
            set_region(env, array, 0, len, out.as_ptr().cast::<jbyte>());
        }
        array
    }
}

/// `external fun nativeOpen(config: ByteArray): ByteArray?`
///
/// # Safety
/// Called by the JVM with a valid `env`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_argus_observability_core_NativeCore_nativeOpen(env: *mut JNIEnv, _class: jclass, config: jbyteArray) -> jbyteArray {
    // SAFETY: forwarded JVM contract.
    unsafe {
        match read(env, config) {
            Ok(bytes) => {
                let (status, handle, text) = api::open(&bytes);
                reply(env, status, Some(handle), &text)
            }
            Err(f) => reply(env, f.status, Some(0), &f.to_json()),
        }
    }
}

/// `external fun nativeCall(handle: Long, op: Int, input: ByteArray): ByteArray?`
///
/// # Safety
/// Called by the JVM with a valid `env`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_argus_observability_core_NativeCore_nativeCall(
    env: *mut JNIEnv,
    _class: jclass,
    handle: jlong,
    operation: jint,
    input: jbyteArray,
) -> jbyteArray {
    // SAFETY: forwarded JVM contract.
    unsafe {
        match read(env, input) {
            Ok(bytes) => {
                let (status, text) = api::call(handle as u64, operation as u32, &bytes);
                reply(env, status, None, &text)
            }
            Err(f) => reply(env, f.status, None, &f.to_json()),
        }
    }
}

/// `external fun nativeInvoke(op: Int, input: ByteArray): ByteArray?`
///
/// # Safety
/// Called by the JVM with a valid `env`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn Java_dev_argus_observability_core_NativeCore_nativeInvoke(
    env: *mut JNIEnv,
    _class: jclass,
    operation: jint,
    input: jbyteArray,
) -> jbyteArray {
    // SAFETY: forwarded JVM contract.
    unsafe {
        match read(env, input) {
            Ok(bytes) => {
                let (status, text) = api::invoke(operation as u32, &bytes);
                reply(env, status, None, &text)
            }
            Err(f) => reply(env, f.status, None, &f.to_json()),
        }
    }
}

/// `external fun nativeClose(handle: Long): Int`
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_argus_observability_core_NativeCore_nativeClose(_env: *mut JNIEnv, _class: jclass, handle: jlong) -> jint {
    api::close(handle as u64) as jint
}

/// `external fun nativeAbiVersion(): Int`
#[unsafe(no_mangle)]
pub extern "system" fn Java_dev_argus_observability_core_NativeCore_nativeAbiVersion(_env: *mut JNIEnv, _class: jclass) -> jint {
    crate::ABI_VERSION as jint
}
