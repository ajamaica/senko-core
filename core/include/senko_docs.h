#ifndef SENKO_DOCS_H
#define SENKO_DOCS_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
/* Actions. Numbers are stable: never reuse or renumber one. */
enum { WD_CREATE = 1, WD_OPEN = 2, WD_RUN = 3, WD_EDIT = 4, WD_PREPARE_EDIT = 5,
       WD_COMMIT_EDIT = 6, WD_CANCEL_EDIT = 7, WD_PAGE = 8, WD_HIT = 9, WD_INSPECT = 10,
       WD_COMMANDS = 11, WD_SAVE_AS = 12, WD_ADD_FONT = 13, WD_CLOSE = 14, WD_RELEASE = 15,
       WD_VERSION = 16,
       /* D3: the AI features (block ids, Markdown, agent edits, Draft with Senko). */
       WD_READ_BLOCKS = 17, WD_OUTLINE = 18, WD_AGENT_EDIT = 19, WD_PREPARE_AGENT_EDIT = 20,
       WD_MARKDOWN = 21, WD_SET_MARKDOWN = 22, WD_PARSE_MARKDOWN = 23, WD_DRAFT_REQUEST = 24,
       WD_DRAFT_KEEP = 25, WD_DRAFT_TEXT = 26,
       /* D2a: fonts on demand and the host's languages. */
       WD_FONT_NEEDS = 27, WD_SET_LANGUAGES = 28,
       /* Ask Senko on the chat engine: one Undo per message. */
       WD_HISTORY_MARK = 29, WD_HISTORY_SQUASH = 30, WD_HISTORY_UNMARK = 31 };
/* Statuses, as in senko_sheets.h. On any status but WD_OK with a buffer, the buffer holds
 * {"code","message"} JSON; code is invalid, stale, limit, broken, encrypted, unsupported,
 * unreadable, blocked or engine, or for the agent's edits (SPEC "Agent tool" D) stale_ids
 * (WD_STALE, with "ids": the ids that aren't current, in op order, each once), invalid_ops and
 * unknown_style (WD_INVALID) or protected_block (WD_BLOCKED). */
enum { WD_OK = 0, WD_INVALID = 1, WD_HANDLE = 2, WD_STALE = 3, WD_LIMIT = 4,
       WD_ENGINE = 5, WD_PANIC = 6, WD_BLOCKED = 7 };
