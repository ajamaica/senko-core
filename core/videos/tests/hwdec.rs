//! Platform (VideoToolbox, MediaCodec) source decoding with the software fallback. The platform
//! tests run on the Mac host, where VideoToolbox exists, and on Android (the test binary pushed
//! to a device or emulator, task-4-report.md). The hardware switch and counters are process-wide,
//! so every test holds `LOCK` and reads counter deltas.
// Elsewhere only the speed measurement and the software ones run.
#![cfg_attr(
    not(any(target_os = "macos", target_os = "android")),
    allow(dead_code, unused_imports)
)]
mod common;
use filmcraft_codecs::gop_stats;
use senko_videos::{
    hwdec::{self, test_hooks},
    player::PlayerConfig,
    workspace::Workspace,
};
use serde_json::{Value, json};
use std::path::Path;
use std::{
    path::PathBuf,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        Self(std::env::temp_dir().join(format!(
            "senko-hwdec-{}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

static LOCK: Mutex<()> = Mutex::new(());

const FRAMES: i64 = 30;

fn edit(w: &mut Workspace, id: &str, params: Value) -> Value {
    w.execute(w.revision(), id, params).unwrap()
}

fn open(folder: &Folder, (width, height): (u32, u32), video: u32) -> Workspace {
    Workspace::open(
        &folder.0,
        Some(&json!({"name":"Hardware decoding","width":width,"height":height,"fps":24,"video":video,"audio":1})),
    )
    .unwrap()
}

/// The 320×180 test clip.
fn clip() -> &'static [u8] {
    static CLIP: OnceLock<Vec<u8>> = OnceLock::new();
    CLIP.get_or_init(|| common::h264_clip((320, 180)))
}

/// Frames 0..FRAMES of the test clip, as RGBA, from a fresh workspace (fresh sources and
/// decoders), and how long decoding took.
fn render() -> (Vec<Vec<u8>>, Duration) {
    render_order(&(0..FRAMES).collect::<Vec<_>>())
}

/// The test clip's frames in this order (a seek for each jump), from a fresh workspace.
fn render_order(order: &[i64]) -> (Vec<Vec<u8>>, Duration) {
    let (frames, _, decode) = render_clip(clip(), (320, 180), 320, order);
    (frames, decode)
}

/// A workspace with the clip imported and placed at frame 0.
fn with_clip(folder: &Folder, bytes: &[u8], size: (u32, u32)) -> Workspace {
    let mut w = open(folder, size, 1);
    std::fs::write(folder.0.join("assets/clip.mp4"), bytes).unwrap();
    let revision = w.revision();
    let item = w.import(revision, "clip.mp4").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","frame":0,"audio":false}),
    );
    w
}

/// Frames of an imported clip previewed at `edge`, in `order`, with the wall time of the frame
/// loop and FilmCraft's decode time.
fn render_clip(
    bytes: &[u8],
    size: (u32, u32),
    edge: u32,
    order: &[i64],
) -> (Vec<Vec<u8>>, Duration, Duration) {
    let folder = Folder::new();
    let w = with_clip(&folder, bytes, size);
    let before = gop_stats().decode_ns;
    let started = Instant::now();
    let frames = order
        .iter()
        .map(|&f| {
            let rgba = decode_png(&w.preview_size(f, edge).unwrap());
            assert_eq!(rgba.1.max(rgba.2), edge.min(size.0.max(size.1)));
            rgba.0
        })
        .collect();
    (
        frames,
        started.elapsed(),
        Duration::from_nanos(gop_stats().decode_ns.saturating_sub(before)),
    )
}

fn decode_png(png: &[u8]) -> (Vec<u8>, u32, u32) {
    let mut reader = png::Decoder::new(std::io::Cursor::new(png))
        .read_info()
        .unwrap();
    let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut rgba).unwrap();
    (rgba, info.width, info.height)
}

/// Hardware and software output must be identical: H.264 decoding is bit-exact between
/// conformant decoders and both paths hand the same planar YUV to the same compositor (observed
/// maximum difference: 0).
fn assert_same(a: &[Vec<u8>], b: &[Vec<u8>]) {
    assert_eq!(a.len(), b.len());
    for (i, (a, b)) in a.iter().zip(b).enumerate() {
        assert_eq!(a.len(), b.len());
        let worst = a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap();
        assert_eq!(worst, 0, "frame {i} differs by up to {worst}");
    }
}

/// A frame sequence that is not one flat picture (the leader moves).
fn assert_moving(frames: &[Vec<u8>]) {
    assert!(
        frames.windows(2).any(|w| w[0] != w[1]),
        "the test clip should change over time"
    );
}

fn software_order(order: &[i64]) -> Vec<Vec<u8>> {
    hwdec::set_enabled(false);
    let (frames, took) = render_order(order);
    hwdec::set_enabled(true);
    eprintln!("software decode: {took:?} for {} frames", order.len());
    frames
}

fn software() -> Vec<Vec<u8>> {
    software_order(&(0..FRAMES).collect::<Vec<_>>())
}

fn guard() -> std::sync::MutexGuard<'static, ()> {
    let g = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    hwdec::register();
    hwdec::set_enabled(true);
    test_hooks::force_decline(false);
    test_hooks::fail_at_sample(None);
    test_hooks::missing_codec(false);
    test_hooks::use_codec(None);
    // An emulator's MediaCodec only has Google's software codecs and its host-backed goldfish
    // ones, which the factory declines by default: the platform tests exercise MediaCodec
    // whichever codec it picks.
    test_hooks::allow_software_platform_decoder(cfg!(target_os = "android").then_some(true));
    g
}

