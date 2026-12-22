# Senko Videos

Native SwiftUI and Compose editors backed by the same FilmCraft Rust engine.
FilmCraft is pinned to `0800a8b0aa4a703ba42172f415b45a61f8d8a5e1` (0.6.0).
Desktop egui is excluded. `senko-videos` is a member of the senko-core workspace
(`src/shared/core`): it shares that workspace's `Cargo.lock`, Rust 1.95.0 and
release profile, and links into `libsenko_core`, the one Rust library each app
ships (`senko-core` re-exports `sv_call` and the transfer controls). It does not depend on the unmerged
PhotoCraft port.

## Delivered behavior

Home → Videos opens an on-device project library. Both apps create named
landscape/portrait/square 1080p sequences at 24/30/60 fps, import through system
Photos or Files pickers,
place media, preview and step frames, select/trim/move/split/delete clips,
undo/redo, add colour clips/titles, edit effects/colour/keyframes and audio gain,
and export/share with progress and cancellation. Both support fit-to-frame,
timeline zoom buttons/pinch and clip dragging (hold first on Android).
Projects can be shared with their media and imported from Files.
The library shows sequence durations and versioned 160-pixel preview thumbnails.
Native mask controls create ellipse/rectangle/polygon/Bézier masks, edit vertices
and handles, feather/opacity/expansion/combine modes and keyframe mask paths.
The audio mixer exposes named tracks/master/submixes, volume, pan, mute/solo,
routing and automation mode. Lane automation remains available through tools.
Senko's `senko-videos` agent command reads, creates, edits, packages and exports
the same projects, with an explicit Videos permission and stale-version checks.
Wide screens use media/monitor/inspector columns. Typed command forms expose
supported editing tools and dedicated effect controls use engine defaults/types.
Unsupported host/device commands have an explicit reason in the catalogue.

Rust owns edits, history, precise integer ticks, rendering, codecs and DSP.
Swift and Kotlin own presentation, picker permissions, streaming copies and
share flows and the playback hosts (audio output and display). Playback streams
composited frames from the engine's own player; see Playback below.

## Playback

**Player** (`src/player.rs`, `src/player_audio.rs`, `src/playback_cache.rs`).
`SV_PLAY` starts a player at a frame. It snapshots the project (an `Arc` of the
project, a media-pool provider and the sequence id), so edits never reach a
running player; hosts stop it and start a new one. Worker threads render
composited frames ahead of the clock, outside the registry lock, with the CPU or
GPU renderer. Frames are opaque RGBA8 at a long edge of 640 px.

- **Start and stalls.** The player reports Preparing with progress until
  `START_AHEAD_S` (1 s) of frames is ready, then Playing. If it runs dry it
  reports Stalled and resumes on its own once 1 s is ready again.
- **Lower resolution.** A waiting player that stays below 0.9× real time for 2 s
  steps down to 480 and then 360 px.
- **Clock.** Audio is the master clock: every sample `sv_play_audio` hands out
  advances it. A sequence without audio plays silence at the same speed.
- **Cache.** Frames go into one process-wide cache of 128 MiB. Keys are the
  render-bar segment hash, the offset in the segment, the edge, and the
  workspace and its media epoch. A new player or a later revision reuses every
  frame whose segment did not change. The `KEEP_BEHIND` (16) frames just behind a running
  player's clock are kept too, because hosts show the frame being heard. Host op `readyRanges` lists the cached runs
  for the ruler. `sv_play_clear_cache` empties the cache on memory warnings,
  the media of native export runs in progress (see below), and the timeline's
  filmstrip tiles with the media pool they decode from.
- **Limits.** At most 2 players run per process. `stop` waits up to about 150 ms
  for the workers, then leaves them to finish their frame.

**C ABI** (`include/senko_videos.h`). This section covers the calls; the threading
rules are in the header.

