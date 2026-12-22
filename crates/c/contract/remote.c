/* Authenticated direct clients against the live host of the remote fixture. */
#include "proof.h"
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define NO_SESSION ((sdk_encoded){0})

static uint64_t connect_as(const char *key_name) {
  uint8_t key[32];
  sdk_key_from_environment(key_name, key);
  const char *host = sdk_environment("TERMINAL_ENGINE_REMOTE_PROOF_HOST_ID");
  /* One direct address per line, encoded as Vec<String>. */
  const char *lines = sdk_environment("TERMINAL_ENGINE_REMOTE_PROOF_ADDRESSES");
  size_t capacity = 4;
  for (const char *c = lines; *c; ++c)
    capacity += *c == '\n' ? 5 : 1;
  capacity += 4;
  uint8_t *addresses = calloc(1, capacity);
  CHECK(addresses);
  size_t at = 4;
  uint32_t count = 0;
  for (const char *line = lines; line;) {
    const char *end = strchr(line, '\n');
    size_t len = end ? (size_t)(end - line) : strlen(line);
    CHECK(len && len < 256);
    addresses[at] = (uint8_t)len;
    memcpy(addresses + at + 4, line, len);
    at += 4 + len;
    ++count;
    line = end ? end + 1 : NULL;
  }
  CHECK(count < 256);
  addresses[0] = (uint8_t)count;
  uint64_t client = sdk_object("RemoteClient.connect", "ysrn", key,
                               sizeof(key), host, addresses, at);
  free(addresses);
  return client;
}

static uint64_t cursor_revision(sdk_encoded cursor) {
  sdk_reader r = {cursor.data, cursor.len, 0, false};
  sdk_blob(&r);
  return sdk_number(&r, 8);
}

static void input(uint64_t client) {
  sdk_rejects(SDK_ANY_ERROR, "RemoteClient.send", "hsy", client,
              "not-an-input-id", "x", (size_t)1);
  sdk_run("RemoteClient.claim", "h", client);
  char *id = sdk_text("remote_input_id", "");
  sdk_range sent = sdk_accepted(sdk_invoke("RemoteClient.send", "hsy", client,
                                           id, "c-remote\n", (size_t)9));
  CHECK(sent.end - sent.start == 9);
  sdk_range recovered =
      sdk_accepted(sdk_invoke("RemoteClient.receipt", "hs", client, id));
  CHECK(recovered.start == sent.start && recovered.end == sent.end);
  free(id);
  sdk_await_text("RemoteClient.observe", "RemoteClient.watch", client,
                 NO_SESSION, "reply:c-remote");

  id = sdk_text("remote_input_id", "");
  sdk_range typed = sdk_accepted(sdk_invoke("RemoteClient.key", "hs" SDK_KEY,
                                            client, id,
                                            SDK_PRESS(Unidentified, "c-typed")));
  CHECK(typed.start == sent.end && typed.end - typed.start == 7);
  free(id);
  id = sdk_text("remote_input_id", "");
  sdk_accepted(sdk_invoke("RemoteClient.key", "hs" SDK_KEY, client, id,
                          SDK_PRESS(Enter, "")));
  free(id);
  sdk_await_text("RemoteClient.observe", "RemoteClient.watch", client,
                 NO_SESSION, "reply:c-typed");

  sdk_run("RemoteClient.resize", "huu", client, 92, 30);
  sdk_screen resized = sdk_remote_screen(sdk_ok("RemoteClient.observe", "h", client));
  CHECK(resized.columns == 92 && resized.rows == 30);
  free(resized.text);
}

static void artifacts(uint64_t client, const char *session,
                      const char *scratch) {
  sdk_reply checkpoint = sdk_ok("RemoteClient.checkpoint", "h", client);
  CHECK(checkpoint.bytes.len > 4);
  sdk_discard(&checkpoint);
  uint64_t manifest = sdk_object("RemoteClient.export_artifact", "hu", client,
                                 SDK_ArtifactKind_Checkpoint);
  uint64_t restored = sdk_restore_manifest(manifest);
  sdk_check_session(restored, session);
  sdk_reply range = sdk_ok("RemoteClient.artifact_range", "hhh", client,
                           restored, UINT64_C(0));
  CHECK(range.bytes.len > 4);
  sdk_discard(&range);
  sdk_rejects(SDK_RemoteError_Invalid, "RemoteClient.artifact_range", "hhh",
              client, restored, UINT64_C(1));

  char path[4096], unused[4096];
  CHECK((size_t)snprintf(path, sizeof(path), "%s/checkpoint", scratch) <
        sizeof(path));
  CHECK((size_t)snprintf(unused, sizeof(unused), "%s/download", scratch) <
        sizeof(unused));
  sdk_run("RemoteClient.download_artifact", "hhs", client, restored, path);
  FILE *file = fopen(path, "rb");
  CHECK(file && !fseek(file, 0, SEEK_END));
  CHECK((uint64_t)ftell(file) ==
        sdk_value("ArtifactManifest.size", "h", manifest));
  fclose(file);
  /* The host shares no directory, even with an otherwise unrestricted writer. */
  sdk_rejects(SDK_ANY_ERROR, "RemoteClient.upload", "hss", client, path,
              "checkpoint");
  sdk_rejects(SDK_ANY_ERROR, "RemoteClient.download", "hss", client,
              "checkpoint", unused);
  file = fopen(unused, "rb");
  CHECK(!file);
  sdk_release(manifest);
  sdk_release(restored);
}