/// Pictures and decoders from the platform decoder, hardware or software.
fn platform(s: hwdec::Stats) -> (u64, u64) {
    (s.hw.frames + s.software_frames, s.hw.sessions + s.software)
}

/// Frames out of order: every jump back is a seek (a fresh VideoToolbox session from the sync
/// sample), forward jumps continue or seek, and the B-frames are reordered after each.
const SEEKS: [i64; 7] = [29, 3, 17, 0, 28, 12, 13];

#[test]
fn test_clip_has_b_frames() {
    let _g = guard();
    // B-frames give the MP4 composition offsets (`ctts`); without them there is nothing to
    // reorder and the reorder buffer goes untested.
    assert!(
        clip().windows(4).any(|w| w == b"ctts"),
        "the exported clip should have B-frames"
    );
}

#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn decodes_with_platform_decoder() {
    let _g = guard();
    let reference = software();
    assert_moving(&reference);
    let before = hwdec::stats();
    let (frames, took) = render();
    let after = hwdec::stats();
    eprintln!("platform decode: {took:?} for {FRAMES} frames ({before:?} -> {after:?})");
    assert!(
        platform(after).1 > platform(before).1,
        "{before:?} {after:?}"
    );
    assert!(
        platform(after).0 > platform(before).0,
        "{before:?} {after:?}"
    );
    assert_eq!(after.hw.fallbacks, before.hw.fallbacks);
    assert_same(&frames, &reference);
}

#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn seeks_out_of_order_match_software() {
    let _g = guard();
    let reference = software_order(&SEEKS);
    let before = hwdec::stats();
    let (frames, _) = render_order(&SEEKS);
    let after = hwdec::stats();
    assert!(
        platform(after).0 > platform(before).0,
        "{before:?} {after:?}"
    );
    assert_eq!(after.hw.fallbacks, before.hw.fallbacks);
    assert_same(&frames, &reference);
}

