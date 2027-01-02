#ifndef SENKO_RUNTIME_H
#define SENKO_RUNTIME_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
enum { SR_CREATE=1, SR_STEP=2, SR_INPUT=3, SR_EOF=4, SR_RESIZE=5, SR_CLOSE=6, SR_CHECKPOINT=7, SR_RENEW_BUDGET=16 };
enum { SR_NATIVE_NEXT=8, SR_NATIVE_READ=9, SR_NATIVE_WRITE=10, SR_NATIVE_COMPLETE=11, SR_NATIVE_STATUS=12, SR_REFRESH_MOUNTS=13, SR_NATIVE_PATH=14, SR_NATIVE_ABORT=15 };
enum { SR_FILES_OPEN=17, SR_FILES_OPERATION=18, SR_FILES_CLOSE=19 };
enum { SR_MOUNT_CHANGES=20 };
enum { SR_READY=0, SR_WAITING=1, SR_EXITED=2, SR_ERROR=3, SR_CANCELLED=4, SR_BUSY=5 };
typedef struct {
    uint32_t status, code;
    uint64_t session, value, buffer;
    const uint8_t *data;
    size_t len, stdout_len, stderr_len;
} SrResult;
/* CREATE input is UTF-8 JSON: {rootfs,storage?,legacy_metadata?,legacy_android?,mounts?,create_mount_targets?,native_commands?,native_directory?,args,env?,network?,terminal?:[cols,rows],
 * stdin?,memory_mib?,rootfs_mib?,instructions?,confinement?}. The rootfs is a trusted, quiescent
 * host directory. Optional storage is an app-owned durable-store directory;
 * absent storage keeps changes in memory. Sessions with the same canonical store
 * share filesystem state and must use the same rootfs_mib. Import happens once.
 * Up to 32 process sessions share 512 MiB of mapped guest memory. Before each
 * STEP, future allocations are limited by the configured per-session bound and
 * remaining aggregate allowance; existing mappings and idle shell state persist.
 * Fork spaces count conservatively, shared thread spaces once. Filesystem and
 * host I/O/staging memory have separate bounds.
 * legacy_metadata optionally selects a schema-3 fakefs JSON export on first import.
 * legacy_android converts Android link2symlink chains; it cannot combine with legacy_metadata.
 * The legacy runtime and host writers must be stopped; original data stays untouched.
 * mounts is [{source,target,read_only?:true}]. Sources are trusted host directories;
 * targets must be canonical guest directories. create_mount_targets?:false may
 * create missing base-directory ancestors; existing symlink ancestors reject.
 * This preparation is atomic and never changes a host-mounted directory. Writable mounts perform
 * directory-relative host writes; checkpoint flushes them. Each session has its
 * own mount view, while mounts of the same source share file contents. Absolute
 * or escaping symlinks and guest ownership changes on host mounts are rejected.
 * native_commands is [{path,handler}] (max 128), installed before guest execution.
 * The host selects the handler using this identifier and its own trusted session
 * identity/permissions; guest argv/env/cwd are untrusted and never identify a session.
 * confinement?:{writable,readable?,hidden?,protect_git?} (guest paths, max 64, never "/") confines the session's
 * filesystem view (a Code project's shell): the longest root containing a resolved path decides;
 * writes need a writable root (device data writes always work), hidden roots refuse every access
 * (EACCES; one leading to a visible root can be passed through but not listed), and anything else
 * is read-only (EROFS). Every process of the session keeps it. Writable roots outside every mount
 * are created like mount targets; ones inside a mount must exist. File views refuse it. protect_git
 * keeps each repository's .git/config, hooks, info, objects/info (also under modules/ and worktrees/) read-only
 * inside the writable roots, case-insensitively, and its .git entry in place (made only as a directory); no
 * symlink can be made, moved or hard-linked anywhere inside a .git (nor as .git itself).
 * The own-socket exception of "external" needs the same socket type, family and bound address.
 * Networking defaults to disabled; network "external" is the host's network without the device
 * itself (no loopback, unspecified or link-local destination except this session's own bound
 * ports; SO_REUSEADDR/SO_REUSEPORT are not applied). STEP checkpoints dirty storage every second
 * and on exit/failure; CHECKPOINT flushes explicitly (call before app suspension).
 * STEP executes at most 10,000 instructions and never waits for guest I/O.
 * Its result contains stdout, stderr, then error text; lengths separate them.
 * INPUT accepts up to 64 KiB, value reports accepted bytes (retry the remainder).
 * RESIZE takes two little-endian uint16 values: columns, rows. Other inputs empty.
 * On EXITED, code is the guest exit status and value counts ENOSYS responses.
 * Copy returned bytes before release. Serialize calls per session. Never call on
 * the UI thread: create imports files and operations queue on a shared worker.
 * BUSY leaves the guest unchanged; release outstanding buffers before retrying.
 * CLOSE checkpoints then releases descendants. It is idempotent. A save error
 * retains the handle and dirty data for CHECKPOINT/CLOSE retry; do not discard it.
 * CLOSE remains available under buffer pressure (errors may have no text).
 * Cancellation is permanent; drain via STEP then CLOSE. */
