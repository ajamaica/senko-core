/* C-level check of libsenko_core's Docs ABI. Usage: docs_harness <01-plain.docx> */
#undef NDEBUG /* the checks are the asserts */
#include "senko_docs.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void release(WdResult r) {
    if (r.buffer) {
        assert(wd_call(WD_RELEASE, r.buffer, 0, NULL, 0).status == WD_OK);
        assert(wd_call(WD_RELEASE, r.buffer, 0, NULL, 0).status == WD_HANDLE);
    }
}

static WdResult text(uint32_t action, uint64_t id, uint64_t revision, const char *s) {
    return wd_call(action, id, revision, (const uint8_t *)s, s ? strlen(s) : 0);
}

static int contains(WdResult r, const char *needle) {
    char *copy = malloc(r.len + 1);
    assert(copy);
    if (r.len) memcpy(copy, r.data, r.len); /* data is NULL when there is no buffer */
    copy[r.len] = 0;
    int found = strstr(copy, needle) != NULL;
    free(copy);
    return found;
}

/* The u32 little-endian metadata length that starts WD_SAVE_AS and raster WD_PAGE output. */
static uint32_t meta_len(WdResult r) {
    assert(r.len >= 4);
    return (uint32_t)r.data[0] | (uint32_t)r.data[1] << 8 | (uint32_t)r.data[2] << 16 | (uint32_t)r.data[3] << 24;
}

/* The open envelope: name, an empty or given password, then the file. */
static size_t envelope(uint8_t *packet, size_t room, const char *name, const char *password, const uint8_t *file, size_t size) {
    size_t n = strlen(name), p = strlen(password);
    assert(4 + n + p + size <= room);
    packet[0] = (uint8_t)(n & 255);
    packet[1] = (uint8_t)(n >> 8);
    memcpy(packet + 2, name, n);
    packet[2 + n] = (uint8_t)(p & 255);
    packet[3 + n] = (uint8_t)(p >> 8);
    memcpy(packet + 4 + n, password, p);
    memcpy(packet + 4 + n + p, file, size);
    return 4 + n + p + size;
}

