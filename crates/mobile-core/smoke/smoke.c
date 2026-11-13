/*
 * Smoke test of a built core, through the C header exactly as a native module uses it.
 * scripts/mobile-core-build.sh links it against the host build of the same sources, processed the
 * same way as the iOS archive, and runs it: the header compiles as C, the exported symbols link,
 * a queue file survives a reopen, and a panic inside the core comes back as ARGUS_PANIC.
 *
 * Usage: smoke <directory for the queue file>
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "ArgusCoreFFI/argus_core.h"

static int failures = 0;

static void expect(int ok, const char *what) {
  if (!ok) {
    fprintf(stderr, "FAILED: %s\n", what);
    failures++;
  }
}

/* Runs one call and returns the response as a NUL-terminated string the caller frees. */
static char *take(ArgusCoreBuffer buffer) {
  char *text = malloc(buffer.len + 1);
  if (buffer.len > 0) memcpy(text, buffer.ptr, buffer.len);
  text[buffer.len] = '\0';
  argus_core_buffer_free(buffer);
  return text;
}

static char *invoke(uint32_t op, const char *request, int32_t *status) {
  ArgusCoreBuffer out = {0};
  *status = argus_core_invoke(op, (const uint8_t *)request, strlen(request), &out);
  return take(out);
}

static char *call(uint64_t handle, uint32_t op, const char *request, int32_t *status) {
  ArgusCoreBuffer out = {0};
  *status = argus_core_call(handle, op, (const uint8_t *)request, strlen(request), &out);
  return take(out);
}

int main(int argc, char **argv) {
  if (argc != 2) {
    fprintf(stderr, "usage: smoke <directory>\n");
    return 2;
  }
  int32_t status;
  char *out;

  expect(argus_core_abi_version() == ARGUS_CORE_ABI_VERSION, "ABI version of the library matches the header");

  out = invoke(ARGUS_OP_SCRUB_EVENT,
               "{\"event\":{\"event_id\":\"e1\",\"kind\":\"error\",\"occurred_at\":\"2026-11-12T10:00:00.000Z\","
               "\"attributes\":{\"password\":\"hunter2\",\"note\":\"mail a@b.co\"}}}",
               &status);
  expect(status == ARGUS_OK && strstr(out, "[redacted]") && strstr(out, "[email]") && !strstr(out, "hunter2"), "scrub");
  free(out);

  out = invoke(ARGUS_OP_SCRUB_EVENT, "{", &status);
  expect(status == ARGUS_INVALID_JSON && strstr(out, "\"error\""), "malformed JSON is an error code with a message");
  free(out);

  /* A panic inside the core must come back as a status code — and leave the library usable. */
  out = invoke(ARGUS_OP_SELF_TEST_PANIC, "{}", &status);
  expect(status == ARGUS_PANIC, "a panic is contained");
  free(out);
  out = invoke(ARGUS_OP_FIT_EVENT, "{\"event\":{\"event_id\":\"e1\",\"kind\":\"domain\"}}", &status);
  expect(status == ARGUS_OK, "the library works after a contained panic");
  free(out);

  char config[2048];
  snprintf(config, sizeof config, "{\"sdk\":{\"name\":\"smoke\",\"version\":\"0\"},\"path\":\"%s/queue.log\",\"environment\":\"test\"}", argv[1]);
  uint64_t handle = 0;
  ArgusCoreBuffer buffer = {0};
  status = argus_core_open((const uint8_t *)config, strlen(config), &handle, &buffer);
  out = take(buffer);
  expect(status == ARGUS_OK && handle != 0, "open a durable queue");
  free(out);

  uint64_t second = 0;
  status = argus_core_open((const uint8_t *)config, strlen(config), &second, NULL);
  expect(status == ARGUS_BUSY && second == 0, "the queue file cannot be opened twice");

  out = call(handle, ARGUS_OP_ENQUEUE_CRASH_REPORT,
             "{\"now_ms\":1794477600000,\"mono_ms\":1,\"report\":{\"event_id\":\"c1\",\"occurred_at\":\"2026-11-12T09:59:59.000Z\","
             "\"report\":{\"format\":\"kscrash_json\",\"version\":\"1\",\"payload\":{\"token\":\"secret-value\",\"user\":\"a@b.co\"}}}}",
             &status);
  expect(status == ARGUS_OK && strstr(out, "\"queued\""), "enqueue a crash report");
  free(out);

  expect(argus_core_close(handle) == ARGUS_OK, "close");
  expect(argus_core_close(handle) == ARGUS_INVALID_HANDLE, "closing twice is an error, not a crash");
  out = call(handle, ARGUS_OP_QUEUE_SIZE, "{}", &status);
  expect(status == ARGUS_INVALID_HANDLE, "a closed handle is refused");
  free(out);

  status = argus_core_open((const uint8_t *)config, strlen(config), &handle, NULL);
  expect(status == ARGUS_OK, "reopen");
  out = call(handle, ARGUS_OP_QUEUE_PEEK, "{\"maxEvents\":10,\"maxBytes\":1000000}", &status);
  expect(status == ARGUS_OK && strstr(out, "\"c1\"") && strstr(out, "\"kind\":\"crash\"") && strstr(out, "\"environment\":\"test\"") && strstr(out, "[redacted]") &&
             strstr(out, "[email]") && !strstr(out, "secret-value"),
         "the scrubbed crash event survived the reopen");
  free(out);
  expect(argus_core_close(handle) == ARGUS_OK, "close again");

  if (failures == 0) printf("mobile core smoke test: ok\n");
  return failures == 0 ? 0 : 1;
}
