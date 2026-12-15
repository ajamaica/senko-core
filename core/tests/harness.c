/* C-level check of libsenko_core's Sheets ABI. Usage: harness <f02-formulas.xlsx> */
#undef NDEBUG /* the checks are the asserts */
#include "senko_sheets.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

static void release(SsResult r) {
    if (r.buffer) {
        assert(ss_call(SS_RELEASE, r.buffer, 0, NULL, 0).status == SS_OK);
        assert(ss_call(SS_RELEASE, r.buffer, 0, NULL, 0).status == SS_HANDLE);
    }
}

static SsResult text(uint32_t action, uint64_t id, uint64_t revision, const char *s) {
    return ss_call(action, id, revision, (const uint8_t *)s, s ? strlen(s) : 0);
}

/* Whether the buffer, from byte `from` on, holds `needle` (before any NUL byte). */
static int contains_from(SsResult r, size_t from, const char *needle) {
    size_t len = r.len > from ? r.len - from : 0;
    char *copy = malloc(len + 1);
    assert(copy);
    if (len) memcpy(copy, r.data + from, len); /* data is NULL when there is no buffer */
    copy[len] = 0;
    int found = strstr(copy, needle) != NULL;
    free(copy);
    return found;
}

static int contains(SsResult r, const char *needle) { return contains_from(r, 0, needle); }

/* Runs one command (SS_RUN) at *revision; checks the status and, when given, a piece of the
 * answer, and moves *revision on. */
static void step(uint64_t id, uint64_t *revision, const char *command, uint32_t status, const char *needle) {
    SsResult r = text(SS_RUN, id, *revision, command);
    if (r.status != status || (needle && !contains(r, needle))) {
        fprintf(stderr, "step %s: status %u\n", command, r.status);
        assert(0);
    }
    if (r.status == SS_OK) *revision = r.revision;
    release(r);
}

/* A viewport request's answer holds `needle`. */
static void view_has(uint64_t id, const char *request, const char *needle) {
    SsResult r = text(SS_VIEWPORT, id, 0, request);
    if (r.status != SS_OK || !contains(r, needle)) {
        fprintf(stderr, "viewport %s lacks %s\n", request, needle);
        assert(0);
    }
    release(r);
}

/* R3: the editing commands of src/shared/sheets/editing-commands.md, one or more per row, on a
 * blank workbook; automatic row heights; structured save warnings; the sheet-name check. */