| Call | Purpose |
| --- | --- |
| `sv_call(21, session, revision, {"frame","maxEdge","gpu"})` | Starts a player and stops the session's earlier one. Replies `{"player","width","height","sampleRate","channels":2,"rateNum","rateDen","startFrame"}`. |
| `sv_play_audio` | Interleaved stereo f32. The audio thread calls it; it never blocks or allocates. |
| `sv_play_video` | Copies the frame at the clock into a buffer sized from the reply. Called on the display thread. |
| `sv_play_video_at` | The same for a frame the host asks for (its audible clock), clamped to the clock. Android uses it. |
| `sv_play_status` | Wait-free 48-byte `SvPlayStatus`: state, progress, ready run, clock frame, render rate, size and edge. |
| `sv_play_stop` / `sv_play_clear_cache` | Called from non-real-time threads. |

Player ids are never reused. A stopped or unknown id answers -1 or silence.
Android's JNI wrappers (`NativeVideos.play*`) take direct `ByteBuffer`s.

**Hosts.** iOS `Videos/Core/VideoPlayback.swift` uses an `AVAudioSourceNode`
and a `CADisplayLink`. Android `videos/VideoPlayback.kt` uses an `AudioTrack`
writer thread and a `Choreographer`. Both show the frame that is audible after
the output latency. If no audio output is available, they use a timer clock.

The AudioTrack takes samples in bursts (about 70 ms on the emulator), so the
engine clock moves in steps. On every vsync, Android works out the frame being
heard and copies it with `sv_play_video_at`:

- It extrapolates the AudioTrack timestamp with monotonic time and re-anchors
  on each new report.
- It subtracts the silence the clock does not count. The writer narrows this
  down from the clock after every chunk.
- The shown clock never goes back and never passes the engine clock.

**Hardware decoding** (`src/hwdec`). `hwdec::register()` runs when a workspace
opens. It puts a decoder factory in front of FilmCraft's decoders
(`filmcraft_codecs::register_video_decoder`). Containers keep FilmCraft's
demuxing and GOP handling; only the codec is swapped.

- **Which streams.** VideoToolbox on iOS and macOS, MediaCodec (NDK
  `AMediaCodec`) on Android, for H.264 and HEVC streams the platform accepts.
  Everything else goes to FilmCraft's software decoders.
- **Fallback.** Each platform decoder is wrapped in `FallbackDecoder`, adapted
  from FilmCraft's `HybridDecoder`. It keeps a replay log from the last IRAP
  (on phones: 32 MiB per decoder, 96 MiB per process). On a decoder error or an in-band
  parameter-set change, it replays the log through FilmCraft's software decoder.
- **Software platform decoders are declined.** This covers VideoToolbox's
  software decoder on the iOS simulator and MediaCodec's `c2.android.*`,
  `OMX.google.*` and `c2.goldfish.*` codecs. They measured slower than
  FilmCraft's decoder on the simulator and emulator.
- **Playback only; exports decode in software.** `Workspace::export` (action 8)
  runs FilmCraft's export on its own thread, and `raw_frame` (action 18, the
  native export loops) renders frames. Both use a media pool of their own
  (`src/export_media.rs`), so they never share playback's sources, decoders or
  decoded frames. Each frame request runs inside `hwdec::software_only`, a
  thread-local scope that the factory checks. The decoders an export creates are
  FilmCraft's software ones on any thread, the export job's or a rayon worker's.
  A player running at the same time keeps the hardware decoders.
  `hwdec::export_software_streams()` counts the streams left to software this
  way (`tests/hwdec.rs`: `export_decodes_in_software`,
  `native_export_frames_decode_in_software`,
  `player_keeps_hardware_during_an_export`).
  A native export run has its own pool: host op `renderInfo` starts the run
  and `renderEnd` ends it (both hosts call it however the run ends, and it
  works with a stale revision, as after a run failed on a project change); either drops the
  pool, with its decoded stills and whole WAV/MP3 files, and memory warnings
  empty it mid-run. Like engine exports, native runs read full-resolution
  media, never proxies (`native_export_media_lives_for_one_run`,
  `native_export_ignores_proxies`).
- **Host ops.** `hwDecoding` switches the process-wide setting (default on) and
  reopens sources. `gpu` reports `"hw":{frames,sessions,declined,fallbacks,software,softwareFrames}`.
  `hwDecodingTest` is for device tests only: `missingCodec` and the
  `softwareCodecs` override. `historyLimitTest` (`{"limit":1-50}`) is for device
  tests only too: it lowers the undo history's step limit and trims History to it
  now (no revision, save or `serial` change), so Ask's squash at a trimmed mark can
  be tested in a few steps.

