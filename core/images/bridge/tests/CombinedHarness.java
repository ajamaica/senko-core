import com.usesenko.app.videos.NativeVideos;

/** Both production JNI entry points load one library in the same process. */
public class CombinedHarness {
    public static void main(String[] args) throws Exception {
        if (args[3].equals("videos-first")) NativeVideos.main(new String[]{args[2]});
        WrapperHarness.main(new String[]{args[0], args[1]});
        if (!args[3].equals("videos-first")) NativeVideos.main(new String[]{args[2]});
        WrapperHarness.main(new String[]{args[0], args[1]});
        System.out.println("Shared JNI PASS: Images and Videos, " + args[3]);
    }
}
