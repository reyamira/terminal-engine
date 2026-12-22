#define _POSIX_C_SOURCE 200809L
#include "scenario.h"
#include <assert.h>
#include <dirent.h>
#include <pthread.h>
#include <semaphore.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* The call completes before `error` is read. Successes carry no message and
 * failures always do. */
#define EXPECT(code, call)                                                     \
  do {                                                                         \
    uint32_t status_ = (call);                                                 \
    expect(__LINE__, status_, (code), error);                                  \
  } while (0)
#define CHECK(call) EXPECT(TE_INTEROP_OK, call)

static void expect(int line, uint32_t status, uint32_t expected,
                   te_interop_buffer error) {
  if (status != expected || (status == TE_INTEROP_OK) != !error.len) {
    fprintf(stderr, "line %d: C adapter status %u, expected %u: ", line,
            (unsigned)status, (unsigned)expected);
    if (error.len)
      fwrite(error.data, 1, error.len, stderr);
    fputc('\n', stderr);
    exit(EXIT_FAILURE);
  }
  te_interop_buffer_free(error);
}

static void must(int failed) {
  if (failed) {
    fputs("C proof harness call failed\n", stderr);
    exit(EXIT_FAILURE);
  }
}

static int contains(te_interop_buffer buffer, const char *text) {
  size_t len = strlen(text);
  if (!len)
    return 1;
  if (len > buffer.len)
    return 0;
  for (size_t i = 0; i <= buffer.len - len; ++i)
    if (memcmp(buffer.data + i, text, len) == 0)
      return 1;
  return 0;
}

static size_t open_descriptors(void) {
  DIR *directory = opendir("/proc/self/fd");
  must(!directory);
  size_t count = 0;
  while (readdir(directory))
    ++count;
  must(closedir(directory));
  return count;
}

/* The child reads in raw mode and dumps what arrived, so this checks delivery,
 * not only admission. READY follows stty, so no byte meets the line discipline's
 * canonical processing. */
static void prove_binary_delivery(void) {
  te_interop_session *session = NULL;
  te_interop_observation report;
  te_interop_buffer error = {0};
  const char *arguments[] = {"-c",
                             "stty raw -echo && printf READY && "
                             "dd bs=1 count=8 2>/dev/null | od -An -v -tx1"};
  CHECK(te_interop_spawn("/bin/sh", arguments, 2, 80, 24, &session, &error));
  CHECK(te_interop_wait_text(session, "READY", 5000, &report, &error));
  te_interop_buffer_free(report.text);

  const uint8_t binary[] = {'a', 0, 'b', '\r', '\n', 0x03, 0x04, 0xff};
  uint64_t start, end;
  CHECK(te_interop_send(session, binary, sizeof(binary), &start, &end, &error));
  assert(end - start == sizeof(binary));
  CHECK(te_interop_wait_exit(session, 5000, &report, &error));
  CHECK(te_interop_session_free(session, &error));
  /* Observation text belongs to the caller, not the session. */
  assert(report.has_exit_code && report.exit_code == 0 &&
         report.output_drained);
  assert(contains(report.text, "61 00 62 0d 0a 03 04 ff"));
  te_interop_buffer_free(report.text);
}

typedef struct {
  const te_interop_wait *wait;
  sem_t *returned;
  uint32_t status;
} collector;

static void *collect(void *argument) {
  collector *self = argument;
  te_interop_observation report;
  te_interop_buffer error = {0};
  self->status = te_interop_wait_result(self->wait, &report, &error);
  if (self->status == TE_INTEROP_OK)
    te_interop_buffer_free(report.text);
  te_interop_buffer_free(error);
  must(sem_post(self->returned));
  return NULL;
}

/* Two threads collect one pending wait. The first to return is the rejected one,
 * which proves the other has claimed the outcome before shutdown starts. */