**Benchmark gate.** `SenkoTests/VideosPlaybackBenchmarkTests` (iOS) and the
instrumented `VideosPlaybackBenchmarkTest` (Android) build a light 1080p30 H.264
project: three 4 s clips, a title and two 1 s cross dissolves. Each test presses
Play and prints
`VIDEOS_BENCH ttf_ms= fps= stalls= max_edge= renderer= hw_frames= load=`.
It asserts `ttf_ms ≤ 1000`, no stalls and at least 24 fps delivered. The tests
run only with `SENKO_VIDEOS_BENCH=1`: on iOS through `TEST_RUNNER_SENKO_VIDEOS_BENCH=1`,
on Android as an instrumentation argument (plus `softwareCodecs=true` and
`hostLoad=<uptime 1-min>`). CI skips them.

## Boundaries and persistence

`src/lib.rs` exposes the 64-bit C ABI in `src/shared/core/include/senko_videos.h`
(module `SenkoVideos` in that folder's module map):

| Action | Operation |
| --- | --- |
| 1 / 2 | Create / open managed project |
| 3 / 4 | Inspect / command metadata and enablement |
| 5 | Execute project edit with expected revision |
| 6 | PNG preview with optional GPU acceleration (maximum 640 pixels per side) |
| 7 | Import a file already copied into managed assets |
| 8 / 9 / 12 | Export / poll jobs / cancel |
| 10 / 11 / 13 | Close session / release returned buffer / save |
| 14 / 15 | Package project with media / open a copied project bundle |
| 16 | Native-host-scoped agent command (managed library and UUID projects) |
| 17 | Managed relink/interchange, project rename (`{"op":"rename","name":…}`), title fonts (`{"op":"fonts"}`), scopes/waveforms, camera inspection, keyframe curves/edits, on-preview handle geometry (`{"op":"overlays","time":ticks?}`: read-only item quads, matrices and motion paths in sequence pixels; `locked` pinned/rolling layers, `adjustment` clips), the History and Ask Senko ops (`historyJump`, `historyMark`, `historySquash`, `historyUnmark`, `batch`; see [History and Ask Senko host ops](#history-and-ask-senko-host-ops-action-17); none of them agent commands), and codec metadata |
| 18 / 19 | Revision-checked raw video / PCM audio blocks for native codecs and speech |
| 20 | Bounded camera-angle PNG preview |
| 21 | Start a streaming player (see Playback) |

Every returned buffer, including errors, must be copied and released. Native
owners serialize calls on a worker. Handles are never pointers. The registry
limits sessions and outstanding buffers, reserves reply capacity before edits,
and rejects stale revisions. On Android, `libsenko_core_jni.so` exports only the
engines' JNI entry points (the build script fails on any other export), so Rust
symbols never collide with other native libraries; JNI/Java classes are kept for R8.

### History and Ask Senko host ops (action 17)

The editors' History list, the "Updated by Senko" banner's run Undo, an effect form's Apply and Ask Senko use these.
They are host-only: they are not in `commands()`, and agents can't send them (an agent `batch` refuses `history.*`). Each
one runs at the host's expected revision and refuses a stale one ("This project changed…"), except `historyUnmark`.

| Op | Request → reply | Rules |
| --- | --- | --- |
| `historyJump` | `{"op":"historyJump","index":n}` → snapshot | Walks undo or redo as many times as needed, with one revision and one save. Row 0 is the base, and row `k` is after `past[k-1]`. Rows past `past.len()` are the redo steps. The current row, or one out of range, is an error. |
| `historyMark` | `{"op":"historyMark"}` → `{"marked":true}` | Remembers the project and `past.len()`. A second mark replaces the first. An undo, redo or jump that goes below the mark clears it. |
| `historySquash` | `{"op":"historySquash","label":"Senko Edit"}` → `{"squashed":true,"revision":r,…snapshot}` or `{"squashed":false,"revision":r,…}` | Folds every step since the mark into one step with that label (default "Senko Edit"), with one revision and one save. If nothing was pushed since the mark, or all of it was undone, the reply is `squashed:false` with the current `revision`, and the revision doesn't change. If steps were pushed but cancel out (the project equals the marked one again, by value), they are dropped and redo is cleared, with one revision and one save: the reply is `squashed:false` with the new `revision` and the snapshot, and no empty step is left. The marked project is found wherever the limit's trim moved it, so a full History still squashes. A mark that was trimmed out completely, or lost to an undo or jump below it, is an error, and History is unchanged. A squash always uses up the mark. |
| `historyUnmark` | `{"op":"historyUnmark"}` → `{}` | Drops the mark at any revision, and never fails, so a host's way out always works. |
| `batch` | `{"op":"batch","label":str,"commands":[{"id","params"}…]}` → snapshot with `output` `{outputs:[…],changed}` | Takes 1–100 commands, with the same commands and checks as `execute`, run against a backup. Any failure puts the backup back and fails with `Command index:i (id) failed: …` (match `index:(\d+)`; the `(id)` is left out when the id is empty). Success is one History step named `label` (none when only editor state moved, or the commands cancel out and the project equals the one before by value: `changed:false`), with one revision and one save. `senko.*`, `history.*`, `edit.undo` and `edit.redo` are refused. |
| `batch` with `"ask":true` | adds `"selection":[clip id…]` | Ask Senko's batches (`src/ask.rs`). `{"frame":n}` or `{"seconds":s}` stands for ticks wherever a value goes; a plain non-zero number shorter than one frame in a time field is refused, and so is a parameter the command doesn't document (the error names the ones it has). The batch starts with only the clips in `selection` selected, and the person's own selection comes back afterwards unless the batch made another one. |
| `askInspect` | `{"op":"askInspect","clip":id}` → the clip's frames, speed, gain and every effect with its current values; `{"op":"askInspect","effect":id}` → the effect's parameters, ranges and choices | Reads only: no revision and no History step. |
| `historyLimitTest` | `{"op":"historyLimitTest","limit":1-50}` | For device tests only (see Host ops above). |

The snapshot's `history` is `{past, redo, serial}`:

- `past` and `redo` are step labels, capped at 50 steps in the apps. Older steps are trimmed.
- `serial` grows by one on every History push: an edit, a batch step, a squash, or a background job's step (mask tracking, scene detection) when `poll_jobs` saves it. It never changes on an undo, a redo, a
  jump or the limit's trim, so it keeps changing once `past` is full.

The hosts use `serial` in two places:

- Ask Senko's foreign-writer fingerprint is `(serial, past.last)` with the `past` and `redo` counts (an undo, redo or jump never moves `serial`).
- The banner counts an agent run by its `serial` pushes.

`inPoint` and `outPoint` feed the in/out marks.

How the apps use these ops (see `docs/design/videos.md`, "Ask Senko (V5)"):

- An Ask request sends `historyMark` before its first change.
- It then sends one `batch` (label "Senko Edit") per tool call.
- On the way out it sends `historySquash`. If nothing changed, or another writer's step landed, it sends
  `historyUnmark` instead.
- An effect form's Apply is one `batch` labelled "Edit <effect>" (as FilmCraft labels one `effects.setParam`; "Apply <effect>" is adding the effect).
- The banner's Undo for an agent run is one `historyJump`.

`src/workspace.rs` provides a streaming Services reader limited to canonical
managed assets. The adapter checks dimensions/item counts and denies commands
that perform arbitrary host filesystem/device operations. Failed edits restore
project, view, history and revision; successful edits atomically save
`project.fcproj`. Assets have UUID-prefixed names with retained media extensions.
On disk, project media paths are relative to `assets/`; relocating the entire
project directory is supported. The JSON project alone does not embed media.

New JPEG imports respect EXIF rotation/mirroring through the shared
[image orientation API](https://docs.rs/image/0.25.10/image/enum.DynamicImage.html#method.apply_orientation).
Only the managed copy is prepared; the source in Photos/Files is preserved.
Oriented JPEGs are re-encoded once at quality 100, with ICC/EXIF metadata retained
and the orientation tag reset. Failed imports restore the copied file along
with project/history/revision. Upright JPEGs remain byte-for-byte unchanged.
Preparation is limited to 256 MiB decoded data and 64 MiB encoded data. Photos
imported before this fix need reimporting to correct their orientation.

Portable `.senkovideo.zip` bundles contain `project.fcproj` and flat `assets/`
files, including media not yet placed on the timeline. They exclude exports. The shared Rust importer validates and stages files before
opening a new project; it never overwrites an existing project. Stored ZIPs are
limited to 2 GiB and 10,000 media files. Links, nested asset folders, duplicate
entries, external paths, archive comments, ZIP64 and other compression methods
are rejected. Bundle generation streams files using the
[zip crate](https://docs.rs/zip/6.0.0/zip/), whose MIT notice ships in both apps.
Sharing needs additional free space for the bundle; importing needs space for
both the copied bundle and extracted assets. Imports, relinks and packaging stream
64 KiB blocks with byte progress and cancellation. Transfer controls use an
independent registry, so cancellation does not wait for the engine lock. Partial
files and unpublished bundle staging are removed on failure or cancellation.
iOS also reports/cancels the Photos provider's download Progress; Files errors
retain the project so the user can choose the source again.

Timeline zoom is bounded to a 24,000-point visible section. Long projects show
the frame range around the playhead rather than allocating an enormous native
view. Zooming and panning do not change project state. Android clip moves use a
long-press drag, following the native
[Compose gesture API](https://developer.android.com/develop/ui/compose/touch-input/pointer-input/understand-gestures).

## Build

Videos builds as part of `libsenko_core` (see `src/shared/core/README.md`):

- iOS: the Senko target's "Build Senko Core" phase runs
  `deps/build_senko_core_ios.sh`, which installs
  `deps/senko-core/{iphoneos,iphonesimulator}/libsenko_core.a` (arm64). The
  target links `-lsenko_core` and finds module `SenkoVideos` in
  `src/shared/core/include`.
- Android: Gradle's `buildCoreNative` task runs
  `deps/build_senko_core_android.sh aarch64-linux-android`, which links
  `libsenko_core.a` with `src/android/app/src/main/cpp/videos_jni.c` into
  `libsenko_core_jni.so` for arm64-v8a. `NativeVideos` loads `senko_core_jni`.
  `x86_64-linux-android` builds as a link probe and is never packaged.

Both scripts install Rust 1.95.0 and the target with `scripts/ci/install_rust.sh`
when they are missing, and run `deps/prepare_gridcraft_patched.sh` first (the
workspace resolves GridCraft too). Builds go to `deps/.cache/core-target`:

```sh
export CARGO_BUILD_JOBS=2
sh deps/build_senko_core_ios.sh aarch64-apple-ios-sim
ANDROID_NDK_HOME=~/Library/Android/sdk/ndk/28.0.12433566 sh deps/build_senko_core_android.sh
```

Use the normal Senko Xcode/Gradle build after configuring the existing app
integration dependencies. No marketing version or CI build-number changes are
required.

## Verification

The script uses Rust 1.95.0 and the workspace target directory. It tests
`senko-videos` with `senko-core` selected, so Videos builds with the features of
the library the apps link, and links the host harnesses against
`libsenko_core.a`. `scripts/tests/test_senko_core_rust.sh` also runs these
tests. On device: `SenkoTests/Videos/VideosEngineTests` (iOS) and the
instrumented `NativeVideosTest` (Android).

```sh
export CARGO_BUILD_JOBS=2 RAYON_NUM_THREADS=2
export JAVA_HOME=/path/to/jdk17   # a JDK with include/jni.h
export SENKO_FFPROBE=/path/to/ffprobe
export SENKO_FFMPEG=/path/to/ffmpeg
export FILMCRAFT_TEST_CACHE=/path/to/cache/native-tests
sh deps/prepare_gridcraft_patched.sh
cargo fetch --locked --manifest-path src/shared/core/Cargo.toml
bash scripts/tests/test_filmcraft_native.sh
```

Passed on 2026-10-11:

- Sixteen production Rust workflow tests: real editing/history, typed metadata,
  persistence/relocation, malformed input and rollback, buffer/session ownership,
  procedural previews, effects/title/keyframes, imported audio/video and exact
  frame-based move/trim/copy with history and save/reopen, and shared project
  presets with validated dimensions/frame rate, fit-to-frame pixels/history and
  portable project media/preview transfer with unsafe-input rejection, all eight
  EXIF orientations with ICC preservation and failed-photo-import rollback.
  Mask geometry also changes rendered pixels, survives undo/reopen and retains
  Bézier handles. Agent tests edit an open native session, reject stale versions
  and external paths, export/poll through the real engine and transfer an export
  session to the native editor. Failed agent creation removes partial projects.
- H.264 and 48 kHz WAV exports independently checked by ffprobe; exported H.264
  reimported, placed and decoded with expected pixels after project relocation.
  ProRes, Motion JPEG, DNxHR and GIF independently probed and decoded by FFmpeg
  with dimensions and expected image colours checked.
- Production Swift wrapper and production JNI implementation exercised by host
  harnesses with repeated success/error calls, preview, close/reopen and project
  packaging/import through the actual C ABI.
- `cargo fmt --check`, Clippy with warnings denied, shellcheck and diff checks.
- Physical-iOS ARM64 engine archive, full iOS simulator app and Android debug
  APK builds. Android JNI LOAD segments
  use 16 KiB alignment and only the intended JNI symbol is dynamically exported.
- After Videos joined senko-core (R1 Task 5b): the same sixteen workflow tests
  (with ffprobe and FFmpeg), both host harnesses against `libsenko_core.a`, the
  iOS simulator XCTest and the Android emulator instrumented test. The
  `libsenko_core_jni.so` LOAD segments keep 16 KiB alignment.

The earlier `scripts/probes/filmcraft` tests establish engine feasibility across
four target triples. They are separate from these production bridge tests.
Device testing uses dedicated Senko Videos QA devices. The emulator verified
project creation/reopening, colour-matte generation, timeline placement and CPU
preview. A native UI WAV export was independently checked as 5 seconds of
48 kHz stereo PCM. The iOS simulator verified Home → Videos, named project
creation, colour-matte generation/placement, rendered preview and reopening
after reinstalling the final build, plus the native editing-tools browser and parameter-form navigation. Simulator
accessibility automation timed out on deeper editor trees; screenshots provide
additional visual evidence. Both platforms also verified colour-matte form
defaults, inline invalid-number errors and disabled Apply, correction and saved
two-second mattes through the engine. The saved generator colour matches
`#C26742`. Both native Move/Trim forms saved a move to Video 2 at frame 12 and
trimmed the clip from 150 to 149 frames. Playhead and one-frame shortcuts updated
the visible fields. Android's Copy option created a distinct clip on Video 3 at
frame 30 while preserving the source. This leaves PhotoCraft devices and worktrees alone.
The preset/picker pass verified 1080 × 1080 at 24 fps on both native apps.
Android's system picker imported JPEG and H.264 fixtures into owned assets and
rendered the video on the timeline. The dedicated iOS picker device imported a
HEIC library sample as JPEG, placed it and rendered it; its staging directory was
removed. The square project also reopened after app reinstall. Simulator video
fixture injection stalled, so iOS Photos video selection and cloud downloads
still need physical-device verification.
The finishing pass verified both native fit-to-frame switches and 2× timeline
zoom against rendered previews and saved state. An Android long-press drag saved
the imported H.264 clip at frame 8. Native Android project sharing produced a
CRC-checked ZIP with both source assets; Files import reopened it as a new project,
preserved the complete project JSON and rendered the clip at frame 8. iOS project
sharing produced a CRC-checked ZIP with its JPEG and project, saved it through
the system Save to Files flow and imported it through the native Files picker.
The imported project JSON was identical and its fitted photo rendered correctly.
Archive tests also reject duplicate names, links,
bad checksums, oversized directory metadata, ZIP64 and missing media.
The final Photos pass reproduced EXIF orientation 3 on the system's HEIC-to-JPEG
sample and verified a fresh import writes orientation 1, preserves ICC/EXIF and
removes its preparation backup. The native timeline references the new managed
JPEG and its fitted preview is upright. Existing imported copies are preserved
and can be replaced by reimporting.
Build/test logs live in the session's external cache.
The agent/control pass also verifies native ellipse creation in both saved
projects and native library duration/thumbnail display. Android's actual native
offload endpoint shows the Videos Ask Once prompt over the editor, reads the
library and edits its open project's A1 strip to −6 dB with pan 25. A subsequent
agent selection changes the engine revision without changing the saved-file
hash; the final native editor refreshes on either signal and displays the clip
controls. Both app bundles contain the regenerated transitive inventory and
notice files. Tracking results are polled on the shared owner and saved atomically before native
callers observe completion; Undo and reopen retain the resulting mask paths.

## Mobile integrations and limits

The editing tools provide missing-media relinking, visible-range decoded
waveforms, histogram/waveform/parade/vectorscopes, interpolated keyframe graphs,
multicamera source creation and angle previews/cuts, and mask-tracking jobs.
Compound keyframe value/interpolation/time edits commit as one undo step.
Missing assets no longer prevent opening a project; managed path and fingerprint
checks still protect relinking. “Allow a different take” explicitly bypasses
fingerprint matching.

EDL, XML, FCPXML, OTIO, AAF and OMF timelines import/export through managed files.
Imported references become owned offline placeholders for relinking. Embedded
AAF/OMF audio is staged only inside managed assets. Conversion notes are shown in
the tools panel. Format differences can drop unsupported effects or metadata;
these formats do not promise lossless interchange.

Voice-over capture writes local mono PCM WAV and places it at the original
playhead on the first audio track. Leaving/backgrounding stops capture;
edits are disabled during recording. System speech recognition uses local
30-second source-audio sections, up to one hour per source. iOS requires installed
on-device speech support; Android requires API 33 and a compatible on-device
recognizer. Android 34 word timings are used when supplied; older providers yield
timed phrases. No cloud speech fallback or fabricated word times are used.
Transcripts can create real FilmCraft captions. Simulator speech availability
varies with installed language services.

Optional GPU compositing uses the pinned upstream renderer (Metal on Apple,
Vulkan/GLES on Android). Unsupported render plans use the reference CPU path.
Export can use native AVFoundation or MediaCodec AVC/AAC encoding. Native HEVC Main 10 delivery consumes PQ/BT.2020 half-float pictures;
Android additionally needs API 33 and a compatible P010 encoder. Unavailable HDR
encoding reports a capability error rather than exporting an SDR file as HDR.
Raw video replies are bounded to 64 MiB and audio to 4096 PCM frames; every block
checks the current revision and releases its returned native buffer.

The 693-command catalogue remains a structured interface to supported upstream
commands. Complex union fields and full desktop parity are outside these curated
mobile flows. Direct HEIC file import requires conversion to JPEG; iOS Photos
requests JPEG. Hardware-specific HDR/speech behavior, battery use and physical
device performance require release validation beyond simulator checks.

The iOS Photos importer requests JPEG images and compatible movie files with
[PhotosPicker](https://developer.apple.com/documentation/photosui/photospicker)
and copies the temporary provider file before returning from its transfer
callback. It removes that staging directory after the worker owns the asset or
reports an error. Android uses
[PickVisualMedia](https://developer.android.com/training/data-storage/shared/photo-picker)
and immediately copies the selected URI into the project. Both routes share the
same Rust probe/managed-asset path as Files import.

FilmCraft's notices, the OFL texts of the fonts it compiles in, and the license
texts of every crate Videos pulls in are part of the one license file each app
bundles for Senko's Rust core, `senko-core-licenses.txt` (with Sheets and
GridCraft). No ArtCraft branding/demo assets are shipped. Symphonia's MPL text is
supplied from its pinned 0.5.5 repository (`../licenses/LICENSE-Symphonia.txt`)
because the published crates omit it. `../licenses/native/NativeLicenseSources.json`
records exact upstream commits and hashes for GPU/platform crates whose published
archives omit license texts; the generator verifies those bundled originals.
Regenerate with `python3 src/shared/core/scripts/licenses.py`, and check with
`scripts/tests/test_senko_core_licenses.sh`; the check fails on a license outside
the allowlist, a missing license text, an unlisted embedded font, or a stale file.

See [agent command](../../../../docs/VIDEOS_AGENT.md) for invocation, permissions,
revision checking, native-editor coordination and export ownership.

See [architecture](../../../../docs/plans/2026-10-11-filmcraft-videos.md) and
[interface brief](../../../../docs/design/videos.md).
