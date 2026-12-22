#include "wire.h"
#include <ctype.h>
#include <stdarg.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
  uint8_t *data;
  size_t len, capacity;
} arguments;

static _Thread_local const char *current = "setup";

void sdk_fail_at(const char *file, int line, const char *detail) {
  fprintf(stderr, "SDK contract %s:%d: %s: %s\n", file, line, current, detail);
  exit(EXIT_FAILURE);
}

void sdk_fail(const char *detail) { sdk_fail_at("schema", 0, detail); }

void sdk_advance(sdk_reader *r, size_t len) {
  CHECK(r->at <= r->len && len <= r->len - r->at);
  r->at += len;
}

uint64_t sdk_number(sdk_reader *r, size_t width) {
  size_t start = r->at;
  sdk_advance(r, width);
  uint64_t value = 0;
  for (size_t i = 0; i < width; ++i)
    value |= (uint64_t)r->data[start + i] << (8 * i);
  return value;
}

bool sdk_flag(sdk_reader *r) {
  uint64_t value = sdk_number(r, 1);
  CHECK(value <= 1);
  return value;
}

void sdk_blob(sdk_reader *r) { sdk_advance(r, sdk_number(r, 4)); }

void sdk_handle(sdk_reader *r) {
  uint64_t handle = sdk_number(r, 8);
  CHECK(handle);
  if (r->release)
    sdk_release(handle);
}

char *sdk_string(sdk_reader *r) {
  size_t len = sdk_number(r, 4), start = r->at;
  sdk_advance(r, len);
  char *copy = malloc(len + 1);
  CHECK(copy);
  if (len)
    memcpy(copy, r->data + start, len);
  copy[len] = 0;
  return copy;
}

static void append(arguments *a, const void *data, size_t len) {
  if (!len)
    return;
  if (len > a->capacity - a->len) {
    a->capacity = (a->len + len) * 2;
    a->data = realloc(a->data, a->capacity);
    CHECK(a->data);
  }
  memcpy(a->data + a->len, data, len);
  a->len += len;
}

static void put(arguments *a, uint64_t value, size_t width) {
  uint8_t bytes[8];
  for (size_t i = 0; i < width; ++i)
    bytes[i] = (uint8_t)(value >> (8 * i));
  append(a, bytes, width);
}

static void encode(arguments *a, const char *format, va_list values) {
  for (; *format; ++format) {
    switch (*format) {
    case ' ': break;
    case 'n': put(a, 0, 1); break;
    case '+': put(a, 1, 1); break;
    case 'b': put(a, (uint64_t)va_arg(values, int), 1); break;
    case 'u': put(a, va_arg(values, uint32_t), 4); break;
    case 'i': put(a, (uint32_t)va_arg(values, int32_t), 4); break;
    case 'h': put(a, va_arg(values, uint64_t), 8); break;
    case 'd': {
      double number = va_arg(values, double);
      uint64_t bits;
      memcpy(&bits, &number, sizeof(bits));
      put(a, bits, 8);
      break;
    }
    case 's': {
      const char *text = va_arg(values, const char *);
      size_t len = strlen(text);
      put(a, len, 4);
      append(a, text, len);
      break;
    }
    case 'y':
    case 'r': {
      const void *data = va_arg(values, const void *);
      size_t len = va_arg(values, size_t);
      if (*format == 'y')
        put(a, len, 4);
      append(a, data, len);
      break;
    }
    default: sdk_fail("unknown argument format");
    }
  }
}

static bool contains(te_interop_buffer buffer, const char *text) {
  size_t len = strlen(text);
  for (size_t i = 0; len <= buffer.len && i <= buffer.len - len; ++i)
    if (!memcmp(buffer.data + i, text, len))
      return true;
  return false;
}

_Noreturn static void unexpected(uint32_t status, te_interop_buffer bytes) {
  fprintf(stderr, "%s: unexpected status %u: ", current, (unsigned)status);
  for (size_t i = 0; i < bytes.len && i < 512; ++i)
    fputc(isprint(bytes.data[i]) ? bytes.data[i] : '.', stderr);
  fputc('\n', stderr);
  exit(EXIT_FAILURE);
}

static sdk_method *find(const char *name) {
  for (size_t i = 0; i < sdk_method_count; ++i)
    if (!strcmp(sdk_methods[i].name, name))
      return &sdk_methods[i];
  sdk_fail("method is not in the installed schema");
}

static sdk_reply call(uint64_t context, te_sdk_event_fn listener,
                      const char *name, const char *format, va_list values) {
  current = name;
  sdk_method *method = find(name);
  arguments a = {0};
  encode(&a, format, values);
  sdk_reader sent = {a.data, a.len, 0, false};
  method->args(&sent);
  CHECK(sent.at == sent.len);

  sdk_reply reply = {.method = method};
  reply.status =
      te_sdk_call(name, a.data, a.len, context, listener, &reply.bytes);
  free(a.data);
  if (reply.status != TE_INTEROP_OK &&
      (reply.status != TE_INTEROP_ENGINE_ERROR || !method->error))
    unexpected(reply.status, reply.bytes);
  sdk_reader received = sdk_read(&reply);
  (reply.status == TE_INTEROP_OK ? method->result : method->error)(&received);
  CHECK(received.at == received.len);
  method->completed = true;
  return reply;
}

#define FORWARD(reply)                                                         \
  va_list values;                                                              \
  va_start(values, format);                                                    \
  sdk_reply reply = call(0, NULL, method, format, values);                     \
  va_end(values)
