/* Bounded public-ABI decoder properties. The generated corpus has no valid
 * operations. Linux seccomp also blocks executable launches and networking. */
#define _GNU_SOURCE
#include "terminal-engine-interop.h"
#include <errno.h>
#include <inttypes.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#ifdef __linux__
#include <linux/audit.h>
#include <linux/filter.h>
#include <linux/seccomp.h>
#include <stddef.h>
#include <sys/prctl.h>
#include <sys/syscall.h>
#endif

static const char *current = "startup";
static size_t current_case;
static size_t calls, callbacks, releases;

#define CHECK(test) do { if (!(test)) { \
  fprintf(stderr, "decoder property: case=%zu method=%s line=%d: %s\n", \
          current_case, current, __LINE__, #test); \
  exit(EXIT_FAILURE); \
} } while (0)

static te_interop_buffer call(const char *method, const uint8_t *data, size_t len,
                              uint64_t context, te_sdk_event_fn callback,
                              uint32_t expected) {
  current = method ? method : "<NULL>";
  te_interop_buffer out = {0};
  uint32_t status = te_sdk_call(method, data, len, context, callback, &out);
  ++calls;
  if (status != expected) {
    fprintf(stderr, "decoder property: status=%" PRIu32 " expected=%" PRIu32 "\n",
            status, expected);
    te_interop_buffer_free(out);
    CHECK(status == expected);
  }
  CHECK(out.len == 0 || out.data != NULL);
  if (expected == TE_INTEROP_INVALID_ARGUMENT)
    CHECK(out.len > 0);
  return out;
}

static void final_callback(uint64_t context, uint64_t sequence,
                           const uint8_t *event, size_t len) {
  CHECK(context == UINT64_C(0x43414c4c4241434b));
  CHECK(sequence == 0 && event == NULL && len == 0);
  ++callbacks;
}

static void reject(const char *method, const uint8_t *data, size_t len) {
  te_interop_buffer out = call(method, data, len, 0, NULL, TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(out);
  size_t before = callbacks;
  out = call(method, data, len, UINT64_C(0x43414c4c4241434b), final_callback,
             TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(out);
  CHECK(callbacks == before + 1);
}

static void sandbox(void) {
#ifdef __linux__
#if defined(__x86_64__)
  const unsigned arch = AUDIT_ARCH_X86_64;
#elif defined(__aarch64__)
  const unsigned arch = AUDIT_ARCH_AARCH64;
#else
#error Decoder sandbox needs a Linux audit architecture for this target.
#endif
#define DENY(syscall) \
  BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, __NR_##syscall, 0, 1), \
  BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM)
  struct sock_filter instructions[] = {
    BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, arch)),
    BPF_JUMP(BPF_JMP | BPF_JEQ | BPF_K, arch, 1, 0),
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_KILL_PROCESS),
    BPF_STMT(BPF_LD | BPF_W | BPF_ABS, offsetof(struct seccomp_data, nr)),
#if defined(__x86_64__)
    /* Reject the x32 syscall-number namespace as well. */
    BPF_JUMP(BPF_JMP | BPF_JGE | BPF_K, UINT32_C(0x40000000), 0, 1),
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ERRNO | EPERM),
#endif
    DENY(execve), DENY(execveat), DENY(socket), DENY(connect),
    DENY(bind), DENY(listen), DENY(accept), DENY(accept4),
    BPF_STMT(BPF_RET | BPF_K, SECCOMP_RET_ALLOW),
  };
#undef DENY
  struct sock_fprog program = {
    .len = (unsigned short)(sizeof instructions / sizeof instructions[0]),
    .filter = instructions,
  };
  CHECK(prctl(PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) == 0);
  CHECK(prctl(PR_SET_SECCOMP, SECCOMP_MODE_FILTER, &program) == 0);
#else
  fputs("The decoder harness requires the Linux seccomp sandbox.\n", stderr);
  exit(EXIT_FAILURE);
#endif
}

#ifndef DECODER_SCHEMA_ONLY
#include "corpus.h"

static uint64_t number(const uint8_t *bytes, size_t width) {
  uint64_t value = 0;
  for (size_t i = 0; i < width; ++i)
    value |= (uint64_t)bytes[i] << (8 * i);
  return value;
}

static void put(uint8_t *bytes, uint64_t value, size_t width) {
  for (size_t i = 0; i < width; ++i)
    bytes[i] = (uint8_t)(value >> (8 * i));
}

static void release(uint64_t handle, uint32_t expected) {
  CHECK(te_sdk_release(handle) == expected);
  ++releases;
}

