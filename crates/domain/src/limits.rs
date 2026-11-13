//! Protocol and processing limits. Every untrusted input has an explicit bound.

pub const MAX_REQUEST_COMPRESSED: usize = 1024 * 1024;
pub const MAX_REQUEST_DECOMPRESSED: usize = 5 * 1024 * 1024;
pub const MAX_BATCH_EVENTS: usize = 200;
pub const MAX_EVENT_BYTES: usize = 32 * 1024;
pub const MAX_CRASH_EVENT_BYTES: usize = 512 * 1024;
pub const MAX_JSON_DEPTH: usize = 16;

pub const MAX_NAME_LEN: usize = 200;
pub const MAX_SUBJECT_LEN: usize = 128;
pub const MAX_REQUEST_ID_LEN: usize = 128;
pub const MAX_ARTIFACT_SET_ID_LEN: usize = 128;
pub const MAX_SHORT_FIELD_LEN: usize = 200;
pub const MAX_ERROR_CODE_LEN: usize = 100;

pub const MAX_ATTR_KEYS: usize = 64;
pub const MAX_ATTR_KEY_LEN: usize = 64;
pub const MAX_ATTR_STRING_BYTES: usize = 2048;
pub const MAX_ATTR_DEPTH: usize = 6;
pub const MAX_ATTR_ARRAY_LEN: usize = 64;

pub const MAX_EXCEPTION_CHAIN: usize = 8;
pub const MAX_FRAMES: usize = 128;
pub const MAX_MESSAGE_BYTES: usize = 2048;
pub const MAX_RAW_STACK_BYTES: usize = 16 * 1024;
pub const MAX_COMPONENT_STACK_BYTES: usize = 8 * 1024;
pub const MAX_DEBUG_IMAGES: usize = 1024;

/// Server dedup retention: must exceed the 7 day max client retry TTL.
pub const DEDUP_RETENTION_DAYS: i64 = 8;
/// Events older than this (by client clock) are rejected with `too_old`.
pub const MAX_EVENT_AGE_DAYS: i64 = 8;
/// Tolerated client clock skew into the future before `occurred_at` is clamped to `received_at`.
pub const MAX_FUTURE_SKEW_HOURS: i64 = 24;

pub const MAX_ARTIFACT_BYTES: u64 = 512 * 1024 * 1024;
pub const MAX_ARTIFACT_FILES_PER_SET: usize = 2000;
pub const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

pub const MAX_FINGERPRINT_PARTS: usize = 8;
pub const MAX_FINGERPRINT_PART_LEN: usize = 128;

/// `flags` (wire-v1 §3.2): entries per event, key and string-variant length in characters.
pub const MAX_FLAGS: usize = 64;
pub const MAX_FLAG_KEY_CHARS: usize = 64;
pub const MAX_FLAG_VARIANT_CHARS: usize = 64;
/// `recorder` (wire-v1 §3.1): record classes in one account, and the length of a class name.
pub const MAX_RECORDER_CLASSES: usize = 16;
pub const MAX_RECORDER_CLASS_NAME_LEN: usize = 32;