typedef struct {
    uint32_t status, reserved;
    uint64_t session, revision, buffer;
    const uint8_t *data;
    size_t len;
} WdResult;
/* Contract (the same envelope and buffers as ss_call in senko_sheets.h):
 * - bytes must stay readable for len during the call, and are never retained. With len 0,
 *   bytes is never read: NULL or any other pointer is fine (an empty array or Data). Actions
 *   without input (CREATE, COMMIT_EDIT, CANCEL_EDIT, INSPECT, COMMANDS, CLOSE, RELEASE,
 *   VERSION, OUTLINE, MARKDOWN, HISTORY_MARK, HISTORY_UNMARK) take len 0. bytes may be NULL only with len 0.
 * - Returned data is immutable and valid until WD_RELEASE(buffer). Never free it yourself.
 * - WD_RELEASE takes the buffer id; WD_CLOSE the session id; WD_ADD_FONT, WD_VERSION,
 *   WD_PARSE_MARKDOWN and WD_DRAFT_TEXT take 0.
 * - At most 4 sessions, 64 live buffers and 256 MiB of buffers.
 * - One global lock serializes every call, and every call runs on one long-lived worker
 *   thread with a 16 MiB stack. Calls never unwind into the caller.
 * WD_CREATE   no input. New blank document; result.session, revision 1, {"warnings","encrypted"}.
 * WD_OPEN     u16 little-endian name length (1..240), UTF-8 name, u16 little-endian password
 *             length (0 for none, up to 1020), UTF-8 password, file bytes (<= 128 MiB). The
 *             name's extension picks the format: docx docm dotx dotm odt, doc dot (Word
 *             97-2003), txt md html htm rtf tex; a Word document encrypted with a password
 *             needs it (code "encrypted" without it or with a wrong one). Mobile limits are
 *             checked first (128 MiB in, 64 MiB encrypted, 128 MiB uncompressed, and caps on
 *             markup and text to lay out; code "limit"), and the name and file checks before the
 *             session limit. -> {"warnings","encrypted"}.
 * WD_RUN      {"id","params"} JSON at the current revision -> {"result","revision","requests"}.
 *             Blocked commands, and any "path" parameter holding a string, give WD_BLOCKED.
 * WD_EDIT     [{"id","params"},...] at the current revision; all or nothing, one undo step
 *             ("Senko Edit") -> {"results","revision"}.
 * WD_PREPARE_EDIT same input as WD_EDIT; returns .docx bytes to persist, then WD_COMMIT_EDIT
 *             at the same revision, or WD_CANCEL_EDIT. Other writes are stale until then.
 * WD_PAGE     {"page"} (0-based) -> the page's display list JSON {"page","pages","number",
 *             "width","height","items"} in points; or {"page","raster":{"x","y","width",
 *             "height","scale"}} (an area in points, scale in pixels per point, at most
 *             4194304 pixels) -> u32 little-endian metadata length, metadata JSON {"page",
 *             "pages","width","height","format":"rgba8","premultiplied":true}, then the pixels.
 * WD_HIT      {"page","x","y","story"?} -> {"pos"} (null off the text); or {"pos","pageHint"?}
 *             -> {"caret":{"page","x","top","height","width"}} (null when not laid out); or
 *             {"anchor","focus","pageHint"?} -> {"rects":[{"page","x","y","width","height"}]}, the
 *             range's selection rectangles in page points, one per line, in reading order.
 * WD_INSPECT, WD_COMMANDS -> JSON. WD_COMMANDS lists WordCraft's commands without the blocked ones.
 * WD_SAVE_AS  UTF-8 format: docx, pdf, md, odt, rtf, html or txt. Output: u32 little-endian
 *             metadata length, metadata JSON {"format","warnings","encrypted"}, then the file.
 * WD_ADD_FONT font file bytes (TTF, OTF, TTC; <= 64 MiB, 192 MiB in all) -> {"faces"}. Fonts
 *             are process-wide and kept until the process ends; open documents lay out again.
 * WD_VERSION  -> {"core","wordcraft"} JSON.
 *
 * The AI actions (Docs' SPEC "Agent tool and Draft with Senko"; the rules in senko-docs-engine's
 * ai module). Inputs are at most 7 MiB. A block id is "{index}-{h}": the body block's 0-based
 * index and the first 6 hex digits of SHA-256 over WordCraft's JSON of the block. Writes (19, 20,
 * 22, 25) take the current revision, are refused as stale while an edit is prepared, and are one
 * undo step: "Senko Edit" (19, 20, 22) or "Draft with Senko" (25); the revision goes up only
 * when the document changed.
 * WD_READ_BLOCKS  {"format"?: "markdown" (default) | "json", "blocks"?: [id,...]} -> {"format",
 *             "content", "ids"}: content is "<!-- b:ID -->\nTEXT\n" per block joined by "\n"
 *             (markdown) or {"blocks":[{"id","block"}]} with canonical JSON (json); "blocks" picks
 *             some, in document order (an empty list is invalid, one not current stale_ids); ids
 *             lists every body block's id. Hyperlinks read as [TEXT](URL) (URL with \, ( and )
 *             backslash-escaped; #NAME for a bookmark), and Markdown edits turn them back into links.
 *             Blocks holding a picture, a labelled object, a tracked change or a field are
 *             protected: replace and delete refuse them with protected_block.
 * WD_OUTLINE  no input -> {"blocks":[{"id","type":"paragraph"|"table","style"?,"list"?:{"kind",
 *             "level"},"text"}],"plainText"}: text cut to 80 code points; plainText is the card's.
 * WD_AGENT_EDIT the ops file's bytes as the agent wrote them ({"ops":[...]} or an array of 1 to
 *             200 ops) -> {"revision","blocks","plainText","changed"}: blocks is the body's size,
 *             changed the ids, in the new document, of every inserted, replaced or restyled block.
 * WD_PREPARE_AGENT_EDIT the same input -> u32 little-endian metadata length, that JSON (with the
 *             revision WD_COMMIT_EDIT gives), then the .docx bytes to persist; then WD_COMMIT_EDIT
 *             at the same revision, or WD_CANCEL_EDIT.
 * WD_MARKDOWN no input -> the body's Markdown export, UTF-8 (no buffer when it is empty).
 * WD_SET_MARKDOWN UTF-8 Markdown -> {"revision","blocks","plainText"}: the body becomes the
 *             imported blocks (one empty paragraph when there are none); section properties stay.
 * WD_PARSE_MARKDOWN id 0, {"markdown","styles"?:[id],"hasTableGrid"?,"numbering"?,"textWidth"?,
 *             "mode"?: "blocks" | "inlines","base"?: run props} -> {"blocks"} or {"inlines"} in
 *             canonical JSON, with no document (Draft's preview; lists numbered from 100).
 * WD_DRAFT_REQUEST {"instruction"? | "action"?, "attachments"?: [{"name","text"}], "selection"?:
 *             {"anchor","focus"}} (positions as in WD_HIT; the session's selection by default) ->
 *             {"mode":"insert"|"inline"|"blocks","target","system","user","instruction",
 *             "maxTokens","before","after","selected"?,"selectionTooLong"}. action is rewrite,
 *             shorten, expand, fixGrammar, tone.professional|friendly|confident|casual or summarize.
 *             An inline selection holding a tracked change or a field is protected_block.
 * WD_DRAFT_KEEP {"target" (as WD_DRAFT_REQUEST gave it), "answer"} -> {"revision","selection"};
 *             stale "The document changed. Retry?" when a block the target read changed, invalid
 *             when the answer cleans to nothing.
 * WD_DRAFT_TEXT id 0, {"op":"prompt"} -> the system prompt, limits and chip instructions;
 *             {"op":"clean","text"} -> {"text"}; {"op":"split","text"} -> {"complete","partial"};
 *             {"op":"message","kind":"insert"|"selection","before","after","selected"?,
 *             "instruction","attachments"?} -> {"text"}.
 * WD_FONT_NEEDS no input. The scripts the document's text uses that no loaded face covers ->
 *             {"scripts":[{"script","chars"}],"languages":[...],"checked"}: ISO 15924 codes (Hani,
 *             Jpan, Kore, Thai, Arab…), the distinct characters each misses, and the run languages
 *             they are in. The host feeds fonts for them (WD_ADD_FONT) and draws again.
 * WD_SET_LANGUAGES JSON array of the host's preferred BCP 47 tags, in order (id 0; process-wide,
 *             <= 4096 bytes) -> {"languages"}. They pick the CJK face for Han characters in runs
 *             without a language and mark typed East Asian and right-to-left text; open documents
 *             lay out again.
 *
 * One Undo per Ask Senko message. The mark is the session's; a later mark replaces it.
 * WD_HISTORY_MARK no input. Remembers where the undo history stands (at Senko's first change of
 *             a message) -> {"revision"}. Changes nothing; stale while an edit is prepared.
 * WD_HISTORY_SQUASH {"expected": the revision after Senko's last change, "label"?: 1 to 200
 *             bytes, default "Senko Edit"} (<= 4096 bytes) -> {"revision","squashed"}: every
 *             undo step since the mark becomes one step back to the marked document and
 *             selection, and redo is cleared; squashed counts the steps it replaced (steps the
 *             undo limit pushed out since the mark included). The revision goes up only when
 *             squashed > 0. Uses the mark up. No mark is invalid; a prepared edit or another
 *             revision is stale, and those refusals keep the mark.
 * WD_HISTORY_UNMARK no input, no output. Drops the mark, if any, without folding anything (each
 *             change stays its own step); always WD_OK on an open session. */
WdResult wd_call(uint32_t action, uint64_t id, uint64_t revision, const uint8_t *bytes, size_t len);
#ifdef __cplusplus
}
#endif
#endif