// macOS only: on Android MediaCodec returns pictures with less delay, the first run feeds fewer
// samples and the frame cache serves every later frame, so no run after a seek reaches the
// failing sample (`decoder_runs_match_software` covers MediaCodec's resets).
#[cfg(target_os = "macos")]
#[test]
fn falls_back_after_a_seek() {
    let _g = guard();
    let reference = software_order(&SEEKS);
    // Frame 29 decodes 30+ samples; the jump back to 3 resets the decoder, and the failure comes
    // in that second run.
    test_hooks::fail_at_sample(Some(32));
    let before = filmcraft_codecs::hw::hw_stats();
    let (frames, _) = render_order(&SEEKS);
    let after = filmcraft_codecs::hw::hw_stats();
    test_hooks::fail_at_sample(None);
    assert!(after.fallbacks > before.fallbacks, "{before:?} {after:?}");
    assert_same(&frames, &reference);
}

#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn falls_back_when_hardware_refuses() {
    let _g = guard();
    let reference = software();
    test_hooks::force_decline(true);
    let before = hwdec::stats();
    let (frames, _) = render();
    let after = hwdec::stats();
    test_hooks::force_decline(false);
    assert!(
        after.hw.declined > before.hw.declined,
        "{before:?} {after:?}"
    );
    assert_eq!(platform(after), platform(before));
    assert_same(&frames, &reference);
}

#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn falls_back_on_mid_stream_error() {
    let _g = guard();
    let reference = software();
    test_hooks::fail_at_sample(Some(10));
    let before = hwdec::stats();
    let (frames, _) = render();
    let after = hwdec::stats();
    test_hooks::fail_at_sample(None);
    assert!(
        after.hw.fallbacks > before.hw.fallbacks,
        "{before:?} {after:?}"
    );
    assert!(
        platform(after).0 > platform(before).0,
        "the platform decoder decoded the first samples"
    );
    assert_same(&frames, &reference);
}

#[test]
fn disabled_uses_software() {
    let _g = guard();
    hwdec::set_enabled(false);
    let before = hwdec::stats();
    let (frames, _) = render();
    let after = hwdec::stats();
    hwdec::set_enabled(true);
    assert_moving(&frames);
    assert_eq!(after, before);
}

/// Exports decode in software (hardware decoding is for playback only): with hardware decoding
/// on, an export makes no platform decoder and writes the same file as with it off.
#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn export_decodes_in_software() {
    let _g = guard();
    let export = |on: bool| {
        hwdec::set_enabled(on);
        let folder = Folder::new();
        let mut w = with_clip(&folder, clip(), (320, 180));
        let result = w.export(&json!({"format":"h264","audio":false})).unwrap();
        let file = wait_export(&mut w, &folder.0, &result);
        hwdec::set_enabled(true);
        file
    };
    let software = export(false);
    let (before, streams) = (hwdec::stats(), hwdec::export_software_streams());
    let exported = export(true);
    assert_eq!(hwdec::stats(), before, "export used a platform decoder");
    assert!(
        hwdec::export_software_streams() > streams,
        "the factory saw the export's stream"
    );
    assert!(software.len() > 1000);
    assert!(
        software == exported,
        "exports differ ({} vs {} bytes)",
        software.len(),
        exported.len()
    );
}

/// The native export loops' frames (action 18) decode in software too.
#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn native_export_frames_decode_in_software() {
    let _g = guard();
    let folder = Folder::new();
    let w = with_clip(&folder, clip(), (320, 180));
    let (before, streams) = (hwdec::stats(), hwdec::export_software_streams());
    for frame in 0..FRAMES {
        let raw = w
            .raw_frame(&json!({"frame":frame,"scale":1.0,"expected":w.revision()}))
            .unwrap();
        assert_eq!(raw.len(), 8 + 320 * 180 * 4);
    }
    assert_eq!(
        hwdec::stats(),
        before,
        "a native export frame used a platform decoder"
    );
    // Not vacuous on a host without a platform decoder: the factory saw the stream and left it
    // to software.
    assert!(
        hwdec::export_software_streams() > streams,
        "the factory never saw the native export's stream"
    );
}

