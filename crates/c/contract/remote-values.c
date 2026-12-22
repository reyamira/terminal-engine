/* Values that direct remote clients and device applications have in common. */
#include "proof.h"
#include <stdlib.h>
#include <string.h>

sdk_encoded sdk_copy(const sdk_reader *r, size_t start) {
  CHECK(start < r->at);
  sdk_encoded copy = {malloc(r->at - start), r->at - start};
  CHECK(copy.data);
  memcpy(copy.data, r->data + start, copy.len);
  return copy;
}

const char *sdk_environment(const char *name) {
  const char *value = getenv(name);
  if (!value || !*value)
    sdk_fail(name);
  return value;
}

static uint8_t hex_digit(char c) {
  static const char digits[] = "0123456789abcdef";
  const char *found = c ? strchr(digits, c) : NULL;
  CHECK(found);
  return (uint8_t)(found - digits);
}

void sdk_key_from_environment(const char *name, uint8_t key[32]) {
  const char *hex = sdk_environment(name);
  CHECK(strlen(hex) == 64);
  for (size_t i = 0; i < 32; ++i)
    key[i] = (uint8_t)(hex_digit(hex[2 * i]) << 4 | hex_digit(hex[2 * i + 1]));
}

sdk_range sdk_accepted(sdk_reply reply) {
  CHECK(reply.status == TE_INTEROP_OK);
  sdk_reader r = sdk_read(&reply);
  CHECK(sdk_number(&r, 4) == SDK_RemoteInputStatus_Accepted);
  uint64_t receipt = sdk_number(&r, 8);
  sdk_range range = {sdk_value("InputReceipt.start", "h", receipt),
                     sdk_value("InputReceipt.end", "h", receipt)};
  CHECK(sdk_number(&r, 8) == range.end - range.start); /* accepted_bytes */
  sdk_discard(&reply);
  return range;
}

sdk_screen sdk_remote_screen(sdk_reply reply) {
  CHECK(reply.status == TE_INTEROP_OK);
  sdk_reader r = sdk_read(&reply);
  sdk_walk_RemoteCursor(&r);
  sdk_walk_RemoteSyncOutcome(&r);
  sdk_blob(&r); /* Observation.session_id */
  sdk_screen screen = {.text = sdk_string(&r)};
  sdk_advance(&r, 8); /* revision */
  screen.columns = (uint32_t)sdk_number(&r, 4);
  screen.rows = (uint32_t)sdk_number(&r, 4);
  sdk_discard(&reply);
  return screen;
}

void sdk_await_text(const char *sync, const char *watch, uint64_t receiver,
                    sdk_encoded session, const char *expected) {
  sdk_reply reply = sdk_ok(sync, "hr", receiver, SDK_RAW(session));
  for (;;) {
    sdk_screen screen = sdk_remote_screen(reply);
    bool visible = strstr(screen.text, expected);
    free(screen.text);
    if (visible)
      return;
    /* An idle session times out here and fails the proof. */
    reply = sdk_ok(watch, "hru", receiver, SDK_RAW(session), 5000);
  }
}

sdk_encoded sdk_semantic_cursor(sdk_reply reply) {
  CHECK(reply.status == TE_INTEROP_OK);
  sdk_reader r = sdk_read(&reply);
  sdk_walk_RemoteSemanticCursor(&r);
  sdk_encoded cursor = sdk_copy(&r, 0);
  sdk_discard(&reply);
  return cursor;
}

uint64_t sdk_restore_manifest(uint64_t manifest) {
  char *json = sdk_text("ArtifactManifest.to_json", "h", manifest);
  uint64_t restored = sdk_object("ArtifactManifest.from_json", "s", json);
  free(json);
  sdk_rejects(SDK_RemoteError_Invalid, "ArtifactManifest.from_json", "s", "{}");
  CHECK(sdk_value("ArtifactManifest.kind", "h", restored) ==
        SDK_ArtifactKind_Checkpoint);
  uint64_t size = sdk_value("ArtifactManifest.size", "h", manifest);
  CHECK(size && size == sdk_value("ArtifactManifest.size", "h", restored));
  sdk_reply first = sdk_ok("ArtifactManifest.content_id", "h", manifest);
  sdk_reply second = sdk_ok("ArtifactManifest.content_id", "h", restored);
  CHECK(first.bytes.len == 36 && second.bytes.len == 36 &&
        !memcmp(first.bytes.data, second.bytes.data, 36));
  sdk_discard(&first);
  sdk_discard(&second);
  return restored;
}

void sdk_check_session(uint64_t manifest, const char *expected) {
  char *session = sdk_text("ArtifactManifest.session_id", "h", manifest);
  CHECK(!strcmp(session, expected));
  free(session);
}
