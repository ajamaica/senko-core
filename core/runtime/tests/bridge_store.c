#include "senko_runtime.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static uint64_t create(const char *config) {
    SrResult r = sr_call(SR_CREATE, 0, (const uint8_t *)config, strlen(config));
    if (r.status != SR_READY && r.len) fwrite(r.data, 1, r.len, stderr);
    assert(r.status == SR_READY && r.session);
    uint64_t id = r.session;
    sr_release(r.buffer);
    return id;
}
static void ready(uint32_t action, uint64_t id) {
    SrResult r = sr_call(action, id, NULL, 0);
    assert(r.status == SR_READY);
    sr_release(r.buffer);
}
static void finish(uint64_t id, const char *expected) {
    char output[1024] = {0};
    size_t used = 0;
    for (int i = 0; i < 10000; i++) {
        SrResult r = sr_call(SR_STEP, id, NULL, 0);
        if ((r.status == SR_ERROR || r.stderr_len) && r.len) fwrite(r.data, 1, r.len, stderr);
        assert(r.status <= SR_EXITED && r.stderr_len == 0);
        assert(used + r.stdout_len < sizeof output);
        if (r.stdout_len) memcpy(output + used, r.data, r.stdout_len);
        used += r.stdout_len;
        uint32_t status = r.status, code = r.code;
        sr_release(r.buffer);
        if (status == SR_EXITED) {
            assert(code == 0 && strcmp(output, expected) == 0);
            return;
        }
    }
    assert(!"guest did not exit");
}
// What changed in the session's mounted folders since it was last asked, on one line.
static void changes(uint64_t id, const char *label) {
    SrResult r = sr_call(SR_MOUNT_CHANGES, id, NULL, 0);
    assert(r.status == SR_READY && r.stderr_len == 0);
    printf("%s %.*s\n", label, (int)r.stdout_len, (const char *)r.data);
    sr_release(r.buffer);
}
int main(int argc, char **argv) {
    assert(argc == 4 || argc == 5);
    uint64_t writer = create(argv[1]);
    uint64_t reader = create(argv[2]); // Both imports precede the write.
    uint64_t isolated = argc == 5 ? create(argv[4]) : 0;
    finish(writer, "");
    ready(SR_CHECKPOINT, writer);
    finish(reader, "shared-store\n"); // Reader sees the writer's live filesystem.
    if (isolated) {
        finish(isolated, "private-store\n");
        // The reader had the folder before the writer changed it; asking takes the list.
        changes(reader, "CHANGES");
        changes(reader, "AGAIN");
        changes(isolated, "ELSEWHERE");
    }
    ready(SR_CLOSE, writer);
    ready(SR_CLOSE, reader); // The store stays open, at rest, for the next session.
    if (isolated) ready(SR_CLOSE, isolated);
    uint64_t reopened = create(argv[3]);
    finish(reopened, "shared-store\n");
    ready(SR_CLOSE, reopened);
    puts("PASS shared durable store across C ABI sessions and reopen");
    return 0;
}
