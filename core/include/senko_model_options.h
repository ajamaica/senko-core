#ifndef SENKO_MODEL_OPTIONS_H
#define SENKO_MODEL_OPTIONS_H
#include <stddef.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
typedef struct { uint32_t status; uint8_t *data; size_t len; } MoResult;
/* Internal native-facts packet, UTF-8 JSON. Platform: 1 iOS, 2 Android.
 * Input remains caller-owned. Copy the returned bytes before releasing them.
 * Nonzero status means a transport/packet failure, never valid empty options. */
MoResult mo_resolve(uint32_t platform, const uint8_t *input, size_t len);
void mo_release(uint8_t *data, size_t len);
#ifdef __cplusplus
}
#endif
#endif
