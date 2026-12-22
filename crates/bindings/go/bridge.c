#include "bridge.h"
#include "_cgo_export.h"
static void te_go_event(uint64_t context, uint64_t sequence,
                        const uint8_t *event, size_t len) {
    goTerminalEvent(context, sequence, (uint8_t *)event, len);
}
uint32_t te_go_call(const char *method, const uint8_t *args, size_t len,
                    uint64_t context, te_interop_buffer *out) {
    return te_sdk_call(method, args, len, context,
                       context ? te_go_event : NULL, out);
}
