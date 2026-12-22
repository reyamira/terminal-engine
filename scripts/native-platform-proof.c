/* Keep this proof portable: the full Linux gate owns /proc and semaphore checks. */
#include "scenario.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(test)                                                            \
  do {                                                                         \
    if (!(test)) {                                                             \
      fprintf(stderr, "Native platform proof line %d: %s\n", __LINE__, #test); \
      exit(EXIT_FAILURE);                                                      \
    }                                                                          \
  } while (0)

static int contains(te_interop_buffer text, const char *value) {
  size_t length = strlen(value);
  for (size_t i = 0; i < text.len && length <= text.len - i; ++i)
    if (!memcmp(text.data + i, value, length))
      return 1;
  return 0;
}

int main(void) {
  CHECK(te_interop_abi_compatible(te_interop_abi_version()));
  CHECK(te_sdk_abi_compatible(te_interop_abi_version()));
  const uint8_t input[] = "platform-input\n";
  te_interop_observation report = {0};
  te_interop_buffer error = {0};
  uint64_t start = 0, end = 0;
  uint32_t status = interop_scenario("/bin/sh", input, sizeof(input) - 1,
                                     &report, &start, &end, &error);
  if (status != TE_INTEROP_OK && error.len)
    fwrite(error.data, 1, error.len, stderr);
  te_interop_buffer_free(error);
  CHECK(status == TE_INTEROP_OK);
  CHECK(end - start == sizeof(input) - 1);
  CHECK(report.columns == 100 && report.rows == 31);
  CHECK(report.has_exit_code && report.exit_code == 7 && report.output_drained);
  CHECK(contains(report.text, "GOT:platform-input"));
  CHECK(contains(report.text, "31 100"));
  te_interop_buffer_free(report.text);
  puts("Native C PTY delivery, resize, drain, exit status and cleanup passed");
  return EXIT_SUCCESS;
}
