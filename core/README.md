# senko-core

Senko's Rust core: one cargo workspace that builds one static library, `libsenko_core`, linked
into the iOS app and wrapped in `libsenko_core_jni.so` on Android.

| Path | What it is |
|---|---|
| `ffi/` | `senko-core`, the static library. One feature per engine. |
| `runtime/` | Experimental shared Rust AArch64 ELF runner and Linux compatibility harness. Not linked into the shipping app; see its README for current scope and replacement milestones. |
| `sheets/engine/` | `senko-sheets-engine`: GridCraft (pinned) with mobile limits, blocked commands, localized number formats and the viewport query. |
| `sheets/bridge/` | `senko-sheets-bridge`: the `ss_call` C ABI (`include/senko_sheets.h`). |
| `videos/` | `senko-videos`: Senko Videos on FilmCraft (pinned), engine and `sv_call` C ABI in one crate (`include/senko_videos.h`). Its own README covers the app integration. |
| `images/engine/`, `images/bridge/` | PhotoCraft (pinned), mobile limits and the `si_call` ABI. |
| `decks/engine/`, `decks/bridge/` | DeckCraft (pinned), transactional edits and the `sd_call` ABI. See `decks/README.md` for parity status. |
| `code/engine/`, `code/bridge/` | Senko Code: buffers, undo, syntax, project tree and search on forked Lapce core modules (`code/vendor/lapce/`), and the `se_call` ABI (`include/senko_code.h`). |
| `docs/engine/`, `docs/bridge/` | WordCraft (pinned) with the Office limits, blocked commands and layout caps, and the `wd_call` ABI (`include/senko_docs.h`). |
| `zip-envelope/` | The zip checks Sheets and Docs share before any parse. |
| `include/` | One C header per engine and one module map (`SenkoSheets`, `SenkoVideos`, `SenkoImages`, `SenkoDecks`, `SenkoDocs`, `SenkoCode`). |
| `licenses/` | Upstream license texts and notices, and the generated `DEPENDENCIES.md`. |
| `patches/gridcraft/` | Senko's patch set over the pinned GridCraft (reader efficiency fixes) and `UPSTREAM.md`, the same fixes written up for upstream. |
| `scripts/env.sh` | Toolchain 1.95.0, the target directory and the disk guard, for every script. |

GridCraft is built from `deps/.cache/gridcraft-patched`: the pinned commit with
`patches/gridcraft/*.patch` applied by `deps/prepare_gridcraft_patched.sh`, which every build
and test script runs first (it does nothing when the tree is current; `--unpatched` prepares the
pin alone, only for writing `src/shared/sheets/reader/cases.json`). To change a patch, check
the pin out (`git worktree add`), `git am` the patches, edit, commit, and regenerate them with
`git format-patch --zero-commit --no-signature`.

Build and test from the repository root:

    scripts/tests/test_senko_core_rust.sh       # Rust tests, fmt, clippy, offline re-run
    sh scripts/tests/test_senko_runtime.sh      # Runtime foundation, real ELF fixtures, compatibility harness
    scripts/tests/test_senko_core_gridcraft.sh  # GridCraft's own tests on the patched pin
    scripts/tests/test_senko_core_bridge.sh     # the C harness on the Mac
    scripts/tests/test_deckcraft.sh             # Presentations: offline Rust tests, C ABI and notices
    scripts/tests/test_prepare_gridcraft_lock.sh  # the prepare script's lock
    scripts/tests/test_senko_core_ios.sh        # Sheets: Swift wrapper and XCTests on the Mac,
                                                #   C and Swift harnesses in the simulator
    scripts/tests/test_images_bridge.sh         # Images: Rust tests, C ABI and independent PNG checks
    scripts/tests/test_code_bridge.sh           # Code: Rust tests, fmt, clippy and the C ABI harness
    scripts/tests/test_filmcraft_native.sh      # Videos: tests, lints, Swift and JNI harnesses
    deps/build_senko_core_ios.sh aarch64-apple-ios-sim
    deps/build_senko_core_android.sh aarch64-linux-android

The iOS app builds the archive in its "Build Senko Core" phase and Gradle in `buildCoreNative`;
both scripts install Rust 1.95.0 and the target (`scripts/ci/install_rust.sh`) when they are
missing. The Swift Sheets wrapper (`src/ios/Office/Sheets/SheetsEngine.swift`) runs every
`ss_call` on one serial background queue at default QoS, never the main thread: a call, even
`SS_RELEASE`, waits behind any long call on the core's one worker (spec §4.2). Videos and Images
use per-crate rustfmt defaults. Android has one load hook (`core_jni.c`) that caps the lazy global
Rayon pool at four threads for both engines.

Build profiles: device Release builds and size measurements use `release` (size optimization,
fat LTO, one codegen unit). iOS simulator builds, Xcode Debug builds, Android debug variants,
the Mac C bridge harness and the Android native harness use `fast` (the same release settings,
but LTO off and 16 codegen units). Rust unit tests and existing debug host harnesses continue
to use `dev`/`test`, with LTO off. `fast` artifacts have their own Cargo output directory;
Android also packages each build type from its own generated JNI directory.

Set `SENKO_CORE_PROFILE=release`, `fast`, or `dev` to override mobile build selection.
For size checks, build both device slices explicitly with `SENKO_CORE_PROFILE=release`, then
run `scripts/tests/test_senko_core_size.sh`. The check reads Cargo's release directories so
an installed Debug archive cannot contaminate the measurement. Run
`python3 scripts/tests/test_senko_core_profiles.py` to check build routing without compiling
the full workspace.

Platform-neutral Sheets test data (test workbooks, hostile files, number-format cases and the
golden ABI cases) is in `src/shared/sheets/`. To add an engine: a `<name>/{engine,bridge}` pair here, a header and a
module in `include/`, a feature and a `pub use` in `ffi`, and its JNI shim in
`deps/build_senko_core_android.sh`'s `SHIMS` list. Code's shim (`CODE_SHIM`) is linked only
with `SENKO_CORE_WITH_CODE=1` until Phase 2 gives Code a size budget; the size check always
measures it.
