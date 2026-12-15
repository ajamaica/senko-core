#ifndef SENKO_IMAGES_H
#define SENKO_IMAGES_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
enum { SI_IMPORT=1, SI_OPEN=2, SI_APPLY=3, SI_PREVIEW=4, SI_SAVE=5,
       SI_EXPORT=6, SI_CLOSE=7, SI_RELEASE=8, SI_CREATE=9, SI_IMPORT_FILE=10,
       SI_INSPECT=11, SI_COMMANDS=12, SI_RUN=13, SI_EDIT=14, SI_EXPORT_AS=15, SI_PREPARE_EDIT=16, SI_COMMIT_EDIT=17, SI_CANCEL_EDIT=18, SI_PLACE_IMAGE=19, SI_PREPARE_PLACE=20,
       SI_INSPECT_CONTENTS=21, SI_PROJECT_PREVIEW=22, SI_STAGE_PREVIEW=23,
       SI_LAYER_THUMBNAIL=24, SI_LAYER_PREVIEW=25, SI_COMMIT_STEPS=26 };
enum { SI_OK=0, SI_INVALID=1, SI_HANDLE=2, SI_STALE=3, SI_LIMIT=4,
       SI_ENGINE=5, SI_PANIC=6 };
typedef struct {
    uint32_t status, width, height, reserved;
    uint64_t session, revision, buffer;
    const uint8_t *data;
    size_t len;
} SiResult;
/* SI_PREPARE_PLACE prepares placement without mutating live state; commit with
 * SI_COMMIT_EDIT after saving returned native bytes, or SI_CANCEL_EDIT.
 * SI_PLACE_IMAGE uses the SI_IMPORT_FILE envelope and the current revision.
 * Adds one embedded Smart Object layer, centered and fitted, with one undo step.
 */
/* Bytes must be readable for len throughout the call; no concurrent writes.
 * NULL is accepted only with len=0. Inputs are never retained.
 * Returned bytes are immutable and valid until SI_RELEASE(buffer). Do not
 * release concurrently with a reader. Never free data yourself.
 * SI_RELEASE and SI_CLOSE use id; all other session actions use session id.
 * Unused bytes must be NULL/0. SI_APPLY requires the current revision.
 * Panics are caught; invalid nonnull foreign pointers remain caller UB.
 * Result status is authoritative; error text may be absent at resource limits.
 * SI_CREATE: file.new params JSON. SI_IMPORT_FILE: u16 little-endian name length,
 * UTF-8 file name, then encoded file bytes. SI_RUN: {id,params} JSON.
 * SI_EDIT: [{id,params},...] JSON, committed as one Senko Edit undo step.
 * SI_PREPARE_EDIT: same input as SI_EDIT; returns the prepared native project
 * without changing live state. Persist it atomically, then SI_COMMIT_EDIT at the
 * same revision (one undo step); SI_CANCEL_EDIT discards preparation on failure.
 * No other mutation may run between prepare and commit.
 * SI_RUN/SI_EDIT require revision. SI_INSPECT/SI_COMMANDS return UTF-8 JSON.
 * SI_INSPECT adds canvas overlay data: layerBounds [{id,bounds:[x0,y0,x1,y1],locked}]
 * for visible leaf layers, top-most first (not clipped to the selection), and,
 * with a selection, selectionOutline [[x0,y0,x1,y1,...],...] in document pixels.
 * Each outline polyline is explicitly closed: its last point repeats the first.
 * selectionOutline is omitted when it would exceed 20 000 points. Agent-facing
 * inspect results strip both keys.
 * SI_PROJECT_PREVIEW returns the containing image composite, ignoring canvas view state.
 * SI_INSPECT_CONTENTS takes [[layer-index,...],...] for nested Smart Object
 * contents, each path in top-to-bottom layer order. Returns inspection JSON
 * from a private session without changing live revision, canvas or history.
 * Commands accept params.layerPath instead of params.layer; paths use the
 * current document's top-to-bottom layer order at each command step.
 * SI_STAGE_PREVIEW: same input as SI_EDIT at the current revision; returns RGBA
 * like SI_PREVIEW for the staged result. Never commits, never changes live
 * revision, history, canvas or a prepared SI_PREPARE_EDIT transaction.
 * SI_LAYER_THUMBNAIL: {"layer":<id>,"size":<1..256>} JSON (at most 256 bytes);
 * returns RGBA like SI_PREVIEW of that one layer (mask applied) alone on a
 * transparent canvas, at most size pixels on the longer side, aspect kept.
 * Groups render their subtree; adjustment layers return 1x1 transparent.
 * Read-only: never changes revision, history, canvas or a prepared edit.
 * SI_LAYER_PREVIEW: {"layer":<id>,"size":<1..256>,"steps":[{id,params},...]}
 * JSON (at most 1 MiB; unknown fields refused); returns RGBA like
 * SI_LAYER_THUMBNAIL of that layer with 0..16 steps applied, each an
 * image.adjustments.* or filter.* command. The steps run on a private copy of
 * the thumbnail (one unlocked pixel layer keeping the layer's id, the image's
 * mode and depth, no selection), so the live selection never applies. No steps:
 * identical to SI_LAYER_THUMBNAIL; adjustment layers return 1x1 transparent.
 * A step that changes the size is refused. Read-only like SI_LAYER_THUMBNAIL.
 * SI_COMMIT_STEPS: {"label":"...","steps":[{id,params},...]} JSON (at most
 * 1 MiB; unknown fields refused) at the current revision. Runs 1..100 steps as
 * SI_EDIT stages them and commits them as one undo step named label (1..64
 * bytes, no control characters, never "Senko Edit"); all or nothing. Output
 * {"revision":n,"results":[...],"undoLabel":label}. No native-save validation
 * runs first: persist with the usual autosave. Discards a prepared
 * SI_PREPARE_EDIT transaction, keeps a senko.history.mark usable.
 * SI_INSPECT layers carry locks {all,position,pixels,transparency} (the layer's
 * own); the result adds historyIndex (current entry of history) and redoHistory
 * [label,...] (next redo first). SI_RUN accepts the host-only command
 * senko.history.jump {"index":n}, n in 0..historyIndex+len(redoHistory): undo
 * or redo to that entry as one revision (a floating piece is put back first, as
 * Undo does). Not listed by SI_COMMANDS; refused in SI_EDIT, SI_PREPARE_EDIT and
 * SI_STAGE_PREVIEW. The same holds for the host-only pair senko.history.mark {}
 * -> {historyIndex} (records the active image's state; no new revision unless a
 * floating piece drops first) and senko.history.squash {} -> {squashed,
 * historyIndex} (folds every step since the mark into one "Senko Edit" step that
 * one Undo reverts; with no change since the mark, history and revision stay).
 * Squash uses the mark up and fails without one or while another canvas is
 * active; senko.history.jump, an Undo below the mark and closing the marked
 * canvas clear it. After a failed squash the steps stay separate: the host must
 * not offer a single-step Undo for them. A squash with no net change puts the
 * marked history (redo steps included) back. senko.history.unmark {} -> {}
 * drops the mark without folding; it runs at any revision and never fails
 * with a mark or without one.
 * SI_EXPORT_AS: UTF-8 extension. Output: u32 little-endian JSON length,
 * metadata JSON {format,warnings}, then encoded file bytes. No host paths.
 */
SiResult si_call(uint32_t action, uint64_t id, uint64_t revision,
                 const uint8_t *bytes, size_t len);
#ifdef __cplusplus
}
#endif
#endif