/* Native jobs: keep calling STEP while host handlers run; all native calls are
 * nonblocking. NEXT takes no input and returns one JSON request in stdout bytes:
 * {id,pid,handler,args,env,cwd}, value=id; WAITING means no unannounced request.
 * READ takes little-endian {job:u64,maximum:u32}, max 65536; READY stdout bytes
 * are stdin data (empty=EOF), WAITING asks the host to retry after guest progress.
 * WRITE takes {job:u64,descriptor:u8,data...}, descriptor 1 or 2, max data 65527;
 * READY value is accepted bytes. Retry the remainder before completing the job.
 * COMPLETE takes {job:u64,exit_code:u8}; it closes guest descriptors and wakes wait.
 * STATUS takes {job:u64}; READY value 1=running, 2=stopped. Pause cooperative host
 * work when stopped; abort it on CANCELLED. READ/WRITE return WAITING while stopped.
 * CANCELLED on a native operation means the job/session ended; discard late output.
 * ERROR with code!=0 carries a guest errno; code=0 is a session/protocol failure.
 * Host handlers must run outside the runtime worker and preserve stdout/stderr.
 * Never call a blocking native handler inside sr_call. */
SrResult sr_call(uint32_t action, uint64_t session, const uint8_t *input, size_t len);
void sr_cancel(uint64_t session);
void sr_release(uint64_t buffer);
#ifdef __cplusplus
}
#endif
#endif

/* REFRESH_MOUNTS (empty input) reconciles host-created/deleted/replaced entries
 * in this session's mounts. Each mount is atomic; live guest file descriptions
 * and mappings retain the old inode after replacement. No host symlinks are
 * followed during import. Call after host edits at a coordinated boundary.
 * NATIVE_COMPLETE automatically refreshes before publishing exit status; an
 * import/capacity error leaves the job pending so the host can repair and retry.
 * Refresh temporarily holds old and new bounded snapshots in memory. */

/* MOUNT_CHANGES (empty input) drains what changed in this session's mounts since
 * the last call, or since CREATE: READY stdout is JSON
 * [{path,host,deleted,file}], one entry per guest path, with the entry's host
 * path, whether the path lost its entry (otherwise it has a new or changed
 * one) and whether the entry is a regular file. It holds every change made
 * through the runtime by any session or file view of the folder, and the host's
 * own changes as of the last refresh (REFRESH_MOUNTS, NATIVE_COMPLETE, another
 * view's attach); nothing on the host is read. A path made and removed in
 * between is left out. Valid after exit, cancellation and failure, until CLOSE.
 * File views: FILES_OPERATION {op:"changes"}, which first refreshes when host
 * paths were handed out. */

/* NATIVE_PATH input JSON {job,path,write?:false}; READY stdout is a UTF-8 host
 * path for this job. Resolve every guest path through this action. Mounted paths
 * retain the session view and read-only checks. Base paths require CREATE
 * native_directory (an existing app-private directory); private staging is
 * removed on completion/cancellation. Existing paths remain stable when expanding directory access.
 * Staged directories currently accept regular files/directories only; resolve
 * linked files individually. Guest edits during native work cause completion
 * to fail without publishing staged changes. Write access to a child does not
 * grant staging write access to its siblings. Completion imports changes, checks
 * capacity/conflicts, then exposes the guest exit status. Host handlers must
 * still enforce their own permissions, session identity and cancellation. */

/* NATIVE_ABORT: LE u64 job + nonzero u8 exit status. Discard unpublished staged
 * base changes and end the guest command after a native/import error. Already
 * written host-mounted data cannot be rolled back. Late results are CANCELLED. */

/* RENEW_BUDGET (empty input) starts another host-authorized window using the
 * CREATE instruction/output bounds. Undrained output still consumes the window.
 * It does not reset cumulative instruction diagnostics, memory/rootfs bounds,
 * cancellation, or failed state. Finite jobs need not call it. Long-lived shell
 * owners may renew after consuming each successful STEP through bounded streams;
 * they must retain host cancellation/timeouts. Guest code cannot renew budgets. */

/* Host file tools: FILES_OPEN uses CREATE filesystem fields (rootfs, storage,
 * legacy_metadata/legacy_android, mounts, create_mount_targets, rootfs_mib,
 * native_directory) without args/env/native_commands/stdin/terminal. It returns
 * a file-view handle, not a process; storage is required, at most 64 views and
 * four distinct shared stores may be open. Views share
 * the durable store with processes but retain their own mount namespace.
 * FILES_OPERATION input JSON is one of:
 * {op:"stat",path,follow?:false}, {op:"list",path},
 * {op:"read",path,offset?:0,maximum}, {op:"path",path,write?:false},
 * {op:"mkdir",path,parents?:false}, {op:"remove",path,directory?:false},
 * {op:"rename",old,new}, {op:"commit"}, {op:"refresh"}, {op:"changes"}.
 * READY stdout contains stat/list JSON {path,mode,size,modified:[sec,nsec]},
 * raw read bytes (maximum <= 65536; empty at EOF), or the checkout host path.
 * Paths resolve from guest /. Checkouts use native_directory and the same
 * scoped staging/conflict/read-only rules as NATIVE_PATH. Host paths remain
 * valid only until FILES_CLOSE. Commit publishes staged base changes then
 * refreshes mounts and checkpoints; a failed commit retains the view for retry.
 * No new checkout is allowed after publication; commit retry remains valid.
 * FILES_CLOSE takes empty input, refreshes mounts when host paths were handed out,
 * checkpoints and drops staging; uncommitted
 * staged base changes are discarded. Metadata mutations (mkdir/remove/rename)
 * apply immediately and are saved by commit/close. Mounted writes cannot be rolled back.
 * Close is idempotent and remains available under result-buffer pressure.
 * File views do not execute guest code or consume a process slot. Never pass
 * a file-view handle to process operations; never call these APIs on the UI.
 */
