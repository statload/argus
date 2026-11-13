/*
 * Argus mobile core — C ABI (docs/adr/0009-mobile-rust-core.md).
 *
 * Every operation is "JSON request in, JSON response out". The request and response shapes are
 * documented per operation in crates/mobile-core/src/ops.rs.
 *
 * Rules for callers
 *   - Any thread. Calls on one handle are serialized and do file I/O: keep them off the UI thread.
 *   - NEVER from a signal handler or a crash callback: these functions allocate and take locks.
 *   - Inputs are borrowed for the duration of the call. An output buffer belongs to the caller and
 *     is returned with argus_core_buffer_free exactly once. `out` may be NULL.
 *   - No function unwinds or aborts on bad input; the result is always one of the ARGUS_* codes.
 *     On failure the output buffer holds {"error": "..."}.
 *   - A handle is an opaque number, not a pointer. Unknown or closed handles are reported
 *     (ARGUS_INVALID_HANDLE), never dereferenced. 0 is never a valid handle.
 */
#ifndef ARGUS_CORE_H
#define ARGUS_CORE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define ARGUS_CORE_ABI_VERSION 1u

/* Status codes. Values are never reused. */
#define ARGUS_OK 0
#define ARGUS_INVALID_ARGUMENT 1 /* NULL pointer, unknown operation, missing request field */
#define ARGUS_INVALID_UTF8 2
#define ARGUS_INVALID_JSON 3
#define ARGUS_INVALID_EVENT 4   /* not shaped like a wire-v1 event */
#define ARGUS_INVALID_HANDLE 5
#define ARGUS_IO 6
#define ARGUS_BUSY 7            /* the queue file is open through another handle or process */
#define ARGUS_INPUT_TOO_LARGE 8 /* request larger than 2 MiB */
#define ARGUS_POISONED 9        /* an earlier call on this handle failed internally */
#define ARGUS_PANIC 10          /* a bug in the core; the call had no reliable effect */

/* Stateless operations: argus_core_invoke. */
#define ARGUS_OP_SCRUB_EVENT 1u  /* {event, options?} -> {event} */
#define ARGUS_OP_FIT_EVENT 2u    /* {event, max_bytes?} -> {event, bytes} | {event: null} */
#define ARGUS_OP_CRASH_EVENT 3u  /* {report, environment?} -> {event} | {event: null} */
#define ARGUS_OP_BUILD_BATCH 4u  /* {events, batch_id, sdk, sent_at} -> batch */
/* Panics inside the core on purpose; the answer must be ARGUS_PANIC. Proves on the shipped
 * binary that a panic is contained. Request: {}. */
#define ARGUS_OP_SELF_TEST_PANIC 255u

/* Operations on an open core: argus_core_call. */
#define ARGUS_OP_ENQUEUE_EVENT 16u        /* {event, now_ms, mono_ms, scrub?} -> {status, ...} */
#define ARGUS_OP_ENQUEUE_CRASH_REPORT 17u /* {report, now_ms, mono_ms} -> {status, ...} */
#define ARGUS_OP_QUEUE_PUT 20u            /* {records} -> {} */
#define ARGUS_OP_QUEUE_PEEK 21u           /* {maxEvents, maxBytes} -> {records} */
#define ARGUS_OP_QUEUE_REMOVE 22u         /* {ids} -> {} */
#define ARGUS_OP_QUEUE_SIZE 23u           /* {} -> {count, bytes} */
#define ARGUS_OP_QUEUE_PRUNE 24u          /* {now, maxBytes, maxEvents} -> {expired, evicted} */
#define ARGUS_OP_FLUSH_NEXT 30u           /* {now_ms, mono_ms, batch_id, ...} -> {action, ...} */
#define ARGUS_OP_FLUSH_RESULT 31u         /* {now_ms, mono_ms, random, outcome} -> {continue, ...} */
#define ARGUS_OP_NOTIFY_ONLINE 32u        /* {} -> {} */
#define ARGUS_OP_HEALTH 33u               /* {mono_ms?} -> health snapshot */

/* Bytes allocated by the core. ptr is NULL when there is no output. */
typedef struct ArgusCoreBuffer {
  uint8_t *ptr;
  size_t len;
  size_t cap;
} ArgusCoreBuffer;

uint32_t argus_core_abi_version(void);

int32_t argus_core_invoke(uint32_t operation, const uint8_t *input, size_t input_len, ArgusCoreBuffer *out);

/* config: {path?, sdk: {name, version}, delivery?, scrub?, environment?, sync?}. Without `path`
 * the queue lives in memory. On success *out_handle is non-zero. */
int32_t argus_core_open(const uint8_t *config, size_t config_len, uint64_t *out_handle, ArgusCoreBuffer *out);

int32_t argus_core_call(uint64_t handle, uint32_t operation, const uint8_t *input, size_t input_len, ArgusCoreBuffer *out);

int32_t argus_core_close(uint64_t handle);

void argus_core_buffer_free(ArgusCoreBuffer buffer);

#ifdef __cplusplus
}
#endif

#endif /* ARGUS_CORE_H */
