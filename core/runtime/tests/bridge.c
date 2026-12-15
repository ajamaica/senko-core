#include "senko_runtime.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

static void release(SrResult reply) { sr_release(reply.buffer); }
static void wait_output(uint64_t id, const char *expected) {
    char captured[256] = {0};
    size_t used = 0;
    for (int i = 0; i < 2000; i++) {
        SrResult reply = sr_call(SR_STEP, id, NULL, 0);
        assert(reply.status == SR_READY || reply.status == SR_WAITING);
        assert(reply.stderr_len == 0);
        assert(used + reply.stdout_len < sizeof captured);
        if (reply.stdout_len) memcpy(captured + used, reply.data, reply.stdout_len);
        used += reply.stdout_len;
        release(reply);
        if (strstr(captured, expected)) return;
    }
    assert(!"Runtime output did not arrive");
}
int main(int argc, char **argv) {
    assert(argc == 2);
    SrResult created = sr_call(SR_CREATE, 0, (const uint8_t *)argv[1], strlen(argv[1]));
    if (created.status != SR_READY) {
        if (created.len) fwrite(created.data, 1, created.len, stderr);
        release(created);
        return 1;
    }
    uint64_t id = created.session;
    assert(id != 0);
    release(created);
    wait_output(id, "ready");
    SrResult renewed = sr_call(SR_RENEW_BUDGET, id, NULL, 0);
    assert(renewed.status == SR_READY);
    release(renewed);
    renewed = sr_call(SR_RENEW_BUDGET, id, (const uint8_t *)"x", 1);
    assert(renewed.status == SR_ERROR);
    release(renewed);
    SrResult input = sr_call(SR_INPUT, id, (const uint8_t *)"hello\n", 6);
    assert(input.status == SR_READY && input.value == 6);
    release(input);
    wait_output(id, "got:hello\n");
    sr_cancel(id);
    renewed = sr_call(SR_RENEW_BUDGET, id, NULL, 0);
    assert(renewed.status == SR_CANCELLED);
    release(renewed);
    SrResult cancelled = sr_call(SR_STEP, id, NULL, 0);
    assert(cancelled.status == SR_CANCELLED);
    assert(cancelled.len > 0);
    SrResult closed = sr_call(SR_CLOSE, id, NULL, 0);
    assert(closed.status == SR_READY);
    release(closed);
    /* A session's closure does not invalidate previously returned output. */
    assert(cancelled.len == strlen("execution cancelled"));
    assert(memcmp(cancelled.data, "execution cancelled", cancelled.len) == 0);
    release(cancelled);
    release(sr_call(SR_CLOSE, id, NULL, 0));
    SrResult stale = sr_call(SR_STEP, id, NULL, 0);
    assert(stale.status == SR_ERROR);
    release(stale);
    puts("PASS runtime C ABI");
    return 0;
}