#define FORWARD_OK(reply)                                                      \
  FORWARD(reply);                                                              \
  if (reply.status != TE_INTEROP_OK)                                           \
  unexpected(reply.status, reply.bytes)

sdk_reply sdk_invoke(const char *method, const char *format, ...) {
  FORWARD(reply);
  return reply;
}

sdk_reply sdk_listen(uint64_t context, te_sdk_event_fn listener,
                     const char *method, const char *format, ...) {
  va_list values;
  va_start(values, format);
  sdk_reply reply = call(context, listener, method, format, values);
  va_end(values);
  return reply;
}

sdk_reply sdk_ok(const char *method, const char *format, ...) {
  FORWARD_OK(reply);
  return reply;
}

void sdk_run(const char *method, const char *format, ...) {
  FORWARD_OK(reply);
  sdk_discard(&reply);
}

bool sdk_try(const char *method, const char *format, ...) {
  FORWARD(reply);
  bool succeeded = reply.status == TE_INTEROP_OK;
  sdk_discard(&reply);
  return succeeded;
}

uint64_t sdk_object(const char *method, const char *format, ...) {
  FORWARD_OK(reply);
  sdk_reader r = sdk_read(&reply);
  CHECK(r.len == 8);
  uint64_t handle = sdk_number(&r, 8);
  sdk_free(&reply);
  return handle;
}

uint64_t sdk_value(const char *method, const char *format, ...) {
  FORWARD_OK(reply);
  sdk_reader r = sdk_read(&reply);
  CHECK(r.len && r.len <= 8);
  uint64_t value = sdk_number(&r, r.len);
  sdk_free(&reply);
  return value;
}

char *sdk_text(const char *method, const char *format, ...) {
  FORWARD_OK(reply);
  sdk_reader r = sdk_read(&reply);
  char *text = sdk_string(&r);
  CHECK(r.at == r.len);
  sdk_free(&reply);
  return text;
}

void sdk_rejects(uint32_t error_tag, const char *method, const char *format,
                 ...) {
  FORWARD(reply);
  CHECK(reply.status == TE_INTEROP_ENGINE_ERROR);
  sdk_reader r = sdk_read(&reply);
  if (error_tag != SDK_ANY_ERROR && sdk_number(&r, 4) != error_tag)
    unexpected(reply.status, reply.bytes);
  sdk_discard(&reply);
}

sdk_reader sdk_read(const sdk_reply *reply) {
  return (sdk_reader){reply->bytes.data, reply->bytes.len, 0, false};
}

void sdk_free(sdk_reply *reply) {
  te_interop_buffer_free(reply->bytes);
  reply->bytes = (te_interop_buffer){0};
}

void sdk_discard(sdk_reply *reply) {
  sdk_reader r = sdk_read(reply);
  r.release = true;
  (reply->status == TE_INTEROP_OK ? reply->method->result
                                  : reply->method->error)(&r);
  sdk_free(reply);
}

void sdk_release(uint64_t handle) {
  CHECK(te_sdk_release(handle) == TE_INTEROP_OK);
}

void sdk_require_coverage(const char *feature) {
  size_t covered = 0, missing = 0;
  for (size_t i = 0; i < sdk_method_count; ++i) {
    if (strcmp(sdk_methods[i].feature, feature))
      continue;
    if (sdk_methods[i].completed) {
      ++covered;
    } else {
      fprintf(stderr, "Not exercised: %s\n", sdk_methods[i].name);
      ++missing;
    }
  }
  CHECK(covered && !missing);
  printf("C contract: exercised all %zu %s methods\n", covered, feature);
}

static void count_release(uint64_t context, uint64_t sequence,
                          const uint8_t *event, size_t len) {
  (void)sequence;
  CHECK(!event && !len); /* A rejected call must not deliver events. */
  ++*(size_t *)(uintptr_t)context;
}

static te_interop_buffer malformed(const char *name, bool has_args,
                                   uint64_t context, te_sdk_event_fn listener) {
  /* Omit all arguments, or add a byte where the method expects none. */
  const uint8_t extra = 0;
  te_interop_buffer out = {0};
  uint32_t status = te_sdk_call(name, has_args ? NULL : &extra, !has_args,
                                context, listener, &out);
  if (status != TE_INTEROP_INVALID_ARGUMENT || !out.len)
    unexpected(status, out);
  return out;
}

void sdk_probe_dispatch(void) {
  /* Establish the diagnostic for a missing method before relying on it. */
  static const char unknown[] = "unknown SDK method";
  current = "Missing.method";
  te_interop_buffer out = malformed(current, true, 0, NULL);
  CHECK(contains(out, unknown));
  te_interop_buffer_free(out);
  for (size_t i = 0; i < sdk_method_count; ++i) {
    const sdk_method *method = &sdk_methods[i];
    current = method->name;
    out = malformed(current, method->has_args, 0, NULL);
    CHECK(!contains(out, unknown));
    te_interop_buffer_free(out);
    /* Rejection still consumes the callback context exactly once. */
    size_t released = 0;
    out = malformed(current, method->has_args, (uintptr_t)&released,
                    count_release);
    CHECK(contains(out, "unexpected listener") == !method->has_listener);
    te_interop_buffer_free(out);
    CHECK(released == 1);
  }
  printf("C contract: dispatched all %zu methods from a schema of %zu types\n",
         sdk_method_count, sdk_type_count);
}
