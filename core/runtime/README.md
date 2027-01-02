# Senko Runtime — shared mobile Linux userspace

`senko-runtime` is Senko's shared Rust AArch64 Linux userspace interpreter. It runs
real ARM64 Alpine binaries through musl without delegating execution to iSH,
PRoot, QEMU or a host shell. The objective remains replacing both mobile
backends while preserving Alpine, Python, Node and native-extension workflows.

**Both iOS and Android route shells, terminals and file tools through Rust.**
iOS no longer links iSH/fakefs or builds their private fork. Android no longer
builds or packages PRoot, its loaders, talloc or the old PTY bridge. Migration retains the original installation. Reset prepares a new store
generation and atomically selects it, with optional guest-tar home recovery.
The runtime has explicit bounds and incomplete Linux compatibility as detailed
below; replacing the backend does not imply full Linux compatibility.

## Implemented behavior

- Host-registered native commands replace a guest process at exec and retain its
  stdin/stdout/stderr, pipe backpressure, redirection, signals and wait status.
  The host handler identifier comes from registration; guest argv/env/cwd remain
  untrusted. Jobs support vfork, close-on-exec, cancellation, stop/continue, and
  rejection of late output/completion. C actions 8–12 expose request, input,
  output, completion and status to both mobile adapters. Handlers must run outside
  the runtime worker and cooperate with cancellation/stopping. Platform
  handlers receive host-owned identity and scoped filesystem access.
- Static and dynamic ELF64 AArch64, PIE, musl loading and guest shebang execution.
  ELF files are limited to 128 program headers in their first 64 KiB. Segments of 16 MiB or
  more are demand paged: their pages load from the file when touched, count against the
  memory budget only then, and MADV_DONTNEED returns them to the file. Such files are read
  by range, so unlike smaller programs they are not hashed at exec. The 1 MiB stack includes
  argv, envp and auxiliary entries. Argument strings follow Linux's contiguous
  ascending layout, including the range libuv uses to change process titles.
- Software page permissions; private anonymous/file-backed mappings, anonymous
  shared mappings, read-only shared file mappings, protection changes, unmapping
  and brk. Shared file pages observe writes and truncation across mappings/forks;
  writes and write-enabling mprotect remain rejected for these mappings. Fork uses copy-on-write
  private pages; threads share an address space. Mappings start as reserves that
  read as zero and cost nothing however large (V8 reserves 128 MiB code ranges);
  a page becomes resident when written or when it must hold contents, and only
  resident pages count against the memory budget. Like Linux's heuristic
  overcommit, mmap refuses a writable mapping larger than the whole budget, while
  PROT_NONE, read-only and MAP_NORESERVE reservations are charged when touched.
  A writable mapping smaller than 64 MiB is also refused when it exceeds what is
  free; a larger one is treated as an arena and charged as it is written (Bun maps
  256 MiB at start). A private file mapping of 16 MiB or more is demand paged like a
  large ELF segment, from the file as it was when mapped; a file still being written
  through a spool is sealed first. When the budget is full, demand-paged pages that were never writable are dropped, oldest
  first, and read from the file again when touched; a lower limit, fork and the other processes
  of a session take room from them too. Loaded ELF images must fit outright. Accounting counts a thread group's space once
  and conservatively counts shared fork pages in each process. MADV_DONTFORK/DOFORK
  control page inheritance; MADV_DONTNEED/MADV_FREE return private anonymous pages
  to a reserve and private file pages to their mapped contents, keeping shared
  pages; access-pattern, huge-page and dump advice are hints. Wipe-on-fork and
  remove modes return errors. MAP_STACK/POPULATE/NONBLOCK/LOCKED are accepted as
  hints and MAP_FIXED_NOREPLACE fails with EEXIST. ELF segments map whole file
  pages as Linux does, including neighbouring bytes in a page's head and tail.