/// Native export frames (action 18) read full-resolution media, as engine exports do: with a
/// (different) proxy attached and proxies on, previews show the proxy, native export the original.
#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn native_export_ignores_proxies() {
    let _g = guard();
    let folder = Folder::new();
    let mut w = with_clip(&folder, clip(), (320, 180));
    let full = w
        .raw_frame(&json!({"frame":12,"scale":1.0,"expected":w.revision()}))
        .unwrap();
    let preview = w.preview_size(12, 320).unwrap();
    // A proxy as long as the clip with another picture: a 2 s colour matte.
    let proxy = {
        let other = Folder::new();
        let mut o = open(&other, (160, 90), 1);
        let matte = edit(
            &mut o,
            "file.newColorMatte",
            json!({"color":"#20c040","seconds":2}),
        )["output"]["item"]
            .clone();
        edit(
            &mut o,
            "timeline.place",
            json!({"item":matte,"track":"V1","frame":0,"audio":false}),
        );
        let result = o.export(&json!({"format":"h264","audio":false})).unwrap();
        wait_export(&mut o, &other.0, &result)
    };
    let path = folder.0.join("assets/proxy.mp4");
    std::fs::write(&path, proxy).unwrap();
    let item = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["item"].clone();
    w.test_use_proxy(
        item.as_u64().unwrap(),
        &path.canonicalize().unwrap().to_string_lossy(),
    )
    .unwrap();
    assert_ne!(
        w.preview_size(12, 320).unwrap(),
        preview,
        "previews show the proxy"
    );
    // A new run, as the hosts start one (`renderInfo`), with proxies now on.
    let rev = w.revision();
    w.host(rev, &json!({"op":"renderInfo"})).unwrap();
    let exported = w
        .raw_frame(&json!({"frame":12,"scale":1.0,"expected":w.revision()}))
        .unwrap();
    assert!(exported == full, "native export rendered the proxy");
}

/// Each native export run (`renderInfo`) has media of its own, dropped when the run ends
/// (`renderEnd`) and emptied on memory warnings (`sv_play_clear_cache`).
#[test]
fn native_export_media_lives_for_one_run() {
    let _g = guard();
    let folder = Folder::new();
    let mut w = with_clip(&folder, clip(), (320, 180));
    let frame = |w: &Workspace| {
        w.raw_frame(&json!({"frame":3,"scale":1.0,"expected":w.revision()}))
            .unwrap()
    };
    assert_eq!(w.export_media_sources(), None, "no run, no media");
    let rev = w.revision();
    w.host(rev, &json!({"op":"renderInfo"})).unwrap();
    let first = frame(&w);
    assert_eq!(w.export_media_sources(), Some(1));
    // A memory warning empties it; the run goes on, reopening its media.
    senko_videos::player_audio::sv_play_clear_cache();
    assert_eq!(w.export_media_sources(), Some(0));
    assert!(frame(&w) == first);
    assert_eq!(w.export_media_sources(), Some(1));
    // A new run starts with fresh media.
    w.host(rev, &json!({"op":"renderInfo"})).unwrap();
    assert_eq!(w.export_media_sources(), None);
    frame(&w);
    w.host(rev, &json!({"op":"renderEnd"})).unwrap();
    assert_eq!(w.export_media_sources(), None, "dropped when the run ends");
    // A run that failed because the project changed still ends: the host's revision is stale.
    w.host(rev, &json!({"op":"renderInfo"})).unwrap();
    frame(&w);
    edit(&mut w, "playhead.set", json!({"frame":5}));
    assert_ne!(w.revision(), rev);
    w.host(rev, &json!({"op":"renderEnd"})).unwrap();
    assert_eq!(
        w.export_media_sources(),
        None,
        "a stale renderEnd still drops the run's media"
    );
}

