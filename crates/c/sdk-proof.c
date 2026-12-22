/* Independent C11 consumer of the SDK wire format. Field order and enum tags
 * come from the public schema; this example needs no generated code or parser. */
#include "terminal-engine-interop.h"
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define CHECK(test)                                                            \
  do {                                                                         \
    if (!(test)) {                                                             \
      fprintf(stderr, "SDK proof line %d: %s\n", __LINE__, #test);             \
      exit(EXIT_FAILURE);                                                      \
    }                                                                          \
  } while (0)

typedef struct {
  uint8_t data[512];
  size_t len;
} Args;

static void put(Args *a, uint64_t value, size_t width) {
  CHECK(width <= sizeof(a->data) - a->len);
  for (size_t i = 0; i < width; ++i) {
    a->data[a->len++] = (uint8_t)value;
    value >>= 8;
  }
  CHECK(!value);
}

static void append(Args *a, const void *data, size_t len) {
  CHECK(len <= sizeof(a->data) - a->len);
  memcpy(a->data + a->len, data, len);
  a->len += len;
}

static void text(Args *a, const char *value) {
  size_t len = strlen(value);
  put(a, len, 4);
  append(a, value, len);
}

static uint64_t get(te_interop_buffer b, size_t offset, size_t width) {
  CHECK(offset <= b.len && width <= b.len - offset && width <= 8);
  uint64_t value = 0;
  for (size_t i = 0; i < width; ++i)
    value |= (uint64_t)b.data[offset + i] << (8 * i);
  return value;
}

static bool contains(te_interop_buffer b, const char *literal) {
  size_t n = strlen(literal);
  for (size_t i = 0; i < b.len && n <= b.len - i; ++i)
    if (!memcmp(b.data + i, literal, n))
      return true;
  return false;
}

/* Each call consumes the argument list. The caller owns the returned buffer. */
static te_interop_buffer invoke(Args *a, const char *method, uint32_t expected) {
  te_interop_buffer out = {0};
  uint32_t status = te_sdk_call(method, a->data, a->len, 0, NULL, &out);
  a->len = 0;
  if (status != expected) {
    fprintf(stderr, "%s: status %u, expected %u\n", method, (unsigned)status,
            (unsigned)expected);
    te_interop_buffer_free(out);
    exit(EXIT_FAILURE);
  }
  return out;
}

static uint64_t object(Args *a, const char *method) {
  te_interop_buffer out = invoke(a, method, TE_INTEROP_OK);
  uint64_t handle = get(out, 0, 8);
  CHECK(out.len == 8 && handle);
  te_interop_buffer_free(out);
  return handle;
}

static void unit(Args *a, const char *method) {
  te_interop_buffer out = invoke(a, method, TE_INTEROP_OK);
  CHECK(!out.len);
  te_interop_buffer_free(out);
}

static void rejected(Args *a, const char *method, uint32_t status) {
  te_interop_buffer out = invoke(a, method, status);
  CHECK(out.len);
  if (status == TE_INTEROP_ENGINE_ERROR)
    CHECK(get(out, 0, 4) == 0); /* BindingError.Engine or RemoteError.Invalid */
  te_interop_buffer_free(out);
}

static void controllers(uint64_t session) {
  Args a = {0};
  put(&a, session, 8);
  uint64_t writer = object(&a, "Session.interactive_controller");
  put(&a, writer, 8);
  rejected(&a, "Session.revision", TE_INTEROP_INVALID_ARGUMENT); /* wrong type */
  put(&a, writer, 8);
  put(&a, 1, 1);
  unit(&a, "InteractiveController.set_input_owned");
  put(&a, writer, 8);
  put(&a, 1, 1);
  te_interop_buffer out = invoke(&a, "InteractiveController.focus", TE_INTEROP_OK);
  CHECK(get(out, 0, 4) == 2); /* FocusChanged */
  te_interop_buffer_free(out);

  put(&a, session, 8);
  uint64_t view = object(&a, "Session.observer_view");
  put(&a, view, 8);
  uint64_t observer = object(&a, "ObserverView.controller");
  put(&a, observer, 8);
  put(&a, 1, 1);
  rejected(&a, "InteractiveController.set_input_owned", TE_INTEROP_ENGINE_ERROR);
  put(&a, observer, 8);
  text(&a, "denied");
  out = invoke(&a, "InteractiveController.commit_text", TE_INTEROP_OK);
  CHECK(get(out, 0, 4) == 11 && get(out, 4, 4) == 0); /* Ignored(ReadOnly) */
  te_interop_buffer_free(out);
  put(&a, writer, 8);
  text(&a, "C-");
  out = invoke(&a, "InteractiveController.commit_text", TE_INTEROP_OK);
  CHECK(get(out, 0, 4) == 1); /* InputSent */
  te_interop_buffer_free(out);
  CHECK(te_sdk_release(observer) == TE_INTEROP_OK);
  CHECK(te_sdk_release(view) == TE_INTEROP_OK);
  CHECK(te_sdk_release(writer) == TE_INTEROP_OK);
}

static void collect(uint64_t operation, const char *expected) {
  Args a = {0};
  put(&a, operation, 8);
  te_interop_buffer out = invoke(&a, "WaitOperation.result", TE_INTEROP_OK);
  /* Observation starts with two strings: session_id and terminal text. */
  size_t offset = 4 + get(out, 0, 4);
  size_t len = get(out, offset, 4);
  CHECK(len <= out.len - offset - 4);
  CHECK(contains((te_interop_buffer){out.data + offset + 4, len}, expected));
  te_interop_buffer_free(out);
  CHECK(te_sdk_release(operation) == TE_INTEROP_OK);
}

static void local(void) {
  Args a = {0};
  text(&a, "/bin/sh");
  put(&a, 2, 4);
  text(&a, "-c");
  text(&a, "stty -echo && printf 'ready\\n'; IFS= read -r line; "
           "printf '\\033]133;C\\007got:%s\\n\\033]133;D;7\\007done\\n' \"$line\"; "
           "read -r quit");
  put(&a, 80, 4);
  put(&a, 24, 4);
  uint64_t session = object(&a, "Session.spawn");

  /* A decoder that checks trailing bytes after dispatch would kill the child. */
  put(&a, session, 8);
  put(&a, 0, 1);
  rejected(&a, "Session.shutdown", TE_INTEROP_INVALID_ARGUMENT);
  put(&a, session, 8);
  text(&a, "ready");
  put(&a, 5000, 4);
  collect(object(&a, "Session.wait_text"), "ready");

  put(&a, session, 8);
  te_interop_buffer out = invoke(&a, "Session.document_json", TE_INTEROP_OK);
  CHECK(out.len == 1 && out.data[0] == 0); /* No capture by default. */
  te_interop_buffer_free(out);
  put(&a, session, 8);
  put(&a, 8, 4);    /* max_commands */
  put(&a, 8192, 8); /* max_bytes */
  put(&a, 4096, 8); /* max_output_bytes */
  put(&a, 0, 1);    /* no screens */
  unit(&a, "Session.start_document");

  controllers(session);
  text(&a, "{\"visible_text\":\"done\"}");
  uint64_t condition = object(&a, "Condition.from_json");
  put(&a, session, 8);
  text(&a, "sdk\r"); /* Vec<u8> has the same length prefix as a string. */
  put(&a, condition, 8);
  put(&a, 5000, 4);
  put(&a, 0, 1); /* no revision guard */
  uint64_t operation = object(&a, "Session.interact");
  CHECK(te_sdk_release(condition) == TE_INTEROP_OK);
  collect(operation, "got:C-sdk");

  put(&a, session, 8);
  text(&a, "viewport");
  text(&a, "plain");
  out = invoke(&a, "Session.read", TE_INTEROP_OK);
  CHECK(get(out, 0, 4) == out.len - 4 && contains(out, "got:C-sdk"));
  te_interop_buffer_free(out);
  put(&a, session, 8);
  unit(&a, "Session.stop_document");
  put(&a, session, 8);
  out = invoke(&a, "Session.document_json", TE_INTEROP_OK);
  CHECK(get(out, 0, 1) == 1 && contains(out, "got:C-sdk"));
  te_interop_buffer_free(out);
  put(&a, session, 8);
  out = invoke(&a, "Session.command_history", TE_INTEROP_OK);
  CHECK(get(out, 0, 4) == 1); /* one OSC 133 command */
  te_interop_buffer_free(out);
  put(&a, session, 8);
  unit(&a, "Session.shutdown");
  CHECK(te_sdk_release(session) == TE_INTEROP_OK);
  put(&a, session, 8);
  rejected(&a, "Session.revision", TE_INTEROP_INVALID_ARGUMENT);
  CHECK(te_sdk_release(session) == TE_INTEROP_INVALID_ARGUMENT);
}

static void remote(void) {
  Args a = {0};
  te_interop_buffer id = invoke(&a, "remote_input_id", TE_INTEROP_OK);
  CHECK(id.len == 40 && get(id, 0, 4) == 36);
  te_interop_buffer_free(id);
  te_interop_buffer key = invoke(&a, "remote_generate_secret_key", TE_INTEROP_OK);
  CHECK(key.len == 36 && get(key, 0, 4) == 32);
  append(&a, key.data, key.len);
  te_interop_buffer_free(key);
  text(&a, "invalid-host-id");
  put(&a, 0, 4); /* no direct addresses */
  put(&a, 0, 1); /* no relay */
  rejected(&a, "RemoteClient.connect", TE_INTEROP_ENGINE_ERROR);
}

static void device(bool directory) {
  Args a = {0};
  uint64_t original = object(&a, "DeviceAppKey.generate");
  put(&a, original, 8);
  te_interop_buffer bytes = invoke(&a, "DeviceAppKey.to_bytes", TE_INTEROP_OK);
  CHECK(bytes.len == 36 && get(bytes, 0, 4) == 32);
  append(&a, bytes.data, bytes.len);
  te_interop_buffer_free(bytes);
  uint64_t restored = object(&a, "DeviceAppKey.from_bytes");
  put(&a, original, 8);
  te_interop_buffer id = invoke(&a, "DeviceAppKey.id", TE_INTEROP_OK);
  put(&a, restored, 8);
  te_interop_buffer copy = invoke(&a, "DeviceAppKey.id", TE_INTEROP_OK);
  CHECK(id.len > 4 && id.len == copy.len && !memcmp(id.data, copy.data, id.len));
  te_interop_buffer_free(copy);
  CHECK(te_sdk_release(original) == TE_INTEROP_OK);

  append(&a, id.data, id.len);
  text(&a, "192.0.2.1:1"); /* non-loopback endpoints must fail validation */
  put(&a, restored, 8);
  rejected(&a, "DeviceClient.connect", TE_INTEROP_ENGINE_ERROR);
  if (directory) {
    /* Only bind a local client. Host validation precedes any directory RPC. */
    append(&a, id.data, id.len);
    text(&a, "127.0.0.1:1");
    put(&a, restored, 8);
    uint64_t client = object(&a, "DeviceClient.connect");
    put(&a, client, 8);
    text(&a, "invalid-host-id");
    rejected(&a, "DeviceClient.directory", TE_INTEROP_ENGINE_ERROR);
    put(&a, client, 8);
    unit(&a, "DeviceClient.shutdown");
    CHECK(te_sdk_release(client) == TE_INTEROP_OK);
  }
  te_interop_buffer_free(id);
  CHECK(te_sdk_release(restored) == TE_INTEROP_OK);
}

int main(int argc, char **argv) {
  bool use_remote = false, use_device = false, directory = false;
  for (int i = 1; i < argc; ++i) {
    if (!strcmp(argv[i], "--remote"))
      use_remote = true;
    else if (!strcmp(argv[i], "--device"))
      use_device = true;
    else if (!strcmp(argv[i], "--directory"))
      directory = true;
    else {
      fprintf(stderr, "usage: %s [--remote] [--device] [--directory]\n", argv[0]);
      return EXIT_FAILURE;
    }
  }
  CHECK(te_sdk_abi_compatible(te_interop_abi_version()));
  CHECK(!te_sdk_abi_compatible(TE_INTEROP_ABI_VERSION));
  CHECK(!te_sdk_abi_compatible(UINT32_C(0x00020000)));
  CHECK(te_sdk_abi_compatible(TE_SDK_ABI_VERSION + 1));
  te_interop_buffer schema = {0};
  CHECK(te_sdk_schema(&schema) == TE_INTEROP_OK);
  CHECK(contains(schema, "\"types\"") && contains(schema, "\"methods\"") &&
        contains(schema, "\"Session\"") && contains(schema, "\"spawn\""));
  te_interop_buffer error = {0};
  CHECK(te_sdk_validate(schema.data, schema.len, &error) == TE_INTEROP_OK);
  CHECK(error.data == NULL && error.len == 0);
  te_interop_buffer_free(error);
  CHECK(te_sdk_validate(schema.data, schema.len / 2, &error) ==
        TE_INTEROP_INVALID_ARGUMENT);
  CHECK(error.data && error.len);
  te_interop_buffer_free(error);
  te_interop_buffer_free(schema);
  local();
  if (use_remote || use_device || directory)
    remote();
  if (use_device || directory)
    device(directory);
  puts("C SDK consumer: schema, handles, PTY, controllers, automation and history passed");
  return EXIT_SUCCESS;
}
