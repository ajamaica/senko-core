# Third-Party Licenses

Senko, derived from OpenMinis, bundles, links, or depends on the following third-party components. Versions reflect the current source tree; license types were verified against each project's repository (GitHub license metadata / LICENSE files).

The shared Rust Linux runtime replaces the former iSH and PRoot backends.
Current builds no longer bundle iSH, PRoot or talloc. Matching source archives
and notices for earlier releases remain associated with those releases. OpenMinis
attribution remains unchanged.

## Native C/C++ dependencies (`deps/`)

| Component | Version / Source | License | Notes |
|---|---|---|---|
| [FFmpeg](https://ffmpeg.org) | 6.1.2, built by `deps/build_ffmpeg.sh` | **LGPL-2.1-or-later** (built without `--enable-gpl` / `--enable-nonfree`) | Dynamic frameworks on iOS; keep the LGPL configuration |
| FFmpeg source patches | `deps/ffmpeg-patch/*.patch`, applied to the FFmpeg 6.1.2 tree by `deps/build_ffmpeg.sh` | **LGPL-2.1-or-later** (FFmpeg's license) | Changes to FFmpeg's `fftools/ffmpeg.c`; they are part of the FFmpeg build and keep FFmpeg's license |
| [LAME](https://lame.sourceforge.io) | 3.100, vendored at `deps/lame-3.100` | **LGPL-2.0-or-later** | MP3 encoder, linked into FFmpeg via `--enable-libmp3lame` |
| [cppjieba](https://github.com/yanyiwu/cppjieba) | vendored ([shared headers and license](src/shared/vendor/cppjieba/LICENSE); iOS and Android bridges) | **MIT** | Chinese word segmentation (header-only + dictionaries) |
| Alpine Linux minirootfs | downloaded at build time by `deps/prepare_alpine_rootfs.sh` | Aggregate of package licenses (musl **MIT**, BusyBox **GPL-2.0**, etc.) | Not stored in this repo; bundled into app builds as the default rootfs |

## Rust core (`src/shared/core`, linked as `libsenko_core`)

| Component | Version / Source | License | Notes |
|---|---|---|---|
| [GridCraft](https://github.com/storytold/gridcraft) | git `fc9fd456` (v0.20.0, 2026-11-29), eleven crates and the craft-libs crates they read files with, with Senko's patches (`src/shared/core/patches/gridcraft`) | **MIT OR Apache-2.0** (used under MIT; both texts and its NOTICE ship) | The Senko Sheets engine. The patched files keep GridCraft's license; what changed is in `src/shared/core/licenses/UPSTREAM-ATTRIBUTION.md`. The ArtCraft brand assets are not used |
| [FilmCraft](https://github.com/storytold/filmcraft) | git `0800a8b0`, unmodified | **MIT OR Apache-2.0** (both texts and its NOTICE ship) | The Senko Videos engine. Compiles in the Inter, JetBrains Mono and Noto Serif fonts (**OFL-1.1**). Senko's `senko-videos` includes code adapted from FilmCraft (`hwdec/fallback.rs`, `hwdec/videotoolbox.rs`; taken under MIT); FilmCraft's texts and `ATTRIBUTION.md` are in `src/shared/core/licenses/filmcraft/` |
| [PhotoCraft](https://github.com/storytold/photocraft) | git `fd351918`, unmodified | **MIT OR Apache-2.0** (both texts and its NOTICE ship) | The Senko Images engine. Compiles in the Inter and JetBrains Mono fonts (**OFL-1.1**) and the SCOWL English word list (**SCOWL** license, notice kept). Senko's `senko-images-engine` includes code adapted from PhotoCraft (taken under MIT); PhotoCraft's texts and `ATTRIBUTION.md` are in `src/shared/core/licenses/photocraft/` |
| [DeckCraft](https://github.com/storytold/deckcraft) | git `0ec0cc5e`, unmodified | **MIT OR Apache-2.0** (both texts, NOTICE and ATTRIBUTION.md ship) | Senko Presentations. `senko-decks-engine` adapts native host behavior; upstream texts are in `src/shared/core/licenses/deckcraft/`. Fallback fonts from epaint_default_fonts retain their OFL-1.1, Ubuntu-font-1.0, MIT and Bitstream-Vera texts in the combined notice bundle |
| [Lapce](https://github.com/lapce/lapce) | git `f66ffaa`, modified: forked modules listed in `src/shared/core/code/vendor/lapce/UPSTREAM.md` | **Apache-2.0** (its text ships with `senko-code-engine`) | The Senko Code editor core. Only the files `UPSTREAM.md` lists are Lapce-derived and carry a "Modified by Senko" header; the syntax tree and highlighting modules are written fresh (Lapce's own are MPL-2.0 and not used). The rope is `lapce-xi-rope` 0.3.2 from crates.io (**Apache-2.0**), unmodified |
| [floem-editor-core](https://github.com/lapce/floem) | git `31fa8f4`, unmodified | **MIT** | The Senko Code editing core (buffer, undo history, selection, line endings) |
| [tree-sitter-swift](https://github.com/alex-pinkus/tree-sitter-swift) | 0.7.4 from crates.io, unmodified | **MIT** | Senko Code swift grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/swift/` (Copyright (c) 2021 alex-pinkus) |
| [tree-sitter-kotlin-sg](https://github.com/ast-grep/tree-sitter-kotlin) | 0.4.1 from crates.io, unmodified | **MIT** | Senko Code kotlin grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/kotlin/` (Copyright (c) 2019 fwcd). Its `highlights.scm` is based on [nvim-treesitter](https://github.com/nvim-treesitter/nvim-treesitter)'s and is also used under nvim-treesitter's **Apache-2.0** (its text ships with `senko-code-engine`) |
| [tree-sitter-rust](https://github.com/tree-sitter/tree-sitter-rust) | 0.24.2 from crates.io, unmodified | **MIT** | Senko Code rust grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/rust/` (Copyright (c) 2017 Maxim Sokolov) |
| [tree-sitter-typescript](https://github.com/tree-sitter/tree-sitter-typescript) | 0.23.2 from crates.io, unmodified | **MIT** | Senko Code typescript grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/typescript/` (Copyright (c) 2017 Max Brunsfeld) |
| [tree-sitter-javascript](https://github.com/tree-sitter/tree-sitter-javascript) | 0.25.0 from crates.io, unmodified | **MIT** | Senko Code javascript grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/javascript/` (Copyright (c) 2014 Max Brunsfeld) |
| [tree-sitter-python](https://github.com/tree-sitter/tree-sitter-python) | 0.25.0 from crates.io, unmodified | **MIT** | Senko Code python grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/python/` (Copyright (c) 2016 Max Brunsfeld) |
| [tree-sitter-json](https://github.com/tree-sitter/tree-sitter-json) | 0.24.8 from crates.io, unmodified | **MIT** | Senko Code json grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/json/` (Copyright (c) 2014 Max Brunsfeld) |
| [tree-sitter-yaml](https://github.com/tree-sitter-grammars/tree-sitter-yaml) | 0.7.2 from crates.io, unmodified | **MIT** | Senko Code yaml grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/yaml/` (Copyright (c) 2019-2021 Ika; Copyright (c) 2024 tree-sitter-grammars contributors) |
| [tree-sitter-toml-ng](https://github.com/tree-sitter-grammars/tree-sitter-toml) | 0.7.0 from crates.io, unmodified | **MIT** | Senko Code toml grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/toml/` (Copyright (c) Ika <ikatyang@gmail.com> (https://github.com/ikatyang)) |
| [tree-sitter-md](https://github.com/tree-sitter-grammars/tree-sitter-markdown) | 0.5.4 from crates.io, unmodified | **MIT** | Senko Code markdown grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/markdown/` (Copyright (c) 2021 Matthias Deiml). Its `highlights.scm` is from [nvim-treesitter](https://github.com/nvim-treesitter/nvim-treesitter) and is also used under nvim-treesitter's **Apache-2.0** (its text ships with `senko-code-engine`) |
| [tree-sitter-html](https://github.com/tree-sitter/tree-sitter-html) | 0.23.2 from crates.io, unmodified | **MIT** | Senko Code html grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/html/` (Copyright (c) 2014 Max Brunsfeld) |
| [tree-sitter-css](https://github.com/tree-sitter/tree-sitter-css) | 0.25.0 from crates.io, unmodified | **MIT** | Senko Code css grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/css/` (Copyright (c) 2018 Max Brunsfeld) |
| [tree-sitter-bash](https://github.com/tree-sitter/tree-sitter-bash) | 0.25.1 from crates.io, unmodified | **MIT** | Senko Code bash grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/bash/` (Copyright (c) 2017 Max Brunsfeld) |
| [tree-sitter-c](https://github.com/tree-sitter/tree-sitter-c) | 0.24.2 from crates.io, unmodified | **MIT** | Senko Code c grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/c/` (Copyright (c) 2014 Max Brunsfeld) |
| [tree-sitter-objc](https://github.com/tree-sitter-grammars/tree-sitter-objc) | 3.0.2 from crates.io, unmodified | **MIT** | Senko Code objc grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/objc/` (Copyright (c) 2023 Amaan Qureshi <amaanq12@gmail.com>) |
| [tree-sitter-java](https://github.com/tree-sitter/tree-sitter-java) | 0.23.5 from crates.io, unmodified | **MIT** | Senko Code java grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/java/` (Copyright (c) 2017 Ayman Nadeem) |
| [tree-sitter-go](https://github.com/tree-sitter/tree-sitter-go) | 0.25.0 from crates.io, unmodified | **MIT** | Senko Code go grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/go/` (Copyright (c) 2014 Max Brunsfeld) |
| [tree-sitter-sequel](https://github.com/derekstride/tree-sitter-sql) | 0.3.13 from crates.io, unmodified | **MIT** | Senko Code sql grammar; its query files are copied unchanged into `src/shared/core/code/engine/queries/sql/` (Copyright (c) 2021 Derek Stride) |
| [libgit2](https://github.com/libgit2/libgit2) | 1.9.7, compiled unmodified from the `libgit2-sys` 0.18.8+1.9.7 crate archive (through `git2` 0.21.0) | **GPL-2.0 with the libgit2 linking exception, approved 2026-11-06**; its bundled xdiff **LGPL-2.1-or-later, approved 2026-11-25** | Senko Code's git support on the device: clone (Phase 2; with the GitHub token for private repositories in Phase 4), local status, diffs, staging, commits, branches, checkout, stash, log and remotes, and fetch, pull, push and clone over HTTPS and over SSH (Phase 4). libgit2's own SSH transport is not built (no libssh2): SSH remotes go through Senko's russh client, registered with libgit2 as a custom transport. The linking exception permits linking it into Senko's proprietary binary; it and xdiff's LGPL are the only licenses outside the allowlist Senko takes, each listed by name in `BUNDLED_EXCEPTIONS` in `src/shared/core/scripts/licenses.py` and approved for exactly that code. libgit2's `COPYING` ships in both apps and also states the terms of the code libgit2 bundles and `libgit2-sys` compiles in: xdiff (**LGPL-2.1-or-later** per its file headers; linked as libgit2 ships it, since `libgit2-sys` has no switch to leave it out), PCRE2 (BSD), llhttp (MIT), SHA-1 collision detection (MIT) and others |
| [OpenSSL](https://www.openssl.org) | 3.6.3, compiled unmodified by `openssl-src` 300.6.1+3.6.3 into `openssl-sys` 0.9.118 | **Apache-2.0** | libgit2's TLS and hashing on Android. `git2` and `libgit2-sys` also link it on iOS, where libgit2's HTTPS goes through the system's Secure Transport instead. Vendored because neither platform has a system copy to link. Its text ships with `openssl-sys` |
| [russh](https://github.com/warp-tech/russh) | 0.65.4 from crates.io (with `russh-cryptovec` 0.62.0, `russh-util` 0.52.0), unmodified, `default-features = false`, feature `ring` only (no RSA, no compression, no aws-lc) | **Apache-2.0** (the published crates omit the text; the repository's at each crate's commit ships, `src/shared/core/licenses/native/`) | Senko Code's SSH client for the person's build machines and for git over SSH (Phase 4): the device's Ed25519 key, pinned host keys, public-key authentication only. Its cryptography is RustCrypto's (MIT OR Apache-2.0), `curve25519-dalek`/`ed25519-dalek` (**BSD-3-Clause**) and [ring](https://github.com/briansmith/ring) 0.17.14 (**Apache-2.0 AND ISC**); it runs on [tokio](https://github.com/tokio-rs/tokio) 1.54.1 (**MIT**). No libssh2 and no OpenSSL use of its own. Each crate is listed with its texts in the bundled notices |
| [russh-sftp](https://github.com/AspectUnk/russh-sftp) | 4.0.0 from crates.io, unmodified, `default-features = false`, feature `raw-string` only | **Apache-2.0** (its `LICENSE` ships in the crate) | Senko Code's mirror sync to the person's build machines (Phase 4): the SFTP client over the russh connection above (the crate's server half is compiled in unused; the engine's tests run it). It pulls in [dashmap](https://github.com/xacrimon/dashmap) 6.2.1 (**MIT**, with `hashbrown` 0.14.5, **MIT OR Apache-2.0**), [jiff](https://github.com/BurntSushi/jiff) 1.0.3 (**Unlicense OR MIT**), `serde_bytes` 0.11.19 (**MIT OR Apache-2.0**) and `tokio-util` 0.7.20 (**MIT**). File hashes for its manifest are [BLAKE3](https://github.com/BLAKE3-team/BLAKE3) 1.8.7, already linked for Images. Each crate is listed with its texts in the bundled notices |
| [Symphonia](https://github.com/pdeljanov/Symphonia) | 0.5.5 from crates.io, unmodified | **MPL-2.0** | Videos' audio decoders. The published crates omit the MPL text, so the text from the 0.5.5 repository ships (`src/shared/core/licenses/LICENSE-Symphonia.txt`) |
| [Rust standard library](https://github.com/rust-lang/rust/tree/1.95.0) | 1.95.0 (`std`, `core`, `alloc`, `compiler_builtins`, `panic_unwind`, and the crates.io crates std links, read from the sysroot's rlibs: addr2line, adler2, cfg-if, gimli, hashbrown, libc, memchr, miniz_oxide, object, rustc-demangle) | **Apache-2.0 OR MIT** (in-tree Unicode tables: Unicode-3.0; each linked crate under its own license) | Linked into every Rust binary. Rust's `COPYRIGHT`, license texts, `COPYRIGHT-library.html` and `library/Cargo.lock`, and each linked crate's license files from its exact-version crates.io archive, are committed in `src/shared/core/licenses/rust-1.95.0/` |
| Crates GridCraft, FilmCraft, PhotoCraft, DeckCraft, Lapce's editor core, tree-sitter and Senko depend on | `src/shared/core/Cargo.lock` | MIT, Apache-2.0, Zlib, BSD-2-Clause, BSD-3-Clause, 0BSD, Unlicense, Unicode-3.0, MPL-2.0, ISC, IJG (each crate's expression must be satisfiable from this list; a license WITH an exception is never on it; the C code `libgit2-sys` compiles in is listed above with its two approved exceptions) | Crates whose published archives omit their license text (wgpu's backends; wasmi, wasmparser, zune, alloc-stdlib, pulp-wasm-simd-flag; lapce-xi-rope and seven tree-sitter grammars) use committed originals pinned by hash in `src/shared/core/licenses/native/`. jpeg-encoder's IJG terms (from its source) are attached with IJG's required statement: this software is based in part on the work of the Independent JPEG Group. Listed in `src/shared/core/licenses/DEPENDENCIES.md`. Every crate's license and notice texts are in the one file each app bundles, `senko-core-licenses.txt` (iOS `Office/Sheets/`, Android `assets/licenses/`), generated and checked by `src/shared/core/scripts/licenses.py` |

## iOS — Swift Package Manager dependencies

Direct packages declared in `src/ios/Senko.xcodeproj`:

| Package | Version | Repository | License |
|---|---|---|---|
| SwiftAnthropic | 2.2.0 (exact) | https://github.com/jamesrochabrun/SwiftAnthropic | **MIT** |
| swift-cmark (`cmark-gfm`, `cmark-gfm-extensions`) | 0.7.1 | https://github.com/swiftlang/swift-cmark | **BSD-2-Clause** (with some MIT-licensed vendored files, see its `COPYING`) |
| SwiftMath | 1.7.3 | https://github.com/mgriebling/SwiftMath | **MIT** |
| RealTimeCutVADLibrary | 1.0.14 (exact) | https://github.com/helloooideeeeea/RealTimeCutVADLibrary | **MIT** |

The VAD artifact also bundles ONNX Runtime (MIT), Silero VAD (MIT), and WebRTC
audio processing (BSD-3-Clause). See [component notices](docs/third-party/voice-vad-notices.md)
for sources, the binary artifact checksum and component-version limitations.

Transitive packages (pinned in `Package.resolved`), all **Apache-2.0**, maintained by Apple / the Swift Server Workgroup: `async-http-client`, `swift-algorithms`, `swift-asn1`, `swift-async-algorithms`, `swift-atomics`, `swift-certificates`, `swift-collections`, `swift-crypto`, `swift-distributed-tracing`, `swift-http-structured-headers`, `swift-http-types`, `swift-log`, `swift-nio` (+ `-extras`, `-http2`, `-ssl`, `-transport-services`), `swift-numerics`, `swift-service-context`, `swift-service-lifecycle`, `swift-system`.

## Android — Gradle dependencies

| Library | Version | License |
|---|---|---|
| AndroidX / Jetpack (Compose BOM 2025.09.00, core-ktx, lifecycle, activity, navigation, Room, DataStore, security-crypto, browser, webkit, exifinterface) | see `app/build.gradle.kts` | **Apache-2.0** (Google / AOSP) |
| OkHttp + okhttp-sse | 4.12.0 | **Apache-2.0** |
| kotlinx-serialization-json | 1.7.3 | **Apache-2.0** |
| kotlinx-coroutines-android | 1.9.0 | **Apache-2.0** |
| Coil (coil-compose) | 2.7.0 | **Apache-2.0** |
| multiplatform-markdown-renderer (+ m3) — mikepenz | 0.33.0 | **Apache-2.0** |
| Reorderable (sh.calvin.reorderable) | 2.4.0 | **Apache-2.0** |
| ACRA (acra-core) | 5.12.0 | **Apache-2.0** |
| Shizuku API + provider (dev.rikka.shizuku) | 13.1.5 | **MIT** |
| Gradle Wrapper (`src/android/gradlew` start script and `src/android/gradle/wrapper/gradle-wrapper.jar`) | 8.11.1, generated unmodified by Gradle's `wrapper` task (build tooling, not shipped in the app) | **Apache-2.0** (Gradle, Inc.) |

Test-only dependencies: JUnit 4.13.2 (**EPL-1.0**), MockWebServer 4.12.0 (**Apache-2.0**), kotlinx-coroutines-test 1.9.0 (**Apache-2.0**), org.json 20231013 (**Public Domain / JSON License**).

## Bundled web/UI assets

| Asset | Location | License |
|---|---|---|
| KaTeX | Android `app/src/main/assets/katex/` | **MIT** |
| jieba dictionaries | iOS bundle / Android `assets/jieba/` | **MIT** (cppjieba distribution) |
| [Material Icons](https://github.com/google/material-design-icons) glyphs `mic`, `photo_camera`, `chat` and `check_circle` | Android `app/src/main/res/drawable/ic_shortcut_{voice,camera,new}_chat.xml` and `ic_notification_completed.xml` | **Apache-2.0** (Google) |
| cl100k_base BPE vocabulary ([tiktoken](https://github.com/openai/tiktoken)) | iOS `src/ios/Shared/cl100k_base.tiktoken`; copied into Android assets at build time | **MIT** (OpenAI tiktoken) |

## Removed / historical

- **swift-markdown-ui** (MIT) — formerly vendored under `deps/swift-markdown-ui`; no longer referenced by the Xcode project or imported by any source file, and is not part of the open-source tree.
