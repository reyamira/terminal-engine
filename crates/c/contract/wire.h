/* Calls te_sdk_call and checks both directions against the generated layouts. */
#ifndef SDK_WIRE_H
#define SDK_WIRE_H
#include "terminal-engine-interop.h"
#include <stdbool.h>

/* Failures name the current method, then stop the proof. */
_Noreturn void sdk_fail(const char *detail);
_Noreturn void sdk_fail_at(const char *file, int line, const char *detail);
#define CHECK(test)                                                            \
  do {                                                                         \
    if (!(test))                                                               \
      sdk_fail_at(__FILE__, __LINE__, #test);                                  \
  } while (0)

/* Bounds-checked cursor over one encoded value. A releasing walk also gives up
 * every object handle in the value. */
typedef struct {
  const uint8_t *data;
  size_t len, at;
  bool release;
} sdk_reader;
void sdk_advance(sdk_reader *r, size_t len);
uint64_t sdk_number(sdk_reader *r, size_t width);
bool sdk_flag(sdk_reader *r);
void sdk_blob(sdk_reader *r);
void sdk_handle(sdk_reader *r);
char *sdk_string(sdk_reader *r); /* The caller frees the copy. */

typedef struct {
  const char *name, *feature;
  void (*args)(sdk_reader *r);
  void (*result)(sdk_reader *r);
  void (*error)(sdk_reader *r);
  bool has_args, has_listener;
  bool completed; /* The operation returned its result or its typed error. */
} sdk_method;
extern sdk_method sdk_methods[];
extern const size_t sdk_method_count, sdk_type_count;

typedef struct {
  const sdk_method *method;
  uint32_t status; /* TE_INTEROP_OK or TE_INTEROP_ENGINE_ERROR */
  te_interop_buffer bytes;
} sdk_reply;

/* Argument formats, in wire order. Spaces have no effect.
 *   b int       u8 or bool          u uint32_t   u32 or enum tag
 *   i int32_t   i32                 h uint64_t   u64 or object handle
 *   d double    f64                 s string     UTF-8 text
 *   y ptr, len  length and bytes    r ptr, len   already encoded bytes
 *   n           absent option       +            present option, value follows */
sdk_reply sdk_invoke(const char *method, const char *format, ...);
sdk_reply sdk_listen(uint64_t context, te_sdk_event_fn listener,
                     const char *method, const char *format, ...);
sdk_reply sdk_ok(const char *method, const char *format, ...);
void sdk_run(const char *method, const char *format, ...);
bool sdk_try(const char *method, const char *format, ...);
uint64_t sdk_object(const char *method, const char *format, ...);
uint64_t sdk_value(const char *method, const char *format, ...);
char *sdk_text(const char *method, const char *format, ...);
#define SDK_ANY_ERROR UINT32_MAX
void sdk_rejects(uint32_t error_tag, const char *method, const char *format, ...);

sdk_reader sdk_read(const sdk_reply *reply);
void sdk_free(sdk_reply *reply);    /* Object handles stay with the caller. */
void sdk_discard(sdk_reply *reply); /* Releases each object handle once. */
void sdk_release(uint64_t handle);

/* Every method of the feature must have completed at least once. */
void sdk_require_coverage(const char *feature);

/* Reach every dispatcher entry with malformed arguments, without an effect. */
void sdk_probe_dispatch(void);
#endif