static void editing(void) {
    SsResult r = text(SS_CREATE, 0, 0, NULL);
    assert(r.status == SS_OK && contains(r, "\"warnings\":[]"));
    uint64_t id = r.session, rev = 1;
    release(r);
    /* Selection, values. */
    step(id, &rev, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"A1\",\"input\":\"5\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"A2\",\"input\":\"=A1*2\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"selection.set\",\"params\":{\"range\":\"A1:A2\",\"active\":\"A2\"}}", SS_OK, "\"selection\":\"A1:A2\"");
    step(id, &rev, "{\"id\":\"cell.get\",\"params\":{}}", SS_OK, "\"input\":\"=A1*2\"");
    /* Clipboard. */
    step(id, &rev, "{\"id\":\"edit.copy\",\"params\":{\"range\":\"A1:A2\"}}", SS_OK, "\"text\":\"5\\n10\\n\"");
    step(id, &rev, "{\"id\":\"edit.paste\",\"params\":{\"at\":\"C1\"}}", SS_OK, "\"pasted\":\"C1:C2\"");
    step(id, &rev, "{\"id\":\"edit.paste\",\"params\":{\"at\":\"E1\",\"text\":\"7\\t8\"}}", SS_OK, "\"cols\":2");
    step(id, &rev, "{\"id\":\"edit.cut\",\"params\":{\"range\":\"E1:F1\"}}", SS_OK, "\"text\"");
    step(id, &rev, "{\"id\":\"edit.paste\",\"params\":{\"at\":\"E3\"}}", SS_OK, "\"pasted\":\"E3:F3\"");
    view_has(id, "{\"row\":2,\"col\":4,\"rows\":1,\"cols\":2}", "\"text\":\"8\"");
    /* Fill. */
    step(id, &rev, "{\"id\":\"edit.fillDown\",\"params\":{\"range\":\"C1:C4\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"edit.fillRight\",\"params\":{\"range\":\"E3:H3\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"range.setValues\",\"params\":{\"range\":\"G1\",\"values\":[[1],[2]]}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"edit.autoFill\",\"params\":{\"source\":\"G1:G2\",\"target\":\"G1:G4\"}}", SS_OK, NULL);
    view_has(id, "{\"row\":3,\"col\":6,\"rows\":1,\"cols\":1}", "\"text\":\"4\"");
    /* Structure. */
    step(id, &rev, "{\"id\":\"home.insertRows\",\"params\":{\"rows\":\"1:1\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.deleteRows\",\"params\":{\"rows\":\"1:1\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.insertColumns\",\"params\":{\"cols\":\"A:A\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.deleteColumns\",\"params\":{\"cols\":\"A:A\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"edit.clearContents\",\"params\":{\"range\":\"H3\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"edit.clearFormats\",\"params\":{\"range\":\"H3\"}}", SS_OK, NULL);
    /* Number formats, font, fill and borders, alignment. */
    step(id, &rev, "{\"id\":\"home.numberFormat\",\"params\":{\"range\":\"A1\",\"format\":\"Currency\"}}", SS_OK, NULL);
    view_has(id, "{\"row\":0,\"col\":0,\"rows\":1,\"cols\":1}", "\"text\":\"$5.00\"");
    step(id, &rev, "{\"id\":\"home.bold\",\"params\":{\"range\":\"A1\",\"on\":true}}", SS_OK, "\"on\":true");
    step(id, &rev, "{\"id\":\"home.fontSize\",\"params\":{\"range\":\"A2\",\"size\":14}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.fontColor\",\"params\":{\"range\":\"A2\",\"color\":\"#C00000\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.fillColor\",\"params\":{\"range\":\"B1\",\"color\":\"#FFFF00\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.borders\",\"params\":{\"range\":\"B2\",\"preset\":\"all\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.alignCenter\",\"params\":{\"range\":\"C1\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.wrapText\",\"params\":{\"range\":\"C2\",\"on\":true}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.mergeCenter\",\"params\":{\"range\":\"K1:L2\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.unmergeCells\",\"params\":{\"range\":\"K1:L2\"}}", SS_OK, NULL);
    view_has(id, "{\"row\":0,\"col\":0,\"rows\":2,\"cols\":3}", "\"bold\":true");
    view_has(id, "{\"row\":0,\"col\":0,\"rows\":2,\"cols\":3}", "\"fill\":\"#FFFF00\"");
    view_has(id, "{\"row\":0,\"col\":0,\"rows\":2,\"cols\":3}", "\"borders\"");
    /* Data, rows and columns (1/96 inch: 40 shows as 30 points). */
    step(id, &rev, "{\"id\":\"data.sortDescending\",\"params\":{\"range\":\"G1:G4\",\"column\":\"G\"}}", SS_OK, "\"sorted\"");
    step(id, &rev, "{\"id\":\"data.filter\",\"params\":{\"range\":\"G1:G4\"}}", SS_OK, "\"filter\":true");
    step(id, &rev, "{\"id\":\"data.filter\",\"params\":{\"range\":\"G1:G4\"}}", SS_OK, "\"filter\":false");
    step(id, &rev, "{\"id\":\"home.rowHeight\",\"params\":{\"rows\":\"9:9\",\"height\":40}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.columnWidth\",\"params\":{\"cols\":\"J:J\",\"width\":100}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.autofitColumnWidth\",\"params\":{\"cols\":\"A:A\"}}", SS_OK, NULL);
    view_has(id, "{\"row\":8,\"col\":9,\"rows\":1,\"cols\":1}", "\"rowHeights\":[[8,1,30.0]]");
    view_has(id, "{\"row\":8,\"col\":9,\"rows\":1,\"cols\":1}", "\"colWidths\":[[9,1,75.0]]");
    /* Automatic row height: GridCraft leaves turned text of the default size unsized; Senko
     * measures it. */
    step(id, &rev, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"J20\",\"input\":\"Turned text\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.orientation\",\"params\":{\"range\":\"J20\",\"angle\":90}}", SS_OK, NULL);
    view_has(id, "{\"row\":19,\"col\":9,\"rows\":1,\"cols\":1}", "\"rowHeights\":[[19,1,53.25]]");
    /* History. */
    step(id, &rev, "{\"id\":\"edit.undo\",\"params\":{}}", SS_OK, "\"undone\"");
    step(id, &rev, "{\"id\":\"edit.redo\",\"params\":{}}", SS_OK, "\"redone\"");
    step(id, &rev, "{\"id\":\"history.list\",\"params\":{}}", SS_OK, "\"undo\":[");
    /* Sheets, and Senko's sheet-name check (ruling 23). */
    step(id, &rev, "{\"id\":\"home.insertSheet\",\"params\":{\"name\":\"Data\"}}", SS_OK, "\"name\":\"Data\"");
    step(id, &rev, "{\"id\":\"sheet.rename\",\"params\":{\"sheet\":\"Data\",\"name\":\"Facts\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"sheet.move\",\"params\":{\"sheet\":\"Facts\",\"to\":0,\"copy\":true}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"sheet.hide\",\"params\":{\"sheet\":\"Facts\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"sheet.unhide\",\"params\":{\"sheet\":\"Facts\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.deleteSheet\",\"params\":{\"sheet\":\"Facts (2)\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"sheet.rename\",\"params\":{\"sheet\":\"Facts\",\"name\":\"History\"}}", SS_INVALID, "\"reason\":\"reserved\"");
    step(id, &rev, "{\"id\":\"home.insertSheet\",\"params\":{\"name\":\"\u00c4BC\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"home.insertSheet\",\"params\":{\"name\":\"\u00e4bc\"}}", SS_INVALID, "\"reason\":\"duplicate\"");
    step(id, &rev, "{\"id\":\"sheet.activate\",\"params\":{\"sheet\":\"Sheet1\"}}", SS_OK, NULL);
    /* Structured warnings: a CSV of a sheet with a formula, beside the other sheets. */
    r = text(SS_SAVE_AS, id, 0, "csv");
    assert(r.status == SS_OK && r.len > 4);
    /* Keys come sorted: code, effect, message, part, summary. */
    assert(contains_from(r, 4, "{\"code\":\"csv_other_sheets\",\"effect\":\"dropped\",\"message\":\"Only the sheet 'Sheet1' was saved.\""));
    assert(contains_from(r, 4, "{\"code\":\"csv_formulas_as_values\",\"effect\":\"changed\""));
    assert(contains_from(r, 4, "\"part\":\"Sheet1\""));
    release(r);
    r = text(SS_COMMANDS, id, 0, NULL);
    assert(r.status == SS_OK && contains(r, "\"enabled\":true,\"id\":\"home.bold\""));
    release(r);
    assert(text(SS_CLOSE, id, 0, NULL).status == SS_OK);
}