static void prove_shutdown_during_collection(void) {
  te_interop_session *session = NULL;
  te_interop_observation report;
  te_interop_buffer error = {0};
  CHECK(te_interop_spawn("/bin/cat", NULL, 0, 80, 24, &session, &error));
  const te_interop_wait *wait;
  CHECK(te_interop_wait_text_start(session, "unreachable", 60000, &wait,
                                   &error));

  sem_t returned;
  must(sem_init(&returned, 0, 0));
  collector collectors[2] = {{wait, &returned, 0}, {wait, &returned, 0}};
  pthread_t threads[2];
  for (int i = 0; i < 2; ++i)
    must(pthread_create(&threads[i], NULL, collect, &collectors[i]));
  must(sem_wait(&returned));
  CHECK(te_interop_shutdown(session, &error));
  for (int i = 0; i < 2; ++i)
    must(pthread_join(threads[i], NULL));
  must(sem_destroy(&returned));
  uint32_t first = collectors[0].status, second = collectors[1].status;
  assert(
      (first == TE_INTEROP_CLOSED && second == TE_INTEROP_ALREADY_COMPLETED) ||
      (second == TE_INTEROP_CLOSED && first == TE_INTEROP_ALREADY_COMPLETED));

  /* The closed session stays owned by the caller until session_free. */
  uint64_t start, end;
  const te_interop_wait *late = wait;
  EXPECT(TE_INTEROP_CLOSED, te_interop_observe(session, &report, &error));
  EXPECT(TE_INTEROP_CLOSED,
         te_interop_send(session, NULL, 0, &start, &end, &error));
  EXPECT(TE_INTEROP_CLOSED, te_interop_resize(session, 100, 31, &error));
  EXPECT(TE_INTEROP_CLOSED,
         te_interop_wait_exit(session, 5000, &report, &error));
  EXPECT(TE_INTEROP_CLOSED,
         te_interop_wait_exit_start(session, 5000, &late, &error));
  assert(!late);
  CHECK(te_interop_shutdown(session, &error));
  CHECK(te_interop_session_free(session, &error));
  CHECK(te_interop_wait_free(wait, &error));
}

/* Tear down a session with a live child and a pending wait, then use the wait
 * after its session is gone. */
static void teardown_cycle(int shutdown_first) {
  te_interop_session *session = NULL;
  te_interop_observation report;
  te_interop_buffer error = {0};
  CHECK(te_interop_spawn("/bin/cat", NULL, 0, 80, 24, &session, &error));
  const te_interop_wait *wait;
  CHECK(te_interop_wait_exit_start(session, 60000, &wait, &error));
  if (shutdown_first)
    CHECK(te_interop_shutdown(session, &error));
  CHECK(te_interop_session_free(session, &error));
  EXPECT(TE_INTEROP_CLOSED, te_interop_wait_result(wait, &report, &error));
  EXPECT(TE_INTEROP_ALREADY_COMPLETED,
         te_interop_wait_result(wait, &report, &error));
  CHECK(te_interop_wait_cancel(wait, &error));
  CHECK(te_interop_wait_free(wait, &error));
}

static void prove_teardown_releases_descriptors(void) {
  /* The first cycle creates any process-wide descriptors. */
  teardown_cycle(1);
  size_t baseline = open_descriptors();
  for (int i = 0; i < 16; ++i) {
    teardown_cycle(i % 2);
    assert(open_descriptors() == baseline);
  }
}