static void *read_until_cancelled(void *argument) {
  sdk_rejects(SDK_RemoteError_Closed, "RemoteSemanticSubscription.next", "hu",
              *(uint64_t *)argument, 60000);
  return NULL;
}

static void cancellation(uint64_t client) {
  sdk_encoded cursor =
      sdk_semantic_cursor(sdk_ok("RemoteClient.semantic_snapshot", "h", client));
  uint64_t idle = sdk_object("RemoteClient.subscribe_semantic", "h+r", client,
                             SDK_RAW(cursor));
  sdk_reply saved = sdk_ok("RemoteSemanticSubscription.cursor", "h", idle);
  CHECK(saved.bytes.len == cursor.len + 1 && saved.bytes.data[0] == 1 &&
        !memcmp(saved.bytes.data + 1, cursor.data, cursor.len));
  sdk_discard(&saved);
  /* Cancellation wins whether it arrives before or during the blocked read. */
  pthread_t reader;
  CHECK(!pthread_create(&reader, NULL, read_until_cancelled, &idle));
  sdk_run("RemoteSemanticSubscription.cancel", "h", idle);
  CHECK(!pthread_join(reader, NULL));
  sdk_release(idle);
  free(cursor.data);
}

static void reconnection(uint64_t client) {
  sdk_run("RemoteClient.release", "h", client);
  sdk_run("RemoteClient.network_change", "h", client);
  sdk_run("RemoteClient.resume", "h", client);
  sdk_run("RemoteClient.claim", "h", client);
  sdk_run("RemoteClient.disconnect", "h", client);
  /* Safe reads reconnect on their own. This call only reports the live link. */
  sdk_rejects(SDK_ANY_ERROR, "RemoteClient.negotiated_protocol_json", "h",
              client);
  sdk_run("RemoteClient.reconnect", "h", client);
  sdk_await_text("RemoteClient.observe", "RemoteClient.watch", client,
                 NO_SESSION, "reply:c-typed");
  /* Reconnection restores the attachment, never the writer lease. */
  char *id = sdk_text("remote_input_id", "");
  sdk_rejects(SDK_ANY_ERROR, "RemoteClient.send", "hsy", client, id, "denied\n",
              (size_t)7);
  free(id);
}

void prove_remote(const char *scratch) {
  sdk_reply key = sdk_ok("remote_generate_secret_key", "");
  CHECK(key.bytes.len == 36);
  sdk_discard(&key);
  uint64_t client = connect_as("TERMINAL_ENGINE_REMOTE_PROOF_WRITER_KEY");
  uint64_t observer = connect_as("TERMINAL_ENGINE_REMOTE_PROOF_OBSERVER_KEY");
  char *first = sdk_text("RemoteClient.id", "h", client);
  char *second = sdk_text("RemoteClient.id", "h", observer);
  CHECK(strcmp(first, second));
  free(first);
  free(second);

  sdk_reply sessions = sdk_ok("RemoteClient.list_sessions", "h", client);
  sdk_reader r = sdk_read(&sessions);
  CHECK(sdk_number(&r, 4) == 1);
  char *session = sdk_string(&r);
  sdk_discard(&sessions);
  sdk_run("RemoteClient.attach", "hs", client, session);
  sdk_run("RemoteClient.attach", "hs", observer, session);
  free(sdk_text("RemoteClient.negotiated_protocol_json", "h", client));
  sdk_run("RemoteClient.watch", "hu", client, 5000); /* the initial image */
  free(sdk_text("RemoteClient.diagnostics_json", "h", client));

  uint64_t subscription =
      sdk_object("RemoteClient.subscribe_semantic", "hn", client);
  sdk_encoded initial = sdk_semantic_cursor(sdk_ok(
      "RemoteSemanticSubscription.next", "hu", subscription, 5000));
  input(client);
  sdk_encoded update = sdk_semantic_cursor(sdk_ok(
      "RemoteSemanticSubscription.next", "hu", subscription, 5000));
  CHECK(cursor_revision(update) > cursor_revision(initial));
  free(initial.data);
  free(update.data);
  sdk_run("RemoteSemanticSubscription.cancel", "h", subscription);
  sdk_release(subscription);

  /* The observer can read the live screen. It has no write or history grant. */
  sdk_await_text("RemoteClient.observe", "RemoteClient.watch", observer,
                 NO_SESSION, "reply:c-typed");
  sdk_rejects(SDK_RemoteError_Denied, "RemoteClient.claim", "h", observer);
  sdk_rejects(SDK_RemoteError_Denied, "RemoteClient.semantic_snapshot", "h",
              observer);
  sdk_rejects(SDK_RemoteError_Denied, "RemoteClient.checkpoint", "h", observer);
  sdk_run("RemoteClient.observe", "h", observer);

  /* The fixture enables semantic history, not document history. */
  sdk_rejects(SDK_ANY_ERROR, "RemoteClient.history_json", "hnu", client, 8);
  artifacts(client, session, scratch);
  cancellation(client);
  reconnection(client);
  free(session);

  sdk_run("RemoteClient.shutdown", "h", observer);
  sdk_run("RemoteClient.shutdown", "h", client);
  sdk_rejects(SDK_RemoteError_Closed, "RemoteClient.observe", "h", client);
  sdk_release(observer);
  sdk_release(client);
  puts("C contract: remote input, receipts, semantic reads, artifacts, "
       "reconnection and permissions passed");
}