- The ARMv8.0 A64 base: integer and bitfield operations, exclusive (including
  pairs) and acquire/release accesses, which must be aligned (SIGBUS), barriers,
  CLREX, all literal loads, single and multiple structure SIMD loads/stores, and
  the integer AdvSIMD groups (three-same, three-different, by-element,
  shift-by-immediate, pairwise and across-lane forms) with cumulative FPSR.QC.
  Scalar and vector floating point covers arithmetic, fused and reciprocal-step
  operations, min/max, comparisons, rounding, integer, fixed-point and
  half/single/double conversions and the 8-bit reciprocal estimates, using integer
  calculations rather than host FP state; only FPCR.RMode is supported. CTR_EL0
  reports IDC/DIC because fetch stays coherent with writes, so guest JITs (V8) run
  and DC/IC maintenance is a no-op. HWCAP advertises FP, AdvSIMD, CRC32 and the
  cryptographic extension (AES, PMULL, SHA-1 and SHA-256, `src/crypto.rs`), which
  is what moves OpenSSL off its slower software ciphers and hashes. Other optional
  extensions (FP16, LSE atomics, SHA-512, MTE, dot product, PAC/BTI beyond NOP
  hints) are not advertised.
  An unsupported or unallocated instruction raises SIGILL when the guest handles it
  (OpenSSL probes CPU features this way); otherwise execution stops reporting the
  exact PC and instruction word.
- An isolated filesystem imported from a **trusted, quiescent directory**.
  Guest paths and symlinks resolve inside the snapshot. Files, offsets and
  directory changes are shared within one process tree. mkdir, link, symlink,
  rename, unlink, directory enumeration, truncation, chmod/chown, umask, utimensat,
  positioned I/O and sendfile to files/pipes/stdio support the tested workflows.
  Imported and guest-created hardlinks share inode identity; open files survive
  unlink. Unlinked nodes remain allocated until teardown. Import maps host owners
  to guest root; guest ownership changes and timestamps persist in the store.
- Optional versioned durable snapshots, bounded decoding, SHA-256 integrity checks,
  exclusive store locks, flushed temporary files, atomic rename and directory sync.
  Guest paths never become host output paths. Existing invalid stores fail closed.
  Explicit checkpoints and sync/fsync/fdatasync/syncfs commit prior changes.
  SharedRootfs allows independent sessions on the worker to share live filesystem
  state. A snapshot persists files, metadata, symlinks and hardlink identity,
  omitting unlinked nodes. It does not persist running processes or descriptors.
- Read-only iOS schema-3 fakefs metadata export and bounded legacy import. Guest
  symlinks stored as host regular files regain their type; database hardlink groups,
  ownership and modes are preserved. Untracked files are retained. Conflicting
  hardlinks, missing data and malformed metadata fail before publishing a store.
  The original tree/database stay untouched, and reopening a migrated store does
  not need either source. Virtual null/zero/full/random/urandom devices use guest
  device numbers; other special inode metadata persists but opening it returns
  an error. No guest-selected host device, FIFO or socket is opened.
- Android directory import converts validated `.l2s.*`/`.proot.l2s.*` hardlink
  chains into shared guest inode identities. Only imported entries within the
  supplied rootfs can become targets. Broken/outside chains fail closed, orphan
  sentinel files remain available for recovery, and the source is never rewritten.
- Session directory mounts over a shared base filesystem. Different sessions can
  bind different host folders at the same guest path; matching host sources share
  live file contents. Read-only restrictions apply per view to writes and metadata
  changes. Writes, truncation, directories, rename, unlink and hardlinks use host
  directory capabilities with no-follow traversal. Relative, contained symlinks
  preserve their bytes. Checkpoints flush changed host files/directories separately
  from the base store. Failed setup and closed sessions release mounted inode slots
  and byte budgets; mount contents never enter the base snapshot.
- Cooperative fork/exec/wait, vfork, and musl thread clone, TLS, clear-tid wakeups,
  futex wait/wake/requeue and timeout handling. Vfork shares memory and suspends
  the calling parent until child exec/exit; failed exec keeps it suspended, and
  parent signal handlers wait for release. Threads share descriptors and
  signal dispositions. Process groups, ordinary signals, stop/continue, wait
  status, alternate signal stacks and AArch64 signal frames are implemented.
  Guest memory faults raise SIGSEGV (SEGV_MAPERR/ACCERR with a 64-bit si_addr and
  fault_address) when an unblocked handler is installed, and stop execution with
  a diagnostic otherwise, where Linux would terminate the process.
  Signal return restores register, SIMD and mask state. Root-group exit or dropping
  the machine releases all guest descendants; no host process is spawned.
