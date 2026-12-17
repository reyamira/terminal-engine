#include "scenario.h"

uint32_t interop_scenario(const char *program, const uint8_t *input, size_t len,
                          te_interop_observation *report, uint64_t *start,
                          uint64_t *end, te_interop_buffer *error) {
  const char *arguments[] = {"-c",
                             "printf 'READY\\n'; IFS= read -r line; "
                             "printf 'GOT:%s\\n' \"$line\"; stty size; exit 7"};
  te_interop_session *session = NULL;
  uint32_t status =
      te_interop_spawn(program, arguments, 2, 80, 24, &session, error);
  if (status != TE_INTEROP_OK)
    return status;
  te_interop_observation ready;
  status = te_interop_wait_text(session, "READY", 2000, &ready, error);
  if (status == TE_INTEROP_OK) {
    te_interop_buffer_free(ready.text);
    status = te_interop_resize(session, 100, 31, error);
  }
  if (status == TE_INTEROP_OK)
    status = te_interop_send(session, input, len, start, end, error);
  if (status == TE_INTEROP_OK)
    status = te_interop_wait_exit(session, 2000, report, error);

  /* Preserve the first error, but always join and consume the owned handle. */
  te_interop_buffer cleanup = {0};
  uint32_t closed = te_interop_shutdown(session, &cleanup);
  if (status == TE_INTEROP_OK && closed != TE_INTEROP_OK) {
    te_interop_buffer_free(report->text);
    *error = cleanup;
    status = closed;
  } else {
    te_interop_buffer_free(cleanup);
  }
  uint32_t freed = te_interop_session_free(session, &cleanup);
  if (status == TE_INTEROP_OK && freed != TE_INTEROP_OK) {
    te_interop_buffer_free(report->text);
    *error = cleanup;
    status = freed;
  } else {
    te_interop_buffer_free(cleanup);
  }
  return status;
}