/// A 16-bit mono 16 kHz WAV of `seconds`: a 440 Hz tone, or silence.
fn wav(seconds: u32, tone: bool) -> Vec<u8> {
    let count = 16000 * seconds;
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + count * 2).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    for v in [1u16, 1] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [16000u32, 32000] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for v in [2u16, 16] {
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(count * 2).to_le_bytes());
    for i in 0..count {
        let v = if tone {
            ((i as f64) * 2.0 * std::f64::consts::PI * 440.0 / 16000.0).sin() * 12000.0
        } else {
            0.0
        };
        out.extend_from_slice(&(v as i16).to_le_bytes());
    }
    out
}

/// The native export's mix (action 19 without an item) reads full-resolution audio from the
/// run's own media: a silent proxy does not replace the original tone.
#[test]
fn native_export_mix_reads_full_resolution_from_the_run() {
    let _g = guard();
    let folder = Folder::new();
    let mut w = open(&folder, (320, 180), 1);
    std::fs::write(folder.0.join("assets/tone.wav"), wav(2, true)).unwrap();
    std::fs::write(folder.0.join("assets/silent.wav"), wav(2, false)).unwrap();
    let rev = w.revision();
    let item = w.import(rev, "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","frame":0,"video":false}),
    );
    let silent = folder.0.join("assets/silent.wav").canonicalize().unwrap();
    w.test_use_proxy(item.as_u64().unwrap(), &silent.to_string_lossy())
        .unwrap();
    let rev = w.revision();
    w.host(rev, &json!({"op":"renderInfo"})).unwrap();
    let block = w
        .raw_audio(&json!({"expected":rev,"start":4800,"frames":4096}))
        .unwrap();
    let peak = block[8..]
        .chunks_exact(2)
        .map(|b| i16::from_le_bytes([b[0], b[1]]).unsigned_abs())
        .max()
        .unwrap();
    assert!(peak > 3000, "the mix played the silent proxy (peak {peak})");
    assert_eq!(
        w.export_media_sources(),
        Some(1),
        "the audio is opened in the run's media"
    );
}

/// A player started next to an export keeps the hardware decoders while the export, from the
/// same workspace at the same time, decodes in software.
#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn player_keeps_hardware_during_an_export() {
    let _g = guard();
    hwdec::set_enabled(false);
    let reference = {
        let folder = Folder::new();
        let mut w = with_clip(&folder, clip(), (320, 180));
        let result = w.export(&json!({"format":"h264","audio":false})).unwrap();
        wait_export(&mut w, &folder.0, &result)
    };
    hwdec::set_enabled(true);
    let folder = Folder::new();
    let mut w = with_clip(&folder, clip(), (320, 180));
    let (before, streams) = (hwdec::stats(), hwdec::export_software_streams());
    let revision = w.revision();
    let player = w
        .start_player(
            revision,
            PlayerConfig {
                start_frame: 0,
                max_edge: 640,
                gpu: false,
            },
        )
        .unwrap();
    let result = w.export(&json!({"format":"h264","audio":false})).unwrap();
    let exported = wait_export(&mut w, &folder.0, &result);
    let deadline = Instant::now() + Duration::from_secs(60);
    while platform(hwdec::stats()).0 == platform(before).0 {
        assert!(Instant::now() < deadline, "the player never decoded");
        std::thread::sleep(Duration::from_millis(10));
    }
    player.stop();
    assert!(
        hwdec::export_software_streams() > streams,
        "the export left its stream to software"
    );
    assert!(
        reference == exported,
        "exports differ ({} vs {} bytes)",
        reference.len(),
        exported.len()
    );
}

fn wait_export(w: &mut Workspace, root: &Path, result: &Value) -> Vec<u8> {
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let jobs = w.jobs();
        if jobs[0]["finished"] == true {
            assert!(jobs[0]["result"]["error"].is_null(), "{jobs}");
            break;
        }
        assert!(Instant::now() < deadline, "export stalled");
        std::thread::sleep(Duration::from_millis(20));
    }
    std::fs::read(root.join("exports").join(result["file"].as_str().unwrap())).unwrap()
}

