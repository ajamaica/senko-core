#!/bin/sh
# Execute actual native boundaries on an explicitly selected, already booted device.
# Does not install SDKs, boot devices, change networking or build full Senko apps.
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../../.." && pwd)
. "$ROOT/src/shared/core/images/bridge/scripts/env.sh"
[ "$#" -eq 2 ] || { echo "Usage: $0 ios <simulator-udid> | android <adb-serial>" >&2; exit 1; }
PLATFORM=$1
DEVICE=$2
OUT="$CARGO_TARGET_DIR/bridge-harness"
INCLUDE="$ROOT/src/shared/core/include"
TESTS="$ROOT/src/shared/core/images/bridge/tests"
mkdir -p "$OUT"
cargo run --quiet --locked --manifest-path "$MANIFEST" -p senko-images-bridge --example fixture -- generate "$OUT/input.png"
case "$PLATFORM" in
 ios)
    export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
    BIN="$DEVELOPER_DIR/Toolchains/XcodeDefault.xctoolchain/usr/bin"
    SDK="${SENKO_IMAGES_SIM_SDK:-$DEVELOPER_DIR/Platforms/iPhoneSimulator.platform/Developer/SDKs/iPhoneSimulator.sdk}"
    LIBDIR="$CARGO_TARGET_DIR/aarch64-apple-ios-sim/${SENKO_IMAGES_PROFILE:-release}"
    export CFFIXED_USER_HOME="${CFFIXED_USER_HOME:-$CARGO_TARGET_DIR/xcode-home}"
    mkdir -p "$CFFIXED_USER_HOME" "$OUT/swift-sim-cache"
    "$BIN/swiftc" -sdk "$SDK" -target arm64-apple-ios27.0-simulator -swift-version 6 \
      -module-cache-path "$OUT/swift-sim-cache" -I "$INCLUDE" \
      "$ROOT/src/ios/Images/Core/PhotoCraftSession.swift" "$TESTS/WrapperHarness.swift" \
      "$LIBDIR/libsenko_core.a" -framework Metal -framework QuartzCore -framework Foundation -framework CoreFoundation -framework CoreGraphics \
      -framework CoreText -framework Security -framework VideoToolbox -framework CoreMedia -framework CoreVideo -liconv -o "$OUT/swift-simulator-harness"
    "$BIN/clang" -target arm64-apple-ios27.0-simulator -isysroot "$SDK" -std=c11 -Wall -Wextra -Werror \
      -I"$INCLUDE" "$TESTS/harness.c" "$LIBDIR/libsenko_core.a" \
      -framework Metal -framework QuartzCore -framework Foundation -framework CoreFoundation -framework CoreGraphics -framework CoreText -framework Security -framework VideoToolbox -framework CoreMedia -framework CoreVideo -liconv \
      -o "$LIBDIR/images-c-harness"
    # dyld_sim can stall before main when an executable lives on an external
    # build-cache volume. Stage only this run's binaries inside the selected
    # simulator's data folder; never change another device or its app data.
    SIM_DATA=$(/usr/bin/xcrun simctl getenv "$DEVICE" SIMULATOR_SHARED_RESOURCES_DIRECTORY)
    [ -d "$SIM_DATA" ] || { echo "Simulator data directory is unavailable" >&2; exit 1; }
    RUNTIME_DIR="$SIM_DATA/tmp/senko-images-bridge-$$"
    mkdir "$RUNTIME_DIR"
    trap 'rm -rf "$RUNTIME_DIR"' EXIT HUP INT TERM
    cp "$LIBDIR/images-c-harness" "$OUT/swift-simulator-harness" "$OUT/input.png" "$RUNTIME_DIR/"
    /usr/bin/xcrun simctl spawn "$DEVICE" "$RUNTIME_DIR/images-c-harness" "$RUNTIME_DIR/input.png" "$RUNTIME_DIR/ios-c.png"
    /usr/bin/xcrun simctl spawn "$DEVICE" "$RUNTIME_DIR/swift-simulator-harness" "$RUNTIME_DIR/input.png" "$RUNTIME_DIR/ios-swift.png"
    cp "$RUNTIME_DIR/ios-c.png" "$RUNTIME_DIR/ios-swift.png" "$OUT/"
    for IMAGE in ios-c ios-swift; do
      cargo run --quiet --locked --manifest-path "$MANIFEST" -p senko-images-bridge --example fixture -- verify "$OUT/$IMAGE.png"
    done
    ;;
 android)
    : "${ANDROID_HOME:?Set ANDROID_HOME to an SDK with platform 36 and build tools 36.0.0}"
    : "${JAVA_HOME:?Set JAVA_HOME to a JDK 17 installation}"
    ADB="${ADB:-$ANDROID_HOME/platform-tools/adb}"
    D8="${D8:-$ANDROID_HOME/build-tools/36.0.0/d8}"
    LIBDIR="$CARGO_TARGET_DIR/aarch64-linux-android/release"
    [ "$("$ADB" -s "$DEVICE" shell getprop sys.boot_completed | tr -d '\r')" = 1 ]
    [ "$("$ADB" -s "$DEVICE" shell getprop ro.product.cpu.abi | tr -d '\r')" = arm64-v8a ]
    CORE="$ROOT/src/android/app/src/main/java/com/usesenko/app/images/core"
    mkdir -p "$OUT/android-classes" "$OUT/android-failure-classes" "$OUT/android-dex" "$OUT/android-failure-dex"
    "$JAVA_HOME/bin/javac" -Xlint:all -Werror -d "$OUT/android-classes" "$CORE/PhotoCraftSession.java" "$TESTS/WrapperHarness.java" "$TESTS/CombinedHarness.java" "$ROOT/scripts/tests/filmcraft/NativeVideos.java"
    "$JAVA_HOME/bin/javac" -Xlint:all -Werror -d "$OUT/android-failure-classes" "$TESTS/jni_failure/com/usesenko/app/images/core/PhotoCraftSession.java"
    "$JAVA_HOME/bin/jar" --create --file "$OUT/android-classes.jar" -C "$OUT/android-classes" .
    "$JAVA_HOME/bin/jar" --create --file "$OUT/android-failure-classes.jar" -C "$OUT/android-failure-classes" .
    "$D8" --lib "$ANDROID_HOME/platforms/android-36/android.jar" --min-api 26 --output "$OUT/android-dex" "$OUT/android-classes.jar"
    "$D8" --lib "$ANDROID_HOME/platforms/android-36/android.jar" --min-api 26 --output "$OUT/android-failure-dex" "$OUT/android-failure-classes.jar"
    : "${ANDROID_NDK_HOME:?Set ANDROID_NDK_HOME to NDK 28.0.12433566}"
    case "$(uname -s)" in Darwin) HOST_TAG=darwin-x86_64 ;; Linux) HOST_TAG=linux-x86_64 ;; esac
    "$ANDROID_NDK_HOME/toolchains/llvm/prebuilt/$HOST_TAG/bin/aarch64-linux-android26-clang" \
      -std=c11 -Wall -Wextra -Werror -Wl,-z,max-page-size=16384 -I"$INCLUDE" \
      "$TESTS/harness.c" "$LIBDIR/libsenko_core.a" -landroid -lmediandk -ldl -lm -llog -o "$LIBDIR/images-c-harness"
    REMOTE="/data/local/tmp/senko-images-bridge-$$"
    trap '"$ADB" -s "$DEVICE" shell rm -rf "$REMOTE" >/dev/null 2>&1 || true' EXIT
    "$ADB" -s "$DEVICE" shell mkdir "$REMOTE"
    "$ADB" -s "$DEVICE" push "$LIBDIR/images-c-harness" "$LIBDIR/libsenko_core_jni.so" "$OUT/input.png" "$REMOTE/"
    "$ADB" -s "$DEVICE" push "$OUT/android-dex/classes.dex" "$REMOTE/wrapper.dex"
    "$ADB" -s "$DEVICE" push "$OUT/android-failure-dex/classes.dex" "$REMOTE/failure.dex"
    "$ADB" -s "$DEVICE" shell "chmod 755 $REMOTE/images-c-harness; $REMOTE/images-c-harness $REMOTE/input.png $REMOTE/c.png"
    for ORDER in images-first videos-first; do
      "$ADB" -s "$DEVICE" shell "CLASSPATH=$REMOTE/wrapper.dex app_process -Djava.library.path=$REMOTE /system/bin CombinedHarness $REMOTE/input.png $REMOTE/jni.png $REMOTE $ORDER"
    done
    "$ADB" -s "$DEVICE" shell "CLASSPATH=$REMOTE/failure.dex app_process -Djava.library.path=$REMOTE /system/bin com.usesenko.app.images.core.PhotoCraftSession $REMOTE/input.png"
    for IMAGE in c jni; do
      "$ADB" -s "$DEVICE" pull "$REMOTE/$IMAGE.png" "$OUT/android-$IMAGE.png"
      cargo run --quiet --locked --manifest-path "$MANIFEST" -p senko-images-bridge --example fixture -- verify "$OUT/android-$IMAGE.png"
    done
    ;;
 *) echo "Unknown platform: $PLATFORM" >&2; exit 1 ;;
esac