/* R4: SS_AGENT (src/shared/sheets/agent.md): reads within their caps, the edit allowlist, the
 * change summary, and the results SS_COMMIT_EDIT returns. */
static void agent(void) {
    SsResult r = text(SS_CREATE, 0, 0, NULL);
    assert(r.status == SS_OK);
    uint64_t id = r.session, rev = 1;
    release(r);
    r = text(SS_AGENT, id, 0, "{\"op\":\"read\"}");
    assert(r.status == SS_OK && contains(r, "\"empty\":true") && contains(r, "\"note\":\"'Sheet1' is empty.\""));
    release(r);
    /* The byte cap: 60 rows of 900 and 1,500 characters stop near 17 rows, and the long texts
     * are cut at 1,000 characters. */
    step(id, &rev, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"A1\",\"input\":\"=REPT(\\\"x\\\",900)\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"B1\",\"input\":\"=REPT(\\\"y\\\",1500)\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"edit.fillDown\",\"params\":{\"range\":\"A1:B60\"}}", SS_OK, NULL);
    r = text(SS_AGENT, id, 0, "{\"op\":\"read\"}");
    assert(r.status == SS_OK && r.revision == rev && r.len < 40000);
    assert(contains(r, "\"truncated\":true") && contains(r, "\"next\":\"A") && contains(r, ":B60\""));
    assert(contains(r, "y\xE2\x80\xA6 |")); /* the cut text ends in U+2026 */
    release(r);
    /* A first row wider than the cell cap ends inside the row. */
    step(id, &rev, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"A70\",\"input\":\"7\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"edit.fillRight\",\"params\":{\"range\":\"A70:CZZ70\"}}", SS_OK, NULL);
    r = text(SS_AGENT, id, 0, "{\"op\":\"read\",\"range\":\"A70:CZZ70\",\"format\":\"grid\"}");
    assert(r.status == SS_OK && contains(r, "\"range\":\"A70:BXX70\"") && contains(r, "\"next\":\"BXY70:CZZ70\""));
    assert(!contains(r, "\"then\"") && !contains(r, "\"revision\"")); /* one row; a headless read */
    release(r);
    /* The allowlist. */
    r = text(SS_AGENT, id, 0, "{\"op\":\"check_edit\",\"commands\":[{\"id\":\"cell.set\",\"params\":{}},{\"id\":\"history.list\"}]}");
    assert(r.status == SS_OK && contains(r, "{\"allowed\":true,\"count\":2}"));
    release(r);
    r = text(SS_AGENT, id, 0, "{\"op\":\"check_edit\",\"commands\":[{\"id\":\"automate.runScript\"},{\"id\":\"insert.chart\"},"
                              "{\"id\":\"sheet.read\"},{\"id\":\"edit.copy\"},{\"id\":\"edit.undo\"}]}");
    assert(r.status == SS_OK && contains(r, "\"allowed\":false") && contains(r, "\"reason\":\"blocked\"") &&
           contains(r, "\"reason\":\"not_allowed\"") && contains(r, "\"reason\":\"clipboard\"") && contains(r, "\"reason\":\"history\""));
    release(r);
    /* A prepared edit: the commit returns the results, and the summary names the cell. */
    uint64_t before = rev;
    r = text(SS_PREPARE_EDIT, id, rev, "[{\"id\":\"cell.set\",\"params\":{\"cell\":\"D2\",\"input\":\"5\"}}]");
    assert(r.status == SS_OK && r.len > 4 && memcmp(r.data, "PK", 2) == 0);
    release(r);
    r = text(SS_AGENT, id, 0, "{\"op\":\"outline\"}");
    assert(r.status == SS_OK && contains(r, "\"pending\":true"));
    release(r);
    r = text(SS_COMMIT_EDIT, id, rev, NULL);
    assert(r.status == SS_OK && r.revision == rev + 1 && contains(r, "\"results\":[{\"cell\":\"D2\",\"value\":\"5\"}]"));
    rev = r.revision;
    release(r);
    char request[64];
    snprintf(request, sizeof request, "{\"op\":\"summarize\",\"before\":%llu}", (unsigned long long)before);
    r = text(SS_AGENT, id, 0, request);
    assert(r.status == SS_OK && contains(r, "\"summary\":\"'Sheet1': D2 (1 cell).\""));
    release(r);
    r = text(SS_AGENT, id, 0, "{\"op\":\"summarize\",\"before\":0}");
    assert(r.status == SS_STALE && contains(r, "\"code\":\"stale\""));
    release(r);
    r = text(SS_AGENT, id, 0, "{\"op\":\"draw\"}");
    assert(r.status == SS_INVALID && contains(r, "\"code\":\"invalid\""));
    release(r);
    assert(text(SS_CLOSE, id, 0, NULL).status == SS_OK);
}

