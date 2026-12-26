#ifndef SENKO_CODE_H
#define SENKO_CODE_H
#include <stdint.h>
#include <stddef.h>
#ifdef __cplusplus
extern "C" {
#endif
enum { SE_OPEN_PROJECT=1, SE_CLOSE_PROJECT=2, SE_RELEASE=3, SE_OPEN_FILE=4, SE_CLOSE_FILE=5, SE_INFO=6,
       SE_LINES=7, SE_EDIT=8, SE_UNDO=9, SE_REDO=10, SE_SAVE=11, SE_LIST_DIR=12, SE_RESCAN=13,
       SE_CREATE=14, SE_RENAME=15, SE_DELETE=16, SE_SEARCH=17, SE_SEARCH_CANCEL=18, SE_REPLACE_ALL=19,
       SE_BRACKET=20, SE_FOLDS=21, SE_EXPAND_SELECTION=22, SE_CLONE_START=23, SE_CLONE_POLL=24,
       SE_CLONE_CANCEL=25, SE_COMMAND=26, SE_FIND=27, SE_FIND_FILES=28, SE_SEARCH_START=29,
       SE_SEARCH_POLL=30, SE_SEARCH_STOP=31, SE_SAVE_COPY=32, SE_TEXT_DIFF=40,
       SE_CLASSIFY_COMMAND=41, SE_CONFIGURE=90, SE_JOB_WAIT=91, SE_JOB_CANCEL=92,
       SE_JOB_INPUT=93, SE_JOB_RESIZE=94,
       SE_GIT_STATUS=95, SE_GIT_DIFF=96, SE_GIT_STAGE=97, SE_GIT_UNSTAGE=98,
       SE_GIT_COMMIT=99, SE_GIT_BRANCHES=100, SE_GIT_BRANCH_CREATE=101,
       SE_GIT_CHECKOUT=102, SE_GIT_STASH=103, SE_GIT_LOG=104, SE_GIT_REMOTES=105,
       SE_GIT_FETCH=106, SE_GIT_PULL=107, SE_GIT_PUSH=108, SE_GIT_CONFLICTS=109,
       SE_GIT_RESOLVE=110, SE_GIT_ABORT_MERGE=111, SE_SSH_PUBLIC_KEY=112,
       SE_SSH_TRUST=113, SE_SSH_FORGET=114, SE_SSH_TEST=115, SE_SYNC=116,
       SE_RUN_REMOTE=117, SE_RUN_SUGGEST=118, SE_GIT_OUTGOING=119,
       SE_GIT_DISCARD_MERGE=120, SE_GIT_INIT=122,
       /* Language servers (Phase 5). 63, 64 and 65 (the plan's device pump: feed, outbox,
        * exited) are reserved and never served (they answer as unknown actions): servers run
        * on a build machine only and the engine carries their bytes itself. 73 and 74 are the
        * no-server fallback. */
       SE_LSP_SERVERS=60, SE_LSP_START=61, SE_LSP_STOP=62, SE_LSP_WAIT=66,
       SE_LSP_REQUEST=67, SE_LSP_CANCEL=68, SE_LSP_DIAGNOSTICS=69, SE_LSP_APPLY=70,
       SE_LSP_LOG=71, SE_LSP_PEEK=72, SE_WORD_COMPLETE=73, SE_OUTLINE=74, SE_LSP_PLAN=75,
       SE_LSP_SYNC_RESTART=76, SE_LSP_PREVIEW_EDIT=77 };
enum { SE_OK=0, SE_INVALID=1, SE_HANDLE=2, SE_STALE=3, SE_LIMIT=4, SE_IO=5, SE_DISK_CHANGED=6, SE_PANIC=7 };
typedef struct {
    uint32_t status, reserved;
    uint64_t project, revision, buffer;
    const uint8_t *data;
    size_t len;
} SeResult;
/* Bytes must be readable for len throughout the call; no concurrent writes.
 * NULL is accepted only with len=0. Inputs are never retained. Input is at
 * most 64 MiB (16 KiB for SE_CLONE_*, SE_FIND_FILES, SE_SEARCH_POLL and
 * SE_SEARCH_STOP, SE_CONFIGURE, SE_JOB_* but SE_JOB_INPUT, SE_GIT_FETCH, SE_GIT_PULL, SE_GIT_PUSH, SE_GIT_OUTGOING, SE_SSH_*, SE_SYNC and
 * SE_RUN_SUGGEST; 96 KiB for SE_RUN_REMOTE and SE_JOB_INPUT; 1 MiB for the other SE_GIT_*; 4 MiB + 1 KiB for SE_TEXT_DIFF and 64 KiB + 1 KiB for
 * SE_CLASSIFY_COMMAND, past which they are SE_LIMIT "limit"; 32 KiB for SE_LSP_PLAN,
 * SE_LSP_START and SE_LSP_SYNC_RESTART, 16 KiB for the other SE_LSP_*, SE_WORD_COMPLETE and
 * SE_OUTLINE, past which they are SE_INVALID with no bytes). SE_CLOSE_PROJECT, SE_RELEASE and SE_SEARCH_CANCEL take no bytes
 * (NULL/0); every other action takes UTF-8 JSON, and unknown fields are refused.
 * Returned bytes are immutable and valid until SE_RELEASE(buffer). Do not
 * release concurrently with a reader. Never free data yourself.
 * Panics are caught (SE_PANIC); invalid nonnull foreign pointers remain caller UB.
 * Result status is authoritative; error text may be absent at resource limits.
 * Successes return JSON or nothing. Failures return {"code":s,"message":s}, and
 * some also "detail" (named with their code below): test "code", which is
 * stable; "message" is English for logs (it can hold project-relative paths,
 * globs and patterns, so keep it out of crash reports).
 * Codes, with the status they come with:
 *   SE_INVALID: "invalid" (no finer reason), "badRequest" (malformed JSON,
 *     unknown field or action, a value out of range), "badPath" (empty,
 *     malformed, absolute or unresolvable path), "escapes" (leaves the project),
 *     "exists" (create, rename or clone onto a taken name), "badName" (clone
 *     name), "badUrl" (clone URL), "badPattern" (empty search, bad regex),
 *     "badGlob" (bad include/exclude glob), "readOnly", "binary", "notFile",
 *     "outOfRange" (line or column), "badEdit" (no edits, overlapping or
 *     reversed edits, nothing to insert, no selections), "nothingToUndo",
 *     "nothingToRedo", "needsReopen" (a panic was caught in that buffer),
 *     "pathChanged" (save: the path no longer leads to the open file),
 *     "linkInPath" (open, save, create, rename, delete, replace-all,
 *     SE_LSP_PREVIEW_EDIT and SE_LSP_APPLY: a folder on the way to the file, or the
 *     file itself, is a link now, checked at the moment of the read or write; detail
 *     {"paths":[rel]}; nothing was read, written or moved, and a save leaves the text
 *     in the buffer, unsaved). Open, save, create, rename, delete (the move to the
 *     trash, and its copy-then-remove across file systems) and replace-all reach files
 *     by folder handles from the root, never through a link on the way, and never
 *     read, write or move inside .git or a name a volume could open as .git
 *     ("badPath", detail.paths; a folder holding a .git is not deleted across file
 *     systems),
 *     "badProject" (SE_OPEN_PROJECT folders), "unencodable" (save: a character
 *     the file's encoding cannot hold), "busy" (rename or delete of a file, or of
 *     a folder holding one, while a save of it is being written: nothing was
 *     done, try again; also a git action while a file is being saved, or while
 *     another git call holds the repository's index).
 *     Git (SE_GIT_*): "notRepo" (no repository of the project's own: .git directly
 *     in the root), "unsafeRepo" (a repository the engine will not work on: .git
 *     a file or a link, a commondir, objects/info/alternates or http-alternates,
 *     a link inside .git, a configuration that moves the working folder, a
 *     repository not owned by the app's user; or a checkout, stash push or pop
 *     that would write through a link to a folder, or a tree naming a path git
 *     never writes: a .git part in any spelling a volume could open as .git
 *     (case, Unicode folds, HFS ignorable characters, NTFS trailing dots and
 *     spaces, :streams, git~1), "..", ".", an empty part, a backslash; with detail
 *     {"paths":[rel,...]} naming them), "conflict" (local changes in the way of a checkout,
 *     stash, pull or abort, staged changes before a merge, or conflicts left in the
 *     index; detail {"paths":[rel,...]}, which may be empty), "dirty" (open buffers with unsaved edits; detail
 *     {"paths":[rel,...]}: save or discard them), "staleHunk" (a hunk id no
 *     longer in the file's diff: read the diff again), "nothingToCommit" (the
 *     index matches HEAD, or nothing to stash), "markersRemain" (SE_GIT_RESOLVE
 *     "working" while a line still starts with <<<<<<< or >>>>>>>), "notMerging"
 *     (SE_GIT_RESOLVE, SE_GIT_ABORT_MERGE with no merge in progress), "merging"
 *     (SE_GIT_PULL while a merge is in progress: commit or abort it; SE_GIT_DISCARD_MERGE while
 *     the engine's own merge is in progress), "outsideMerge" (SE_GIT_COMMIT, also its dryRun:
 *     a .git/MERGE_HEAD the engine's own pull did not record, a merge started outside Senko;
 *     discard it with SE_GIT_DISCARD_MERGE first), "badRemote" (SE_GIT_FETCH,
 *     SE_GIT_PUSH: a URL the engine does not use, see there),
 *     "checkoutIncomplete" (a checkout or stash stopped partway and could not
 *     be undone; detail {"paths":[rel,...]}: the files left changed. The index
 *     records the files as they are. With SE_CONFIGURE's stateDir the engine
 *     remembers it there (never in the project): while HEAD and those files'
 *     index entries are unchanged, checking out either side again finishes it,
 *     touching only those paths beyond an ordinary checkout; any success, or a
 *     change to them, forgets it. Without stateDir nothing is remembered. With
 *     detail "pull": true it is a pull that stopped partway (SE_GIT_PULL): while
 *     stateDir records it every git call but SE_GIT_ABORT_MERGE answers this, and
 *     abort puts the project back from the record).
 *     Only in a job's result (never a call's status): "cancelled", and for
 *     network git "auth" (credentials wanted and none given, or refused),
 *     "network" (connection failed or dropped, a redirect to another host, an
 *     answer git cannot use), "tls" (certificate not verified), "notFound" (no
 *     repository at the URL; for a pull also no such remote branch), "rejected"
 *     (push refused: not a fast-forward, or by the server; a "ff" pull of a
 *     branch that diverged), "stale" (push: the branch moved from "expect"), "tooLarge" (the server sent over 2 GiB); with the status
 *     each would have (SE_INVALID; "io" failures are SE_IO).
 *     SSH (SE_SSH_*): "hostKeyUnknown" (the machine's host key is not pinned
 *     yet; detail {"host":s,"port":n,"fingerprint":s}) and "hostKeyChanged"
 *     (it differs from the pinned one; detail {"host":s,"port":n,"expected":s,
 *     "actual":s}), in SE_SSH_TEST's result, and "hostKeyChanged" also from
 *     SE_SSH_TRUST over a different pin; "auth" (no device seed, or the
 *     machine refused the key: SE_SSH_PUBLIC_KEY's status, SE_SSH_TEST's
 *     result); "network", "cancelled" in SE_SSH_TEST's result;
 *     "notConfigured" (SE_SSH_TRUST, SE_SSH_FORGET, SE_SSH_TEST before
 *     SE_CONFIGURE gave a stateDir). Git over SSH (SE_GIT_FETCH, SE_GIT_PULL,
 *     SE_GIT_PUSH with an SSH URL) reports the same "hostKeyUnknown",
 *     "hostKeyChanged" (with their details) and "auth" in the job's result,
 *     and "notConfigured" as the call's SE_INVALID before SE_CONFIGURE gave a
 *     stateDir; an SSH clone reports them in its CloneState.
 *     Sync (SE_SYNC): "notMirror" (in the job's result: something at the
 *     mirror's place that is not this project's mirror from this device;
 *     nothing was written), and the codes listed there. Runs (SE_RUN_REMOTE)
 *     report SE_SYNC's codes and "network" (also a connection that dropped
 *     mid-run) in the job's result; no new code.
 *     Language servers (SE_LSP_*): "noServer" (no language server is running for
 *     the project or the file, the client is unknown or stopped, the server does not
 *     answer that kind, the file is too large for it or not open on it; also a
 *     plan or start that finds no usable server program on the machine; never a
 *     status of its own), "stale" (SE_LSP_START, SE_LSP_SYNC_RESTART: the plan no
 *     longer matches what would run; nothing ran), "badPath" from SE_LSP_PLAN and
 *     SE_LSP_START also for the machine's login PATH, with detail {"pathEntry":
 *     "empty"|"relative"|"project"|"unreadable"} (an entry that would let the server
 *     find programs in the project; the message never repeats PATH), "notConfigured",
 *     "starting" (SE_LSP_START, SE_LSP_SYNC_RESTART: another start of the project is
 *     under way; nothing ran; SE_SYNC's "busy" there means a sync of the project to that
 *     machine is under way), "tooLarge" (SE_LSP_PREVIEW_EDIT: a change longer than a
 *     preview shows whole, detail.paths), "applyIncomplete" (SE_LSP_APPLY failed and
 *     could not put everything back: detail.paths are left changed), "previewTruncated"
 *     (SE_LSP_APPLY of a preview that did not list every change: detail.unlisted), and SE_SYNC's and SE_SSH_TEST's codes for the connection and the
 *     sync.
 *   SE_HANDLE: "noBuffer", "noClone", "noSearch", "noJob".  SE_STALE: "stale".
 *   SE_LIMIT: "limit".
 *   SE_IO: "io".  SE_DISK_CHANGED: "diskChanged".  SE_PANIC: "internal".
 * A status-only result (no bytes) has no code: go by the status.
 *
 * `project` is the project id from SE_OPEN_PROJECT, except for SE_RELEASE,
 * where it is the result's buffer. At most 8 projects and 64 unreleased
 * buffers (256 MiB in all); past either, SE_LIMIT before any work is done.
 * Buffer ids ("buffer" in JSON) are unique in the process and never reused:
 * an id from one project is SE_HANDLE in another, as is a closed one, and
 * reopening a closed file gives a new id. Positions are
 * {"line":n,"col":n}, 0-based, col in UTF-16 code units. Paths are relative
 * to the project root with '/' separators; one that leaves the root is
 * SE_INVALID. Only SE_OPEN_PROJECT, SE_CLONE_START and SE_SAVE_COPY take
 * absolute paths.
 * On every buffer action, result.revision is that buffer's revision afterwards
 * (also after SE_STALE), except SE_FIND and SE_SAVE_COPY, where it is the
 * revision the answer is for (the buffer may have moved on). SE_EDIT, SE_UNDO and SE_REDO need revision = the
 * buffer's current revision; a stale one changes nothing (SE_STALE).
 * SE_COMMAND carries its revision in its JSON and ignores this argument. Other
 * actions ignore revision.
 *
 * Threads. se_call may be called from any thread, and calls may overlap. Each
 * project has one lock, held only for work on text in memory, never across
 * file IO, a walk of the project or a long parse:
 *   - SE_LIST_DIR, SE_FIND_FILES, SE_SEARCH, SE_SEARCH_START/POLL/STOP,
 *     SE_SEARCH_CANCEL, SE_CLOSE_PROJECT, SE_RELEASE, SE_CLONE_*, SE_TEXT_DIFF,
 *     SE_CLASSIFY_COMMAND, SE_CONFIGURE, SE_JOB_*, SE_GIT_FETCH, SE_GIT_PUSH,
 *     SE_SSH_*, SE_SYNC, SE_RUN_REMOTE, SE_RUN_SUGGEST and every SE_LSP_* but
 *     SE_LSP_REQUEST, SE_LSP_PREVIEW_EDIT and SE_LSP_APPLY never take it; SE_LSP_REQUEST
 *     takes it only to look its buffer up and calls the language-server hub after
 *     releasing it; SE_LSP_PREVIEW_EDIT takes it only to look the open buffers up, and
 *     SE_LSP_APPLY only to check and edit open buffers and to rename (one call each):
 *     both read, hash and write files without it; SE_WORD_COMPLETE and
 *     SE_OUTLINE take it only to look the buffer up and copy its text (and, for words,
 *     the other open buffers': a copy shares storage), and do their work after
 *     releasing it; SE_GIT_PULL's job
 *     takes it only for its checks and its local part (the merge), never while it
 *     fetches.
 *   - SE_OPEN_FILE, SE_SAVE, SE_SAVE_COPY, SE_RESCAN and SE_FIND take it briefly
 *     before and after their slow part (reading, writing, scanning), which runs
 *     without it. Call them off the main thread; typing goes on meanwhile.
 *   - SE_LINES, SE_FOLDS, SE_BRACKET and SE_EXPAND_SELECTION hold it for one
 *     slice of parsing at most (8 ms by default) plus the lines asked for.
 *   - Everything else (SE_EDIT, SE_COMMAND, SE_UNDO, SE_REDO, SE_INFO,
 *     SE_CLOSE_FILE, SE_CREATE, SE_RENAME, SE_DELETE, SE_REPLACE_ALL) holds it
 *     for the call. SE_REPLACE_ALL reads and rewrites its closed files under it
 *     and SE_DELETE may copy to a trash on another file system: keep those off
 *     the main thread.
 * Calls that hold the lock run one at a time in the order they get it, which is
 * not always the order they were made in from different threads: make the
 * revision-checked calls for one buffer (SE_EDIT, SE_COMMAND, SE_UNDO, SE_REDO)
 * from one thread or queue.
 *
 * SE_OPEN_PROJECT {"root":abs,"trash":abs,"recovery":abs (optional)}, host-only
 *   folders, trash outside root -> result.project; no bytes. "recovery" is the
 *   one folder SE_SAVE_COPY may write to for this project: in app data, outside
 *   the root (inside it is "badProject"), one per project. It need not exist
 *   when the project opens; the engine never creates it.
 * SE_CLOSE_PROJECT -> nothing; stops every search of the project that is running
 *   (each returns what it found, truncated: true). With language servers running it
 *   ends them and then waits, holding no lock, up to 3 s for their connections to close
 *   on their machines: call it off the main thread.
 * SE_OPEN_FILE {"path":rel} -> Info; the same file again gives the same buffer.
 *   A file over 64 MiB is SE_LIMIT; over 16 MiB it opens read-only. The file is
 *   read without the project lock: other calls on the project run meanwhile, and
 *   two opens of one file at once give one buffer.
 *   Info = {"buffer":n,"path":rel,"revision":n,"kind":"text"|"readOnly"|"binary",
 *   "reason":s (readOnly only, English),"readOnlyReason":"tooLarge"|"longLine"
 *   (readOnly only: over 16 MiB, or a line over 64 KiB),"lineCount":n,
 *   "lineEnding":"lf"|"crlf","dirty":b,
 *   "language":"swift"|"kotlin"|"rust"|"typescript"|"tsx"|"javascript"|"python"|"json"|
 *   "yaml"|"toml"|"markdown"|"html"|"css"|"bash"|"c"|"objc"|"java"|"go"|"sql"|"plain"}.
 *   "language" follows SE_RENAME (a renamed buffer takes its new name's language).
 *   A save writes .<name>.senko-save-<pid>-<n> next to the file and renames it
 *   over; opening a file removes its own such files older than an hour.
 * SE_CLOSE_FILE {"buffer":n} -> nothing; unsaved changes are dropped.
 * SE_INFO {"buffer":n} -> Info.
 * SE_LINES {"buffer":n,"first":n,"count":n (0 to 2000; more: SE_LIMIT),
 *   "maxCols":n (optional),"budgetMs":n (optional, 0 to 2000, default 8)} ->
 *   {"lines":[{"text":s,"spans":[[start,end,scope],...],"length":n (cut lines
 *   only),"styled":false (only while spans are pending)}],"scopes":[name,...],
 *   "styled":b}. Lines have no ending;
 *   spans are UTF-16 columns; scope indexes "scopes", which every answer carries
 *   (names are append-only, never reordered). With maxCols, a line longer than
 *   that many UTF-16 columns comes back cut there (back to a character start,
 *   never inside a surrogate pair), its spans clipped to the cut, and "length"
 *   is its whole length in UTF-16 columns.
 *   Parsing never holds a call for long: one call does at most budgetMs of parse
 *   work (after a fixed minimum of well under a millisecond, so small files and
 *   most keystrokes are styled by the call that asks). While the parse of a large
 *   file, or of a large change, is still under way the answer has "styled": false
 *   and every line has "styled": false and no spans: the text is current, the
 *   spans are not there yet, and spans of an older revision are never sent. Ask
 *   again (the visible lines; "count": 0 also works) to run the next slice; edits,
 *   undo and redo made meanwhile are kept, and the parse is not started over.
 *   "styled": true means nothing more is coming: the spans are there, the
 *   language is plain, or the parse was given up. Until then keep what you drew
 *   for those lines, or draw them plain. SE_FOLDS answers [], SE_BRACKET scans the
 *   text, and SE_EXPAND_SELECTION and the expandSelection command return the
 *   selection unchanged while a parse is under way (each also runs a slice of 8 ms):
 *   ask for folds again when SE_LINES says "styled": true. A parse whose work adds
 *   up to 2 s is given up, and the buffer has no spans until it is closed and
 *   reopened.
 * SE_EDIT {"buffer":n,"edits":[{"start":Pos,"end":Pos,"text":s}],
 *   "origin":"user"|"senko" (default user)} -> {"revision":n,"selections":
 *   [Sel,...],"changed":{"first":n,"removed":n,"inserted":n}}, as SE_COMMAND
 *   answers: a caret after each edit's text (ordered by position), and the lines
 *   that changed, so only those need fetching again. One revision. Each call is
 *   one undo step, except user typing: a call whose every edit inserts one grapheme
 *   (no line break) at the carets the previous call left, or deletes one grapheme
 *   next to them (backspace or forward delete, the same direction as before), joins
 *   the previous call's step, until a word starts after whitespace. A longer insert
 *   (paste, completion), a ranged delete (cut), a moved caret, any SE_COMMAND that is
 *   not typing, a senko edit, or undo/redo starts a new step. An edit that would
 *   leave a line longer than 64 KiB is SE_LIMIT and changes nothing (larger lines
 *   only come from files, which open read-only). At most 8 MiB of text in all.
 * SE_UNDO, SE_REDO {"buffer":n} -> {"revision":n,"selections":[Sel],
 *   "changed":{"first":n,"removed":n,"inserted":n}}: one caret at the end of the
 *   text the step changed (put the caret there), and the lines from the step's
 *   first changed byte to its last (a step that changed two far-apart places
 *   reports the lines between them too). SE_INVALID ("nothingToUndo",
 *   "nothingToRedo") when there is nothing to do.
 * SE_SAVE {"buffer":n,"force":b (default false)} -> {"savedRevision":n,
 *   "revision":n,"dirty":b}; SE_DISK_CHANGED (nothing written) when the file
 *   changed on disk since it was read, unless force. The text of one revision is
 *   taken, then written without the project lock, so edits to the same buffer
 *   run during the write. "savedRevision" is the revision now on disk and
 *   "revision" (and result.revision) the buffer's current one. If they differ,
 *   an edit arrived during the write: it is kept, the newer revision is NOT
 *   marked saved, and "dirty" is true. From then on "dirty" (here and in Info)
 *   tells whether the text differs from what was written, so an undo back to the
 *   saved text is clean and an undo past it is not; the next save of the current
 *   revision settles it. The file on disk is the engine's own write either way,
 *   so that next save is not SE_DISK_CHANGED. Two saves of one buffer at once run
 *   one after the other. While a save is being written its file cannot be
 *   renamed or deleted ("busy"). A buffer closed during its save is written all
 *   the same.
 * SE_SAVE_COPY {"buffer":n,"path":abs} -> nothing: writes the buffer's current
 *   text to a file directly in the project's recovery folder (the "recovery" of
 *   SE_OPEN_PROJECT), for a copy of edits it cannot save yet (the file changed on
 *   disk). The copy is UTF-8 without a byte order mark whatever the file's
 *   encoding, with the buffer's line endings, written to a temporary file next
 *   to it and renamed over it (an existing file is replaced; a link there is
 *   replaced, not followed). The recovery folder must exist by now (SE_IO
 *   otherwise). Any other destination is SE_INVALID ("escapes"): another folder
 *   of the app, a folder below the recovery folder, the trash, a project. The
 *   folders are compared by resolved path and by folder identity, so links, ".."
 *   and letter case do not get around it, and a recovery folder that is inside
 *   any open project is refused too. A relative path, or a project opened
 *   without "recovery", is "badPath". The buffer is not changed: it stays
 *   unsaved, at its revision, on its own file. The text of one revision is taken
 *   and written without the project lock; result.revision is the revision that
 *   was written. Binary buffers have no text (SE_INVALID "binary"). Failure
 *   messages do not repeat the path.
 * SE_LIST_DIR {"path":rel ("" is the root)} -> [{"path":rel,"dir":b,"ignored":b}]
 *   one level, folders first. Like SE_SEARCH it takes no project lock: it
 *   answers while another call on the project runs. Read by folder handles: a
 *   folder reached through a link now is "linkInPath" (its names are never read),
 *   a path in .git "badPath"; a link inside the folder is listed by its name only
 *   ("dir": false), never followed.
 * SE_RESCAN {"dirs":[rel,...]} -> [{"kind":"created"|"modified"|"deleted","path":rel}];
 *   a folder's first rescan records it and reports nothing. A folder reached through
 *   a link now reads as gone (its old entries "deleted"; the link's names are never
 *   read). The folders are read by folder handles
 *   without the project lock; the engine's own writes (a save, a create) made
 *   during the read are never reported, a save that is still being written
 *   included (neither its file nor its temporary file).
 * SE_CREATE {"path":rel,"dir":b (default false)} -> nothing.
 * SE_RENAME {"from":rel,"to":rel} -> nothing; open buffers follow.
 * SE_DELETE {"path":rel} -> {"closed":[buffer,...]}; moves it to
 *   <trash>/<project folder name>/ (never over an earlier trash entry: the next free
 *   "name 2.ext") and closes buffers at or under it. A trash on another file system
 *   gets a copy made by folder handles (links as links, never followed), then the
 *   original is removed the same way; a tree holding a .git there is "badPath", one
 *   nested deeper than 128 folders "limit" (detail.paths; nothing moved).
 * SE_SEARCH {"query":Query,"maxMatches":n (1 to 10 000, default 10 000)} ->
 *   {"matches":[{"path":rel,"line":n,"start":n,"end":n,"preview":s}],
 *   "truncated":b,"skipped":n}; files on disk, at most maxMatches matches (truncated: true
 *   when more were left out, or on a cancel). Each file is opened by folder handles
 *   from the root: one reached through a link at that moment (a folder swapped for a
 *   link, or into .git) is not read and is counted in "skipped" (never an error). The call's revision argument is
 *   the host's token for this search (0: none), for SE_SEARCH_CANCEL.
 *   Query = {"pattern":s,"regex":b,"caseSensitive":b,"wholeWord":b,
 *   "include":[glob],"exclude":[glob]}, all but pattern optional (false/[]).
 *   Hidden files and folders are searched; only .git is skipped, and
 *   .gitignore rules apply. With "replacement":s in the request, each match also
 *   has "replacement": what SE_REPLACE_ALL by it would put there ($1 and ${name}
 *   expand in regex mode), or null for a match past its preview or once the
 *   answer holds 8 MiB of replacement text. A replacement over 64 KiB is
 *   SE_LIMIT (here, in SE_FIND and in SE_REPLACE_ALL).
 *   The search reads files on disk, not buffers, and holds no lock while it
 *   runs: every other action on the project keeps answering meanwhile, and
 *   searches of one project may overlap, each independent of the others.
 *   SE_SEARCH_START gives the same matches while the search runs.
 * SE_SEARCH_CANCEL -> nothing; revision = a token: stops the searches of the
 *   project started with that token that are running when it arrives (each
 *   returns truncated: true); revision 0 stops every running search of the
 *   project. A search started after the cancel is not affected, so cancel by
 *   token: a late cancel then cannot cut the next search.
 * SE_SEARCH_START {"query":Query,"replacement":s (optional),"maxMatches":n
 *   (1 to 10 000, default 10 000)} -> {"search":n}: the same search as SE_SEARCH
 *   (same files, order, previews, replacement text and cap), run on the engine's
 *   own thread and read with SE_SEARCH_POLL while it runs, so the first matches
 *   can be shown as soon as the first files are read. The request is checked
 *   before anything starts ("badPattern", "badGlob", "badRequest", a replacement
 *   over 64 KiB is SE_LIMIT). The call's revision argument is not used. A project
 *   keeps at most 4 searches; a fifth forgets the oldest one whose search has
 *   ended (its unread matches are dropped), and is SE_LIMIT if all 4 are still
 *   searching. At most 16 run at once in the process (SE_LIMIT). Matches not read
 *   yet are held in memory, at most maxMatches in all.
 * SE_SEARCH_POLL {"search":n,"max":n (1 to 2000, default 500)} ->
 *   {"matches":[Match as SE_SEARCH,...],"done":b,"truncated":b,"skipped":n}
 *   ("skipped" as SE_SEARCH, final with "done", 0 before): up to max of the
 *   matches found since the last poll, in order; it never waits, and an empty
 *   list just means nothing new yet. "done": true comes with the last matches,
 *   once the search has ended; "truncated" is final then (the cap was reached)
 *   and false before. That poll also forgets the search: a later poll of it is
 *   SE_HANDLE ("noSearch"). A poll that is SE_LIMIT (no room for its answer:
 *   release buffers) lost nothing; poll again for the same matches. All polls of one search share its 8 MiB of
 *   replacement text. Poll from any thread; a poll every 50 to 100 ms is plenty.
 * SE_SEARCH_STOP {"search":n} -> nothing: stops the search and forgets it and
 *   what it had not handed over. Stopping one that is already gone is SE_OK.
 *   SE_CLOSE_PROJECT stops every search of the project; SE_SEARCH_CANCEL does not
 *   touch these (it is for SE_SEARCH). A search's thread ends at the next file it
 *   would read after a stop or a close.
 * SE_REPLACE_ALL {"query":Query,"replacement":s,"files":[rel,...]} ->
 *   [{"path":rel,"revision":n,"buffer":n,"changed":{"first":n,"removed":n,
 *   "inserted":n}}]: open files change as one unsaved undo step (their buffer,
 *   new revision and changed lines, as SE_COMMAND's "changed"); closed files are
 *   rewritten on disk (revision 0, no buffer, no "changed"). Every match in the file now is replaced, not
 *   only the previewed ones. SE_LIMIT, with nothing changed in that file, when
 *   a closed file would be rewritten past 16 MiB or an open file's edits would
 *   pass 8 MiB (text plus about 40 bytes per match). Send one file per call: a
 *   failure partway (a limit, a full disk) leaves the files before it changed
 *   and returns no list of them.
 * SE_BRACKET {"buffer":n,"at":Pos} -> {"match":Pos|null}.
 * SE_FOLDS {"buffer":n} -> [[first,last],...] foldable line ranges.
 * SE_EXPAND_SELECTION {"buffer":n,"start":Pos,"end":Pos} -> {"start":Pos,"end":Pos}.
 * SE_COMMAND {"buffer":n,"revision":n,"selections":[Sel,...],"command":Command}
 *   -> {"revision":n,"selections":[Sel,...],"changed":null|{"first":n,"removed":n,
 *   "inserted":n}}. Sel = {"anchor":Pos,"head":Pos} (equal for a caret). The JSON
 *   revision must be current (SE_STALE otherwise; the call's revision argument is
 *   not used). 1 to 1000 selections (more: SE_LIMIT); they are sorted and merged
 *   where they overlap, and the first is the primary one. Command = {"insert":
 *   {"text":s}}, {"insertPair":{"open":s,"close":s}} (both around every
 *   selection, or at every caret with the caret between them, whatever follows;
 *   one undo step; pieces non-empty, one line each), or one of "insertTab" (the
 *   indent unit at every caret, or indent with any selection), "newLine", "deleteBackward", "deleteForward",
 *   "deleteWordBackward", "indent", "outdent", "toggleLineComment", "moveLineUp",
 *   "moveLineDown", "duplicateLine", "selectNextMatch", "expandSelection",
 *   "selectAll". A single typed character auto-closes ( [ { and quotes and steps
 *   over the closer already there; newLine indents from the line above. A command
 *   that changes text is one revision and one undo step, except that typing (an
 *   insert of one grapheme, or deleteBackward/deleteForward at carets) at the
 *   carets the last keystroke left joins one step, as for SE_EDIT. A command that changes nothing keeps the
 *   revision and returns changed: null. "changed": lines first..first+removed of
 *   the old text are now first..first+inserted; others kept their text. Read-only
 *   and binary buffers refuse every command (SE_INVALID); a stale, invalid or
 *   failing command changes nothing. As with SE_EDIT, a command that would leave a
 *   line longer than 64 KiB, or insert more than 8 MiB in all (text times
 *   selections, checked before anything is copied), is SE_LIMIT and changes nothing.
 * SE_FIND {"buffer":n,"query":Query} -> {"matches":[{"start":Pos,"end":Pos}],
 *   "truncated":b}: the buffer's text, saved or not, line by line like SE_SEARCH
 *   (include/exclude do not apply); at most 10 000 matches. With "replacement":s,
 *   each match also has "replacement" as for SE_SEARCH (the in-file Replace;
 *   null once the answer holds 8 MiB of replacement text). The text of one
 *   revision is searched without the project lock; result.revision is the
 *   revision the matches are for (drop them if the buffer has moved on).
 * SE_FIND_FILES {"query":s,"limit":n (1 to 200)} -> [{"path":rel,"score":n,
 *   "hits":[n,...]}], best first: files whose path holds the query's characters
 *   in order, case-insensitively (whitespace in the query is skipped; at most 256
 *   characters). Consecutive characters, word starts and the file name score higher.
 *   "hits" are the UTF-16 indexes in "path" of the matched characters. Ignore
 *   rules apply; hidden files are included, .git is skipped, links are not listed.
 *   An empty query lists files with score 0, shortest paths first, then by path.
 *   No revision. Like
 *   SE_SEARCH it walks the files on disk without blocking the project's other calls.
 *
 * Git. The project's own repository: .git directly in its root (a repository in
 * a folder above is never used). It is opened for each call after the checks of
 * "unsafeRepo"; everything in .git but config, hooks, info and objects/info can
 * be written by the agent's shell, so all of it is treated as untrusted. Only
 * the repository's own config is read (never a global, system or XDG file);
 * libgit2 runs no hooks, filters or other programs, never writes the working
 * folder and never reads a file's contents from it: the engine does, folder by
 * folder from the root without following a link (one on the way, even one made
 * while the call runs, is "unsafeRepo" with its path; a link as the last name is
 * staged or written as a link). Status and the local-change check of checkout
 * and stash still let libgit2 stat and hash files by path. SE_IO, with nothing done,
 * when the outside configuration could not be shut out. Submodules are not
 * worked on: a checkout carries their gitlinks in the index and never touches
 * their folders. Paths are project-relative files (anything in a .git is
 * "badPath"); ".." is "escapes". Every
 * git action needs a project (0 or an unknown one: SE_HANDLE) and ignores
 * revision. SE_GIT_BRANCH_CREATE, SE_GIT_CHECKOUT, SE_GIT_STASH, SE_GIT_RESOLVE
 * and SE_GIT_ABORT_MERGE hold the project lock for the call (they change files,
 * so nothing is edited or saved meanwhile); the others take no project lock. All of them may take a while on
 * a large repository: keep them off the main thread. Open buffers are never
 * reloaded by these calls: after a checkout, stash push, pop or apply, pull,
 * resolve or abort merge, rescan and reload the clean buffers whose files
 * changed.
 * GitStatus = {"branch":s|null (null: HEAD detached; set before the first
 *   commit too),"head":hex|null (null before the first commit),"upstream":s|null
 *   ("origin/main"),"ahead":n,"behind":n,"shallow":b,"merging":b,"mergeParents":
 *   [hex] (only while the engine's own merge is in progress),"outsideMerge":b,"files":
 *   [{"path":rel,"index":Change,"worktree":Change,"conflicted":b}],"truncated":b}.
 *   "mergeParents" is what SE_GIT_COMMIT will give the merge commit, in order: HEAD's
 *   commit (none before the first commit), then each merged commit, from the one source the
 *   commit uses: the engine's own pull record in SE_CONFIGURE's stateDir. .git/MERGE_HEAD is
 *   never read for parents (the agent's shell can write it). Absent when no recorded merge
 *   is in progress. Hosts show these and never read .git/MERGE_HEAD themselves.
 *   "outsideMerge": a .git/MERGE_HEAD (any file or link by that name) with no merge the
 *   engine recorded, i.e. a merge started outside Senko (without a stateDir every merge is
 *   one); "merging" is then false and "mergeParents" absent, SE_GIT_COMMIT (and its dryRun)
 *   refuses "outsideMerge", SE_GIT_PULL "merging", and SE_GIT_DISCARD_MERGE clears it.
 *   Change = "none"|"added"|"modified"|"deleted"|"renamed"|"typechange"|
 *   "untracked" ("index" from HEAD, "worktree" from the index). Files are sorted
 *   by path, ignored ones left out; at most 5000 (truncated: true past that).
 *   Every name said to be in the working folder (untracked, modified, typechange,
 *   renamed) is looked up again from the project root without following links
 *   before it is answered: a folder on the way that is a link fails the status
 *   ("unsafeRepo"), and a name not found is left out, so no name from outside the
 *   project is ever listed.
 * SE_GIT_STATUS {} -> GitStatus.
 * SE_GIT_DIFF {"path":rel,"staged":b} -> {"path":rel,"binary":b,"truncated":b,
 *   "hunks":[{"id":hex,"header":s,"oldStart":n,"oldLines":n,"newStart":n,
 *   "newLines":n,"lines":[{"kind":" "|"+"|"-","text":s,"old":n|null,
 *   "new":n|null}]}]}: the working folder against the index (untracked files
 *   in full), or with staged the index against HEAD. 3 lines of context; "text"
 *   has no line ending (bytes that are not UTF-8 shown replaced); "old"/"new"
 *   are 1-based line numbers. Binary files, and files over 16 MiB on either side
 *   (never loaded), have no hunks ("binary": true). Past 20 000 lines the
 *   rest is left out (truncated: true; the last hunk may be cut, and its id
 *   still stands for all of it). A hunk's "id" names it as it is now.
 * SE_GIT_STAGE {"path":rel,"hunks":[id] (optional)} -> GitStatus: the file as
 *   it is (a deleted file's deletion too), or only those hunks of its unstaged
 *   diff. An id not in the file's diff now is "staleHunk" and stages nothing;
 *   binary files stage whole only; a conflicted file stages whole only
 *   ("conflict"). [] stages nothing. The file itself is never changed.
 * SE_GIT_UNSTAGE {"path":rel,"hunks":[id] (optional)} -> GitStatus: the file's
 *   index entry back to HEAD's (a file HEAD lacks leaves the index, staying in
 *   the folder), or only those hunks of its staged diff out of the index;
 *   "staleHunk" as for SE_GIT_STAGE.
 *   Both also take {"paths":[rel]} instead of "path" (Stage all, Unstage all): each
 *   file whole, as with "path" and no "hunks", in one index write, and one GitStatus
 *   back. 1 to 5000 paths; every path is checked first, and one refused ("badPath",
 *   "escapes") refuses the call with nothing staged. "path" with "paths", "paths" with
 *   "hunks", or neither is "badRequest".
 * SE_GIT_COMMIT {"message":s,"author":{"name":s,"email":s},"expectTree":hex
 *   (optional),"expectParents":[hex] (optional),"expectBranch":s (optional),"dryRun":b
 *   (default false)} -> {"oid":hex}: commits the index on HEAD, author and committer as
 *   given (no configured identity is read). The tree is built from the index's entries
 *   (never from the index's cached-tree extension, which the agent's shell can write), for
 *   the dry run and the commit alike. During a merge the merged commits are its other parents
 *   and the merge ends. "badRequest" for an empty message (or over 64 KiB, or
 *   with a NUL) and an author name or email that is empty, over 256 bytes, or
 *   holds < > or control characters; "conflict" with conflicts in the index;
 *   "nothingToCommit". With "expectTree" (the tree the person was shown) the
 *   commit is made only if the index's tree is exactly that one, and with
 *   "expectParents" only if the parents are exactly those, in order, and with
 *   "expectBranch" only while that branch is checked out (not detached, not another
 *   branch at the same commit); otherwise SE_INVALID "stale" and nothing is written
 *   (show the commit again). A malformed id (not 40 or 64 hex digits) or branch name is
 *   "badRequest". With "dryRun": true nothing is committed and the answer is
 *   {"branch":s|null (the checked-out branch, null when HEAD is detached; pass it as
 *   "expectBranch"),"tree":hex,"parents":[hex],"files":[{"path":rel,
 *   "change":Change}],"truncated":b}: the tree the index would commit, the parents
 *   it would get (HEAD's commit, none before the first, then each merged commit:
 *   "mergeParents"' source), the files that differ from the first parent (at most
 *   5000, truncated: true past that), after the same checks and refusals; dryRun
 *   takes no expectation ("badRequest"). The index's tree objects are written to
 *   the object store, as git write-tree does.
 * SE_GIT_BRANCHES {} -> [{"name":s,"current":b,"upstream":s|null,"ahead":n,
 *   "behind":n,"remote":b}]: local branches by name, then remote-tracking ones
 *   ("origin/main"; "origin/HEAD" left out); at most 2000.
 * SE_GIT_BRANCH_CREATE {"name":s,"from":s (optional: a branch, tag or commit;
 *   default HEAD),"checkout":b (default false)} -> GitStatus. "badRequest" for a
 *   name git refuses (or "HEAD", or one starting with "-"), "exists", "invalid"
 *   before the first commit or for an unknown "from". With checkout it switches
 *   as SE_GIT_CHECKOUT does and refuses as it does; a refused checkout leaves no
 *   branch behind.
 * SE_GIT_CHECKOUT {"ref":s} -> GitStatus: a local branch, or any other branch,
 *   tag or commit (HEAD detached). Safe: local changes are never overwritten;
 *   changes to files the target does not touch stay. The whole change is planned
 *   before the first write. Refused, with nothing written: "dirty" (unsaved
 *   buffers), "busy" (a save being written), "conflict" (the changed files in the
 *   way, and untracked or ignored files where a folder must become a file or a
 *   file a folder), "unsafeRepo" (a link to a folder on the way, a path git never
 *   writes), "badPath" (a name over 255 bytes),
 *   "invalid" (no such branch or commit), "badRequest" (empty, over 1 KiB,
 *   starting with "-", control characters), "merging" (a merge is in progress: the
 *   engine's own, or one started outside Senko; commit, abort or discard it first).
 *   A write that still fails partway is
 *   undone (the error is returned, nothing changed); if the undo fails too,
 *   "checkoutIncomplete".
 * SE_GIT_STASH {"op":"push"|"pop"|"apply"|"drop"|"list","index":n (default 0),
 *   "message":s (push, optional),"includeUntracked":b (push, default false)} ->
 *   GitStatus, or for list [{"index":n,"message":s,"oid":hex}] newest first.
 *   push sets the working folder back to HEAD ("nothingToCommit" when there is
 *   nothing to stash); pop applies entry index and drops it, apply keeps it;
 *   drop removes it. push, pop and apply refuse as SE_GIT_CHECKOUT does ("merging"
 *   included); an unknown index is "invalid". A message is cut at 4 KiB on a
 *   character boundary, with "…" after the cut. push builds its index commit from the
 *   index's entries, as SE_GIT_COMMIT does.
 * SE_GIT_LOG {"ref":s (optional, default HEAD),"skip":n (default 0),"limit":n
 *   (1 to 200)} -> [{"oid":hex,"summary":s,"author":"Name <email>","time":n
 *   (author time, seconds since 1970 UTC),"parents":[hex]}], newest first;
 *   [] before the first commit. The summary, the author's name and the email are each
 *   cut at 4 KiB on a character boundary, with "…" after the cut.
 * SE_GIT_REMOTES {} -> [{"name":s,"url":s,"host":s,"kind":"https"|"ssh"|"file"|
 *   "other","source":"repoConfig"}] by name: the remotes in the repository's
 *   config, which Senko does not use until the app stores them. "url" never has
 *   a password (nor, for https, a user name), a query or a fragment; "host" is
 *   lowercase without the port ("" for none); pushurl is never read. An address that
 *   doesn't parse cleanly (a port that isn't digits, an "@" left in an scp-like path, where
 *   a password could hide) is shown as "" with kind "other".
 *
 * Network git. SE_GIT_FETCH, SE_GIT_PULL and SE_GIT_PUSH run as jobs (see Jobs below) and
 * answer {"job":n}; the request is checked first, and a bad one is the call's
 * SE_INVALID with nothing started ("badRequest"; "badRemote" for the URL; the
 * text never repeats the URL). Branch and remote names are checked in the job
 * ("badRequest" in its result). The URL is the one the app stores for the
 * project, never one from the repository's config: for these jobs the
 * repository is opened with an empty configuration, so its url.*.insteadOf,
 * pushInsteadOf, remote.*.pushurl, http.proxy, remote.*.proxy,
 * http.followRedirects and credential helpers are never used; no proxy is
 * used, and no redirect to another host is followed. Accepted URLs:
 * https://host[:port]/path with no user name or password, query, fragment,
 * backslash, space or control character, at most 2048 bytes; SSH (below);
 * file:///path only to an existing folder inside SE_CONFIGURE's
 * testRemoteRoot (none: no file:// remote); anything else (http, git://,
 * ssh+git://) is "badRemote". The
 * GitHub token is asked of the credential provider only for https on
 * github.com (port 443 or none), at most once per job and only when the server
 * asks for credentials; it is sent as user x-access-token and never appears in
 * a reply, the job's output, progress or an error (failures carry a fixed
 * message per code; the server's own text is never passed on). Fetch and push
 * never write the working folder, the index or local branches, and take no
 * project lock (a pull's local part does, see SE_GIT_PULL).
 * SSH remotes: ssh://user@host[:port]/path (port 22 by default; a path
 * starting /~ is home-relative, as git reads it) or git's scp-like
 * user@host:path (user@[v6]:path). The user name is required (1 to 64 of
 * A-Z a-z 0-9 . _ -, not starting with -; no password), the host is a DNS name
 * or an IP address as for build machines, and the path (at most 1024 bytes)
 * has no ', !, %, backslash, space or control character and does not start
 * with - or ~- ("badRemote" otherwise, at the call). The engine's own SSH
 * client connects: the host key is checked against <stateDir>/known_hosts.json
 * inside the key exchange ("hostKeyUnknown"/"hostKeyChanged" with their
 * details end it there: nothing is sent and the seed is not asked for; pin it
 * with SE_SSH_TRUST only on the person's word), then the credential provider
 * is asked for the device seed (SE_CRED_SSH_SEED, the job's project) and the
 * device key authenticates ("auth" when there is none or it is refused). No
 * ssh program, ssh config, agent, core.sshCommand or other key is ever used.
 * The machine runs git-upload-pack '<path>' (fetch, pull) or
 * git-receive-pack '<path>' (push); its own messages are never passed on, and
 * a command that ends without a word is "notFound". Each read and write waits
 * at most 30 s ("network"); a cancel stops it within 50 ms.
 * Progress phases: "receiving", "resolving" (fetch), "counting",
 * "sending" (push). A cancel stops a fetch at its next progress report, and a
 * push before it sends its pack (once sending, it runs to its end or the
 * 30 s stall timeout).
 * SE_GIT_FETCH {"url":s,"remoteName":s,"unshallow":b (default false)} ->
 *   {"job":n}; result {"updated":n,"shallow":b}: every branch of the remote
 *   into refs/remotes/<remoteName>/<branch> (forced, as for any remote-tracking ref),
 *   no tags, no FETCH_HEAD, nothing pruned; "updated" counts the refs made or
 *   moved; unshallow fetches the whole history of a shallow repository.
 *   remoteName: 1 to 64 of A-Z a-z 0-9 . _ -, not starting with . or -.
 * SE_GIT_PUSH {"url":s,"remoteName":s,"branch":s,"expect":hex,"setUpstream":b
 *   (default false),"outgoing":{"remoteOid":hex|null,"count":n,"digest":hex}
 *   (optional)} -> {"job":n}; result {"branch":s,"oid":hex,"tracking":s
 *   ("origin/feature"),"upstream":s|null}: commit "expect" (required: the full
 *   id of the branch's commit the person was shown) to refs/heads/<branch> at
 *   url, never forced. The object itself is pushed by id, so a branch moved
 *   after the job's check changes nothing about what goes; "oid" is always
 *   "expect". "stale" (nothing sent) when the local branch no longer points at
 *   "expect" when the job starts: show the branch again. A malformed "expect"
 *   (not 40 or 64 hex digits, or not a commit) is "badRequest". Only after the
 *   server accepted it does
 *   refs/remotes/<remoteName>/<branch> move to "expect" and, with
 *   setUpstream, the branch's upstream become <remoteName>/<branch> (the
 *   repository's config also gets remote.<remoteName>.url = url and the usual
 *   fetch refspec when it names no such remote yet). A failed push of any kind
 *   leaves every local ref as it was. A branch that does not exist, "HEAD", or
 *   a name git refuses is "badRequest".
 *   "outgoing" binds the push to what the person was shown: SE_GIT_OUTGOING's
 *   "remoteOid", "count" and "digest" for the same "branch" and "expect", copied as
 *   answered. The job works the list out again before it connects and once more on
 *   its own connection just before the pack is made (from the remote's branch as the
 *   remote advertises it then), and refuses "stale" with nothing sent when the
 *   remote's branch, the count, any listed or counted commit, or .git/shallow
 *   differs ("unsafeRepo" when the history is cut, as for SE_GIT_OUTGOING). A
 *   malformed "outgoing" (an id not 40 or 64 hex digits, a digest not 64) is the
 *   call's "badRequest". Without it the push is bound to "expect" alone.
 * SE_GIT_PULL {"url":s,"remoteName":s,"mode":"ff"|"merge","branch":s (optional,
 *   default the checked-out branch's name),"author":{"name":s,"email":s}
 *   (required with "merge")} -> {"job":n}; result {"outcome":"upToDate"|
 *   "fastForward"|"merged"|"conflicts","head":hex|null,"conflicts":[rel]}. A
 *   fetch exactly as SE_GIT_FETCH (same URL rules, token, failures), then
 *   <remoteName>/<branch> into HEAD: nothing to do; a fast-forward (any mode),
 *   written as SE_GIT_CHECKOUT writes; with "merge" a merge, else "rejected".
 *   The merge is worked out in memory with libgit2's defaults: the repository's
 *   config is not read for it (merge.default, rename limits), and no merge
 *   driver, filter or hook runs. A clean merge is committed at once ("Merge
 *   remote-tracking branch '<remoteName>/<branch>'", parents HEAD and the remote
 *   branch, author and committer "author"). With conflicts HEAD stays and git's
 *   own merging state is left, which survives a restart and real git reads:
 *   the files with <<<<<<< HEAD / ======= / >>>>>>> markers (our version, with no
 *   markers, for binary files, text over 16 MiB on any side, links, submodules and a
 *   file one side deleted: theirs then),
 *   the clean part of the merge staged, the three versions as conflict stages in
 *   the index, and .git/MERGE_HEAD, MERGE_MSG, MERGE_MODE, ORIG_HEAD; status
 *   shows "merging": true. HEAD moves only while the branch still points where
 *   the pull found it ("conflict" otherwise). Refused in the call (SE_INVALID,
 *   no job): "badRequest" (fields, names, a merge without an author),
 *   "badRemote". Refused in the job's result, with nothing written: "dirty",
 *   "busy", "merging", "conflict" (local changes in the way, or any staged
 *   change before a merge), "unsafeRepo" (a link on the way, or a path git never
 *   writes in either tree or the merge), "notFound" (no such remote branch),
 *   "rejected", "invalid" (no shared history, e.g. cut off by a shallow clone:
 *   fetch the full history first; HEAD detached with no "branch" is
 *   "badRequest"). Before its first write the pull checks that git's state files
 *   are files or absent ("unsafeRepo") and that the index and branch are not
 *   locked ("busy"), then records in SE_CONFIGURE's stateDir (app data, never
 *   the project) HEAD, the branch and every path with both versions; it then
 *   writes ORIG_HEAD, MERGE_*, the branch, the folder and the index, in that
 *   order. Any later failure puts all of it back from that record and is the
 *   job's failure ("io", "busy", "conflict" for a branch moved meanwhile, ...;
 *   with detail "kept":[rel] naming files edited meanwhile, which are left as they
 *   are). Putting back never overwrites a file that no longer holds what the
 *   pull wrote, and moves the branch back only from exactly the commit the pull
 *   set it to (a commit made meanwhile is never dropped);
 *   if that can't finish, or the app dies, the record stays and the next call is
 *   "checkoutIncomplete" (detail "pull": true) until SE_GIT_ABORT_MERGE. A merge
 *   left with conflicts stays recorded until it is committed or aborted: status
 *   "merging", the merge commit's second parent and abort go by the record, not
 *   by .git/MERGE_HEAD. Without stateDir the same undo runs, nothing is kept.
 * SE_GIT_CONFLICTS {"path":rel (optional)} -> [{"path":rel,"binary":b,
 *   "truncated":b,"present":{"base":b,"ours":b,"theirs":b},"base":s|null,
 *   "ours":s|null,"theirs":s|null}] sorted by path: every conflict in the index
 *   (or the one at path), with the three versions' texts. "present" says which
 *   versions exist (a side that deleted the file has none). No texts when
 *   "binary" (a version is binary, not UTF-8, or a submodule) or "truncated" (a
 *   version over 16 MiB, or the answer's texts would pass 16 MiB in all: ask for
 *   that path alone). [] when there are none. Takes no project lock.
 * SE_GIT_RESOLVE {"path":rel,"take":"ours"|"theirs"|"working"} -> GitStatus:
 *   settles one conflicted file and stages it: our (HEAD's) or their version
 *   written to the folder (a side that deleted it deletes it), or the folder's
 *   copy as the person edited it ("markersRemain" while a line starts with
 *   <<<<<<< or >>>>>>>; binary files and links are taken as they are). The merge
 *   goes on until SE_GIT_COMMIT (which makes the merge commit and ends it).
 *   "notMerging", "invalid" (that file has no conflict), "dirty", "busy",
 *   "unsafeRepo" (a link on the way), "conflict" (a folder with files where the
 *   file goes).
 * SE_GIT_ABORT_MERGE {} -> GitStatus and "kept":[rel]: ends the merge in
 *   progress, or puts back a pull that stopped partway. With a stateDir record it
 *   goes by that alone and always finishes (record cleared): every recorded file
 *   that still holds what the pull wrote gets its old version back; one edited
 *   since (conflicted or not) is left as it is and listed in "kept"; the index
 *   entries go back, MERGE_* are removed, and the branch goes back only if it is
 *   still at the commit the pull set. Without one ("kept" is []): every file the
 *   merge changed gets HEAD's version back (conflicted files whatever they hold
 *   now; others only while they still match the index, else "conflict" with
 *   them), the conflict stages and MERGE_* go, HEAD stays. "notMerging",
 *   "dirty", "busy", "unsafeRepo"; a failed write is undone, or
 *   "checkoutIncomplete" as for SE_GIT_CHECKOUT.
 * SE_GIT_DISCARD_MERGE {} -> GitStatus: the state of a merge started outside Senko
 *   ("outsideMerge") goes: .git/MERGE_HEAD, MERGE_MSG and MERGE_MODE are each unlinked by
 *   name (a link is removed as a link, never followed; .git itself was checked as for every
 *   git call). The working files and the index are not touched; the next commit has one
 *   parent. "merging" while the engine's own merge is in progress (commit or abort that),
 *   "notMerging" with no such state; a folder by one of those names is "io". Hosts call it
 *   only from the person's tap; no agent tool reaches it.
 * SE_GIT_INIT {} -> GitStatus: the project folder becomes a repository. An empty .git on
 *   branch "main" with a clone's settings (core.symlinks false, core.autocrlf false), no
 *   commit, nothing staged: every file reads "untracked". "badRequest" when the folder has a
 *   .git of any kind (file, folder or link), which is left as it is; a .git that could not be
 *   finished is removed ("io"). Hosts call it only from the person's tap; no agent tool
 *   reaches it.
 * SE_GIT_OUTGOING {"url":s,"branch":s,"expect":hex} -> {"job":n}; result
 *   {"remoteOid":hex|null,"state":"new"|"ahead"|"upToDate"|"diverged","commits":
 *   [{"oid":hex,"summary":s}],"count":n,"countExact":b}: what SE_GIT_PUSH of commit "expect"
 *   (a full id, a commit) as "branch" would send. The remote's branch comes from the remote
 *   itself: its commit is fetched (with its objects) under a temporary ref of the job's own,
 *   read from libgit2's update callback in memory, and the temporary ref deleted; no
 *   refs/remotes ref is read or moved. "new": the remote has no such branch, every commit
 *   reachable from "expect" goes; "ahead": the remote's commit is an ancestor, the commits
 *   between go; "upToDate": nothing goes; "diverged": the remote has commits "expect"
 *   doesn't (pull first; no list). "commits" newest first, at most 50, each "summary" cut
 *   at 4 KiB ("…" after the cut); "count" all of them, exact unless over 10000 or cut by a
 *   real shallow boundary ("countExact": false). Each counted commit's parents are read from
 *   its own bytes: a commit whose parents .git/shallow replaced while those parents are in
 *   the object store (a push would send what the list leaves out) is "unsafeRepo" ("the
 *   history is cut inside what would be sent": fetch the full history); a cut whose
 *   parents are absent (a real shallow clone) only makes the count inexact. "digest" (64
 *   hex) names this answer: the state, "remoteOid", every counted commit in order and
 *   .git/shallow as it was; pass it with "remoteOid" and "count" as SE_GIT_PUSH's
 *   "outgoing". Same URL, credential, redirect, host-key rules and failures as
 *   SE_GIT_FETCH; no progress phases are promised.
 *
 * Language servers (SE_LSP_*). Phase 5 runs every server on one of the person's build
 * machines (Settings > Build machines), never on the device: the engine connects over SSH
 * (as SE_SYNC does: host key against the pins first, then the device seed through the
 * credential provider for this project; nothing key-related ever crosses se_call), runs
 * the server's fixed command in the project's mirror, and carries its bytes on a thread of
 * its own. Every action takes the project (0 or an unknown one: SE_HANDLE). Client ids and
 * tickets are per project (project A's client 1 is not project B's): key them by
 * (project, id), and send STOP, LOG, PEEK and CANCEL to the project that gave them.
 * Who may call what:
 *   - SE_LSP_PLAN connects to the machine with the device key and runs the person's login
 *     shell there: call it only when the person opens the start card or the server sheet,
 *     once per card, never from a tool call, an event or a timer.
 *   - SE_LSP_START and SE_LSP_SYNC_RESTART only from the person's tap on that card (Start,
 *     "Sync and restart"); SE_LSP_PEEK only from the person's tap on a definition or
 *     reference result outside the project. Never from Senko's tools, the model, an event or
 *     a timer.
 *   - The queries (SE_LSP_REQUEST, CANCEL, DIAGNOSTICS, LOG, SERVERS, WAIT) start nothing:
 *     they answer "noServer" when no server runs.
 * A start runs a plan the host built from SE_LSP_PLAN and handed back unchanged; it runs only
 * while that plan still matches (else "stale", nothing runs). The one tap also covers the
 * engine's relaunch of the identical line after a crash, with backoff (1, 4, 16 s), up to
 * "restartLimit" (3) exits within 180 s; past that the client stops ("restartLimit", or
 * "machineUnreachable" "network" when the machine stayed away through the backoff) and the
 * next start needs a new tap. Closing the project stops its servers (the remote process gets
 * EOF, then is sent TERM, then KILL, within about 4 s, then its channel closes; an old SSH
 * server may ignore the signals, and the server's own child processes are not signalled) and
 * stops a plan, start or peek under way.
 * Everything a server sends is untrusted. Answers reach the host only as the allowlisted
 * fields below, re-encoded by the engine; even so, a Result object is never forwarded as it
 * is to Senko, logs or the model: hosts read the named fields they need. Server text (labels,
 * titles, hover text, messages, log) is plain text with invisible characters shown.
 * SE_LSP_PLAN, SE_LSP_START, SE_LSP_SYNC_RESTART and SE_LSP_PEEK are slow (they connect;
 * start and sync-and-restart also sync the whole project first, waiting up to 60 s for
 * another sync of it): call them off the main thread. They hold no lock while they run.
 *   Target = {"server":s (a catalogue row's id, SE_LSP_SERVERS),"machine":{...as
 *   SE_SSH_TEST...},"mirror":{...as SE_SYNC...}}.
 *   Plan = {"server":s,"displayName":s,"machineId":s,"machineName":s,"destination":
 *   "user@host:port" ([v6] in brackets),"mirror":abs (the mirror on the machine, ~/
 *   resolved),"program":abs (the server program the machine's login shell found, outside
 *   the work folder and mirror by path and real path),"argv":[program,word,...],
 *   "searchPath":s (the login shell's PATH as the server will see it: the person's full
 *   machine PATH),"command":s (the exact line the machine's login shell is given; it holds
 *   the full PATH too)}: hand it back unchanged. Show machineName, destination, mirror,
 *   program and command (invisible characters visible: shown = run); searchPath only on
 *   the person's request. A Plan, above all its mirror, program, destination, command and
 *   searchPath, is for the person's start card and server sheet ONLY: keep it host-side;
 *   never give any of it to Senko or the model (no tool result, card text or context the
 *   model reads), never log it, never put it in crash reports.
 * SE_LSP_SERVERS {} -> [{"server":s,"displayName":s,"languages":[language as Info],
 *   "host":"machine","rootMarkers":[name],"found":[name] (root markers present at the
 *   project's top, links not counted),"clients":[{"client":n,"state":State}]}]: every
 *   catalogue row, in catalogue order, with the clients the project has had for it
 *   (running ones and the last stopped ones, for their logs). Languages with no row use the
 *   fallback. Fast; no network.
 * SE_LSP_PLAN Target -> {"plan":Plan,"facts":[code],"restartLimit":3}: the start card. Slow:
 *   connects (host key, seed), resolves the mirror, reads the login shell's PATH and looks
 *   the program up with its `command -v`, and reads real paths over SFTP (read-only); syncs
 *   nothing, runs nothing else, writes nothing. "facts" are stable codes the card states in
 *   the person's words (unknown ones: ignore): "syncsProject" (the project folder is copied
 *   to the mirror first), "runsWithYourAccount" (it runs as the machine's user),
 *   "mayRunProjectCode" (it may run the project's build files and the tools they name on
 *   that machine), "projectFilesChooseWhatRuns" (the command is fixed, but the project's
 *   toolchain files, plugins, wrappers and build definitions, and the machine's shell
 *   startup files, decide what it then runs), "restartsAfterCrash" (relaunched with the same
 *   line up to restartLimit times without a new tap), and per server: "rustToolchainFile",
 *   "cargoConfig", "buildScriptsOff" (rust-analyzer: build scripts, proc macros and check on
 *   save are off), "projectTypescript", "tsconfigPlugins", "projectInterpreter",
 *   "xcodeSelection", "packageManifest", "buildServer", "gradleOrMaven", "goToolchain",
 *   "compileCommands". Failures: "badRequest", "notConfigured", "noServer" (no usable
 *   program on the machine), "badPath" (a mirror path a server cannot name, or a PATH entry
 *   with detail "pathEntry" as above), "hostKeyUnknown"/"hostKeyChanged" (with their
 *   details), "auth", "network", "cancelled" (the project closed).
 * SE_LSP_START {"server","machine","mirror" as Target,"plan":Plan} -> {"client":n}. Slow;
 *   the person's tap only. "stale" (nothing synced or run) when the plan's server, machine
 *   or destination differ from the target, or, after connecting, its mirror, PATH, program
 *   or any other field differs from what would run now ("badPath" with "pathEntry" for a
 *   PATH turned bad); then syncs the project to its mirror (SE_SYNC's rules and failures),
 *   runs exactly plan.command and starts the client. "limit" past 8 running servers in the
 *   project. Follow the client with SE_LSP_WAIT's "state" events. A start that finishes
 *   after its project closed is SE_HANDLE (its server is ended). One start (or
 *   sync-and-restart) of a project runs at a time: a second one while it runs answers
 *   "starting" at once and runs nothing (a double tap never runs the build code twice).
 * SE_LSP_SYNC_RESTART {"client":n, then as SE_LSP_START} -> {"client":n (a new one)}: the
 *   person's "Sync and restart". Slow; the person's tap only. "starting" first (another start
 *   of the project under way), then "notConfigured";
 *   "noServer" for a client the project does not know; "badRequest" for a client of another
 *   server row or another machine (it is left running); then the old one stops (as
 *   SE_LSP_STOP) and the plan starts as SE_LSP_START (a stale plan, or a failed connection,
 *   then starts nothing; the old one stays stopped).
 * SE_LSP_STOP {"client":n,"waitMs":n (optional, 0 to 5000, default 0)} -> nothing when
 *   waitMs is 0, else {"closed":b}: the person's stop (shutdown, exit; 2 s later, if it
 *   lingers, the process is sent TERM, then KILL, then its channel closes: an old SSH server
 *   may ignore the signals, and the server's own child processes are not signalled). The client is "stopped" at once either way. With waitMs above
 *   0 the call then waits (holding no lock) until the server's connection has closed on its
 *   machine (shutdown/exit written or attempted, the channel closed, its thread done:
 *   "closed": true) or waitMs passes ("closed": false; it goes on closing). Slow then: call
 *   it off the main thread (keep the app awake in the background until "closed" is true,
 *   or call again). A client with no connection answers "closed": true at once.
 *   "noServer" for an unknown client; "badRequest" for waitMs out of range.
 * SE_LSP_WAIT {"timeoutMs":0 to 1000} -> {"events":[Event],"more":b}: the project's events
 *   since the last wait, at once if there are any, else when one comes or timeoutMs passes.
 *   Holds no lock while it waits: poll from a thread of its own (one loop per project,
 *   timeoutMs 500 is plenty), never the main thread. An answer holds at most 4 MiB of events;
 *   "more": true means more are queued (wait again at once). A wait whose project closes
 *   meanwhile is SE_HANDLE. Event (by "type"):
 *     {"type":"state","client":n,"server":s,"host":{"machine":{"id":s}},"state":State};
 *     {"type":"diagnostics","path":rel,"errors":n,"warnings":n,"source":"publish"|"edit"|
 *     "cleared","version":n|null} (that file's counts now; read them with SE_LSP_DIAGNOSTICS).
 *     One per path per wait. "source": "publish" when a server published for the path since
 *     the last wait (it wins over the others), "cleared" when a client stopped or restarted
 *     and its list went, "edit" when only the engine moved, marked stale or clamped the
 *     stored ones for an edit or an open (no server said anything). "version" (publish
 *     only, else null): the buffer revision the latest publish was for: the server's own
 *     "version" when it sent one, else the last revision this client actually sent that
 *     server for the file (a revision the engine holds but hasn't sent yet never counts;
 *     still only as good as the server's ordering); a "version" the server sends is never taken
 *     above the last revision sent to it: a higher one is clamped to that revision; null when
 *     the file isn't open on that server (whatever the server sent). Bounds: at most 4,096
 *     diagnostics events per wait; a path past that gets no event in that wait (counted as
 *     dropped; any diagnostics event means "read SE_LSP_DIAGNOSTICS", which holds them all);
 *     a server that publishes for more than 4,096 new paths between two waits is stopped
 *     ("flood"); a publish of an empty list for a path with no stored diagnostics is reported
 *     only for a file open on that server (never for any path a server names). Cost: a path
 *     whose event was dropped is not reported in that wait, so a host waiting for it to
 *     settle times out;
 *     {"type":"result","client":n,"ticket":n,"revision":n,"stale":b,"result":Result};
 *     {"type":"failed","ticket":n,"reason":s (English; after "error <code>:" it is the
 *     server's own text: untrusted, never logged at info level, never given to Senko)}.
 *   State = {"state":"starting"|"ready"} | {"state":"restarting","attempt":n} |
 *   {"state":"indexing","title":s,"percent":n|null} | {"state":"stopped","reason":{"kind":
 *   "user"|"restartLimit"|"flood"|"crashed"|"notInstalled"|"protocol"|"initializeFailed"|
 *   "machineUnreachable","detail":... (protocol, initializeFailed: English text;
 *   machineUnreachable: a code: "network" (only once the backoff is used up),
 *   "hostKeyChanged", "hostKeyUnknown", "auth", "badPath", "noServer", "stale", or
 *   "limit: ..."; crashed: {"code":n|null})}}. Server text in titles and reasons is
 *   untrusted plain text.
 * SE_LSP_REQUEST {"buffer":n,"revision":n,"pos":Pos,"kind":Kind} -> {"ticket":n}; the answer
 *   comes later as a "result" or "failed" event with that ticket. Kind = "completion",
 *   {"completionResolve":{"handle":s}} (an item's "resolve"), "hover", "signatureHelp",
 *   "definition", {"references":{"includeDeclaration":b}}, "prepareRename",
 *   {"rename":{"newName":s}}, {"codeActions":{"end":Pos,"only":[s]}},
 *   {"codeActionResolve":{"handle":s}} (an action's "action"), {"format":{"tabSize":n,
 *   "insertSpaces":b}}, {"formatRange":{"end":Pos,"tabSize":n,"insertSpaces":b}} (the
 *   editor's settings for that file; tabSize 1 to 16, else "badRequest"), "organizeImports"
 *   (a code-action request for "source.organizeImports" over the whole file; "noServer"
 *   when the server lists its code-action kinds without it or "source"),
 *   "documentSymbols". A handle is accepted
 *   only from an answer of the client that serves the buffer, while it runs ("badRequest"
 *   otherwise, or over 64 bytes). SE_STALE (result.revision: the buffer's revision now) when
 *   revision is not the buffer's current one; "outOfRange" for a position outside the text,
 *   "badEdit" for a range ending before it starts; SE_HANDLE "noBuffer"; "noServer" as above
 *   (the message says which case); SE_LIMIT past 1024 requests in flight. Completion waits
 *   5 s, other kinds 15 s ("failed", reason "timeout"). A result for a revision the buffer
 *   has moved past is "stale": true; never apply it at its old place. An answer for a file
 *   closed meanwhile is "failed" (reason "stale: the file closed").
 *   Result: only these fields, re-encoded by the engine from the server's answer (every
 *   other key is dropped; no URI, machine path or opaque server value is in any structured
 *   field). Text fields are the server's text and may hold anything, paths included: show
 *   them as plain text where no link acts, never log them, and fence them as data before
 *   any reaches Senko. An entry missing its label, title, name or range is dropped (a
 *   position that is not one still fails the whole answer):
 *     R = {"start":P,"end":P}, P = {"line":n,"character":n} (UTF-16, u32; a position that is
 *     not one fails the answer as malformed); one in the request's own file is clamped into
 *     its text (past the end: the end; past a line: the line's end), and every range is
 *     ordered (a reversed one collapses at its start). Edit = {"range":R,"newText":s}.
 *     definition, references: {"locations":[{"path":rel,"range":R,"preview"?:s} |
 *       {"external":token,"name":s,"range":R}],"truncated":b,"dropped":n}: at most 2000
 *       ("truncated": the server sent more); "dropped" counts the locations Senko does not
 *       follow (another scheme or host, an escaped slash, "..", control characters, no
 *       range). A file outside the project is an opaque token for SE_LSP_PEEK and its file
 *       name only, never previewed; a link gives its target's selection range; a range in an
 *       open file is clamped into its text. "preview" is the line the range starts on, without
 *       leading blanks, at most 200 characters, plain untrusted text: from the open buffer
 *       (unsaved text included), else read from the project file (at most 1 MiB of it, 256
 *       files per answer, never through a link out of the project or in .git, never a binary
 *       file); absent when it could not be read.
 *     hover: null | {"parts":[Part],"range"?:R}, Part = {"text":s} | {"code":s,
 *       "language"?:s}. Never Markdown to trust: a server's code block is a code part, the
 *       rest text parts as the server wrote them; show every part as plain text (code parts
 *       monospaced) where nothing acts: no link, URI or HTML from a server is a link, and
 *       fence characters in a part are its text. "language" only when it is 1 to 32 of
 *       [A-Za-z0-9_+#.-] (else dropped). At most 64 parts and 64 KiB of text in all.
 *     completion: {"incomplete":b,"items":[Item]}; completionResolve: Item. Item =
 *       {"label":s,"kind"?:n (1-25, LSP CompletionItemKind),"detail"?:s,"documentation"?:s
 *       (plain text),"sortText"?:s,"filterText"?:s,"insert":s,"snippet":b,"select"?:[n,n],
 *       "range"?:R,"additional"?:[Edit],"resolve"?:handle}. "insert" is the plain text to
 *       insert (the item's edit text, else its insertText, else its label); for a snippet
 *       ("snippet": true) the engine has already made it plain (tab stops and placeholders
 *       are their text, a choice its first option, a variable its default or nothing, \$
 *       \} \\ their characters) and "select" is the UTF-16 range in "insert" to select
 *       after inserting (the first placeholder, else $0, else the end), counted from where
 *       "insert" lands after the "additional" edits apply. "range" (the request's own file,
 *       clamped) is what "insert" replaces, present only when it is on the request's line
 *       and holds the request's position; absent: the word at the caret. "additional" are
 *       the item's auto-import edits in the same file, clamped, on any line (any naming
 *       another file is dropped); they never cross "range" (or the caret) or each other, and
 *       an item with more than 32 of them, or over 16 KiB of their text, is dropped: apply
 *       them with the insert in one SE_EDIT. Snippet work is bounded per answer: past it the
 *       rest of the list is cut ("incomplete": true).
 *       Display text (label, detail, documentation, sortText, filterText) is cut at 1 KiB;
 *       an item whose text to insert, or an additional edit's, is over 16 KiB is dropped
 *       (never inserted cut), as is one with no label. The item's command and data stay in
 *       the engine behind "resolve": no item command is ever run or reaches the host.
 *     signatureHelp: null | {"signatures":[{"label":s,"documentation"?:s,"parameters":
 *       [{"label":s,"start"?:n,"end"?:n}],"activeParameter"?:n}],"activeSignature"?:n,
 *       "activeParameter"?:n}: plain text, label and documentation cut at 1 KiB; at most 16
 *       signatures and 64 parameters each; a parameter's "start"/"end" are UTF-16 offsets in
 *       its signature's label (in order, clamped into it; absent when the server's text is
 *       not in the label): bold that range. An active index is mapped onto the entries kept;
 *       one outside its list, or naming an entry that was dropped or cut, is absent (use 0).
 *     prepareRename: null | {"range":R,"placeholder"?:s} | {"defaultBehavior":b}.
 *     rename: null | Held. Held = {"edit":handle} (the server's workspace edit, decoded,
 *       checked and kept in the engine: show it with SE_LSP_PREVIEW_EDIT) |
 *       {"unavailable":code} (not offered, nothing kept): "outsideProject" (a file outside
 *       the project or a URI Senko does not follow), "protectedPath" (a path in .git or a
 *       protected git name), "deletesFiles" (Senko never deletes on a server's word),
 *       "badEdit" (a reversed range, a position that is not one, two edit lists for one
 *       file, a path in two creates or renames, an edit to a file before it exists),
 *       "tooLarge" (over 500 files, 50,000 edits or 8 MiB of new text). Nothing of the edit
 *       itself crosses.
 *     codeActions, organizeImports: [Action]; codeActionResolve: Action. Action =
 *       {"title":s,"kind"?:s,"isPreferred"?:b,"disabled"?:s (the reason: nothing else),
 *       "edit"?:handle,"unavailable"?:code,"commandSkipped"?:true,"action"?:handle}. An
 *       action with an edit has "edit" (as Held) or "unavailable" (as Held's codes); if it
 *       also carries a server command, "commandSkipped": true (the command is never run:
 *       say so). An action with no edit has "action" (resolve it with codeActionResolve,
 *       then use the resolved Action) when its server resolves actions; otherwise, and in
 *       a resolved one, "unavailable": "runsCommand" (it only runs a server command: Senko
 *       never runs one; offer it disabled with that reason) or "noEdit". A bare Command is
 *       "unavailable": "runsCommand". organizeImports keeps only actions of kind
 *       source.organizeImports (or a sub-kind); codeActions with "only" those kinds. No
 *       command, argument, "data" or diagnostic crosses; workspace/executeCommand is never
 *       sent and a server's workspace/applyEdit is always answered applied: false.
 *     format, formatRange: null (nothing to change) | Held (the request's own file only).
 *     documentSymbols: [Symbol], Symbol = {"name":s,"kind"?:n,"detail"?:s,"range":R,
 *       "selectionRange":R,"containerName"?:s,"children":[Symbol]} (16 levels at most; flat
 *       answers keep the request's own file only).
 *   Lists are cut at 2000 (a completion list then "incomplete": true, also when its items
 *   would pass the 2 MiB answer cap), strings at 64 KiB; any other answer over 2 MiB as
 *   JSON is "failed" ("too large"). Handles and tokens live with the
 *   client that answered (at most 4096 of each per project, the oldest forgotten first; a
 *   handle's value at most 64 KiB, else the item has none) and die when it stops or the
 *   project closes. Later phases narrow each kind further.
 * SE_LSP_PREVIEW_EDIT {"edit":handle} -> {"preview":handle,"files":[File],"fileCount":n,
 *   "editCount":n,"truncated":b,"unlisted":n}: the person's preview of a held edit (a rename, a code
 *   action's edit, a format). The person's path only: never Senko's tools or the model (an
 *   edit Senko proposes is a pending suggestion, never this). The edit handle is used up.
 *   File = {"path":rel (as before the edit),"op":"edit"|"create"|"rename","newPath"?:rel
 *   (a rename's),"open":b (applied to the open buffer, unsaved, one undo step; else written
 *   to the file),"edits":n,"more":b (more edits than listed),"changes":[{"start":Pos,
 *   "end":Pos,"old":s,"new":s}]} (Pos as everywhere in the bridge, the old and new text
 *   whole, untrusted plain text; at most 2000 changes and 4 MiB of their text listed in all:
 *   later ones are not listed, never cut ("more", "truncated", "unlisted": how many), and
 *   such a preview is never applied (SE_LSP_APPLY "previewTruncated"); an edit with a change
 *   whose old or new text is over 1 MiB is "tooLarge" with detail.paths, as no preview can
 *   show it whole). Every
 *   target is resolved in the project by its own name (out of the project: "escapes"; into
 *   .git or a folder that is not there: "badPath"; through a link or by another spelling of
 *   its name: "linkInPath"); an open file must be at the
 *   revision its server had when asked, a closed one unchanged since the server's copy of
 *   the project was made (its sync), else "stale" with detail {"paths":[rel]} (ask again;
 *   a closed file Senko saved since the server started stays stale until "Sync and
 *   restart"); ranges are clamped into each file's text (past a line: its end) and
 *   overlapping ones are "badEdit"; a create or rename onto an existing file is "exists";
 *   a rename of anything but a file (or by a name not its own) "notFile"; a binary or too
 *   large file "binary" / "readOnly"; a file the edit would make over 16 MiB "limit" with
 *   detail.paths; a closed file the server had open when asked is "stale" too.
 *   "badRequest" for a handle that was never given, is used, or whose server stopped. Nothing changes. Slow (reads files): off the main thread.
 * SE_LSP_APPLY {"preview":handle} -> {"files":[{"path":rel (after a rename),"revision":n (an
 *   open buffer's new revision, 0 for a file written on disk),"buffer"?:n (the host's
 *   buffer id)}]}: applies exactly what that preview showed, as the person's own change (one
 *   undo step per buffer; name it in the host: "Rename", "Format", the action's title).
 *   The person's tap only. The preview handle is used up; there is no apply without one.
 *   A preview that did not list every change is never applied: "previewTruncated" with
 *   detail {"unlisted":n}, nothing changed (tell the person the edit is too large to show).
 *   All or nothing: every check runs again before the first change ("stale" with
 *   detail.paths when an open buffer moved, a closed file changed, or a closed file was
 *   opened meanwhile; "busy" when a file to rename is being saved; "exists" when something
 *   is at a rename's or create's target; "linkInPath" when a folder on the way became a
 *   link); a failure after the first change ("exists", "io", "linkInPath", a buffer edit
 *   refused) puts everything back (buffers undone, renames reversed, files restored) and
 *   answers that failure: nothing changed (a panic is put back the same way and answers
 *   "internal"). Only if putting back fails too (or a written file cannot be read back to
 *   check it) is the answer
 *   "applyIncomplete" with detail {"paths":[rel]}: those paths are left changed (show them;
 *   never say "applied" or "nothing changed"). "busy" also while another apply of the
 *   project runs. "badRequest" as SE_LSP_PREVIEW_EDIT. Closed files are written atomically
 *   in their own encoding and line endings, by folder handles. Slow (writes files): off the main thread.
 * SE_LSP_CANCEL {"ticket":n} -> nothing: no event follows for it ($/cancelRequest goes to
 *   its server); an answered or unknown ticket is fine. "noServer" when none runs.
 * SE_LSP_DIAGNOSTICS {"path":rel (optional),"minSeverity":"error"|"warning"|"info"|"hint"
 *   (optional, default hint)} -> {"diagnostics":[{"path":rel,"start":Pos,"end":Pos,
 *   "severity":"error"|"warning"|"info"|"hint","message":s (at most 4 KiB),"source":s|null,
 *   "code":s|null (each at most 256 bytes),"stale":b (an edit touched it since)}],
 *   "truncated":b}: worst first, at most 2000 (1000 per file); positions clamped into open
 *   files' text and moved with edits. Never waits for a server. "noServer" when none runs.
 * SE_LSP_LOG {"client":n} -> {"text":s}: the server's stderr and log messages, the newest
 *   64 KiB, lossy UTF-8, untrusted: for the server sheet's log view on the person's request
 *   only, never Senko. "noServer" for an unknown client.
 * SE_LSP_PEEK {"client":n,"token":s} -> {"name":s,"untrustedText":s}: the person's tap on a
 *   definition or reference result outside the project ONLY; never Senko's tools or the
 *   model. "token" is an "external" token from that client's own "definition" or
 *   "references" result (at most 64 bytes); the file is read on that client's machine, at
 *   most 1 MiB, regular files only, read-only. Slow (its own connection). "noServer" when
 *   that client id is not running in this project (stopped: its tokens died with it; or
 *   another project's id); "badRequest" for any token that client did not get (made up,
 *   another client's); then "limit" (over 1 MiB), "notFile", "binary", "notConfigured" and
 *   the connection's failures. The text is the machine's file as it is: untrusted, show it
 *   as plain text with invisible characters visible, read-only, never saved or given to
 *   Senko.
 *
 * No language server (SE_WORD_COMPLETE, SE_OUTLINE). What every project has on the device
 * (servers run only on a build machine): the engine's own word completion and outline,
 * from open buffers and its built-in grammars only; no file is read from disk. Both start
 * nothing and do bounded work without the project lock (see Threads), but that work is not
 * small (an outline may parse for up to 750 ms): call them off the main thread, and call
 * SE_OUTLINE on demand or debounced, never per keystroke. One SE_OUTLINE of a project runs
 * at a time: a second one while it runs answers "busy" at once.
 * SE_WORD_COMPLETE {"buffer":n,"revision":n,"pos":Pos} -> {"prefix":s,"range":{"start":Pos,
 *   "end":Pos},"items":[{"label":s}],"incomplete":b}: the identifier before the caret
 *   ("prefix", letters, digits and '_', not starting with a digit; "range" is where it
 *   starts to the caret, the range an accepted word replaces with SE_EDIT) completed from
 *   the words (at least 3 characters, at most 128 bytes) of this buffer, nearest the caret
 *   first, then of the other open buffers, the most recently opened or changed first.
 *   Matching ignores case; words in the typed case come first; each word once; never the
 *   word being typed or one equal to the prefix. At most 50 items; "incomplete" when more
 *   matched or it ran out of its 50 ms. An empty prefix answers no items. Read: 1 MiB of
 *   this buffer around the caret and 16 other buffers of at most 1 MiB each; read-only
 *   buffers (over 16 MiB, or a line over 64 KiB) and binary ones give no words (a read-only
 *   current buffer answers no items). SE_STALE (result.revision: the buffer's revision now),
 *   "outOfRange" (pos outside the text), "binary", SE_HANDLE "noBuffer", "badRequest".
 * SE_OUTLINE {"buffer":n,"revision":n} -> {"available":b,"symbols":[Symbol],"truncated":b}:
 *   the buffer's definitions from its grammar's tags query, Symbol exactly as the
 *   documentSymbols Result (with P = {"line","character"}, UTF-16; "kind" an LSP
 *   SymbolKind: 2 module, 5 class/type, 6 method, 7 property, 11 interface, 12 function or
 *   macro, 14 constant, 13 anything else; other SymbolKinds may appear later: show them as
 *   13), nested by where each sits (at most 16 levels),
 *   a function's own constants and properties left out. "available": false (no symbols)
 *   for a language with no outline: JSON, YAML, TOML, Markdown, HTML, CSS, Bash, SQL and
 *   plain text; swift, kotlin, rust, typescript, tsx, javascript, python, c, objc, java and
 *   go have one. "truncated": more than 2000 symbols, a text over 4 MiB (no symbols), or a
 *   parse over 500 ms (none) or query over 250 ms (some). Names are the file's text (at
 *   most 128 bytes, first line): plain text. Same failures as SE_WORD_COMPLETE but
 *   "outOfRange", and "busy" (another outline of the project is being made).
 *
 * SE_TEXT_DIFF {"old":s,"new":s,"context":n (0 to 10, default 3)} -> {"hunks":
 *   [{"oldStart":n,"newStart":n,"old":[s],"new":[s],"before":[s],"after":[s]}],
 *   "added":n,"removed":n,"truncated":b}. `project` may be 0 (and is not used).
 *   A line diff (Myers); "\r\n" counts as "\n" and lines carry no ending. Each
 *   hunk is one change: "old" (from 0-based line oldStart of old) became "new"
 *   (from line newStart of new), with up to `context` unchanged lines of old
 *   "before" and "after" it. Changes closer than twice the context share a hunk,
 *   so old/new can hold unchanged lines between them; no two hunks share a line.
 *   "added"/"removed" count the inserted and deleted lines of the whole diff. Over
 *   200 hunks: the first 200 and "truncated": true. Either text over 2 MiB: no
 *   hunks, counts 0, "truncated": true. A diff that takes over 500 ms stops with
 *   a coarser answer (larger hunks, counts too high) and "truncated": true.
 * SE_CLASSIFY_COMMAND {"command":s} -> {"risks":[...]}: what the shell command
 *   would do that the user must approve, sorted, each once, from "commit", "push",
 *   "openPr", "deleteFiles", "rewriteHistory", "installPackages", "unparsed"
 *   (that order). [] runs without asking; "unparsed" means the classifier could
 *   not tell what runs (treat any failure of this call the same way). Default
 *   deny: a command is [] only when its name is on the engine's allowlist and every
 *   option is one its rule understands; unknown commands, wrappers, options and
 *   control bytes (other than tab, LF, CR) are "unparsed". So are environment
 *   variables off a short allowlist (LANG, LC_*, TZ, CI, NODE_ENV, RUST_LOG, ...;
 *   GIT_PAGER/PAGER=cat, GIT_TERMINAL_PROMPT=0; any name before a project runner
 *   such as cargo, npm or make), whether set before a command, by export,
 *   declare -x or env, and writes to files outside the project (other than
 *   /tmp/<name> and /dev/null). Command names match exactly (`Ls` is not `ls`).
 *   Commands in
 *   lists, pipelines, substitutions, groups, functions and heredocs count, through
 *   wrappers (sudo, env, xargs, timeout, ...) and strings run by a shell (sh -c,
 *   eval, trap, heredocs fed to a shell), 4 levels deep. With `project`, script
 *   files the command runs, or sources by a path with a slash (`. ./x`; a bare
 *   name is looked up in PATH, so it is "unparsed"), relative to the project root (the
 *   shell's folder) are read and classified by their contents (64 KiB each at
 *   most, read by folder handles; a link out of the project, a folder on the way
 *   that is a link when read, a file in .git, a missing file, a non-shell #! line or a
 *   file the same command may change or `cd` away from first is "unparsed");
 *   with `project` 0 every script file is "unparsed". A command over 64 KiB is
 *   "unparsed". Never takes the project lock.
 *
 * SE_CONFIGURE {"stateDir":abs,"testRemoteRoot":abs (optional)} -> nothing.
 *   Host-only, `project` 0 (another is "badRequest"); call it once at launch,
 *   before any network action (again is fine: the last call wins). "stateDir" is
 *   an existing folder in app data, outside every project, where the engine
 *   keeps what it must remember (known SSH hosts, an incomplete checkout). "testRemoteRoot" is for tests
 *   only (DEBUG builds, -codeTestRemotes): file:// remotes are accepted only
 *   inside it. A path that is not an existing absolute folder is "badPath".
 *   Also sets git's process-wide options (SE_IO if git's configuration outside
 *   the repository could not be shut out).
 *
 * Jobs. Long network operations (fetch, push, credentialed clone, sync, runs)
 * start with their own action, which answers {"job":n}, and run on a thread of
 * their own. Job ids are unique in the process; `project` and `revision` are
 * ignored by SE_JOB_WAIT and SE_JOB_CANCEL. A job is forgotten once an update
 * with its end ("done") has been returned: after that its id is SE_HANDLE
 * "noJob", as an unknown one is. At most 16 jobs are kept; a start past that
 * forgets the oldest ended job nobody read, and is SE_LIMIT only when all 16 are
 * running (nothing starts). Closing a project cancels its jobs and forgets them
 * (the running ones when they end). A job's failure is never the status of a
 * call: it is in its last update.
 * SE_JOB_WAIT {"job":n,"afterSeq":n (default 0),"timeoutMs":n (0 to 1000, default
 *   0)} -> JobUpdate: at once when there is output past afterSeq, a progress
 *   report not seen yet, or the end; otherwise when one comes or timeoutMs
 *   passes (then "running" with no output). Never holds a lock while it waits;
 *   poll from a thread or task of the job's own, never the main thread.
 *   JobUpdate = {"state":"running"|"done","seq":n,"out":base64,"dropped":n,
 *   "progress":null|{"phase":"counting"|"receiving"|"resolving"|"sending"|
 *   "syncing"|"running","done":n,"total":n (0: unknown)},"status":null|n,
 *   "result":null|value}. "seq" counts output bytes: pass it back as afterSeq.
 *   "out" is the output from afterSeq on, at most 1 MiB per update; a job keeps
 *   its newest 4 MiB, and "dropped" counts the bytes after afterSeq that were
 *   dropped before this wait. "status" and "result" are set only in the last
 *   update ("done"), which comes with the last of the output: "status" is 0 and
 *   "result" the action's answer, or "status" is the status the failure would
 *   have as a call and "result" is {"failure":code,"message":s,"detail":v
 *   (optional)} with a code of the list above, or "cancelled" (the job was
 *   cancelled). "afterSeq" past the output is "badRequest"; an unknown or
 *   forgotten job is SE_HANDLE "noJob".
 * SE_JOB_CANCEL {"job":n} -> nothing: asks the job to stop; it ends soon after,
 *   usually as "cancelled" (wait for its end). Idempotent while the job is
 *   kept (also once ended, until its end is read); SE_HANDLE "noJob" for an
 *   unknown or forgotten job.
 * SE_JOB_INPUT {"job":n,"data":base64 (at most 64 KiB decoded)} -> nothing:
 *   typed bytes for a run (SE_RUN_REMOTE), passed to its terminal as they are.
 *   Never waits on the machine: queued, and SE_LIMIT "limit" while the command
 *   is not taking what was typed (try again). Bytes sent before the command
 *   started (while connecting or syncing) are dropped; after it ended they go
 *   nowhere (no error). "badRequest" for a job that is not a run, data that is
 *   not base64 or too much of it; SE_HANDLE "noJob" as SE_JOB_CANCEL.
 * SE_JOB_RESIZE {"job":n,"cols":1 to 500,"rows":1 to 300} -> nothing: a run's
 *   terminal size (window-change); sent before the command started, the newest
 *   one is the terminal's first size. Otherwise as SE_JOB_INPUT.
 *
 * Credentials reach the engine only through the host's provider, at the moment
 * of use, never through se_call: no reply, job output or error text ever holds
 * one. se_set_credential_provider(fn) registers it (NULL removes it; without
 * one every credential is "none"). The engine calls it on a job's thread, never
 * the caller's of se_call (except SE_SSH_PUBLIC_KEY, which asks for the seed on
 * the calling thread: call it off the main thread), with no lock of its own held; it may block briefly
 * (a Keychain read) and must not call se_set_credential_provider. `kind` is
 * SE_CRED_GITHUB_TOKEN or SE_CRED_SSH_SEED; `request` is UTF-8 JSON:
 *   {"kind":"githubToken","url":s,"host":s,"purpose":"clone"|"fetch"|"pull"|
 *   "push","project":n} -- "url" is the remote URL about to be used, https://
 *   (http:// only to a loopback test server), never with a user name, password,
 *   query or fragment; "host" is its host, lowercase, without the port; give a
 *   token only for https and host github.com, else answer "none";
 *   {"kind":"sshSeed","purpose":"ssh","project":n} -- the device's 32-byte
 *   Ed25519 seed.
 * "project" is the project id (0 for none). Write at most out_cap (4096) bytes to
 * out, set *out_len and return 0; return 1 for "none" (any other value counts as
 * "none", as does *out_len over out_cap, a token that is empty or not printable
 * ASCII, or a seed that is not exactly 32 bytes). The engine copies the answer
 * into memory it wipes after the one use and zeroes out at once, on every path;
 * wipe your own copies too.
 *
 * SSH to build machines. All four take `project` 0 (another is "badRequest")
 * and no project lock; the host calls them from Settings > Build machines, never
 * for the agent. Only the device's Ed25519 key authenticates: no password or
 * other method is ever tried. Host keys are pinned in <stateDir>/known_hosts.json
 * ({"host:port":"SHA256:..."}, the host in lowercase, IPv6 as [addr]); a
 * connection never pins anything. Fingerprints are "SHA256:" and 43 characters of
 * base64 without padding, as ssh-keygen prints them. Hosts are DNS names (labels
 * of A-Z a-z 0-9 -, not starting or ending with -) or IP addresses; port 1 to
 * 65535; a bad one is "badRequest".
 * SE_SSH_PUBLIC_KEY {"comment":s (optional, 1 to 64 of A-Z a-z 0-9 . _ @ -,
 *   default "senko")} -> {"openssh":"ssh-ed25519 AAAA... <comment>",
 *   "fingerprint":"SHA256:..."}: the device key's public half, for the
 *   person to add to the machine's authorized_keys. The seed is asked of the
 *   credential provider (SE_CRED_SSH_SEED, project 0) on this call's thread;
 *   none (or not 32 bytes) is "auth". Nothing else is in the answer.
 * SE_SSH_TRUST {"host":s,"port":n,"fingerprint":s} -> nothing: pins the
 *   fingerprint the person was shown (from "hostKeyUnknown"). The same pin again
 *   is fine; a different one already pinned is "hostKeyChanged" (forget it
 *   first). "badRequest" for a malformed fingerprint, "limit" past 4096 hosts,
 *   SE_IO when the file cannot be written; the file is replaced atomically.
 * SE_SSH_FORGET {"host":s,"port":n} -> nothing: removes the pin (fine when
 *   there is none).
 * SE_SSH_TEST {"machine":{"id":s,"name":s,"host":s,"port":n,"user":s,
 *   "workFolder":s}} -> {"job":n}; result {"uname":s,"workFolder":abs}. The
 *   machine is checked first ("badRequest", no job): id 1 to 64 of A-Z a-z 0-9 -,
 *   name 1 to 128 bytes without control characters, user 1 to 64 of A-Z a-z
 *   0-9 . _ - not starting with -, workFolder absolute or ~/..., not /, ~, ~/ or
 *   $HOME themselves, no .. part. The job connects (TCP, version and key
 *   exchange within 15 s, at most 256 KiB read before authentication), checks
 *   the host key against the pin inside the key exchange ("hostKeyUnknown" or
 *   "hostKeyChanged" end it there: no authentication request is sent and the
 *   seed is not asked for), then asks the provider for the seed and
 *   authenticates with it ("auth" when there is none or the key is refused),
 *   runs `uname -a` and, for a ~/ work folder, prints $HOME, each with 30 s of
 *   silence at most and 4 KiB of output kept. "uname" is its first line
 *   (control characters dropped, at most 512 bytes); "workFolder" the work
 *   folder as an absolute path on the machine. Failures in the result:
 *   "hostKeyUnknown", "hostKeyChanged", "auth", "network" (unreachable, timed
 *   out, dropped, or not speaking SSH), "invalid" (uname failed, no usable
 *   $HOME), "cancelled", "io" (the pins could not be read: a damaged file
 *   connects nowhere). Keepalives every 15 s. Nothing the machine sends appears
 *   in an error message, and no output reaches the job's "out".
 * SE_SYNC {"machine":{...as SE_SSH_TEST...},"mirror":{"projectId":s,
 *   "deviceId":s,"name":s,"remote":{"name":s,"url":s} (optional)}} ->
 *   {"job":n}; result {"sent":n,"deleted":n,"bytes":n,"skipped":n,
 *   "mirror":abs}. Takes the project (SE_HANDLE for 0 or an unknown one) and no
 *   project lock: it sends the folder as it is on disk, so save first. Checked
 *   at the call (SE_INVALID, no job): the machine as SE_SSH_TEST; projectId and
 *   deviceId 1 to 64 of A-Z a-z 0-9 -; name 1 to 1024 bytes ("badRequest");
 *   remote name 1 to 64 of A-Z a-z 0-9 . _ - not starting with - or .
 *   ("badRequest") and its URL as SE_GIT_FETCH's, never file:// ("badRemote");
 *   "notConfigured" before SE_CONFIGURE's stateDir. The mirror is
 *   <workFolder>/<name>, the name with every character outside A-Z a-z 0-9 . _ -
 *   made -, leading . and - dropped, at most 64 bytes, "project" when nothing
 *   is left. The job reads the manifest <stateDir>/sync/<machine id>/<projectId>.json
 *   (a damaged, cut-short or unreadable one is lost state: everything is sent
 *   again and nothing removed on its word), connects as SE_SSH_TEST
 *   does (host key first, then the seed: SE_CRED_SSH_SEED for this project),
 *   and over the "sftp" subsystem only (no command, no shell): makes the work
 *   folder where missing; refuses with "notMirror" a folder at the mirror's
 *   place with files and no .senko-mirror marker, another project's or
 *   device's marker, a damaged marker, a link or a file there; writes the
 *   marker {"project":id,"device":id} first in a new mirror; removes what the
 *   manifest has and the device no longer sends (never through a link: the
 *   parent's realpath must be inside the mirror, and an emptied folder's own
 *   realpath exactly its mirror path; folders only once empty); then sends each new or changed file (size, time and
 *   executable bit; a time-only change compares BLAKE3 hashes) as
 *   <path>.senko-tmp, mode 0755 or 0644, renamed into place, recording it in the
 *   manifest once the rename is confirmed, so after a drop the next sync sends
 *   only the rest. Sent: the working folder by the project's .gitignore and
 *   .ignore files, hidden files included; from .git only HEAD, index,
 *   packed-refs, shallow, description, the *_HEAD, MERGE_* and COMMIT_EDITMSG
 *   files, refs/, logs/, objects/ (no alternates) and info/exclude, never a
 *   *.lock, and a .git/config of the engine's own (format 0, symlinks false, the
 *   given remote) instead of the device's. A relative link whose target stays
 *   inside the project (not the project itself, not into .git) is made with
 *   both SFTP SYMLINK paths absolute inside the mirror (so it points at the
 *   target's absolute mirror path), read back, and the other argument order
 *   tried once when the server reads them the other way. Never sent, counted
 *   in "skipped": other links (and one neither order made), pipes and devices, files over 2 GiB, names that are not UTF-8 or end
 *   in .senko-tmp, a top-level .senko-mirror, and names a machine could open as
 *   .git. Progress {"phase":"syncing","done":bytes,"total":bytes}. Failures in
 *   the result: "hostKeyUnknown", "hostKeyChanged", "auth", "network",
 *   "cancelled", "notMirror", "invalid" (no SFTP on the machine), "conflict" (a file of the person's where a folder is to go, or
 *   a folder where a file is to go; detail {"paths":[rel]}), "escapes" (a folder
 *   on the machine leads out of the mirror; detail {"paths":[rel]}), "busy"
 *   (this project is already syncing to that machine), "limit" (over 200000
 *   files; SE_LIMIT), "io" (SE_IO: the device folder, the manifest, or a file
 *   operation the machine refused). No output reaches the job's "out".
 * SE_RUN_REMOTE {"machine":{...as SE_SSH_TEST...},"mirror":{...as SE_SYNC...},
 *   "command":s,"cols":1 to 500,"rows":1 to 300} -> {"job":n}; result
 *   {"exit":n|null,"signal":s (only when the machine said a signal ended it:
 *   "INT", "KILL", "TERM", ..., "OTHER" for a name that is not plain)}. Takes
 *   the project (SE_HANDLE for 0 or an unknown one) and no project lock; save
 *   first. "command" is exactly the text the person was shown and approved
 *   (the host decides that a tap happened; the engine runs nothing else): 1 to
 *   32 KiB, not blank, no NUL ("badRequest"); it may hold line breaks and any
 *   other character. Checked at the call (SE_INVALID, no job): the machine and
 *   mirror as SE_SYNC, the command, the size, unknown fields (there is no
 *   environment field: nothing from the device's environment is sent),
 *   "notConfigured". The job connects as SE_SYNC (host key first, then the
 *   seed for this project), syncs the project as SE_SYNC does (progress
 *   "syncing"; a failed sync runs nothing), then on the same connection opens
 *   one session channel, asks for a terminal (pty-req "xterm-256color",
 *   cols x rows, no modes) and runs exactly
 *     exec "$SHELL" -lc 'cd <mirror> && <command>'
 *   where <mirror> is the mirror's real path from the sync, single-quoted, and
 *   the whole script single-quoted, every ' written '\'' and every backslash
 *   written '\\' so no single-quoted run holds either (a mirror path that is not
 *   absolute or holds a control character is refused, "badRequest"). sh, bash,
 *   zsh, dash, fish (by its quoting rules; not run in tests) and csh read it as
 *   the same bytes; csh refuses a command with a line break. Progress "running" once it
 *   started. No env, agent, X11 or port forwarding request is ever made. The
 *   job's "out" is what the terminal printed, byte for byte (escape sequences,
 *   bytes that are not UTF-8: terminal data from the machine, for a terminal
 *   view only; never parse it for links or markers), at most the newest 4 MiB
 *   kept as for every job. There is no silence limit while it runs (keepalives
 *   every 15 s find a machine that went away). SE_JOB_CANCEL stops it: ^C on the
 *   terminal and an INT signal request, up to 3 s for it to end, then a KILL
 *   signal request, at most 0.5 s more, and the channel is closed; the result
 *   is then what the machine said ({"exit":130}, {"exit":null,"signal":"INT"},
 *   {"exit":null,"signal":"KILL"}), or {"exit":null} if it said nothing.
 *   Failures in the result: SE_SYNC's, "cancelled" (stopped before the command was
 *   sent: nothing ran; only then may a host say so), "invalid" (the machine refused to
 *   run it), "network" (a stop while the command was being started, or the
 *   connection dropping before the command ended; the output so far stays in "out";
 *   the command may have started and may still be running there).
 * SE_RUN_SUGGEST {} -> [{"title":s,"command":s,"target":"device"|"machine",
 *   "needsEdit":bool,"kind":"xcodeTest"|"gradleTest"|"cargoTest"|"npmScript"|
 *   "makeTarget","name":s}], at most 16; [] when there is nothing. Takes the
 *   project (SE_HANDLE for 0 or an unknown one) and no project lock. Plain data
 *   read from the project's files; nothing is executed, sourced or evaluated,
 *   and no script body appears. Read without following any link (a link, pipe
 *   or device is skipped), each file at most 1 MiB, folders at most 3 deep (512
 *   in all; hidden, node_modules, build, target, Pods, DerivedData, vendor,
 *   dist and out skipped). From: <dir>/<P>.xcodeproj/xcshareddata/xcschemes/
 *   <S>.xcscheme -> "xcodebuild test -project <dir/P.xcodeproj> -scheme <S>
 *   -destination 'platform=iOS Simulator,name=<simulator>'" (machine,
 *   needsEdit: the person names the simulator; at most 4 schemes a project);
 *   <dir>/gradlew -> "./gradlew test" at the root, else "./<dir>/gradlew -p
 *   <dir> test" (machine); a root Cargo.toml -> "cargo test"; the root
 *   package.json's scripts -> "npm run <script>"; the root Makefile's test,
 *   check, lint and build targets -> "make <target>" (all device). Names
 *   that go into a command are plain ASCII words (A-Z a-z 0-9 . _ + -, npm
 *   scripts also :, not starting with - or .; Xcode project and scheme names
 *   may have single spaces and are then quoted); others are skipped. "title"
 *   and "name" are words of the command, not prose: build the shown label from
 *   "kind" and "name". The text still comes from the project: show it before
 *   any tap, and run it only through the person's own Run.
 *
 * Clones belong to no project: `project` and `revision` are ignored. At most 2
 * run at once (SE_LIMIT); 16 are kept for polling, and a new one forgets the
 * oldest finished one.
 * SE_CLONE_START {"url":s,"parent":abs,"name":s,"depth":n (1 to 1000, default 50),
 *   "auth":"github"|"ssh" (optional)} -> {"clone":n}. With "auth":"ssh" the
 *   URL is an SSH remote (the rules of Network git above; SE_INVALID
 *   "badUrl" otherwise, and "notConfigured" before SE_CONFIGURE gave a
 *   stateDir) and the clone connects as fetch does: host key against the pin
 *   first (failure hostKeyUnknown/hostKeyChanged with "detail" as there),
 *   then the device seed (provider, project 0); no seed or a refused key fails
 *   as authRequired. One connection serves the default-branch probe and the
 *   fetch. Without it, SSH URLs are refused. SE_IO, with nothing started, if
 *   git's configuration outside the repository could not be shut out (see below).
 *   Anonymous unless "auth" is "github": then the GitHub token is asked of the
 *   credential provider (project 0, purpose "clone") as for SE_GIT_FETCH (only
 *   for github.com, once, only when the server wants credentials; the URL must
 *   also have no query or fragment), redirects to another host are never
 *   followed on any of its connections (a rule the engine sets, never read
 *   from a config), the token is never offered to another scheme or host, and a clone that needs credentials it did not get or that were
 *   refused fails as authRequired. Without "auth":"ssh": https:// URLs with no user name or password only,
 *   default branch only, no tags, no submodules; `parent` is a host-only folder,
 *   `name` follows SE_CREATE's rules for a new top-level folder (not hidden, no
 *   slashes, at most 128 bytes) and must not exist. SE_INVALID before anything
 *   starts otherwise; error text never repeats the input. The clone runs in
 *   <parent>/.senko-clone-<id>/ and becomes <parent>/<name> only when done;
 *   failing or cancelled clones leave nothing behind. The first start under a
 *   parent removes .senko-clone-* folders there older than an hour. Symlinks in
 *   the repository are checked out as plain files.
 * SE_CLONE_POLL {"clone":n} -> CloneState; SE_HANDLE for an unknown clone.
 * SE_CLONE_CANCEL {"clone":n} -> CloneState; idempotent, no effect once finished.
 *   CloneState = {"phase":"connecting"|"receiving"|"resolving"|"checkingOut"|
 *   "done"|"failed","receivedBytes":n,"objects":n,"totalObjects":n,
 *   "failure":null|"network"|"authRequired"|"notFound"|"tls"|"unsupportedUrl"|
 *   "tooLarge"|"nameTaken"|"cancelled"|"io"|"hostKeyUnknown"|"hostKeyChanged",
 *   "path":null|abs (when done),"detail":{...} (only with hostKeyUnknown or
 *   hostKeyChanged, the same objects as those codes' details)}.
 *   A clone stops as tooLarge past 2 GiB received, or when its checkout would
 *   write more than 2 GiB, more than 500 000 entries (files, links and
 *   folders) or one file over 100 MiB, all checked before any file is written.
 *   A server that takes over 15 s to connect, or then stops answering for 30 s,
 *   fails the clone as network (this also ends a cancelled clone stuck there).
 *   No git configuration outside the new repository is read (no global, system
 *   or XDG file, so no url.*.insteadOf). On Android the system's trusted roots
 *   are used; verification is never turned off. Failures are reported here,
 *   never as a status.
 */
SeResult se_call(uint32_t action, uint64_t project, uint64_t revision,
                 const uint8_t *bytes, size_t len);
enum { SE_CRED_GITHUB_TOKEN=1, SE_CRED_SSH_SEED=2 };
typedef int32_t (*SeCredentialFn)(uint32_t kind, const uint8_t *request, size_t request_len,
                                  uint8_t *out, size_t out_cap, size_t *out_len);
void se_set_credential_provider(SeCredentialFn fn);
#ifdef __cplusplus
}
#endif
#endif
