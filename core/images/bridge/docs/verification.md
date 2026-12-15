> Historical standalone boundary evidence. For the current shared-core app
> results, see the app tests under `src/ios/SenkoTests` and `src/android/app/src/test`.

# Verification — 2026-10-11

Host: macOS arm64, scoped Rust/Cargo 1.95.0, Xcode 27.0/SDK 27.0, JDK 17.
Android NDK 28.0.12433566, API 26. No upstream source or adapter changes.

## RED before implementation

With src/lib.rs containing only a comment, after offline lockfile generation:

~~~sh
cargo build --locked --manifest-path src/shared/images/bridge/Cargo.toml
clang -Isrc/shared/images/bridge/include \
  src/shared/images/bridge/tests/harness.c \
  "$CARGO_TARGET_DIR/debug/libsenko_images_bridge.a" -o /tmp/senko-images-red
cargo test --locked --manifest-path src/shared/images/bridge/Cargo.toml
~~~

C link failed: Undefined symbols for architecture arm64: "_si_call".
Rust failed E0432: no si_call in the root. The C roundtrip/error harness and
initial Rust pointer-contract test existed before the implementation.

## GREEN

scripts/tests/test_images_bridge.sh executes these exact Rust checks:

~~~sh
cargo test --locked --manifest-path src/shared/images/engine/Cargo.toml
cargo test --locked --manifest-path src/shared/images/bridge/Cargo.toml
cargo fmt --check --manifest-path src/shared/images/bridge/Cargo.toml
cargo clippy --locked --no-deps --all-targets \
  --manifest-path src/shared/images/bridge/Cargo.toml -- -D warnings
cargo build --locked --manifest-path src/shared/images/bridge/Cargo.toml
~~~

Results: all 10 existing engine integration tests; 2 bridge unit tests and
2 bridge integration tests passed; zero failed/ignored. Formatting and Clippy
passed. Unit tests cover checked ID exhaustion, bounded buffers/byte counts and
panic conversion. Integration tests cover pointer/length contracts, error-buffer
release and competing same-revision mutations (one winner, three stale errors).

The script compiles a real C11 executable against the static library with
-Wall -Wextra -Werror, generates a tiny PNG using an independent PNG encoder,
executes the harness, then independently decodes its exported PNG. Output:

~~~text
C ABI PASS: pixels, revisions, undo/redo, native reopen, stale identity, errors, checked releases, resource caps
Independent PNG decoder PASS: 2x1 exact inverted pixels
~~~

The C harness imports, inverts, verifies RGBA/dimensions/revisions, undoes/redoes,
saves native bytes, destroys, reopens into a different session with revision 1,
rejects the closed session's edit, edits the reopened native project twice and
exports. It also checks unsupported ops, stale revisions, unknown/repeated
close, invalid/null/oversized lengths, error-buffer releases, double releases,
4-session and 64-buffer caps, then frees every successful resource.

src/shared/images/bridge/scripts/test_wrappers.sh compiles the actual Swift 6
wrapper and JNI C/Java wrapper against the built library and runs both. Java uses
-Xcheck:jni; native compilation and javac use warnings as errors. Both export
PNGs are independently decoded:

~~~text
Java/JNI PASS: real pixels, stale revision, native reopen, close
Swift PASS: real pixels, stale revision, native reopen, close
Independent PNG decoder PASS: 2x1 exact inverted pixels
Independent PNG decoder PASS: 2x1 exact inverted pixels
~~~

All host checks and wrappers repeated with CARGO_NET_OFFLINE=true after caching.
Attempted stronger OS-level network denial with
sandbox-exec -p '(version 1) (allow default) (deny network*)' /usr/bin/true;
the environment rejected nested sandbox creation: sandbox_apply: Operation not
permitted. Therefore dependency-offline execution is proved; an OS-enforced
all-network-disabled run remains for parent verification.

## Mobile compilation/linkage

Executed all four build commands in README, including again with
CARGO_NET_OFFLINE=true. The scripts link actual C harness executables; the
Android script also links JNI shared libraries with no unresolved non-system
references. Swift 6 wrapper modules compile for both iOS targets.

| Target | Verified metadata |
| --- | --- |
| aarch64-apple-ios | Mach-O arm64 executable, platform IOS, minOS/SDK 27.0 |
| aarch64-apple-ios-sim | Mach-O arm64 executable, platform IOSSIMULATOR, minOS/SDK 27.0 |
| aarch64-linux-android | ELF64 AArch64 .so, LOAD alignment 0x4000 |
| x86_64-linux-android | ELF64 X86-64 .so, LOAD alignment 0x4000 |

Both Android .so files depend on libc.so, libdl.so, libm.so and liblog.so.
Builds retained over 15 GiB free disk space. Outputs are development artifacts.
x86_64 is outside the current app ABI filter and is not an app-support claim.

## Independent parent validation

The parent reran the complete bridge harness, all 14 Rust tests, host wrappers
and all four native build scripts with `CARGO_NET_OFFLINE=true`. All passed.

Review found that successful JNI import/open could orphan a native session if
Java result construction failed. A separate test-only class, loaded in its own
JVM/ART process against the production JNI, throws from the real Output
constructor. Before the fix, four failures exhausted session capacity and the
next import returned status 4. After closing newly created sessions on all
failed result-construction paths, both import and native reopen regressions pass.
The pending Java exception remains intact; no production test switch was added.
Focused independent re-review approved the bounded bridge slice.

The parent compiled and executed the real Swift wrapper on the iOS 27 simulator,
and ran the Android wrapper through ART/app_process on an arm64 Android 36 AOSP
emulator. The C harness executed on both. Commands, with scoped toolchain/cache
environment from README and explicitly discovered booted devices:

~~~sh
src/shared/images/bridge/scripts/test_mobile.sh ios <simulator-udid>
src/shared/images/bridge/scripts/test_mobile.sh android <adb-serial>
~~~

Actual iOS output:

~~~text
C ABI PASS: pixels, revisions, undo/redo, native reopen, stale identity, errors, checked releases, resource caps
Swift PASS: real pixels, stale revision, native reopen, close
Independent PNG decoder PASS: 2x1 exact inverted pixels
Independent PNG decoder PASS: 2x1 exact inverted pixels
~~~

Actual Android output, omitting push/pull progress:

~~~text
C ABI PASS: pixels, revisions, undo/redo, native reopen, stale identity, errors, checked releases, resource caps
Java/JNI PASS: real pixels, stale revision, native reopen, close
JNI failed-result cleanup PASS: import/open constructor exceptions preserve native session capacity
Independent PNG decoder PASS: 2x1 exact inverted pixels
Independent PNG decoder PASS: 2x1 exact inverted pixels
~~~

Android repeated these checks in airplane mode: settings read back 1 before the
run and 0 after disabling it. This proves airplane-mode execution of standalone
boundaries, not OS-enforced denial of every network interface or full app UI QA.
No iOS airplane-mode evidence is claimed.

Full Senko app packaging/linking, UI, production thread/memory budgets, 16 KiB
runtime, physical devices, release builds and redistribution notices remain
integration gates. These harnesses are not packaged Senko app-sandbox tests.
