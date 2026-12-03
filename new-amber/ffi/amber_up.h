#ifndef AMBER_UP_H
#define AMBER_UP_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

enum amber_up_status {
  AMBER_UP_OK = 0, AMBER_UP_NEED_INPUT = 1, AMBER_UP_NEED_OUTPUT = 2,
  AMBER_UP_DONE = 3, AMBER_UP_ERROR = 4
};

enum amber_up_error {
  AMBER_UP_NO_ERROR = 0, AMBER_UP_INVALID_STATE = 1, AMBER_UP_INVALID_ARGUMENT = 2,
  AMBER_UP_TRUNCATED_ROW = 3, AMBER_UP_LIMIT_REACHED = 4
};

/* Requirements packs the workspace size into bits 0..15 and alignment into 16..31.
 * Other results pack status, error, consumed, and written into bits 0..3, 4..7,
 * 8..15, and 16..23. Bits 24..31 are zero.
 *
 * Allocate aligned workspace before init. Successful init authorizes subsequent
 * step/reset. Keep the workspace opaque and exclusively owned through the stream.
 * Do not clone its bytes or use it concurrently. The input, output, and workspace
 * ranges must be valid and disjoint. Null buffers are allowed at length zero.
 * Calls are synchronous and retain no buffer pointers. final_input is zero or one.
 */
uint32_t amber_up_requirements(void);
uint32_t amber_up_init(void *workspace, uint32_t width, uint64_t max_rows);
uint32_t amber_up_step(void *workspace, const uint8_t *input, uint32_t input_len,
                       uint8_t *output, uint32_t output_len, uint32_t final_input);
uint32_t amber_up_reset(void *workspace);

#ifdef __cplusplus
}
#endif

#endif