/* R5: a chart made by a command is in the layout's chart list and renders as a display list;
 * a bad request and an unknown chart are invalid. */
static void charts(void) {
    SsResult r = text(SS_CREATE, 0, 0, NULL);
    assert(r.status == SS_OK);
    uint64_t id = r.session, rev = 1;
    release(r);
    step(id, &rev, "{\"id\":\"range.setValues\",\"params\":{\"range\":\"A1\",\"values\":[[\"Item\",\"Qty\"],[\"Tea\",3],[\"Rice\",5]]}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"insert.chart\",\"params\":{\"range\":\"A1:B3\",\"type\":\"pie\",\"at\":\"D2\"}}", SS_OK, NULL);
    r = text(SS_LAYOUT, id, 0, NULL);
    assert(r.status == SS_OK && contains(r, "\"charts\":[{") && contains(r, "\"kind\":\"pie\"") && contains(r, "\"mode\":\"moveAndSize\""));
    release(r);
    r = text(SS_CHART_RENDER, id, 0, "{\"chart\":1,\"width\":300,\"height\":200,\"appearance\":\"dark\",\"scale\":2}");
    assert(r.status == SS_OK && r.revision == rev && contains(r, "\"type\":\"clip\"") && contains(r, "[\"A\",") && contains(r, "\"fill\":\"#1F1F1F\""));
    release(r);
    r = text(SS_CHART_RENDER, id, 0, "{\"chart\":1,\"width\":300,\"height\":200,\"scale\":16}");
    assert(r.status == SS_OK && contains(r, "\"capped\":[]") && contains(r, "\"role\":\"legend\"") && contains(r, "\"baseline\":")
           && contains(r, "\"textAnchor\":\"start\"") && contains(r, "\"family\":\"system\""));
    release(r);
    /* A PivotTable refusal names its reason: the report would cover B2's data. */
    step(id, &rev, "{\"id\":\"insert.pivotTable\",\"params\":{\"source\":\"A1:B3\",\"destination\":\"Sheet1!B2\",\"rows\":[\"Item\"]}}", SS_ENGINE, "\"reason\":\"overlaps_source\"");
    step(id, &rev, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"F3\",\"input\":\"x\"}}", SS_OK, NULL);
    step(id, &rev, "{\"id\":\"insert.pivotTable\",\"params\":{\"source\":\"A1:B3\",\"destination\":\"Sheet1!F2\",\"rows\":[\"Item\"]}}", SS_ENGINE, "\"reason\":\"would_overwrite\"");
    r = text(SS_CHART_RENDER, id, 0, "{\"chart\":9,\"width\":300,\"height\":200}");
    assert(r.status == SS_INVALID && contains(r, "\"code\":\"invalid\""));
    release(r);
    r = text(SS_CHART_RENDER, id, 0, "{\"chart\":1,\"width\":0,\"height\":200}");
    assert(r.status == SS_INVALID);
    release(r);
    assert(text(SS_CLOSE, id, 0, NULL).status == SS_OK);
}