static void boundary_properties(void) {
  static const char invalid_name[] = {(char)0xff, 0};
  static const uint8_t byte = 0;
  reject(NULL, NULL, 0);
  reject(invalid_name, NULL, 0);
  reject("Decoder.missing", NULL, 0);
  reject("native_build_info", NULL, 1);
  reject("native_build_info", &byte, SIZE_MAX);
  te_interop_buffer out = call("native_build_info", NULL, 0, 1, NULL,
                               TE_INTEROP_INVALID_ARGUMENT);
  te_interop_buffer_free(out);
  /* Even a rejected output pointer must consume the listener context once. */
  size_t before = callbacks;
  CHECK(te_sdk_call("Session.spawn", NULL, 0, UINT64_C(0x43414c4c4241434b),
                    final_callback, NULL) == TE_INTEROP_INVALID_ARGUMENT);
  ++calls;
  CHECK(callbacks == before + 1);
  CHECK(te_sdk_schema(NULL) == TE_INTEROP_INVALID_ARGUMENT);
  ++calls;
  out = call("native_build_info", NULL, 0, 0, NULL, TE_INTEROP_OK);
  CHECK(out.len >= 4 && number(out.data, 4) == out.len - 4);
  te_interop_buffer_free(out);
}

static void handle_properties(void) {
  /* These constructors only parse JSON. They never own a PTY or a connection. */
  static const char json[] = "{\"visible_text\":\"decoder\"}";
  uint8_t args[4 + sizeof json - 1];
  put(args, sizeof json - 1, 4);
  memcpy(args + 4, json, sizeof json - 1);
  te_interop_buffer out = call("Condition.from_json", args, sizeof args, 0, NULL,
                               TE_INTEROP_OK);
  CHECK(out.len == 8);
  uint64_t handle = number(out.data, 8);
  CHECK(handle != 0);
  te_interop_buffer_free(out);
  uint8_t receiver[9];
  put(receiver, handle, 8);
  out = call("Condition.to_json", receiver, 8, 0, NULL, TE_INTEROP_OK);
  CHECK(out.len >= 4 && number(out.data, 4) == out.len - 4);
  te_interop_buffer_free(out);
  receiver[8] = 0;
  reject("Condition.to_json", receiver, 9); /* A live receiver cannot hide trailing bytes. */
  reject("Session.revision", receiver, 8); /* Valid ID, incorrect object type. */
  release(handle, TE_INTEROP_OK);
  release(handle, TE_INTEROP_INVALID_ARGUMENT);
  reject("Condition.to_json", receiver, 8); /* Released ID. */
  release(0, TE_INTEROP_INVALID_ARGUMENT);
  release(UINT64_MAX, TE_INTEROP_INVALID_ARGUMENT);
  put(receiver, 0, 8);
  reject("Condition.to_json", receiver, 8);
  put(receiver, UINT64_MAX, 8);
  reject("Condition.to_json", receiver, 8);
  static const uint8_t bad_json[] = {1, 0, 0, 0, '{'};
  out = call("Condition.from_json", bad_json, sizeof bad_json, 0, NULL,
             TE_INTEROP_ENGINE_ERROR);
  CHECK(out.len >= 4); /* Typed engine errors are encoded values, not diagnostics. */
  te_interop_buffer_free(out);
}
#endif

int main(int argc, char **argv) {
  CHECK(te_sdk_abi_compatible(te_interop_abi_version()));
#ifdef DECODER_SCHEMA_ONLY
  CHECK(argc == 2);
  te_interop_buffer schema = {0};
  CHECK(te_sdk_schema(&schema) == TE_INTEROP_OK);
  FILE *file = fopen(argv[1], "wb");
  CHECK(file != NULL);
  CHECK(fwrite(schema.data, 1, schema.len, file) == schema.len);
  CHECK(fclose(file) == 0);
  te_interop_buffer_free(schema);
#else
  CHECK(argc == 1 || (argc == 3 && strcmp(argv[1], "--report") == 0));
  /* Open the report before confinement. No SDK method receives its path. */
  FILE *report = argc == 3 ? fopen(argv[2], "w") : stdout;
  CHECK(report != NULL);
  sandbox();
  /* No objects exist during the generated corpus. Every guessed ID is invalid. */
  for (current_case = 0; current_case < sizeof corpus / sizeof corpus[0]; ++current_case)
    reject(corpus[current_case].method, corpus[current_case].data, corpus[current_case].len);
  boundary_properties();
  handle_properties();
  CHECK(fprintf(report, "{\"result\":\"passed\",\"seed\":\"0x%016" PRIx64
        "\",\"rounds\":%u,\"methods\":%u,\"cases\":%zu,\"calls\":%zu,"
        "\"callback_releases\":%zu,\"handle_releases\":%zu,\"sandbox\":\"seccomp\"}\n",
        CORPUS_SEED, (unsigned)CORPUS_ROUNDS, (unsigned)CORPUS_METHODS,
        sizeof corpus / sizeof corpus[0], calls, callbacks, releases) > 0);
  if (report != stdout)
    CHECK(fclose(report) == 0);
#endif
  return EXIT_SUCCESS;
}
