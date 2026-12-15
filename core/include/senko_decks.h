#ifndef SENKO_DECKS_H
#define SENKO_DECKS_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
enum { SD_CREATE=1, SD_OPEN=2, SD_INSPECT=3, SD_COMMANDS=4,
       SD_PREPARE=5, SD_COMMIT=6, SD_CANCEL=7, SD_PREVIEW=8,
       SD_EXPORT=9, SD_SAVE=10, SD_QUERY=11, SD_CLOSE=12, SD_RELEASE=13, SD_SHOW=14, SD_SHOW_FRAME=15, SD_IMPORT_MEDIA=16, SD_REGISTER_FONT=17, SD_NATIVE_TEXT=18, SD_MEDIA_CONTROL=19, SD_AUDIO_PCM=20, SD_VIDEO_FRAME=21, SD_PREFERENCES=22, SD_GESTURE_PREVIEW=23, SD_GESTURE_INFO=24, SD_CLIPBOARD_READ=25, SD_CLIPBOARD_WRITE=26, SD_HISTORY_MARK=27, SD_HISTORY_SQUASH=28 };
typedef struct {
    uint32_t status, reserved;
    uint64_t session, revision, buffer;
    const uint8_t *data;
    size_t len;
} SdResult;
/* Caller serializes each session off the UI thread. Inputs are borrowed for the call.
 * Rust runs every action on one dedicated 16 MiB-stack worker; the caller waits.
 * NULL is valid only for len=0. Copy results before SD_RELEASE(buffer).
 * SD_CREATE: file.new params JSON. SD_OPEN: u16 LE UTF-8 name length, name, bytes.
 * SD_PREPARE: [{id,params}] or [{kind:"pointer",event}] / [{kind:"tool",tool}].
 * Requires expected revision; returns native bytes without changing live state.
 * Persist those bytes atomically, then SD_COMMIT at the SAME revision. On save
 * failure SD_CANCEL leaves live state and history unchanged. No interleaved edit.
 * SD_INSPECT/SD_COMMANDS: JSON. SD_PREVIEW: {slide?,maxSide?,edit?}, returns PNG.
 * SD_EXPORT: {format,options?}, returns bytes. SD_SAVE returns native bytes.
 * SD_QUERY: {id,params?}, read-only upstream query or ui.catalog. Revision unchanged.
 * SD_SHOW: {action:start|next|previous|goto|tick|black|white|end,from?,slide?}, presenter JSON.
 * SD_SHOW_FRAME: {maxSide?}, shared animated/transition frame PNG. Neither edits the document.
 * SD_IMPORT_MEDIA: u16 LE metadata length, {id,name,media?} JSON, binary media. Metadata <=2048.
 * Like PREPARE: persist returned native bytes then COMMIT; CANCEL on storage failure.
 * SD_CLIPBOARD_READ/WRITE: native DeckCraft clipboard bytes, containing rich text or shapes/slides/media.
 * SD_GESTURE_PREVIEW: {ops:[pointer/tool events],maxSide?} -> PNG of a private gesture fork.
 * SD_GESTURE_INFO: -> inspection of the last preview; never changes live document/history.
 * SD_PREFERENCES: complete prefs JSON (ui.prefs), applies to all sessions and future opens.
 * SD_MEDIA_CONTROL: {action:play|pause|toggle|stop|seek|stopAll|pauseAll|flush|status,id?,from?,ms?}, status JSON.
 * SD_AUDIO_PCM: {frames?:4800,rate?:48000,queuedFrames?}, interleaved stereo f32 LE bytes.
 * SD_VIDEO_FRAME: {id,ms?}, codec frame PNG (empty until decoded). No document mutation.
 * SD_NATIVE_TEXT: {shape,cell?,oldText,newText,selection:[UTF16 start,length],format?:{id,params}}.
 * Like PREPARE; keeps untouched rich runs and coalesces text and formatting into one undo step.
 * SD_REGISTER_FONT: raw font bytes, global id=0. Deduplicated device cache. No document mutation.
 * SD_HISTORY_MARK: remembers this session's undo depth and document (an Ask Senko request starts changing the deck);
 * returns {revision, depth}. A new mark replaces the old one. No document or revision change.
 * SD_HISTORY_SQUASH: revision = the revision after the last change since the mark. Merges every undo step since the mark
 * into one "Senko edit" step back to the mark's document, clears redo and bumps the revision; returns {squashed, revision}.
 * A stale revision fails as usual and changes nothing (the mark stays). Nothing since the mark: {squashed:false}, revision
 * unchanged. Clears the mark. Refused while a prepared edit waits and when there is no mark.
 * CLOSE and RELEASE are idempotent. No panic crosses the ABI. Foreign pointer
 * validity and length remain the caller's responsibility. */
SdResult sd_call(uint32_t action, uint64_t id, uint64_t revision, const uint8_t *bytes, size_t len);
#ifdef __cplusplus
}
#endif
#endif
