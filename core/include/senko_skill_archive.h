#ifndef SENKO_SKILL_ARCHIVE_H
#define SENKO_SKILL_ARCHIVE_H
#include <stddef.h>
#include <stdint.h>
// 1: ZIP -> packet in central order; 4: ZIP -> packet in local-record order.
// 2: packet -> stored ZIP; 3: packet -> deflated ZIP.
// status 0 succeeds; otherwise data is an UTF-8 error message.
// Input is borrowed for this call. Copy output before releasing it exactly once.
// SKA1 packet: magic (4 bytes), u32 entry count, then u32 name length,
// u32 data length, UTF-8 name bytes and payload bytes. All integers little-endian.
// A trailing slash marks a directory; directories have empty payloads.
// Limits: ZIP 20 MiB, packet 64 MiB, expanded payloads 40 MiB, entries 2048.
typedef struct { uint32_t status; uint8_t *data; size_t len; } SaResult;
SaResult sa_call(uint32_t action, const uint8_t *input, size_t len);
void sa_release(uint8_t *data, size_t len);
#endif
