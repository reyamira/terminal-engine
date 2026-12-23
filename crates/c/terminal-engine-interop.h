/* Terminal Engine native SDK: x86_64 Linux, glibc, System V C ABI.
 * Forward stability starts with the first final SDK distributed after 1.6.0.
 * Earlier SDKs and prereleases remain previews. See docs/compatibility.md.
 * The library exports the functions below. Only SDK spawn takes a listener.
 * In stable ABI family 1, additions preserve existing layouts, function
 * signatures, ownership rules and numeric status values. Use default C packing.
 */
#ifndef TERMINAL_ENGINE_INTEROP_H
#define TERMINAL_ENGINE_INTEROP_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

/* Check this scalar before passing handles or structs across the boundary.
 * The upper 16 bits identify the ABI family. The lower 16 bits count
 * compatible additions. A newer library minor accepts an older client.
 * The direct interface below requires ABI 1.1; the SDK extension requires 1.2.
 * te_interop_abi_version reports the library's highest supported revision. */
#define TE_INTEROP_ABI_VERSION UINT32_C(0x00010001)
uint32_t te_interop_abi_version(void);

static inline int te_interop_abi_compatible(uint32_t runtime) {
  return (runtime >> 16) == (TE_INTEROP_ABI_VERSION >> 16) &&
         runtime >= TE_INTEROP_ABI_VERSION;
}

/* Check this revision before resolving or calling any te_sdk_* entry point.
 * A direct ABI 1.1 library need not export those symbols. */
#define TE_SDK_ABI_VERSION UINT32_C(0x00010002)
static inline int te_sdk_abi_compatible(uint32_t runtime) {
  return (runtime >> 16) == (TE_SDK_ABI_VERSION >> 16) &&
         runtime >= TE_SDK_ABI_VERSION;
}

#define TE_INTEROP_OK UINT32_C(0)
#define TE_INTEROP_ENGINE_ERROR UINT32_C(1)
#define TE_INTEROP_INVALID_ARGUMENT UINT32_C(2)
#define TE_INTEROP_TIMED_OUT UINT32_C(3)
#define TE_INTEROP_CLOSED UINT32_C(4)
#define TE_INTEROP_PANIC UINT32_C(5)
#define TE_INTEROP_CANCELLED UINT32_C(6)
#define TE_INTEROP_ALREADY_COMPLETED UINT32_C(7)
#define TE_INTEROP_BUSY UINT32_C(8)

/* OK means success. ENGINE_ERROR covers other engine failures. PANIC
 * reports a caught Rust unwind. Treat unknown nonzero statuses as failures.
 * Diagnostics are UTF-8 text, not machine-readable status codes. */

typedef struct InteropSession te_interop_session;
typedef struct WaitOperation te_interop_wait;
typedef struct {
  uint8_t *data;
  size_t len;
} te_interop_buffer;
typedef struct {
  te_interop_buffer text;
  uint64_t revision;
  uint32_t columns, rows;
  uint8_t alive, output_drained, has_exit_code;
  int32_t exit_code;
} te_interop_observation;

/* LP64 ABI: reject accidental packing or a mismatched target at build time. */
#ifdef __cplusplus
#define TE_ABI_ASSERT static_assert
#define TE_ALIGNOF alignof
#else
#define TE_ABI_ASSERT _Static_assert
#define TE_ALIGNOF _Alignof
#endif
TE_ABI_ASSERT(sizeof(te_interop_buffer) == 16 &&
              TE_ALIGNOF(te_interop_buffer) == 8 &&
              offsetof(te_interop_buffer, len) == 8, "unexpected buffer ABI");
TE_ABI_ASSERT(sizeof(te_interop_observation) == 40 &&
              TE_ALIGNOF(te_interop_observation) == 8 &&
              offsetof(te_interop_observation, revision) == 16 &&
              offsetof(te_interop_observation, columns) == 24 &&
              offsetof(te_interop_observation, rows) == 28 &&
              offsetof(te_interop_observation, alive) == 32 &&
              offsetof(te_interop_observation, output_drained) == 33 &&
              offsetof(te_interop_observation, has_exit_code) == 34 &&
              offsetof(te_interop_observation, exit_code) == 36,
              "unexpected observation ABI");
#undef TE_ALIGNOF
#undef TE_ABI_ASSERT

/* Pointer contract:
 * - All output pointers are valid, writable, non-overlapping and exclusive.
 * - Input strings are NUL-terminated UTF-8; byte buffers can contain any bytes.
 * - NULL arguments/bytes are allowed only when their count/length is zero.
 * - Input storage remains valid until its call returns; Rust retains no borrow.
 * - NULL required pointers and oversized input lengths return INVALID_ARGUMENT.
 *   If error is NULL, the call is rejected without an error buffer.
 * - Every accepted call initializes error to an owned buffer (empty on success).
 * - Free every error and successful observation.text exactly once with
 *   te_interop_buffer_free; never use the host allocator to release them.
 * - Other outputs are usable only on success. Spawn clears *out on failure.
 * - Free output buffers before reusing output storage. Buffers are not strings.
 * - Calls may overlap on a live handle. Shutdown stops the owner and joins it;
 *   a pending wait can finish or report CLOSED. Shutdown does not free handles.
 *   After all calls on a handle return, free it exactly once. Session free
 *   also shuts down the owner. Free consumes the handle even on shutdown error.
 *   Never access a freed handle. Wait handles and buffers outlive the session.
 * - Calls are synchronous and can block. Use a foreign worker, not a UI loop.
 * - Panic conversion does not protect against invalid pointers, UB, or aborts.
 * - Input receipts prove admission only, not child processing or causality.
 */
