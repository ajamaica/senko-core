# Images bridge in Senko core

`senko-images-bridge` is an `rlib` workspace member. The default `images` feature
of `senko-core` re-exports `si_call`; apps and harnesses link the same umbrella
library. PhotoCraft v0.7.0 is pinned to
`fd351918e52f31df3f692a063c5db959bc5c9365` in the shared lockfile.

Include [senko_images.h](../../include/senko_images.h), or import the SenkoImages
Clang module from [the common module map](../../include/module.modulemap).
The bytes-only ABI is version 1, on 64-bit platforms. The header documents every
action and payload. No host filesystem path enters the Rust boundary.

| Actions | Behavior |
| --- | --- |
| Import / open / create | Allocate a document handle at revision 1 |
| Preview / project preview | Render the current canvas or clean containing image |
| Stage preview / layer thumbnail / layer preview | Render staged steps, one layer, or one layer's thumbnail with adjustment/filter steps, read-only |
| Inspect / inspect contents / commands | Return document, nested Smart Object or command JSON |
| Run / edit / place image | Run real engine commands with revision validation |
| Prepare edit / prepare place | Return staged native bytes without changing live state |
| Commit edit / cancel edit | Commit one undo step after persistence, or discard staging |
| Commit steps | Run several steps as one undo step under a caller-given History label |
| Save / export / export as | Return native project or encoded image bytes |
| Close / release | Release a session or owned output buffer |

All calls share one mutex. Mutations validate revision while holding that mutex;
closing cannot race an edit. IDs are checked, monotonic and never reused in a
process. Reopen gives a new handle even though its revision starts at 1.

Returned bytes are immutable until release. Copy them before releasing; never
free the pointer directly or race release with a reader. Successful save buffers
survive session closure. Failure status is authoritative; error text may be
absent at capacity. The boundary catches unwinding panics, but cannot recover
allocation aborts, hardware faults or invalid foreign pointers.

Limits: four sessions, 64 output buffers, 256 MiB retained output bytes, 128 MiB
input files, 1 MiB command JSON, 24 million pixels and 16,384 pixels per side.
Import also bounds decoded structures and blobs before calling upstream codecs.
These are accepted-input limits, not a process-memory guarantee.

The production [Swift wrapper](../../../../ios/Images/Core/PhotoCraftSession.swift)
and [Java/JNI wrapper](../../../../android/app/src/main/java/com/usesenko/app/images/core/PhotoCraftSession.java)
copy and release outputs on success and error. Java result-construction failures
close newly allocated sessions. Native coordinators schedule work off the UI
thread, provide atomic persistence and enforce permissions and stale identities.
Android loads `senko_core_jni`; `core_jni.c` initializes the shared Rayon pool once.

From the repository root, with Rust 1.95.0 and the appropriate platform tools:

```sh
sh scripts/tests/test_senko_core_rust.sh
sh scripts/tests/test_images_bridge.sh
sh src/shared/core/images/bridge/scripts/test_wrappers.sh
sh deps/build_senko_core_ios.sh aarch64-apple-ios-sim
sh deps/build_senko_core_ios.sh aarch64-apple-ios
sh deps/build_senko_core_android.sh aarch64-linux-android
sh src/shared/core/images/bridge/scripts/test_mobile.sh ios <booted-simulator-udid>
sh src/shared/core/images/bridge/scripts/test_mobile.sh android <booted-arm64-serial>
```

Set `CARGO_HOME`, `RUSTUP_HOME`, `CARGO_TARGET_DIR`, `JAVA_HOME`, `ANDROID_HOME`
and `ANDROID_NDK_HOME` for your installed tools. Scripts use the shared workspace,
locked dependencies, bounded build parallelism and no external craft-fonts path.
Build outputs stay outside source control. Android artifacts have 16 KiB LOAD
alignment; x86_64 is a link probe outside the app's arm64 ABI filter.

C, Swift and JNI roundtrips independently verify exported PNG pixels. Combined
JNI tests load Videos before Images and Images before Videos in the same process.
App validation records (in git history)
cover installed apps, tests and the unsigned iPhone Release archive.
The [historical boundary verification](docs/verification.md) records the original
foundation checks; its standalone build details predate the core migration.

Pinned upstream, font and dictionary notices and every transitive crate's texts are in the one
license file both apps bundle for the Rust core, `senko-core-licenses.txt`. Regenerate with
`python3 src/shared/core/scripts/licenses.py`; check with `scripts/tests/test_senko_core_licenses.sh`.
