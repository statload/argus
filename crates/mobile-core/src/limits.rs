//! Protocol and SDK-default limits (wire-v1 §1, §3, §4, §9). Mirrors `LIMITS` in
//! `packages/sdk-core/src/wire.ts`; `fixtures/conformance/limits.json` is generated from that
//! object and compared with `ALL` below, so the two cannot drift apart.
#![forbid(unsafe_code)]

pub const MAX_REQUEST_BYTES: usize = 1024 * 1024;
pub const MAX_BATCH_EVENTS: usize = 200;
pub const MAX_EVENT_BYTES: usize = 32 * 1024;
pub const MAX_CRASH_EVENT_BYTES: usize = 512 * 1024;
pub const MAX_JSON_DEPTH: usize = 16;
pub const MAX_NAME_CHARS: usize = 200;
pub const MAX_SUBJECT_ID_CHARS: usize = 128;
pub const MAX_REQUEST_ID_CHARS: usize = 128;
pub const MAX_ARTIFACT_SET_ID_CHARS: usize = 128;
pub const MAX_ERROR_CODE_CHARS: usize = 100;
pub const MAX_ATTRIBUTE_KEYS: usize = 64;
pub const MAX_ATTRIBUTE_KEY_CHARS: usize = 64;
pub const MAX_ATTRIBUTE_STRING_BYTES: usize = 2048;
pub const MAX_ATTRIBUTE_DEPTH: usize = 6;
pub const MAX_CAUSE_CHAIN: usize = 8;
pub const MAX_MESSAGE_BYTES: usize = 2048;
pub const MAX_FRAMES: usize = 128;
pub const MAX_RAW_STACK_BYTES: usize = 16 * 1024;
pub const MAX_COMPONENT_STACK_BYTES: usize = 8 * 1024;
/// `flags` (wire-v1 §3.2): entries per event, key and string-variant length in UTF-16 units.
pub const MAX_FLAGS: usize = 64;
pub const MAX_FLAG_KEY_CHARS: usize = 64;
pub const MAX_FLAG_VARIANT_CHARS: usize = 64;
pub const FLUSH_INTERVAL_MS: usize = 5_000;
pub const FLUSH_AT_EVENTS: usize = 50;
pub const BATCH_TARGET_BYTES: usize = 256 * 1024;
pub const TTL_NORMAL_MS: usize = 72 * 60 * 60 * 1000;
pub const TTL_ERROR_MS: usize = 7 * 24 * 60 * 60 * 1000;
pub const SPOOL_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const RETRY_BASE_MS: usize = 1_000;
pub const RETRY_CAP_MS: usize = 5 * 60 * 1000;
pub const CIRCUIT_BASE_MS: usize = 60 * 1000;
pub const CIRCUIT_CAP_MS: usize = 60 * 60 * 1000;
/// `DEFAULT_DELIVERY_CONFIG.maxSpoolEvents` / `.requestTimeoutMs` (sdk-core `delivery.ts`).
pub const SPOOL_MAX_EVENTS: usize = 10_000;
pub const REQUEST_TIMEOUT_MS: usize = 15_000;

/// Every limit the SDK also defines, by the SDK's name.
pub const ALL: [(&str, usize); 32] = [
    ("MAX_REQUEST_BYTES", MAX_REQUEST_BYTES),
    ("MAX_BATCH_EVENTS", MAX_BATCH_EVENTS),
    ("MAX_EVENT_BYTES", MAX_EVENT_BYTES),
    ("MAX_CRASH_EVENT_BYTES", MAX_CRASH_EVENT_BYTES),
    ("MAX_JSON_DEPTH", MAX_JSON_DEPTH),
    ("MAX_NAME_CHARS", MAX_NAME_CHARS),
    ("MAX_SUBJECT_ID_CHARS", MAX_SUBJECT_ID_CHARS),
    ("MAX_REQUEST_ID_CHARS", MAX_REQUEST_ID_CHARS),
    ("MAX_ARTIFACT_SET_ID_CHARS", MAX_ARTIFACT_SET_ID_CHARS),
    ("MAX_ERROR_CODE_CHARS", MAX_ERROR_CODE_CHARS),
    ("MAX_ATTRIBUTE_KEYS", MAX_ATTRIBUTE_KEYS),
    ("MAX_ATTRIBUTE_KEY_CHARS", MAX_ATTRIBUTE_KEY_CHARS),
    ("MAX_ATTRIBUTE_STRING_BYTES", MAX_ATTRIBUTE_STRING_BYTES),
    ("MAX_ATTRIBUTE_DEPTH", MAX_ATTRIBUTE_DEPTH),
    ("MAX_CAUSE_CHAIN", MAX_CAUSE_CHAIN),
    ("MAX_MESSAGE_BYTES", MAX_MESSAGE_BYTES),
    ("MAX_FRAMES", MAX_FRAMES),
    ("MAX_RAW_STACK_BYTES", MAX_RAW_STACK_BYTES),
    ("MAX_COMPONENT_STACK_BYTES", MAX_COMPONENT_STACK_BYTES),
    ("MAX_FLAGS", MAX_FLAGS),
    ("MAX_FLAG_KEY_CHARS", MAX_FLAG_KEY_CHARS),
    ("MAX_FLAG_VARIANT_CHARS", MAX_FLAG_VARIANT_CHARS),
    ("FLUSH_INTERVAL_MS", FLUSH_INTERVAL_MS),
    ("FLUSH_AT_EVENTS", FLUSH_AT_EVENTS),
    ("BATCH_TARGET_BYTES", BATCH_TARGET_BYTES),
    ("TTL_NORMAL_MS", TTL_NORMAL_MS),
    ("TTL_ERROR_MS", TTL_ERROR_MS),
    ("SPOOL_MAX_BYTES", SPOOL_MAX_BYTES),
    ("RETRY_BASE_MS", RETRY_BASE_MS),
    ("RETRY_CAP_MS", RETRY_CAP_MS),
    ("CIRCUIT_BASE_MS", CIRCUIT_BASE_MS),
    ("CIRCUIT_CAP_MS", CIRCUIT_CAP_MS),
];
