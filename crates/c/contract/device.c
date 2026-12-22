/* Approved applications against the live device services of the fixture. */
#include "proof.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define NO_SESSION ((sdk_encoded){0})

static uint64_t key_from(const char *name) {
  uint8_t bytes[32];
  sdk_key_from_environment(name, bytes);
  uint64_t key =
      sdk_object("DeviceAppKey.from_bytes", "y", bytes, sizeof(bytes));
  sdk_reply exported = sdk_ok("DeviceAppKey.to_bytes", "h", key);
  CHECK(exported.bytes.len == 36 &&
        !memcmp(exported.bytes.data + 4, bytes, sizeof(bytes)));
  sdk_discard(&exported);
  return key;
}

static uint64_t connect_as(sdk_encoded endpoint, const char *key_name) {
  uint64_t key = key_from(key_name);
  uint64_t client =
      sdk_object("DeviceClient.connect", "rh", SDK_RAW(endpoint), key);
  char *key_id = sdk_text("DeviceAppKey.id", "h", key);
  char *client_id = sdk_text("DeviceClient.id", "h", client);
  CHECK(!strcmp(key_id, client_id));
  free(key_id);
  free(client_id);
  sdk_release(key);
  return client;
}

/* Returns the first encoded DeviceSession. */
static sdk_encoded first_session(uint64_t client, const char *host) {
  sdk_reply sessions = sdk_ok("DeviceClient.sessions", "hs", client, host);
  sdk_reader r = sdk_read(&sessions);
  CHECK(sdk_number(&r, 4));
  size_t start = r.at;
  sdk_walk_DeviceSession(&r);
  sdk_encoded session = sdk_copy(&r, start);
  sdk_discard(&sessions);
  return session;
}

static void check_directory(sdk_reply entry, const char *host,
                            sdk_encoded session) {
  sdk_reader r = sdk_read(&entry);
  char *owner = sdk_string(&r);
  CHECK(!strcmp(owner, host));
  free(owner);
  CHECK(sdk_number(&r, 4) == 1);
  CHECK(session.len <= r.len - r.at &&
        !memcmp(r.data + r.at, session.data, session.len));
  sdk_discard(&entry);
}

static void discovery(uint64_t client, const char *host, sdk_encoded session) {
  sdk_reply hosts = sdk_ok("DeviceClient.hosts", "h", client);
  sdk_reader r = sdk_read(&hosts);
  CHECK(sdk_number(&r, 4) == 1);
  char *listed = sdk_string(&r);
  CHECK(!strcmp(listed, host));
  free(listed);
  sdk_discard(&hosts);

  check_directory(sdk_ok("DeviceClient.directory", "hs", client, host), host,
                  session);
  /* An entry without sessions is out of date, so the watch returns at once. */
  check_directory(sdk_ok("DeviceClient.watch_directory", "hsuhu", client, host,
                         0, UINT64_MAX, 5000),
                  host, session);
}