int main(int argc, char **argv) {
    assert(argc == 2);
    FILE *f = fopen(argv[1], "rb");
    assert(f);
    static uint8_t packet[1 << 16];
    const char *name = "f02-formulas.xlsx";
    size_t n = strlen(name);
    packet[0] = (uint8_t)(n & 255);
    packet[1] = (uint8_t)(n >> 8);
    memcpy(packet + 2, name, n);
    size_t size = fread(packet + 2 + n, 1, sizeof packet - 2 - n, f);
    assert(feof(f));
    fclose(f);
    SsResult r = ss_call(SS_OPEN, 0, 0, packet, 2 + n + size);
    assert(r.status == SS_OK && r.revision == 1 && contains(r, "\"warnings\""));
    uint64_t id = r.session;
    release(r);
    r = text(SS_RUN, id, 1, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"A1\",\"input\":\"5\"}}");
    assert(r.status == SS_OK && r.revision == 2);
    release(r);
    r = text(SS_RUN, id, 1, "{\"id\":\"cell.set\",\"params\":{\"cell\":\"A1\",\"input\":\"6\"}}");
    assert(r.status == SS_STALE && contains(r, "\"code\":\"stale\""));
    release(r);
    r = text(SS_VIEWPORT, id, 0, "{\"row\":0,\"col\":1,\"rows\":1,\"cols\":1}");
    assert(r.status == SS_OK && contains(r, "\"text\":\"10\""));
    release(r);
    r = text(SS_LAYOUT, id, 0, NULL);
    assert(r.status == SS_OK && contains(r, "\"defaultColWidth\":48.0") && contains(r, "\"truncated\":false"));
    release(r);
    r = text(SS_LAYOUT, id, 0, "{\"sheet\":7}");
    assert(r.status == SS_INVALID && contains(r, "\"code\":\"invalid\""));
    release(r);
    r = text(SS_INSPECT, id, 0, NULL);
    assert(r.status == SS_OK && contains(r, "\"visibility\":\"visible\""));
    release(r);
    r = text(SS_RUN, id, 2, "{\"id\":\"file.open\",\"params\":{\"path\":\"/etc/hosts\"}}");
    assert(r.status == SS_BLOCKED && contains(r, "\"code\":\"blocked\""));
    release(r);
    r = text(SS_SAVE_AS, id, 0, "xlsx");
    assert(r.status == SS_OK && r.len > 4);
    release(r);
    r = text(SS_FORMAT, 0, 0, "{\"value\":0.125,\"code\":\"0.0%\"}");
    assert(r.status == SS_OK && contains(r, "\"text\":\"12.5%\""));
    release(r);
    r = text(SS_VERSION, 0, 0, NULL);
    assert(r.status == SS_OK && contains(r, "\"gridcraft\""));
    release(r);
    assert(text(SS_CLOSE, id, 0, NULL).status == SS_OK);
    assert(text(SS_CLOSE, id, 0, NULL).status == SS_HANDLE);
    editing();
    agent();
    charts();
    assert(ss_call(SS_OPEN, 0, 0, NULL, 1).status == SS_INVALID);
    assert(ss_call(SS_RELEASE, 0, 0, NULL, 0).status == SS_HANDLE);
    uint64_t ids[4];
    for (int i = 0; i < 4; i++) {
        r = text(SS_CREATE, 0, 0, NULL);
        assert(r.status == SS_OK);
        ids[i] = r.session;
        release(r);
    }
    r = text(SS_CREATE, 0, 0, NULL);
    assert(r.status == SS_LIMIT);
    release(r);
    /* A bad name gets its own error, even with every session taken. */
    static const uint8_t bad[] = {3, 0, 'a', '/', 'b', 'x'};
    r = ss_call(SS_OPEN, 0, 0, bad, sizeof bad);
    assert(r.status == SS_INVALID && contains(r, "\"code\":\"invalid\""));
    release(r);
    /* With len 0 the pointer is never read: an empty array's non-NULL pointer is fine. */
    static const uint8_t empty[1] = {0};
    r = ss_call(SS_VERSION, 0, 0, empty, 0);
    assert(r.status == SS_OK && r.buffer);
    assert(ss_call(SS_RELEASE, r.buffer, 0, empty, 0).status == SS_OK);
    for (int i = 0; i < 4; i++) assert(ss_call(SS_CLOSE, ids[i], 0, empty, 0).status == SS_OK);
    puts("C ABI PASS: open, run, stale, viewport, layout, inspect, blocked, save, format, version, close, limits, "
         "editing commands, automatic row heights, save warnings, sheet names, agent queries");
    return 0;
}