- Monotonic/realtime clocks, sleep, bounded pipes, eventfd, level-triggered, edge-triggered
  and one-shot epoll (with epoll_pwait signal masks) and ppoll. Guest blocking operations suspend the interpreter; `run_slice` returns
  immediately with `Waiting`. A host can resume on input or periodically retry
  for socket/timer readiness. `run` supplies a simple polling loop.
- IPv4/IPv6 TCP and UDP through safe `rustix` APIs. Host networking is disabled
  by default. `Loopback` and `Host` are explicit capabilities. Host sockets stay
  nonblocking and guest addresses are translated into typed host addresses.
  Under every policy the device pairing port (62078) is refused, and DNS or
  mDNS queries for Apple ID sign-in and developer signing hosts or for the
  device pairing services are refused with EACCES, so a guest cannot be used to
  sign and install apps on the device it runs on.
  Anonymous UNIX socket pairs support local IPC independently of networking;
  filesystem UNIX sockets are unsupported. Socket options include SO_REUSEADDR/
  REUSEPORT/BROADCAST/KEEPALIVE, buffer sizes, TCP_NODELAY, TCP keep-alive timing
  and IPV6_V6ONLY, which libuv and undici (Node's fetch) set.
- sysinfo reports the memory budget as RAM, sched_getaffinity one CPU (one worker
  runs the guest), prctl keeps a per-task name, and capget reports no capabilities.
- One controlling guest terminal per machine, with canonical/raw input, echo,
  erase, EOF records, CR/LF translation, signal characters, window size and
  foreground groups. The tested shell supports Ctrl-C, Ctrl-Z, `jobs`, `fg` and
  pipelines. Timed/nontrivial VMIN input and software flow control are rejected.
- Pseudo-terminals: `/dev/ptmx` allocates up to 64 pairs, TIOCGPTN names the
  slave, TIOCSPTLCK unlocks it and `/dev/pts/N` opens it (musl's openpty, forkpty
  and login_tty use exactly these steps). The slave runs the same line discipline as
  the host terminal: canonical and raw input, echo, ONLCR output, signal characters,
  window size with SIGWINCH, foreground groups and SIGTTIN. A session leader takes a
  free pty as its controlling terminal by opening the slave or with TIOCSCTTY, after
  which `/dev/tty`, TIOCGPGRP, TIOCGSID and `/proc/self/fd/N` resolve to it. Closing
  the last slave hangs up the master (EIO); closing the master ends slave reads and
  removes the `/dev/pts/N` path. Buffers are 64 KiB per direction and both ends poll.
  Packet mode (TIOCPKT) and hangup signals (SIGHUP on master close) are not
  implemented; `/dev/pts` is not listed as a directory.
- Streaming input/output and per-instruction cancellation. Input is bounded to
  64 KiB; callers retry bytes not accepted. Draining output does not reset its
  budget unless the host explicitly renews it. The CLI's `--tty` enters raw host input when stdin is a terminal
  and restores it on normal exit/error; pipe transports can send control bytes.
  Initial host terminal dimensions are used; apps can resize through the API.

Default library limits remain 64 MiB resident memory, one million instructions and
1 MiB total output. Additional bounds include 32 guest tasks, 1,024 descriptors
per process, 64 KiB pipe buffers and 16,384 rootfs nodes. The CLI accepts explicit
memory, rootfs, instruction and output budgets; rootfs invocations otherwise use
ten million instructions. Limits stop execution with a diagnostic.

Guest code is only ever interpreted: no host machine code is generated or made
executable, as App Store rules require. Each guest thread caches up to 512
recently executed code pages together with the decoded form of each word: what
the instruction does and its operands, worked out once (`src/cpu/decoded.rs`).
A page of them runs in one loop that makes no calls. The common integer,
branch, load/store and atomic instructions have a decoded form, as do the vector
instructions ciphers and hashes spend their time in (`src/cpu/vector.rs`); the rest, and
any memory access that is not to plain private memory already in use, run
through the one-instruction reference interpreter (`Cpu::execute`), and tests
compare the two instruction by instruction. A cached page is used while the
address space's code generation matches; mapping, unmapping, mprotect, sharing
and any write to executable memory change it, and the page is then decoded
again only if its contents are no longer the same page. A fork or new thread
starts from its parent's decoded pages.

The interpreter forbids unsafe Rust. `rustix` supplies safe host socket/terminal
operations and `sha2` hashes durable snapshots. The separate bridge contains the small unsafe C slice boundary.
This is not an audited security boundary or a complete Linux/AArch64 emulator.
Unsupported syscalls return errors and ENOSYS counts remain visible. Realtime
signal queues, robust/cross-process futex semantics, exec from a live
thread group, writable file-backed shared mappings, mremap, inotify, full metadata
and exclusive epoll wakeups need further work.
O_PATH descriptors support stat, `*at` lookups and paths through `/proc/self/fd/N`, which
resolve to the file the descriptor holds. `/proc/self/exe` links to the running program.
`/proc` otherwise holds only `cpuinfo`, `loadavg`, `meminfo`, `mounts`, `self/mounts`,
`stat`, `uptime` and `version` (`src/procfs.rs`): read-only files written at each open and
never saved. There are no per-process entries, so `ps` and `top` find nothing. statfs
reports the volume holding the store or the mounted folder.

## Shared mobile interface

`runtime/bridge` is linked through the `runtime` feature of `senko-core`, enabled
by default. `include/senko_runtime.h` documents the C contract; the existing build
scripts check its exports. Swift uses `Terminal/RustRuntimeSession.swift` and
Android uses `sandbox/RustRuntimeSession.kt` plus `cpp/runtime_jni.c`.

The worker owns all interpreter state. Hosts create a session from a trusted
extracted ARM64 rootfs, step at most 10,000 instructions, deliver input, signal
EOF, resize, cancel and close. A reply carries stdout, stderr and any diagnostic
as separate byte ranges. Hosts copy them before releasing the owned result buffer.
Cancellation is permanent. Close is idempotent and remains available when output
buffers are full. A failed close retains the handle and dirty data for retry;
callers must not discard the session on a save error. Boundary panics close all
sessions because sessions may share filesystem state.

Optional CREATE `storage` selects an app-owned store directory. The trusted rootfs
is imported only for a new store; existing stores do not require the import source.
Sessions using the same canonical store share writes and must use the same rootfs
budget. STEP checkpoints dirty state every second and on exit/error/cancellation;
CHECKPOINT flushes explicitly before app suspension. CLOSE also checkpoints.
Without `storage`, sessions remain ephemeral. A forced termination can lose changes
since the last successful checkpoint. Saves write changed file contents as SHA-256
objects and atomically replace a small metadata index; unchanged objects are reused.
A save empties the device's cache twice: once to make new objects and the new index
durable before the index gets its name, and once for the name. Unreferenced objects are
collected only after that. The first save of a run lists the object directory to find
them; later saves know what they wrote. Existing SENKOFS1 snapshots upgrade on open without
reimporting the source. Missing, corrupt, or symlinked objects fail closed. File
contents are still resident in memory and subject to the rootfs byte budget.

Optional CREATE `legacy_metadata` selects the JSON exported by
`RustRuntimeLegacyImport.export(database:to:)`. Stop the old runtime and all host
writers first, then provide its `data/` tree as `rootfs` and a new app-owned store.
The metadata is read only on first import. Its optional `mounts` list identifies
known old bind points: host symlinks with directory/file guest metadata become
empty virtual placeholders without following their targets. Stale metadata below
those mounts is omitted; the app reconnects the separately retained host folders. Do not delete the old tree on migration
failure or use the existing install/reset paths as a recovery mechanism. The
acceptance suite exercises the actual Swift SQLite exporter on macOS, the shared
C bridge, real Alpine shell operations, a full close/reopen, and source preservation.
For an Android directory, CREATE `legacy_android: true` selects hardlink-chain
conversion instead; it cannot be combined with `legacy_metadata`. Kotlin exposes
this as `legacyAndroid`. The same quiescent-source and retained-backup rules apply.

CREATE `mounts` accepts up to 64 `{source,target,read_only}` directory bindings;
`read_only` defaults to true. Targets must already be canonical guest directories,
with outer mounts listed or resolved before nested ones. The current implementation
rejects duplicate sources within one session, cross-mount rename/hardlinks,
absolute/escaping symlinks, new links through existing host symlinks, set-ID modes,
and non-root ownership changes on host mounts. Guest file modes remain subject to
the host app's access rights. Reopening a file refreshes same-inode host content;
external path replacements return ESTALE until a host-controlled refresh.
`SR_REFRESH_MOUNTS` (Swift/Kotlin `refreshMounts`) imports new/deleted/replaced
entries through retained directory capabilities without following host symlinks.
Native completion refreshes mounts before publishing exit status; an import or
capacity error leaves the job pending for repair/retry. Each mount updates
atomically. Open descriptors and file mappings retain inode identity across
replacement, and old unreferenced mounted nodes are reclaimed. Refresh temporarily
holds both old and new bounded snapshots. Host edits must be coordinated with
checkpoints and refresh; arbitrary concurrent host edits can report ESTALE.

The bridge caps sessions at 32 with 512 MiB of aggregate resident guest memory,
input at 64 KiB per call, outstanding result
storage at 32 MiB, and output below 8 MiB per execution window (lifetime by default). Resident memory and rootfs
contents default to 256 MiB each, with configurable bounds up to 512 MiB each.
`SR_RENEW_BUDGET` starts a new window with the configured limits after the host
consumes output; undrained bytes remain charged. It cannot revive failed or
cancelled bridge sessions. Long-lived hosts must enforce cancellation/timeouts
and bounded consumers; finite jobs retain lifetime limits by default.
Each STEP divides the memory budget among live process trees; idle shells
retain their mappings and state. Fork address spaces are counted conservatively
and shared thread mappings once. Filesystem snapshots, staging and I/O buffers
have separate bounds; these limits are not a total app resident-memory target. Session
operations must run off the UI thread. Android's
`RustRuntimeKernel` owns bootstrap, durable storage, explicit native-handler
contexts, bounded process streams, mount views, cancellation, and failed-save
retries. Its bootstrap is tested through the real C ABI against Alpine, including
asset updates, directory creation, DNS, source preservation and durable reopen.
`SandboxKernel` selects this owner for persistent chat shells, background checks,
interactive terminals and chat-card native actions. Emulator acceptance covers
Alpine, app file writes, read-only mounts, native identity, copy-without-overwrite,
linked home recovery, durable reopen, and cancellation of a 31-second native job.
The Swift process driver
runs the same serialized session loop with bounded input, synchronous output
consumption, separate native workers, cancellation and retained failed saves.
Its real C-ABI acceptance covers binary streams, native staged-file publication,
durable reopen, simultaneous descriptor-stream backpressure, cancellation during
a native stdin read, and release of closed process owners. The iOS owner stages
bootstrap through a read-only asset mount and can export legacy SQLite metadata
before first import. The app-owned native registry selects host handler IDs and
supplies mutable C argv plus cancellable stdin/stdout/stderr descriptors; native
registrations are owned exclusively by Rust through `NativeOffloadUtils`.
Native invocation context carries host-assigned session/run identity, background
policy, cancellation and scoped file access across Objective-C, main-queue and
Swift async work. Document, sheet, image, slide, model, browser and common file
handlers use this context when present; they never fall back to the legacy tree
for an unresolved runtime path. Real acceptance verifies forged identity rejection,
read-only mounts, task-context inheritance and staged-path reporting. Production
routing uses this owner for app commands, terminal sessions, file tools and browsing.
The iOS seed builder records Linux metadata directly, without the old fakefs
conversion tool. Existing SQLite trees remain read-only migration sources.
Declared legacy host mount links, including links missing from SQLite, are
replaced only in the imported store. Real files beneath old global mount paths
are merged into canonical shared directories without overwriting newer files.

Host file tools can open an independent filesystem view through `SR_FILES_OPEN`
and use `SR_FILES_OPERATION` for metadata, directory listings, bounded reads and
scoped host checkouts. These views share the live durable store and session mount
rules without allocating an interpreter process (up to 64 views). Checkout commit
publishes base changes with conflict checks; close discards unpublished base edits,
refreshes mounted host writes and checkpoints. Failed saves retain their handles.
Swift/Kotlin file adapters and kernel-owned synchronous `withFiles` callbacks keep
checkout lifetimes bounded and retain failed closes. Rust and real Swift/C-ABI
acceptance cover app edits observed by Alpine, read-only mounts, source preservation,
conflicts, abandoned edits, durable reopen and store ownership across views. The
Android and iOS file browsers, previews and file tools use this interface. Metadata mkdir/remove/rename
operations apply immediately and are saved by commit/close; staged file contents
publish on commit.

## Run and verify

From the repository root:

```sh
sh scripts/tests/test_senko_runtime.sh
# An extracted ARM64 Alpine rootfs:
deps/.cache/core-target/debug/senko-run --rootfs /path/to/alpine /bin/sh -c \
  'printf "b\na\n" | sort > /tmp/result; cat /tmp/result'
deps/.cache/core-target/debug/senko-run --tty --instructions 100000000 \
  --rootfs /path/to/alpine /bin/sh -i
```

Options precede the ELF path or `--rootfs`: `--stream`, `--tty`,
`--storage DIRECTORY`, `--network disabled|loopback|host`, repeatable `--env NAME=value`,
`--memory-mib`, `--rootfs-mib`, `--output-mib` and `--instructions`.
The CLI checkpoints persistent filesystems at exit (including guest failure).
`tests/check_store.py` checks real Alpine restart/mutation behavior and C ABI sharing.
The CLI returns the guest exit code; interpreter failures return 125. Node runs
with V8's JIT, whose generated code is interpreted like any other guest code.
`NODE_OPTIONS=--jitless` still works but disables WebAssembly, which Node's fetch
(undici) needs. `NODE_COMPILE_CACHE` lets later starts reuse compiled bytecode.
`SENKO_RUNTIME_TRACE=1` records syscalls, guest paths and fault registers for debugging.

The normal test script runs formatting, Rust tests, Clippy, LLVM-assembled ELF
checks, floating-point/SIMD comparisons, Alpine acceptance, streaming/terminal
checks and an actual C ABI harness. It uses non-LTO dev/test builds. The package
suite uses the optimized non-LTO `fast` profile. Shipping/size builds retain full LTO.

- **103 Rust library tests** cover loader failures, memory protections, reserves,
  resource bounds, filesystem behavior, threads/futexes, signals and faults,
  exclusives, sockets, polling, input and ABI errors.
- **69,080 scalar FP result/flag comparisons**, **11,584 SIMD comparisons** and
  **73,710 vector FP/integer SIMD result/FPSR comparisons** (`check_simd.py`) match
  native ARM64 Linux, with recorded golden digests. Inputs include NaNs, infinities,
  subnormals, rounding modes and deterministic pseudorandom values. This validates
  the implemented subset, not every instruction or numeric edge case.
- **24 Alpine checks** pass using the pinned 3.21.0 minirootfs, plus the signal-frame,
  vfork and pseudo-terminal fixtures. Shell commands and the signal-frame and
  pseudo-terminal fixtures also run independently on native ARM64 Linux.
- **Eight streaming/terminal/C ABI checks** cover delayed input, EOF, pipelines,
  interrupts, stop/continue, host raw-mode restoration, cancellation and cleanup.

`check_fuzz.py` runs random data-processing (or, with `SENKO_RUNTIME_FUZZ_KIND=memory`,
load/store) instruction words from fixed register, flag, vector and memory states.
SIGILL/SIGSEGV/SIGBUS handlers separate wrong results, which fail the check, from
unsupported, leniently decoded and alignment-faulting words, which are reported.
With a reference runner it compares every register, flag and arena byte; without
one it only executes the words. `SENKO_RUNTIME_FUZZ_WORDS` and `_SEED` widen a run.

`SENKO_RUNTIME_QEMU` or `SENKO_RUNTIME_REFERENCE_JSON` supplies an independent ELF
runner. The latter is a JSON command prefix; the fixture path is appended.
`SENKO_RUNTIME_ALPINE_REFERENCE_JSON` supplies a runner for the same pinned Alpine
archive. Without a live reference, reports explicitly record that it was not run.
Cross-target Rust builds and Swift/Kotlin/JNI compile/link checks are distinct
from full app builds or physical-device validation.

## Pinned package baseline

**The 16 original seed cases pass on the Rust interpreter and native ARM64 reference**,
with zero omissions and unchanged expectations. The 17th, `node-jit-wasm` (optimized JIT
code and a WebAssembly call), passes on Node 22.21.1 from the arm64 `node:22-alpine`
image and still needs a run against the pinned package snapshot below. `compat/cases.json` covers: architecture, apk
availability, four shell cases, Python JSON/hash/native modules/processes/threads/
mmap/loopback, pip availability, Node built-ins/child processes/workers/event loop, optimized JIT code and WebAssembly,
and npm availability. This is not the historical 227-case iSH suite. Availability
checks do not establish working package installation or all native extensions.

`tests/packages.lock.json` records the exact tested ARM64 package snapshot,
including Python 3.12.15-r0, Node 22.23.2-r0, pip 24.3.1-r0 and npm 10.9.1-r0.
The exported rootfs is a local test artifact and is not bundled with the apps.
The runner requires its exact SHA-256, validates the installed package list,
extracts regular files before guest symlinks, and runs all cases without filtering:

```sh
export SENKO_RUNTIME_PACKAGES_ARCHIVE=/path/to/runtime-packages.tar
# Optional native ARM64 reference for that same snapshot; use an immutable image ID.
export SENKO_RUNTIME_PACKAGES_REFERENCE_JSON='["docker","run","--rm","--network","none","IMAGE_ID"]'
sh scripts/tests/test_senko_runtime_packages.sh
```

A fresh package snapshot requires a reviewed lock update. The recorded export was
prepared by importing the pinned Alpine archive, installing `python3 py3-pip nodejs
npm` on native ARM64 Linux and exporting that container. Repeating these commands
against a changed repository does not reproduce the old archive digest.

Reports include exact commands, expected/actual output and status, timings,
omissions, archive/package-lock identity and executable hash. The reference run
is separate from the interpreter run. The harness bounds wall time/output and
cleans up its subprocess group; remote runners must also arrange guest cleanup.

## Mobile cutover and remaining acceptance

Android production routes through Rust. Its emulator acceptance covers terminal
output, file browsing, chat isolation, native cancellation, persisted file tools,
and reset/restore. The packaged APK contains no PRoot runtime or loaders.

iOS production also routes its coordinator, terminal, filesystem tools, reset
and native media through Rust. Its project, bootstrap and source export no longer
include the iSH/fakefs libraries or private submodule. Legacy import preserves
the original data and metadata for recovery. `RuntimeRoutingTests` exercises
actual app routing, concurrent chat mounts, timeout recovery, file browsing and
imports, native commands, and reset with home recovery.

Broader acceptance still needs online apk/DNS/TLS workloads, compiled extensions,
and physical-device measurements of startup, throughput, memory and battery on
both platforms. The interpreter is substantially slower than native execution;
seed and offline package compatibility are not production performance claims.

## Primary references

- [Arm AArch64 ELF ABI](https://github.com/ARM-software/abi-aa/blob/main/aaelf64/aaelf64.rst)
- [Arm A64 instruction specification](https://developer.arm.com/documentation/ddi0602/latest)
- [Linux asm-generic syscall numbers](https://github.com/torvalds/linux/blob/master/include/uapi/asm-generic/unistd.h)
- [Linux AArch64 signal context](https://github.com/torvalds/linux/blob/master/arch/arm64/include/uapi/asm/sigcontext.h)
- [Linux terminal ABI](https://github.com/torvalds/linux/blob/master/include/uapi/asm-generic/termbits.h)
- [rustix 1.1.5 API](https://docs.rs/rustix/1.1.5/rustix/)

Offline package-install checks in `tests/check_installs.py` create a small wheel and
an npm tarball, install them using real pip/npm, run an npm postinstall script, and
import the installed packages in new runtime processes using the same durable
store. They also exercise ICU collation. The pinned package suite runs these after
the unchanged seed cases; `SENKO_RUNTIME_CHECK_INSTALLS=0` selects only seed cases
when intentionally running that narrower suite. Each install step has a 20-minute
host timeout; the interpreter is substantially slower than native execution.

`tests/check_large_elf.py` runs a 200 MiB program in 16 MiB of guest memory, which only
demand paging can do, and checks that discarded pages refill from the file.

Compare interpreter speed with shipping code generation, not the `fast` profile: its 16
codegen units let unrelated edits move timings by 5% or more through layout alone. Set
`CARGO_PROFILE_FAST_LTO=fat CARGO_PROFILE_FAST_CODEGEN_UNITS=1`, build `senko-run` for each
revision, alternate their order, and run one revision twice to measure the noise.

`tests/check_saturation.py` checks 218,192 vector/scalar result and FPSR observations
against an integer oracle, including all byte input pairs and destination aliasing.
It also compares with native ARM64 when `SENKO_RUNTIME_REFERENCE_JSON` is provided.

`tests/check_native.py` drives real Alpine native-command pipelines through the C
ABI, including binary input, bounded output/backpressure, stderr redirection,
exit status and cancellation. Handler output is delivered directly to inherited
guest descriptors, without a reply-file or socket transport.

Native handlers can request paths through `SR_NATIVE_PATH` (Swift/Kotlin
`nativePath`). Mount paths use the session namespace and reject writes through
read-only bindings. Base files use private staging under CREATE `native_directory`.
Completion checks the original guest contents/metadata for conflicts and checks
capacity before publishing staged changes. In-place edits preserve hardlinks and
open mappings; replacements preserve old open files. Only requested writable
subtrees are imported. Temporary staging is removed after completion or cancellation.
`SR_NATIVE_ABORT` discards unpublished staged changes and returns a failure status;
host-mounted writes cannot be rolled back. Staging temporarily retains original
and imported data. Paths remain stable when a later request expands access to a
parent directory. Directory exports currently require regular files/directories,
so resolve symlinked files individually.
Platform handlers use this path API together with their existing permission checks.


The iOS app uses its own `SandboxKernel`, `ShellExecutor`, and
`ExecutionCoordinator` implementations. Real Alpine integration checks cover
concurrent chats, trusted native run identity, timeout/cancellation, home archive
recovery, and a queued media cancellation that does not abort the running job.
These components own production command and terminal execution.
`RuntimeCPUGovernor` shares guest admission across processes using process-wide
CPU measurements. Its policy tests cover suspension and immediate foreground
wake. The runtime notes each change it makes in a mounted folder, and the
host's own changes when it looks at the folder again (`MOUNT_CHANGES`). The app
asks before a process or file view closes, and every two seconds while a
long-lived process runs; `RuntimeMountChange` turns the answer into host paths
under writable mounts, to avoid selected-chat attribution. The list lives in
memory: it is change reconciliation, not a durable filesystem journal.
The standalone seed builder validates the pinned Alpine archive and emits a
metadata manifest plus regular host files, without requiring iSH's fakefsify.
The production iOS seed script uses this builder.


The iOS native FFmpeg handler now carries the Rust invocation into its worker,
resolves file and directory operations (including image globbing and segmented
output) through guest file checkouts, and maps pipe descriptors without replacing
app stdin. A framework interrupt also wakes packet/frame queues and read-rate
waits. Each worker owns its argv, stream descriptors, and invocation context
until cleanup; a platform codec that ignores cancellation keeps the media slot
occupied rather than allowing a new invocation to race its globals.
`tests/check_swift_ffmpeg.py <simulator-libsenko_core.a> <output> <simulator-UUID>`
compiles the actual Objective-C handler with the Swift runtime adapters and runs
it against the rebuilt simulator frameworks. Checks cover base files, guest
pipes, image sequences, HLS output, read-only mounts, queued cancellation, active
cancellation, and successful reuse. It requires `DEVELOPER_DIR` and frameworks
built with `IOS_SDK_NAME=iphonesimulator bash deps/build_ffmpeg.sh`.