#[test]
fn host_ops_switch_and_report_hardware_decoding() {
    let _g = guard();
    let folder = Folder::new();
    let mut w = open(&folder, (320, 180), 1);
    let rev = w.revision();
    assert_eq!(
        w.host(rev, &json!({"op":"hwDecoding","on":false})).unwrap(),
        json!({"on":false})
    );
    assert!(!hwdec::enabled());
    assert_eq!(
        w.host(rev, &json!({"op":"hwDecoding"})).unwrap(),
        json!({"on":false})
    );
    assert!(w.host(rev, &json!({"op":"hwDecoding","on":"yes"})).is_err());
    assert_eq!(
        w.host(rev, &json!({"op":"hwDecoding","on":true})).unwrap(),
        json!({"on":true})
    );
    // The device-test overrides round-trip and reject bad values.
    assert_eq!(
        w.host(
            rev,
            &json!({"op":"hwDecodingTest","missingCodec":true,"softwareCodecs":false})
        )
        .unwrap(),
        json!({"missingCodec":true,"softwareCodecs":false})
    );
    assert!(
        w.host(rev, &json!({"op":"hwDecodingTest","softwareCodecs":"yes"}))
            .is_err()
    );
    assert_eq!(
        w.host(
            rev,
            &json!({"op":"hwDecodingTest","missingCodec":false,"softwareCodecs":null})
        )
        .unwrap(),
        json!({"missingCodec":false,"softwareCodecs":null})
    );
    let gpu = w.host(rev, &json!({"op":"gpu"})).unwrap();
    for key in [
        "frames",
        "sessions",
        "declined",
        "fallbacks",
        "software",
        "softwareFrames",
    ] {
        assert!(gpu["hw"][key].is_u64(), "{gpu}");
    }
}

/// The simulator's VideoToolbox runs Apple's software decoder, slower than FilmCraft's there
/// (task-3-report.md): the factory declines it and FilmCraft decodes.
#[cfg(all(target_os = "ios", target_abi = "sim"))]
#[test]
fn simulator_declines_software_videotoolbox() {
    let _g = guard();
    let before = hwdec::stats();
    let (frames, _) = render();
    let after = hwdec::stats();
    assert_moving(&frames);
    assert!(
        after.hw.declined > before.hw.declined,
        "{before:?} {after:?}"
    );
    assert_eq!(after.software, before.software);
    assert_eq!(after.hw.sessions, before.hw.sessions);
}

