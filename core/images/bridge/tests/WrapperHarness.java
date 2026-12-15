import com.usesenko.app.images.core.PhotoCraftSession;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.Arrays;
public class WrapperHarness {
    public static void main(String[] args) throws Exception {
        byte[] saved;
        try (PhotoCraftSession s = new PhotoCraftSession(Files.readAllBytes(Path.of(args[0])), false)) {
            s.apply("{\"op\":\"invert\"}", 1);
            PhotoCraftSession.Output p = s.preview();
            if (p.width != 2 || p.height != 1 || p.revision != 2 ||
                !Arrays.equals(p.bytes, new byte[]{0,-1,-1,-1,-1,0,-1,-1})) throw new AssertionError();
            try { s.apply("{\"op\":\"invert\"}", 1); throw new AssertionError(); }
            catch (PhotoCraftSession.BridgeException e) { if (e.status != 3) throw e; }
            saved = s.saveNative().bytes;
        }
        try (PhotoCraftSession s = new PhotoCraftSession(saved, true)) {
            if (s.preview().revision != 1) throw new AssertionError();
            Files.write(Path.of(args[1]), s.exportPNG().bytes);
        }
        System.out.println("Java/JNI PASS: real pixels, stale revision, native reopen, close");
    }
}
