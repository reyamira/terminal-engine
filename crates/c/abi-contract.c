/* Compile against the installed header. Preserve these declarations for ABI 1.x;
 * new functions may be added without changing the existing declarations. */
#include <terminal-engine-interop.h>

typedef te_interop_buffer Buffer;
typedef te_interop_observation Observation;
typedef te_interop_session Session;
typedef const te_interop_wait Wait;
typedef uint32_t Status;
typedef void (*Listener)(uint64_t, uint64_t, const uint8_t *, size_t);

#define REQUIRE(expr) _Static_assert((expr), #expr)
#define SIGNATURE(name, result, ...) \
  REQUIRE(_Generic(&(name), result (*)(__VA_ARGS__): 1, default: 0))
#define FIELD(type, name, offset, value) \
  REQUIRE(offsetof(type, name) == offset); \
  REQUIRE(_Generic(&((type *)0)->name, value *: 1, default: 0))

REQUIRE(TE_INTEROP_ABI_VERSION == 0x00010001);
REQUIRE(TE_SDK_ABI_VERSION == 0x00010002);
REQUIRE(TE_INTEROP_OK == 0 && TE_INTEROP_ENGINE_ERROR == 1);
REQUIRE(TE_INTEROP_INVALID_ARGUMENT == 2 && TE_INTEROP_TIMED_OUT == 3);
REQUIRE(TE_INTEROP_CLOSED == 4 && TE_INTEROP_PANIC == 5);
REQUIRE(TE_INTEROP_CANCELLED == 6 && TE_INTEROP_ALREADY_COMPLETED == 7);
REQUIRE(TE_INTEROP_BUSY == 8);
REQUIRE(sizeof(Buffer) == 16 && _Alignof(Buffer) == 8);
FIELD(Buffer, data, 0, uint8_t *);
FIELD(Buffer, len, 8, size_t);
REQUIRE(sizeof(Observation) == 40 && _Alignof(Observation) == 8);
FIELD(Observation, text, 0, Buffer);
FIELD(Observation, revision, 16, uint64_t);
FIELD(Observation, columns, 24, uint32_t);
FIELD(Observation, rows, 28, uint32_t);
FIELD(Observation, alive, 32, uint8_t);
FIELD(Observation, output_drained, 33, uint8_t);
FIELD(Observation, has_exit_code, 34, uint8_t);
FIELD(Observation, exit_code, 36, int32_t);

SIGNATURE(te_interop_abi_version, uint32_t, void);
SIGNATURE(te_interop_buffer_free, void, Buffer);
SIGNATURE(te_interop_spawn, Status, const char *, const char *const *, size_t,
          uint32_t, uint32_t, Session **, Buffer *);
SIGNATURE(te_interop_send, Status, const Session *, const uint8_t *, size_t,
          uint64_t *, uint64_t *, Buffer *);
SIGNATURE(te_interop_resize, Status, const Session *, uint32_t, uint32_t, Buffer *);
SIGNATURE(te_interop_wait_text, Status, const Session *, const char *, uint32_t,
          Observation *, Buffer *);
SIGNATURE(te_interop_wait_exit, Status, const Session *, uint32_t, Observation *, Buffer *);
SIGNATURE(te_interop_wait_text_start, Status, const Session *, const char *, uint32_t,
          Wait **, Buffer *);
SIGNATURE(te_interop_wait_exit_start, Status, const Session *, uint32_t, Wait **, Buffer *);
SIGNATURE(te_interop_wait_result, Status, Wait *, Observation *, Buffer *);
SIGNATURE(te_interop_wait_cancel, Status, Wait *, Buffer *);
SIGNATURE(te_interop_wait_free, Status, Wait *, Buffer *);
SIGNATURE(te_interop_observe, Status, const Session *, Observation *, Buffer *);
SIGNATURE(te_interop_shutdown, Status, const Session *, Buffer *);
SIGNATURE(te_interop_session_free, Status, Session *, Buffer *);
SIGNATURE(te_sdk_schema, Status, Buffer *);
SIGNATURE(te_sdk_call, Status, const char *, const uint8_t *, size_t, uint64_t,
          Listener, Buffer *);
SIGNATURE(te_sdk_release, Status, uint64_t);
SIGNATURE(te_sdk_validate, Status, const uint8_t *, size_t, Buffer *);