/// The platform decoder driven directly (no frame cache in between) through the runs a source
/// makes: a whole run with a flush, a run cut short by a reset (a seek), a run from a later sync
/// sample, and the whole clip again. Every picture equals the software decoder's.
#[cfg(any(target_os = "macos", target_os = "android"))]
#[test]
fn decoder_runs_match_software() {
    use filmcraft_frame::PixelData;
    let _g = guard();
    let bytes = clip().to_vec();
    let file = filmcraft_isobmff::open(bytes.clone()).unwrap();
    let track = file
        .track_of_kind(filmcraft_isobmff::TrackKind::Video)
        .unwrap();
    let t = &file.tracks[track];
    let n = t.samples.len();
    let syncs: Vec<usize> = t.sync_samples().iter().map(|&s| s as usize).collect();
    let later = syncs.iter().copied().find(|&s| s > 0);
    eprintln!("{n} samples, sync samples {syncs:?}");
    let samples: Vec<(Vec<u8>, i64)> = (0..n)
        .map(|i| {
            (
                file.read_sample(&bytes, track, i).unwrap(),
                t.samples[i].pts,
            )
        })
        .collect();
    // (first sample, end, flush at the end): the cut run is reset, not flushed.
    let mut runs = vec![(0, n, true), (0, n.min(9), false), (0, n, true)];
    if let Some(s) = later {
        runs.insert(2, (s, n, true));
    }
    let picture = |d: &PixelData| match d {
        PixelData::Yuv8 { planes, .. } => planes.iter().map(|p| p.to_vec()).collect::<Vec<_>>(),
        other => panic!("not planar 8-bit: {other:?}"),
    };
    let decode = |decoder: &mut dyn filmcraft_codecs::VideoDecoder| {
        let mut out = Vec::new();
        for &(from, to, flush) in &runs {
            decoder.reset();
            let mut run = Vec::new();
            for (sample, pts) in &samples[from..to] {
                run.extend(decoder.decode(sample, *pts).unwrap());
            }
            if flush {
                run.extend(decoder.flush());
            }
            out.push(
                run.iter()
                    .map(|f| (f.pts, f.frame.width, f.frame.height, picture(&f.frame.data)))
                    .collect::<Vec<_>>(),
            );
        }
        out
    };
    let entry = &t.entries[0];
    let mut sw = filmcraft_codecs::software_video_decoder(entry).unwrap();
    let expected = decode(sw.as_mut());
    // Android: the platform's first decoder, then Google's software one.
    let codecs: &[Option<&str>] = if cfg!(target_os = "android") {
        &[None, Some("c2.android.avc.decoder")]
    } else {
        &[None]
    };
    for &codec in codecs {
        test_hooks::use_codec(codec);
        let before = hwdec::stats();
        let mut hw = filmcraft_codecs::make_video_decoder(entry).unwrap();
        test_hooks::use_codec(None);
        eprintln!("{}", hw.name());
        assert_ne!(hw.name(), sw.name(), "the factory took the stream");
        let got = decode(hw.as_mut());
        let after = hwdec::stats();
        assert_eq!(after.hw.fallbacks, before.hw.fallbacks);
        for (i, ((&(from, to, flush), e), g)) in runs.iter().zip(&expected).zip(&got).enumerate() {
            if flush {
                assert_eq!(g.len(), to - from, "run {i}: every picture");
                assert!(g == e, "run {i} ({from}..{to}) differs from software");
            } else {
                // Cut short: each decoder returns what it had ready (as many as its output delay
                // allows); those pictures are the whole clip's.
                for p in g {
                    assert!(
                        expected[0].contains(p),
                        "run {i}: picture {} differs from software",
                        p.0
                    );
                }
            }
        }
    }
}

/// A platform without a decoder for the stream: the factory's own decline path (MediaCodec asked
/// for a type no device has), and FilmCraft decodes.
#[cfg(target_os = "android")]
#[test]
fn declines_a_missing_codec() {
    let _g = guard();
    let reference = software();
    test_hooks::missing_codec(true);
    let before = hwdec::stats();
    let (frames, _) = render();
    let after = hwdec::stats();
    test_hooks::missing_codec(false);
    assert!(
        after.hw.declined > before.hw.declined,
        "{before:?} {after:?}"
    );
    assert_eq!(platform(after), platform(before));
    assert_same(&frames, &reference);
}

/// Google's software codecs count as software, and the default policy declines them (they are
/// slower than FilmCraft's decoder on the emulator, task-4-report.md); allowed, they decode the
/// same pictures.
#[cfg(target_os = "android")]
#[test]
fn software_codecs_follow_the_policy() {
    let _g = guard();
    let reference = software();
    test_hooks::use_codec(Some("c2.android.avc.decoder"));
    test_hooks::allow_software_platform_decoder(None);
    let before = hwdec::stats();
    let (declined, _) = render();
    let after = hwdec::stats();
    assert!(
        after.hw.declined > before.hw.declined,
        "{before:?} {after:?}"
    );
    assert_eq!(platform(after), platform(before));
    assert_same(&declined, &reference);
    test_hooks::allow_software_platform_decoder(Some(true));
    let before = hwdec::stats();
    let (frames, _) = render();
    let after = hwdec::stats();
    test_hooks::use_codec(None);
    assert!(after.software > before.software, "{before:?} {after:?}");
    assert!(
        after.software_frames > before.software_frames,
        "{before:?} {after:?}"
    );
    assert_eq!(after.hw.frames, before.hw.frames);
    assert_same(&frames, &reference);
}

