#ifndef TE_GO_BRIDGE_H
#define TE_GO_BRIDGE_H
#include <terminal-engine-interop.h>
uint32_t te_go_call(const char *method, const uint8_t *args, size_t len,
                    uint64_t context, te_interop_buffer *out);
#endif
