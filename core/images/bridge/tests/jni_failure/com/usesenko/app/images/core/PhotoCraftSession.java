package com.usesenko.app.images.core;

import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;

/** Test-only class loaded in a separate JVM to exercise failed JNI result construction. */
public final class PhotoCraftSession {
    static { System.loadLibrary("senko_core_jni"); }
    private static boolean rejectOutput = true;
    private static native Output nativeCall(int action, long id, long revision, byte[] input);

    public static final class Output {
        public final int status, width, height;
        public final long session, revision;
        public final byte[] bytes;

        public Output(int status, int width, int height, long session, long revision, byte[] bytes) {
            if (rejectOutput) throw new IllegalStateException("Test rejects JNI result construction");
            this.status = status;
            this.width = width;
            this.height = height;
            this.session = session;
            this.revision = revision;
            this.bytes = bytes;
        }
    }

    public static void main(String[] args) throws Exception {
        byte[] input = Files.readAllBytes(Path.of(args[0]));
        for (int attempt = 0; attempt < 4; attempt++) {
            boolean rejected = false;
            try {
                nativeCall(1, 0, 0, input);
            } catch (IllegalStateException expected) {
                rejected = true;
            }
            if (!rejected) throw new AssertionError("Expected result-constructor exception");
        }
        rejectOutput = false;
        Output opened = nativeCall(1, 0, 0, input);
        if (opened.status != 0 || opened.session == 0) {
            throw new AssertionError("Failed result construction leaked native sessions: status=" + opened.status);
        }
        Output preview = nativeCall(4, opened.session, 0, null);
        byte[] expected = {(byte)255, 0, 0, (byte)255, 0, (byte)255, 0, (byte)255};
        if (preview.status != 0 || preview.width != 2 || preview.height != 1
                || !Arrays.equals(preview.bytes, expected)) {
            throw new AssertionError("Fresh native session did not render the real fixture");
        }
        byte[] saved = nativeCall(5, opened.session, 0, null).bytes;
        rejectOutput = true;
        for (int attempt = 0; attempt < 4; attempt++) {
            boolean rejected = false;
            try {
                nativeCall(2, 0, 0, saved);
            } catch (IllegalStateException expectedException) {
                rejected = true;
            }
            if (!rejected) throw new AssertionError("Expected native-open result-constructor exception");
        }
        rejectOutput = false;
        Output reopened = nativeCall(2, 0, 0, saved);
        if (reopened.status != 0 || reopened.session == 0 || reopened.session == opened.session) {
            throw new AssertionError("Failed native-open result construction leaked sessions");
        }
        if (nativeCall(7, reopened.session, 0, null).status != 0
                || nativeCall(7, opened.session, 0, null).status != 0) {
            throw new AssertionError("Fresh native sessions did not close");
        }
        System.out.println("JNI failed-result cleanup PASS: import/open constructor exceptions preserve native session capacity");
    }
}