/// The emulator's codecs (goldfish H.264, Google's HEVC) are no faster than FilmCraft's decoder
/// there (task-4-report.md): by default the factory declines them and FilmCraft decodes, as on
/// the iOS simulator.
#[cfg(target_os = "android")]
#[test]
fn emulator_declines_its_codecs() {
    let hardware = std::process::Command::new("getprop")
        .arg("ro.hardware")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default();
    if !matches!(hardware.as_str(), "ranchu" | "goldfish") {
        eprintln!("not an emulator ({hardware}): skipped");
        return;
    }
    let _g = guard();
    test_hooks::allow_software_platform_decoder(None);
    let before = hwdec::stats();
    let (frames, _) = render();
    let after = hwdec::stats();
    assert_moving(&frames);
    assert!(
        after.hw.declined > before.hw.declined,
        "{before:?} {after:?}"
    );
    assert_eq!(platform(after), platform(before));
    // The answer is remembered: later decoders are declined without creating a codec.
    let created = test_hooks::codecs_created();
    let before = hwdec::stats();
    let (again, _) = render();
    let after = hwdec::stats();
    assert!(
        after.hw.declined > before.hw.declined,
        "{before:?} {after:?}"
    );
    assert_eq!(test_hooks::codecs_created(), created);
    assert_same(&again, &frames);
}

/// Decode speed on a 1080p H.264 clip, FilmCraft's decoder vs VideoToolbox (whichever decoder
/// VideoToolbox runs: hardware on a Mac or device, its software one on the iOS simulator), for
/// the task reports. Run with `--ignored --nocapture`; `SENKO_HWDEC_CLIP` names a clip to use
/// instead of exporting one. Previews at a small edge so decoding dominates the frame loop.
#[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
#[test]
#[ignore = "slow: exports a 1080p clip"]
fn decode_speed_1080p() {
    let _g = guard();
    let bytes = match std::env::var("SENKO_HWDEC_CLIP") {
        Ok(path) => std::fs::read(path).unwrap(),
        Err(_) => common::h264_clip((1920, 1080)),
    };
    let frames: i64 = std::env::var("SENKO_HWDEC_FRAMES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(FRAMES);
    let order: Vec<i64> = (0..frames).collect();
    test_hooks::allow_software_platform_decoder(Some(true));
    // MediaCodec: `SENKO_HWDEC_CODEC` names the codec to measure (as c2.android.avc.decoder).
    let codec = std::env::var("SENKO_HWDEC_CODEC")
        .ok()
        .filter(|c| !c.is_empty());
    test_hooks::use_codec(codec.as_deref());
    for round in 0..2 {
        hwdec::set_enabled(false);
        let (_, sw_wall, sw_decode) = render_clip(&bytes, (1920, 1080), 64, &order);
        hwdec::set_enabled(true);
        let before = hwdec::stats();
        let (_, vt_wall, vt_decode) = render_clip(&bytes, (1920, 1080), 64, &order);
        let after = hwdec::stats();
        let hardware = after.hw.frames - before.hw.frames;
        let software = after.software_frames - before.software_frames;
        assert!(hardware + software > 0, "VideoToolbox decoded nothing");
        eprintln!(
            "round {round}, 1080p, {frames} frames: FilmCraft {sw_wall:?} wall ({sw_decode:?} decoding), platform {vt_wall:?} wall ({vt_decode:?} decoding; {hardware} hardware / {software} software pictures)"
        );
    }
    test_hooks::allow_software_platform_decoder(None);
    test_hooks::use_codec(None);
}