static void writer_client(uint64_t client, sdk_encoded session,
                          const char *session_id) {
  sdk_run("DeviceClient.watch", "hru", client, SDK_RAW(session), 5000);
  char *id = sdk_text("remote_input_id", "");
  sdk_rejects(SDK_ANY_ERROR, "DeviceClient.input", "hrsy", client,
              SDK_RAW(session), id, "no-lease\n", (size_t)9);
  free(id);
  sdk_run("DeviceClient.claim", "hr", client, SDK_RAW(session));
  id = sdk_text("remote_input_id", "");
  sdk_range sent = sdk_accepted(sdk_invoke("DeviceClient.input", "hrsy", client,
                                           SDK_RAW(session), id, "c-device\n",
                                           (size_t)9));
  CHECK(sent.end - sent.start == 9);
  sdk_range recovered = sdk_accepted(sdk_invoke(
      "DeviceClient.receipt", "hrs", client, SDK_RAW(session), id));
  CHECK(recovered.start == sent.start && recovered.end == sent.end);
  free(id);
  sdk_await_text("DeviceClient.sync", "DeviceClient.watch", client, session,
                 "c-device");
  id = sdk_text("remote_input_id", "");
  sdk_range typed = sdk_accepted(
      sdk_invoke("DeviceClient.key", "hrs" SDK_KEY, client, SDK_RAW(session),
                 id, SDK_PRESS(Unidentified, "c-typed")));
  CHECK(typed.start == sent.end && typed.end - typed.start == 7);
  free(id);
  sdk_await_text("DeviceClient.sync", "DeviceClient.watch", client, session,
                 "c-typed");
  sdk_run("DeviceClient.resize", "hruu", client, SDK_RAW(session), 92, 30);
  sdk_screen resized = sdk_remote_screen(
      sdk_ok("DeviceClient.sync", "hr", client, SDK_RAW(session)));
  CHECK(resized.columns == 92 && resized.rows == 30);
  free(resized.text);
  sdk_run("DeviceClient.release", "hr", client, SDK_RAW(session));
  id = sdk_text("remote_input_id", "");
  sdk_rejects(SDK_ANY_ERROR, "DeviceClient.input", "hrsy", client,
              SDK_RAW(session), id, "released\n", (size_t)9);
  free(id);

  free(sdk_text("DeviceClient.diagnostics_json", "hr", client,
                SDK_RAW(session)));
  free(sdk_text("DeviceClient.history_json", "hrnu", client, SDK_RAW(session),
                8));
  sdk_run("DeviceClient.checkpoint", "hr", client, SDK_RAW(session));
  uint64_t manifest =
      sdk_object("DeviceClient.export_artifact", "hru", client,
                 SDK_RAW(session), SDK_ArtifactKind_Checkpoint);
  uint64_t restored = sdk_restore_manifest(manifest);
  sdk_check_session(restored, session_id);
  sdk_run("DeviceClient.artifact_range", "hrhh", client, SDK_RAW(session),
          restored, UINT64_C(0));
  sdk_release(manifest);
  sdk_release(restored);
}

static void check_lease(uint64_t target, uint32_t expected) {
  CHECK(sdk_value("DeviceTarget.lease", "h", target) == expected);
}

static void writer_target(uint64_t client, sdk_encoded session) {
  uint64_t target =
      sdk_object("DeviceClient.target", "hr", client, SDK_RAW(session));
  sdk_reply bound = sdk_ok("DeviceTarget.session", "h", target);
  CHECK(bound.bytes.len == session.len &&
        !memcmp(bound.bytes.data, session.data, session.len));
  sdk_discard(&bound);
  check_lease(target, SDK_DeviceLeaseState_Unclaimed);
  sdk_encoded cursor =
      sdk_semantic_cursor(sdk_ok("DeviceTarget.semantic_snapshot", "h", target));
  sdk_rejects(SDK_RemoteError_TimedOut, "DeviceTarget.semantic_watch", "hru",
              target, SDK_RAW(cursor), 20);
  free(cursor.data);

  sdk_run("DeviceTarget.watch", "hu", target, 5000); /* the initial image */
  sdk_run("DeviceTarget.claim", "h", target);
  check_lease(target, SDK_DeviceLeaseState_Held);
  char *id = sdk_text("remote_input_id", "");
  sdk_range sent = sdk_accepted(sdk_invoke("DeviceTarget.input", "hsy", target,
                                           id, "c-target\n", (size_t)9));
  sdk_range recovered =
      sdk_accepted(sdk_invoke("DeviceTarget.receipt", "hs", target, id));
  CHECK(recovered.start == sent.start && recovered.end == sent.end);
  free(id);
  id = sdk_text("remote_input_id", "");
  sdk_accepted(sdk_invoke("DeviceTarget.key", "hs" SDK_KEY, target, id,
                          SDK_PRESS(Unidentified, "c-bound")));
  free(id);
  sdk_await_text("DeviceTarget.sync", "DeviceTarget.watch", target, NO_SESSION,
                 "c-bound");
  sdk_run("DeviceTarget.resize", "huu", target, 100, 31);
  free(sdk_text("DeviceTarget.diagnostics_json", "h", target));
  free(sdk_text("DeviceTarget.history_json", "hnu", target, 8));
  sdk_run("DeviceTarget.checkpoint", "h", target);
  uint64_t manifest = sdk_object("DeviceTarget.export_artifact", "hu", target,
                                 SDK_ArtifactKind_Checkpoint);
  sdk_run("DeviceTarget.artifact_range", "hhh", target, manifest, UINT64_C(0));
  sdk_release(manifest);
  sdk_run("DeviceTarget.release", "h", target);
  check_lease(target, SDK_DeviceLeaseState_Unclaimed);
  sdk_run("DeviceTarget.shutdown", "h", target);
  sdk_rejects(SDK_RemoteError_Closed, "DeviceTarget.sync", "h", target);
  sdk_release(target);
}

