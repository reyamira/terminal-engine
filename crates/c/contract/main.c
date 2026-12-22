/* Installed C client. Each mode covers every method of its schema features. */
#include "proof.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
  CHECK(te_sdk_abi_compatible(te_interop_abi_version()));
  if (argc == 2 && !strcmp(argv[1], "local")) {
    sdk_probe_dispatch();
    prove_local();
    sdk_require_coverage("local");
  } else if (argc == 3 && !strcmp(argv[1], "remote")) {
    prove_remote(argv[2]);
    sdk_require_coverage("remote");
  } else if (argc == 2 && !strcmp(argv[1], "device")) {
    prove_device();
    sdk_require_coverage("device");
    sdk_require_coverage("directory");
  } else {
    fprintf(stderr, "usage: %s local | remote SCRATCH_DIR | device\n", argv[0]);
    return EXIT_FAILURE;
  }
  return EXIT_SUCCESS;
}
