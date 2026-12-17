/* Reference experiment only. No production API or ABI stability commitment.
 * The header and library must come from the same source revision and target.
 * This is an explicit C adapter over public Rust APIs, not UniFFI's private
 * ABI.
 */
#ifndef TERMINAL_ENGINE_INTEROP_H
#define TERMINAL_ENGINE_INTEROP_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

#define TE_INTEROP_OK UINT32_C(0)
#define TE_INTEROP_ENGINE_ERROR UINT32_C(1)
#define TE_INTEROP_INVALID_ARGUMENT UINT32_C(2)
#define TE_INTEROP_TIMED_OUT UINT32_C(3)
#define TE_INTEROP_CLOSED UINT32_C(4)
#define TE_INTEROP_PANIC UINT32_C(5)

typedef struct InteropSession te_interop_session;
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
 * - Other output values are usable only on success; spawn clears out on
 * failure.
 * - Free output buffers before reusing output storage. Buffers are not strings.
 * - A live handle allows calls from foreign threads. Never free a handle during
 *   any call, and never use a handle after free. Shutdown joins the owner
 * thread; free consumes the handle even if a Rust destructor unwinds.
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
uint32_t te_interop_observe(const te_interop_session *session,
                            te_interop_observation *out,
                            te_interop_buffer *error);
uint32_t te_interop_shutdown(const te_interop_session *session,
                             te_interop_buffer *error);
uint32_t te_interop_session_free(te_interop_session *session,
                                 te_interop_buffer *error);
void te_interop_buffer_free(te_interop_buffer buffer);

#ifdef __cplusplus
}
#endif
#endif