uint32_t te_interop_spawn(const char *program, const char *const *arguments,
                          size_t argument_count, uint32_t columns,
                          uint32_t rows, te_interop_session **out,
                          te_interop_buffer *error);
uint32_t te_interop_send(const te_interop_session *session,
                         const uint8_t *bytes, size_t len, uint64_t *start,
                         uint64_t *end, te_interop_buffer *error);
uint32_t te_interop_resize(const te_interop_session *session, uint32_t columns,
                           uint32_t rows, te_interop_buffer *error);
uint32_t te_interop_wait_text(const te_interop_session *session,
                              const char *expected, uint32_t timeout_ms,
                              te_interop_observation *out,
                              te_interop_buffer *error);
uint32_t te_interop_wait_exit(const te_interop_session *session,
                              uint32_t timeout_ms, te_interop_observation *out,
                              te_interop_buffer *error);

/* Since ABI 1.1: start registers the wait and clears *out on
 * failure. The timeout starts at registration, not at result collection.
 * A session accepts one pending wait. Another start returns BUSY until the
 * owner completes the first wait. Collect its result to observe cancellation.
 * result blocks and consumes the outcome once, even on timeout or cancellation.
 * A second collector gets ALREADY_COMPLETED. cancel may run concurrently
 * with result and is idempotent. It cannot override a completed outcome.
 * Free each wait once after all its calls return, even after session shutdown.
 * Freeing an uncollected wait requests cancellation. Neither cancel nor free
 * closes the session or affects other waits. */
uint32_t te_interop_wait_text_start(const te_interop_session *session,
                                    const char *expected, uint32_t timeout_ms,
                                    const te_interop_wait **out,
                                    te_interop_buffer *error);
uint32_t te_interop_wait_exit_start(const te_interop_session *session,
                                    uint32_t timeout_ms,
                                    const te_interop_wait **out,
                                    te_interop_buffer *error);
uint32_t te_interop_wait_result(const te_interop_wait *wait,
                                te_interop_observation *out,
                                te_interop_buffer *error);
uint32_t te_interop_wait_cancel(const te_interop_wait *wait,
                                te_interop_buffer *error);
uint32_t te_interop_wait_free(const te_interop_wait *wait,
                              te_interop_buffer *error);

uint32_t te_interop_observe(const te_interop_session *session,
                            te_interop_observation *out,
                            te_interop_buffer *error);
uint32_t te_interop_shutdown(const te_interop_session *session,
                             te_interop_buffer *error);
uint32_t te_interop_session_free(te_interop_session *session,
                                 te_interop_buffer *error);
void te_interop_buffer_free(te_interop_buffer buffer);

/* Extended interface, since ABI 1.2. Require te_sdk_abi_compatible first.
 * Use te_sdk_schema to discover the available methods.
 * The caller owns *out for every status. Free it with te_interop_buffer_free.
 * The schema is UTF-8 JSON. Its ordered fields and variants define the wire
 * layout. Missing features do not grant any operations.
 *
 * Method names are NUL-terminated UTF-8: "Owner.method" or "global_function".
 * Encode receiver first for non-static methods, then arguments in order.
 * Skip Option<EventListener> entirely: use the callback parameters instead.
 * All numbers are little endian, no padding. bool and Option have one byte
 * (0/1); present options append the value. Strings are UTF-8. Strings, vectors
 * and maps start with a u32 byte/element/pair count. Records concatenate
 * fields; enums/errors start with their zero-based u32 variant, then fields.
 * Unit () has no bytes. A successful call returns the encoded result, status
 * ENGINE_ERROR returns the method's encoded error, other failures UTF-8 text.
 * PANIC includes result encoding failures. The operation may have completed;
 * do not replay input on that basis. After ABI negotiation, verify te_sdk_*
 * symbols when loading them dynamically before using a replacement library.
 * Arguments must stay valid until return. NULL args requires zero length.
 *
 * Object values are nonzero u64 handles, not pointers. Never store them on
 * disk or accept them from another process. Pass only live, correctly typed
 * handles. Each returned handle (including nested values) requires exactly
 * one release. Calls borrow handles; release after the last call. Use
 * shutdown for deterministic close. Never unload with live objects or calls.
 * Calls are synchronous and can block. Calls may overlap on live handles.
 * Release each handle only after all calls that borrow it have returned.
 *
 * A non-NULL listener transfers its context at call entry, even on failure.
 * The owner calls it synchronously with a borrowed Event. Copy data before
 * returning. Do not block, unwind or re-enter the owner from the callback.
 * Exactly one final call with NULL event and zero length releases the context.
 * Final cleanup may run on the owner, calling or releasing thread, including
 * before te_sdk_call returns on failure. Cleanup must not assume thread affinity.
 * With no listener pass NULL and context 0. Session shutdown joins the owner. */
typedef void (*te_sdk_event_fn)(uint64_t context, uint64_t sequence,
                                const uint8_t *event, size_t len);
uint32_t te_sdk_schema(te_interop_buffer *out);
/* Validate an expected schema subset before calling typed SDK methods.
 * Required features must exist. Required type and method descriptors must
 * match exactly, including ordered fields, variants and arguments.
 * The runtime may add features, named types and methods.
 * Malformed schemas, duplicate methods and mismatches return INVALID_ARGUMENT.
 * schema is length-delimited UTF-8 JSON; NULL requires zero length.
 * error follows the pointer and ownership contract above. */
uint32_t te_sdk_validate(const uint8_t *schema, size_t len,
                         te_interop_buffer *error);
uint32_t te_sdk_call(const char *method, const uint8_t *args, size_t len,
                     uint64_t context, te_sdk_event_fn listener,
                     te_interop_buffer *out);
uint32_t te_sdk_release(uint64_t handle);

#ifdef __cplusplus
}
#endif
#endif