int main(int argc, char **argv) {
    assert(argc == 2);
    FILE *f = fopen(argv[1], "rb");
    assert(f);
    static uint8_t file[1 << 16], packet[1 << 17];
    size_t size = fread(file, 1, sizeof file, f);
    assert(feof(f));
    fclose(f);
    WdResult r = wd_call(WD_OPEN, 0, 0, packet, envelope(packet, sizeof packet, "01-plain.docx", "", file, size));
    assert(r.status == WD_OK && r.revision == 1 && contains(r, "\"warnings\"") && contains(r, "\"encrypted\":false"));
    uint64_t id = r.session;
    release(r);
    r = text(WD_RUN, id, 1, "{\"id\":\"text.insert\",\"params\":{\"text\":\"Hello \"}}");
    assert(r.status == WD_OK && r.revision == 2 && contains(r, "\"revision\":2"));
    release(r);
    r = text(WD_RUN, id, 1, "{\"id\":\"text.insert\",\"params\":{\"text\":\"late\"}}");
    assert(r.status == WD_STALE && contains(r, "\"code\":\"stale\""));
    release(r);
    r = text(WD_RUN, id, 2, "{\"id\":\"document.text\",\"params\":{}}");
    assert(r.status == WD_OK && r.revision == 2 && contains(r, "Hello "));
    release(r);
    r = text(WD_RUN, id, 2, "{\"id\":\"review.readAloud\",\"params\":{}}");
    assert(r.status == WD_BLOCKED && contains(r, "\"code\":\"blocked\""));
    release(r);
    r = text(WD_RUN, id, 2, "{\"id\":\"insert.picture\",\"params\":{\"path\":\"/etc/hosts\"}}");
    assert(r.status == WD_BLOCKED);
    release(r);
    r = text(WD_EDIT, id, 2, "[{\"id\":\"text.insert\",\"params\":{\"text\":\"a\"}},{\"id\":\"text.insert\",\"params\":{\"text\":\"b\"}}]");
    assert(r.status == WD_OK && r.revision == 3 && contains(r, "\"results\""));
    release(r);
    r = text(WD_PAGE, id, 0, "{\"page\":0}");
    assert(r.status == WD_OK && contains(r, "\"items\"") && contains(r, "\"t\":\"glyphs\""));
    release(r);
    r = text(WD_PAGE, id, 0, "{\"page\":0,\"raster\":{\"x\":0,\"y\":0,\"width\":100,\"height\":50,\"scale\":2}}");
    assert(r.status == WD_OK && r.len == 4 + meta_len(r) + 200 * 100 * 4);
    release(r);
    r = text(WD_PAGE, id, 0, "{\"page\":0,\"raster\":{\"x\":0,\"y\":0,\"width\":600,\"height\":800,\"scale\":16}}");
    assert(r.status == WD_LIMIT);
    release(r);
    r = text(WD_HIT, id, 0, "{\"page\":0,\"x\":100,\"y\":80}");
    assert(r.status == WD_OK && contains(r, "\"pos\""));
    release(r);
    r = text(WD_HIT, id, 0, "{\"pos\":{\"block\":0,\"off\":0}}");
    assert(r.status == WD_OK && contains(r, "\"caret\":{"));
    release(r);
    /* D2: a range's selection rectangles ("Hello" on the first line). */
    r = text(WD_HIT, id, 0, "{\"anchor\":{\"block\":0,\"off\":0},\"focus\":{\"block\":0,\"off\":5}}");
    assert(r.status == WD_OK && contains(r, "\"rects\":[{") && contains(r, "\"page\":0"));
    release(r);
    /* D2a: the scripts no loaded face covers (none in a Latin document), and the host's languages. */
    r = text(WD_FONT_NEEDS, id, 0, NULL);
    assert(r.status == WD_OK && contains(r, "\"scripts\":[]"));
    release(r);
    r = text(WD_SET_LANGUAGES, 0, 0, "[\"ja-JP\",\"en\"]");
    assert(r.status == WD_OK && contains(r, "\"languages\":2"));
    release(r);
    r = text(WD_SET_LANGUAGES, 0, 0, "{\"en\":1}");
    assert(r.status == WD_INVALID);
    release(r);
    {
        static char many[4200];
        memset(many, ' ', sizeof many - 1);
        many[0] = '[';
        many[sizeof many - 2] = ']';
        r = text(WD_SET_LANGUAGES, 0, 0, many);
        assert(r.status == WD_INVALID); /* over the 4096-byte input limit */
        release(r);
    }
    r = text(WD_SET_LANGUAGES, 0, 0, "[]");
    assert(r.status == WD_OK && contains(r, "\"languages\":0"));
    release(r);
    r = text(WD_COMMANDS, id, 0, NULL);
    assert(r.status == WD_OK && contains(r, "\"text.insert\"") && !contains(r, "\"review.readAloud\""));
    release(r);
    r = text(WD_INSPECT, id, 0, NULL);
    assert(r.status == WD_OK && contains(r, "\"revision\":3"));
    release(r);
    /* D3: the AI actions. Block ids come from WD_READ_BLOCKS. */
    r = text(WD_READ_BLOCKS, id, 0, "{}");
    assert(r.status == WD_OK && contains(r, "<!-- b:0-") && contains(r, "\"ids\":[\""));
    char block[32] = {0}, ops[160];
    {
        char *copy = malloc(r.len + 1);
        assert(copy);
        memcpy(copy, r.data, r.len);
        copy[r.len] = 0;
        const char *at = strstr(copy, "\"ids\":[\"") + 8;
        size_t n = strcspn(at, "\"");
        assert(n > 2 && n < sizeof block);
        memcpy(block, at, n);
        free(copy);
    }
    release(r);
    r = text(WD_OUTLINE, id, 0, NULL);
    assert(r.status == WD_OK && contains(r, "\"plainText\"") && contains(r, block));
    release(r);
    snprintf(ops, sizeof ops, "[{\"op\":\"insert_after\",\"id\":\"%s\",\"markdown\":\"**Agent** text\"}]", block);
    r = text(WD_AGENT_EDIT, id, 3, ops);
    assert(r.status == WD_OK && r.revision == 4 && contains(r, "\"changed\":[\"1-"));
    release(r);
    r = text(WD_AGENT_EDIT, id, 4, "[{\"op\":\"delete\",\"id\":\"9-abcdef\"}]");
    assert(r.status == WD_STALE && contains(r, "\"code\":\"stale_ids\"") && contains(r, "\"ids\":[\"9-abcdef\"]"));
    release(r);
    r = text(WD_AGENT_EDIT, id, 4, "{ops:");
    assert(r.status == WD_INVALID && contains(r, "\"code\":\"invalid_ops\""));
    release(r);
    r = text(WD_PREPARE_AGENT_EDIT, id, 4, "[{\"op\":\"insert_after\",\"id\":\"start\",\"markdown\":\"# Top\"}]");
    assert(r.status == WD_OK && r.data[4 + meta_len(r)] == 'P');
    release(r);
    assert(text(WD_CANCEL_EDIT, id, 0, NULL).status == WD_OK);
    r = text(WD_MARKDOWN, id, 0, NULL);
    assert(r.status == WD_OK && contains(r, "**Agent** text") && !contains(r, "# Top"));
    release(r);
    r = text(WD_DRAFT_REQUEST, id, 0, "{\"instruction\":\"Add a line.\"}");
    assert(r.status == WD_OK && contains(r, "\"mode\":\"") && contains(r, "\"target\":{"));
    release(r);
    r = text(WD_PARSE_MARKDOWN, 0, 0, "{\"markdown\":\"- a\\n- b\"}");
    assert(r.status == WD_OK && contains(r, "\"numId\":100"));
    release(r);
    r = text(WD_DRAFT_TEXT, 0, 0, "{\"op\":\"prompt\"}");
    assert(r.status == WD_OK && contains(r, "You are Senko"));
    release(r);
    /* create --from-markdown's body, then Draft's Keep on an inline selection ("ship"). */
    r = text(WD_SET_MARKDOWN, id, 4, "# Plan\n\nWe ship in [May](https://example.com/may).");
    assert(r.status == WD_OK && r.revision == 5 && contains(r, "\"blocks\":2"));
    release(r);
    r = text(WD_DRAFT_REQUEST, id, 0,
             "{\"action\":\"rewrite\",\"selection\":{\"anchor\":{\"block\":1,\"off\":3},\"focus\":{\"block\":1,\"off\":7}}}");
    assert(r.status == WD_OK && contains(r, "\"mode\":\"inline\"") && contains(r, "\"selected\":\"ship\""));
    static char keep[1024];
    {
        char *copy = malloc(r.len + 1);
        assert(copy);
        memcpy(copy, r.data, r.len);
        copy[r.len] = 0;
        const char *start = strstr(copy, "\"target\":") + 9, *end = start;
        int depth = 0;
        do {
            depth += *end == '{' ? 1 : *end == '}' ? -1 : 0;
            end++;
        } while (depth > 0 && *end);
        int written = snprintf(keep, sizeof keep, "{\"target\":%.*s,\"answer\":\"sell\"}", (int)(end - start), start);
        assert(written > 0 && (size_t)written < sizeof keep);
        free(copy);
    }
    release(r);
    r = text(WD_DRAFT_KEEP, id, 5, keep);
    assert(r.status == WD_OK && r.revision == 6 && contains(r, "\"selection\""));
    release(r);
    r = text(WD_DRAFT_KEEP, id, 6, keep); /* the block changed: stale */
    assert(r.status == WD_STALE && contains(r, "\"code\":\"stale\""));
    release(r);
    r = text(WD_MARKDOWN, id, 0, NULL);
    assert(r.status == WD_OK && contains(r, "We sell in [May](https://example.com/may)."));
    release(r);
    r = text(WD_INSPECT, id, 0, NULL);
    assert(r.status == WD_OK && contains(r, "\"undo\":\"Draft with Senko\""));
    release(r);
    r = text(WD_SAVE_AS, id, 0, "docx");
    assert(r.status == WD_OK && r.len > 4 + meta_len(r) && r.data[4 + meta_len(r)] == 'P');
    release(r);
    r = text(WD_SAVE_AS, id, 0, "pdf");
    assert(r.status == WD_OK && memcmp(r.data + 4 + meta_len(r), "%PDF", 4) == 0);
    release(r);
    r = text(WD_SAVE_AS, id, 0, "xlsx");
    assert(r.status == WD_INVALID);
    release(r);
    /* Bytes that hold no font add no face. */
    r = text(WD_ADD_FONT, 0, 0, "not a font");
    assert(r.status == WD_OK && contains(r, "\"faces\":0"));
    release(r);
    r = text(WD_VERSION, 0, 0, NULL);
    assert(r.status == WD_OK && contains(r, "\"wordcraft\""));
    release(r);
    assert(text(WD_CLOSE, id, 0, NULL).status == WD_OK);
    assert(text(WD_CLOSE, id, 0, NULL).status == WD_HANDLE);
    assert(wd_call(WD_OPEN, 0, 0, NULL, 1).status == WD_INVALID);
    assert(wd_call(WD_RELEASE, 0, 0, NULL, 0).status == WD_HANDLE);
    uint64_t ids[4];
    for (int i = 0; i < 4; i++) {
        r = text(WD_CREATE, 0, 0, NULL);
        assert(r.status == WD_OK);
        ids[i] = r.session;
        release(r);
    }
    r = text(WD_CREATE, 0, 0, NULL);
    assert(r.status == WD_LIMIT);
    release(r);
    /* A bad name gets its own error, even with every session taken. */
    static const uint8_t bad[] = {3, 0, 'a', '/', 'b', 0, 0, 'x'};
    r = wd_call(WD_OPEN, 0, 0, bad, sizeof bad);
    assert(r.status == WD_INVALID && contains(r, "\"code\":\"invalid\""));
    release(r);
    /* With len 0 the pointer is never read: an empty array's non-NULL pointer is fine. */
    static const uint8_t empty[1] = {0};
    r = wd_call(WD_VERSION, 0, 0, empty, 0);
    assert(r.status == WD_OK && r.buffer);
    assert(wd_call(WD_RELEASE, r.buffer, 0, empty, 0).status == WD_OK);
    for (int i = 0; i < 4; i++) assert(wd_call(WD_CLOSE, ids[i], 0, empty, 0).status == WD_OK);
    puts("Docs C ABI PASS: open, run, stale, blocked, edit, page, raster, hit, commands, inspect, AI (read, outline, agent edit, prepare, Markdown, set Markdown, Draft request and keep), save, fonts, version, close, limits");
    return 0;
}