/* The reader can discover and synchronize. It cannot write or read history. */
static void reader_client(uint64_t reader, const char *host) {
  sdk_encoded session = first_session(reader, host);
  sdk_await_text("DeviceClient.sync", "DeviceClient.watch", reader, session,
                 "c-device");
  sdk_rejects(SDK_ANY_ERROR, "DeviceClient.claim", "hr", reader,
              SDK_RAW(session));
  char *id = sdk_text("remote_input_id", "");
  sdk_rejects(SDK_ANY_ERROR, "DeviceClient.input", "hrsy", reader,
              SDK_RAW(session), id, "denied\n", (size_t)7);
  free(id);
  sdk_rejects(SDK_ANY_ERROR, "DeviceClient.checkpoint", "hr", reader,
              SDK_RAW(session));
  sdk_rejects(SDK_ANY_ERROR, "DeviceClient.history_json", "hrnu", reader,
              SDK_RAW(session), 8);
  /* A live connection shows that the grant, not a lost link, caused those. */
  sdk_screen screen = sdk_remote_screen(
      sdk_ok("DeviceClient.sync", "hr", reader, SDK_RAW(session)));
  CHECK(!strstr(screen.text, "denied"));
  free(screen.text);
  free(session.data);
}

void prove_device(void) {
  const char *host = sdk_environment("TE_DEVICE_HOST");
  sdk_reply read = sdk_ok("device_endpoint_from_file", "s",
                          sdk_environment("TE_DEVICE_ENDPOINT"));
  sdk_reader r = sdk_read(&read);
  sdk_walk_DeviceEndpoint(&r);
  sdk_encoded endpoint = sdk_copy(&r, 0);
  sdk_discard(&read);

  uint64_t client = connect_as(endpoint, "TE_DEVICE_WRITER_KEY");
  sdk_encoded session = first_session(client, host);
  r = (sdk_reader){session.data, session.len, 0, false};
  sdk_blob(&r); /* DeviceSession.host_id */
  char *session_id = sdk_string(&r);
  discovery(client, host, session);
  writer_client(client, session, session_id);
  writer_target(client, session);

  uint64_t reader = connect_as(endpoint, "TE_DEVICE_READER_KEY");
  reader_client(reader, host);

  /* An application that the device never approved has no access. */
  uint64_t stranger_key = sdk_object("DeviceAppKey.generate", "");
  uint64_t stranger = sdk_object("DeviceClient.connect", "rh",
                                 SDK_RAW(endpoint), stranger_key);
  sdk_rejects(SDK_ANY_ERROR, "DeviceClient.sessions", "hs", stranger, host);
  sdk_run("DeviceClient.shutdown", "h", stranger);
  sdk_release(stranger);
  sdk_release(stranger_key);

  sdk_run("DeviceClient.shutdown", "h", reader);
  sdk_run("DeviceClient.shutdown", "h", client);
  sdk_rejects(SDK_RemoteError_Closed, "DeviceClient.sync", "hr", client,
              SDK_RAW(session));
  sdk_release(reader);
  sdk_release(client);
  free(session_id);
  free(session.data);
  free(endpoint.data);
  puts("C contract: device discovery, leases, input, artifacts and "
       "read-only permissions passed");
}
