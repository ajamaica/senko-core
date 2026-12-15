#!/bin/sh
set -eu
ROOT=$(CDPATH= cd -- "$(dirname -- "$0")/../../../../../.." && pwd)
. "$ROOT/src/shared/core/images/bridge/scripts/env.sh"
: "${JAVA_HOME:?Set JAVA_HOME to a JDK 17 installation}"
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
BIN="$DEVELOPER_DIR/Toolchains/XcodeDefault.xctoolchain/usr/bin"
SDK="${SDKROOT:-$DEVELOPER_DIR/Platforms/MacOSX.platform/Developer/SDKs/MacOSX.sdk}"
OUT="$CARGO_TARGET_DIR/bridge-harness"
mkdir -p "$OUT/swift-cache"
CORE="$ROOT/src/android/app/src/main/java/com/usesenko/app/images/core"
INCLUDE="$ROOT/src/shared/core/include"
TESTS="$ROOT/src/shared/core/images/bridge/tests"
LIB="$CARGO_TARGET_DIR/debug/libsenko_core.a"
"$BIN/clang" -Wall -Wextra -Werror -dynamiclib -isysroot "$SDK" \
 -I"$JAVA_HOME/include" -I"$JAVA_HOME/include/darwin" -I"$INCLUDE" \
 "$CORE/photocraft_jni.c" "$ROOT/src/android/app/src/main/cpp/videos_jni.c" "$ROOT/src/android/app/src/main/cpp/core_jni.c" "$LIB" -framework Metal -framework QuartzCore -framework Foundation -framework CoreFoundation -framework CoreGraphics \
 -framework CoreText -framework Security -framework VideoToolbox -framework CoreMedia -framework CoreVideo -liconv -o "$OUT/libsenko_core_jni.dylib"
"$JAVA_HOME/bin/javac" -Xlint:all -Werror -d "$OUT/classes" "$CORE/PhotoCraftSession.java" "$TESTS/WrapperHarness.java" "$TESTS/CombinedHarness.java" "$ROOT/scripts/tests/filmcraft/NativeVideos.java"
for ORDER in images-first videos-first; do
 "$JAVA_HOME/bin/java" -Xcheck:jni -Djava.library.path="$OUT" -cp "$OUT/classes" CombinedHarness "$OUT/input.png" "$OUT/java.png" "$OUT" "$ORDER"
done
# Separate class loader/JVM injects a real result-constructor exception without
# test switches in the production JNI code or replacing the PhotoCraft engine.
"$JAVA_HOME/bin/javac" -Xlint:all -Werror -d "$OUT/failure-classes" \
 "$TESTS/jni_failure/com/usesenko/app/images/core/PhotoCraftSession.java"
"$JAVA_HOME/bin/java" -Xcheck:jni -Djava.library.path="$OUT" -cp "$OUT/failure-classes" \
 com.usesenko.app.images.core.PhotoCraftSession "$OUT/input.png"
"$BIN/swiftc" -sdk "$SDK" -swift-version 6 -module-cache-path "$OUT/swift-cache" -I "$INCLUDE" \
 "$ROOT/src/ios/Images/Core/PhotoCraftSession.swift" "$TESTS/WrapperHarness.swift" \
 "$LIB" -framework Metal -framework QuartzCore -framework Foundation -framework CoreFoundation -framework CoreGraphics -framework CoreText \
 -framework Security -framework VideoToolbox -framework CoreMedia -framework CoreVideo -liconv -o "$OUT/swift-harness"
"$OUT/swift-harness" "$OUT/input.png" "$OUT/swift.png"
for IMAGE in java swift; do
 cargo run --quiet --locked --manifest-path "$MANIFEST" -p senko-images-bridge --example fixture -- verify "$OUT/$IMAGE.png"
done
