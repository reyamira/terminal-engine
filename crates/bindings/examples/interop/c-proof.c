#include "scenario.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void check(uint32_t status, te_interop_buffer error) {
  if (status != TE_INTEROP_OK) {
    fprintf(stderr, "C adapter status %u: ", status);
    if (error.len)
      fwrite(error.data, 1, error.len, stderr);
    fputc('\n', stderr);
    te_interop_buffer_free(error);
    exit(1);
  }
  te_interop_buffer_free(error);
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

int main(void) {
  te_interop_buffer error = {0};
  te_interop_observation report;
  uint64_t start, end;
  const uint8_t input[] = "native-\xce\xbb\n";
  uint32_t status = interop_scenario("/bin/sh", input, sizeof(input) - 1,
                                     &report, &start, &end, &error);
  check(status, error);
  assert(end - start == sizeof(input) - 1);
  assert(report.columns == 100 && report.rows == 31);
  assert(!report.alive && report.output_drained);
  assert(report.has_exit_code && report.exit_code == 7);
  assert(contains(report.text, "GOT:native-\xce\xbb"));
  assert(contains(report.text, "31 100"));
  te_interop_buffer_free(report.text);

  /* Invalid UTF-8 is rejected before spawn; no private UniFFI error decoder. */
  te_interop_session *session = NULL;
  status = te_interop_spawn("\xff", NULL, 0, 80, 24, &session, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT && session == NULL && error.len);
  te_interop_buffer_free(error);

  status = te_interop_spawn(NULL, NULL, 0, 80, 24, &session, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT && session == NULL);
  te_interop_buffer_free(error);
  status = te_interop_spawn("/bin/sh", NULL, 1, 80, 24, &session, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT && session == NULL);
  te_interop_buffer_free(error);
  status = te_interop_spawn("/bin/sh", NULL, SIZE_MAX, 80, 24, &session, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT && session == NULL);
  te_interop_buffer_free(error);
  status = te_interop_observe(NULL, &report, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(error);
  assert(te_interop_observe(NULL, &report, NULL) == TE_INTEROP_INVALID_ARGUMENT);

  const char *arguments[] = {
      "-c", "IFS= read -r line; printf 'DONE:%s\\n' \"$line\""};
  status = te_interop_spawn("/bin/sh", arguments, 2, 80, 24, &session, &error);
  check(status, error);
  status = te_interop_send(session, NULL, 1, &start, &end, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(error);
  status = te_interop_send(session, input, SIZE_MAX, &start, &end, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(error);
  status = te_interop_send(session, input, sizeof(input) - 1, NULL, &end, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(error);
  status = te_interop_send(session, NULL, 0, &start, &end, &error);
  check(status, error);
  assert(start == end);
  status = te_interop_wait_exit(session, 2000, NULL, &error);
  assert(status == TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(error);
  status = te_interop_wait_exit(session, 0, &report, &error);
  assert(status == TE_INTEROP_TIMED_OUT && error.len);
  te_interop_buffer_free(error);
  /* Length-delimited input includes NUL, not just C strings. PTY canonical
   * processing can change it; admission evidence is the checked contract. */
  const uint8_t binary[] = {'a', 0, 'b', '\n'};
  status =
      te_interop_send(session, binary, sizeof(binary), &start, &end, &error);
  check(status, error);
  assert(end - start == sizeof(binary));
  status = te_interop_wait_exit(session, 2000, &report, &error);
  check(status, error);
  assert(report.has_exit_code && report.exit_code == 0 &&
         report.output_drained);
  te_interop_buffer_free(report.text);
  status = te_interop_shutdown(session, &error);
  check(status, error);
  status = te_interop_observe(session, &report, &error);
  assert(status == TE_INTEROP_CLOSED);
  te_interop_buffer_free(error);
  status = te_interop_session_free(session, &error);
  check(status, error);
  puts("C consumer: real PTY, UTF-8, binary admission, resize, timeout, EOF, "
       "exit and close passed");
  return 0;
}
