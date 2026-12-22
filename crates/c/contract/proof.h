/* Proof entry points and values shared by local, remote and device clients. */
#ifndef SDK_PROOF_H
#define SDK_PROOF_H
#include "sdk-schema.h"

void prove_local(void);
void prove_remote(const char *scratch);
void prove_device(void);

/* One KeyInput argument: use SDK_KEY in the format and SDK_PRESS for its values. */
#define SDK_KEY " uuuunsb "
#define SDK_PRESS(key, text)                                                   \
  SDK_KeyAction_Press, SDK_PhysicalKey_##key, 0, 0, text, 0

/* An owned copy of one encoded value, for use as a later argument. */
typedef struct {
  uint8_t *data;
  size_t len;
} sdk_encoded;
sdk_encoded sdk_copy(const sdk_reader *r, size_t start);
#define SDK_RAW(value) (value).data, (value).len

const char *sdk_environment(const char *name);
void sdk_key_from_environment(const char *name, uint8_t key[32]);

/* Requires RemoteInputStatus.Accepted, then reads and releases its receipt. */
typedef struct {
  uint64_t start, end;
} sdk_range;
sdk_range sdk_accepted(sdk_reply reply);

/* Consumes a RemoteObservation. The caller frees text. */
typedef struct {
  char *text;
  uint32_t columns, rows;
} sdk_screen;
sdk_screen sdk_remote_screen(sdk_reply reply);

/* Synchronize, then wait for change events until the text is visible. session is
 * the encoded DeviceSession argument, or empty for a bound receiver. */
void sdk_await_text(const char *sync, const char *watch, uint64_t receiver,
                    sdk_encoded session, const char *expected);

/* Consumes a RemoteSemanticUpdate and returns its encoded cursor. */
sdk_encoded sdk_semantic_cursor(sdk_reply reply);

/* Checks the manifest, its JSON round trip and that its content ID survives.
 * Returns a restored manifest handle. The original stays with the caller. */
uint64_t sdk_restore_manifest(uint64_t manifest);
void sdk_check_session(uint64_t manifest, const char *expected);
#endif
