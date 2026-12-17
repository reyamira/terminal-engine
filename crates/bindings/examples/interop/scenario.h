/* Consumer-side scenario shared by the C executable and Node-API addon. */
#ifndef TERMINAL_ENGINE_INTEROP_SCENARIO_H
#define TERMINAL_ENGINE_INTEROP_SCENARIO_H
#include "terminal-engine-interop.h"
#ifdef __cplusplus
extern "C" {
#endif
/* program must accept POSIX sh's -c argument. Input must contain a newline.
 * The caller owns report.text and error, following the adapter's buffer rules.
 */
uint32_t interop_scenario(const char *program, const uint8_t *input, size_t len,
                          te_interop_observation *report, uint64_t *start,
                          uint64_t *end, te_interop_buffer *error);
#ifdef __cplusplus
}
#endif
#endif