int main(void) {
  uint32_t runtime = te_interop_abi_version();
  if (!te_interop_abi_compatible(runtime)) {
    fprintf(stderr, "Incompatible terminal ABI: client %08x, library %08x\n",
            (unsigned)TE_INTEROP_ABI_VERSION, (unsigned)runtime);
    return EXIT_FAILURE;
  }
  /* Do not accept a different family or a library missing required calls. */
  assert(!te_interop_abi_compatible(TE_INTEROP_ABI_VERSION ^ UINT32_C(0x10000)));
  assert(!te_interop_abi_compatible(TE_INTEROP_ABI_VERSION - 1));
  assert(te_interop_abi_compatible(TE_INTEROP_ABI_VERSION + 1));
  te_interop_buffer error = {0};
  te_interop_observation report;
  uint64_t start, end;
  const uint8_t input[] = "native-\xce\xbb\n";
  CHECK(interop_scenario("/bin/sh", input, sizeof(input) - 1, &report, &start,
                         &end, &error));
  assert(end - start == sizeof(input) - 1);
  assert(report.columns == 100 && report.rows == 31);
  assert(!report.alive && report.output_drained);
  assert(report.has_exit_code && report.exit_code == 7);
  assert(contains(report.text, "GOT:native-\xce\xbb"));
  assert(contains(report.text, "31 100"));
  te_interop_buffer_free(report.text);

  /* Invalid UTF-8 is rejected before spawn; no private UniFFI error decoder. */
  te_interop_session *session = NULL;
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_spawn("\xff", NULL, 0, 80, 24, &session, &error));
  assert(!session);
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_spawn(NULL, NULL, 0, 80, 24, &session, &error));
  assert(!session);
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_spawn("/bin/sh", NULL, 1, 80, 24, &session, &error));
  assert(!session);
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_spawn("/bin/sh", NULL, SIZE_MAX, 80, 24, &session, &error));
  assert(!session);
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_observe(NULL, &report, &error));
  assert(te_interop_observe(NULL, &report, NULL) == TE_INTEROP_INVALID_ARGUMENT);

  prove_binary_delivery();

  const char *arguments[] = {
      "-c", "IFS= read -r line; printf 'DONE:%s\\n' \"$line\""};
  CHECK(te_interop_spawn("/bin/sh", arguments, 2, 80, 24, &session, &error));
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_send(session, NULL, 1, &start, &end, &error));
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_send(session, input, SIZE_MAX, &start, &end, &error));
  EXPECT(
      TE_INTEROP_INVALID_ARGUMENT,
      te_interop_send(session, input, sizeof(input) - 1, NULL, &end, &error));
  CHECK(te_interop_send(session, NULL, 0, &start, &end, &error));
  assert(start == end);
  EXPECT(TE_INTEROP_INVALID_ARGUMENT,
         te_interop_wait_exit(session, 2000, NULL, &error));
  EXPECT(TE_INTEROP_TIMED_OUT,
         te_interop_wait_exit(session, 0, &report, &error));

  /* A rejected second wait must not disturb the first. Cancellation must
   * release the pending slot without closing the child's input stream. */
  const te_interop_wait *match, *exit_wait;
  CHECK(te_interop_wait_text_start(session, "unreachable", 5000, &match,
                                   &error));
  exit_wait = match;
  EXPECT(TE_INTEROP_BUSY,
         te_interop_wait_exit_start(session, 5000, &exit_wait, &error));
  assert(!exit_wait);
  CHECK(te_interop_wait_cancel(match, &error));
  EXPECT(TE_INTEROP_CANCELLED,
         te_interop_wait_result(match, &report, &error));
  EXPECT(TE_INTEROP_ALREADY_COMPLETED,
         te_interop_wait_result(match, &report, &error));
  CHECK(te_interop_wait_free(match, &error));
  CHECK(te_interop_wait_exit_start(session, 5000, &exit_wait, &error));

  CHECK(te_interop_send(session, input, sizeof(input) - 1, &start, &end,
                        &error));
  CHECK(te_interop_wait_result(exit_wait, &report, &error));
  assert(report.has_exit_code && report.exit_code == 0 && report.output_drained);
  assert(contains(report.text, "DONE:native-\xce\xbb"));
  te_interop_buffer_free(report.text);
  CHECK(te_interop_wait_free(exit_wait, &error));
  CHECK(te_interop_wait_exit(session, 2000, &report, &error));
  assert(report.has_exit_code && report.exit_code == 0 &&
         report.output_drained);
  te_interop_buffer_free(report.text);
  CHECK(te_interop_session_free(session, &error));

  prove_shutdown_during_collection();
  prove_teardown_releases_descriptors();
  puts("C consumer: real PTY, UTF-8, raw binary delivery, resize, "
       "cancellation, timeout, EOF, exit, shutdown during collection and "
       "descriptor release passed");
  return 0;
}
