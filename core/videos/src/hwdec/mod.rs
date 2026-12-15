//! Hardware video decoding for source media: VideoToolbox on iOS and macOS, MediaCodec on
//! Android. [`register`] puts a decoder factory in front of FilmCraft's own decoders
//! (`filmcraft_codecs::register_video_decoder`); containers keep their demuxing, GOP handling and
//! caching, only the codec is swapped. The factory takes H.264 and HEVC streams the hardware
//! accepts and declines everything else, and every hardware decoder is wrapped in a
//! [`fallback::FallbackDecoder`] that continues in software when the hardware fails mid-stream,
//! so registering never makes a file undecodable.
//!
//! The switch ([`set_enabled`], host op `hwDecoding`) is FilmCraft's process-wide
//! `hw::set_hardware_decoding`: Off makes every new decoder a software one.
//!
//! Hardware decoding is for playback only. Exports (engine export jobs and the hosts' native
//! export loops) render from their own media pool whose sources decode inside [`software_only`]
//! (`crate::export_media`), so the factory leaves their streams to FilmCraft's software decoders
//! while a player running at the same time keeps the hardware ones.

pub mod fallback;
#[cfg(target_os = "android")]
mod mediacodec;
#[cfg(any(target_os = "ios", target_os = "macos"))]
mod videotoolbox;

use filmcraft_codecs::{Result, VideoDecoder, hw};
use filmcraft_isobmff::SampleEntry;
use serde_json::{Value, json};
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

thread_local! {
    /// Set while this thread decodes for an export ([`software_only`]).
    static SOFTWARE_ONLY: Cell<bool> = const { Cell::new(false) };
}

/// Streams the factory left to software because they were opened for an export (process-wide).
static EXPORT_SOFTWARE: AtomicU64 = AtomicU64::new(0);

/// Run `f` with hardware decoding off for the decoders it creates on this thread (restoring the
/// previous hint however `f` ends). Exports wrap every frame request in it.
pub fn software_only<R>(f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SOFTWARE_ONLY.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(SOFTWARE_ONLY.with(|c| c.replace(true)));
    f()
}

/// Streams the hardware factory would have considered but left to software because an export
/// opened them (process-wide, for tests and diagnostics).
pub fn export_software_streams() -> u64 {
    EXPORT_SOFTWARE.load(Ordering::Relaxed)
}

/// Register the platform's hardware decoder (idempotent; Workspace::open calls it). A no-op on
/// platforms without one yet.
pub fn register() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        #[cfg(any(target_os = "ios", target_os = "macos"))]
        {
            filmcraft_codecs::register_video_decoder(factory);
            hw::set_hw_backend("videotoolbox");
        }
        #[cfg(target_os = "android")]
        {
            filmcraft_codecs::register_video_decoder(factory);
            hw::set_hw_backend("mediacodec");
        }
    });
}

/// Whether hardware decoders may take new streams (the process-wide switch, default on).
pub fn enabled() -> bool {
    hw::hardware_decoding()
}

/// Turn hardware decoding on or off for decoders created from now on (sources opened before
/// keep their decoder until reopened).
pub fn set_enabled(on: bool) {
    hw::set_hardware_decoding(on);
}

/// A platform decoder the factory can wrap in a [`fallback::FallbackDecoder`].
pub(crate) trait HwDecoder: VideoDecoder {
    /// Whether it decodes on the device's hardware decoder (VideoToolbox may run its software
    /// one; MediaCodec may pick Google's software codecs or an emulator's host-backed ones).
    fn is_hardware(&self) -> bool;
    /// An error it hit where `VideoDecoder` cannot report one (while flushing), once.
    fn take_error(&mut self) -> Option<String>;
}

/// Platform decoders that run on the platform's software decoder (VideoToolbox without a
/// hardware decoder, as on the iOS simulator), and their pictures. FilmCraft's `hw_stats` counts
/// only the hardware ones.
static SOFTWARE_SESSIONS: AtomicU64 = AtomicU64::new(0);
static SOFTWARE_FRAMES: AtomicU64 = AtomicU64::new(0);

pub(crate) fn note_session(hardware: bool) {
    if hardware {
        hw::note_hw_session();
    } else {
        SOFTWARE_SESSIONS.fetch_add(1, Ordering::Relaxed);
    }
}

pub(crate) fn note_frames(hardware: bool, n: usize) {
    if hardware {
        hw::note_hw_frames(n);
    } else {
        SOFTWARE_FRAMES.fetch_add(n as u64, Ordering::Relaxed);
    }
}

/// Process-wide counters: `software` / `softwareFrames` count platform decoders running without
/// the hardware decoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub hw: hw::HwStats,
    pub software: u64,
    pub software_frames: u64,
}

pub fn stats() -> Stats {
    Stats {
        hw: hw::hw_stats(),
        software: SOFTWARE_SESSIONS.load(Ordering::Relaxed),
        software_frames: SOFTWARE_FRAMES.load(Ordering::Relaxed),
    }
}

/// The process-wide decoding counters, as the `gpu` host op reports them.
pub fn stats_json() -> Value {
    let s = stats();
    json!({"frames": s.hw.frames, "sessions": s.hw.sessions, "declined": s.hw.declined, "fallbacks": s.hw.fallbacks, "software": s.software, "softwareFrames": s.software_frames})
}

/// Whether a platform decoder that runs without the hardware decoder is used (else the stream is
/// declined and FilmCraft's decoder takes it). See `SOFTWARE_PLATFORM_DECODER`.
fn software_platform_decoder_allowed() -> bool {
    match test_hooks::SOFTWARE.load(Ordering::Relaxed) {
        1 => return false,
        2 => return true,
        _ => {}
    }
    SOFTWARE_PLATFORM_DECODER
}

/// VideoToolbox's software decoder (the iOS simulator; devices decode H.264 / HEVC in hardware):
/// measured on the simulator against FilmCraft's decoder (task-3-report.md, fix round 1).
/// MediaCodec's software and emulator codecs (`c2.android.*`, `c2.goldfish.*`: everything an
/// emulator has): measured on the emulator against FilmCraft's decoder (task-4-report.md).
const SOFTWARE_PLATFORM_DECODER: bool = false;

/// The registered factory: a [`fallback::FallbackDecoder`] around the platform decoder for H.264
/// and HEVC streams the hardware takes, `None` (FilmCraft's software decoder) otherwise.
#[cfg_attr(
    not(any(target_os = "ios", target_os = "macos", target_os = "android")),
    allow(dead_code)
)]
fn factory(entry: &SampleEntry) -> Option<Result<Box<dyn VideoDecoder>>> {
    if !hw::hardware_decoding() {
        return None;
    }
    let info = hw::NalStreamInfo::from_entry(entry)?.ok()?;
    if SOFTWARE_ONLY.with(Cell::get) {
        // An export: software decoders only, whatever the switch says (not a decline).
        EXPORT_SOFTWARE.fetch_add(1, Ordering::Relaxed);
        return None;
    }
    if test_hooks::DECLINE.load(std::sync::atomic::Ordering::Relaxed) {
        hw::note_hw_declined();
        return None;
    }
    match open(info.clone(), software_platform_decoder_allowed()) {
        Ok(decoder) if !decoder.is_hardware() && !software_platform_decoder_allowed() => {
            hw::note_hw_declined();
            None
        }
        Ok(decoder) => Some(Ok(Box::new(fallback::FallbackDecoder::new(
            decoder,
            entry.clone(),
            info,
        )))),
        Err(_why) => {
            hw::note_hw_declined();
            None
        }
    }
}

/// The platform's hardware decoder for a stream, or why it does not take it.
#[cfg_attr(
    not(any(target_os = "ios", target_os = "macos", target_os = "android")),
    allow(dead_code)
)]
/// `allow_software`: whether a platform decoder without hardware would be used (MediaCodec
/// declines a software codec before configuring it; VideoToolbox only knows once its session
/// exists, and the factory declines it then).
fn open(
    info: hw::NalStreamInfo,
    allow_software: bool,
) -> std::result::Result<Box<dyn HwDecoder>, String> {
    #[cfg(any(target_os = "ios", target_os = "macos"))]
    {
        let _ = allow_software;
        videotoolbox::VtDecoder::new(info).map(|d| Box::new(d) as Box<dyn HwDecoder>)
    }
    #[cfg(target_os = "android")]
    {
        mediacodec::McDecoder::new(info, allow_software).map(|d| Box::new(d) as Box<dyn HwDecoder>)
    }
    #[cfg(not(any(target_os = "ios", target_os = "macos", target_os = "android")))]
    {
        let _ = (info, allow_software);
        Err("no hardware decoder on this platform".into())
    }
}

/// Fault injection for tests. Process-wide. The decline and decoder-choice overrides are always
/// built (device tests reach them through the `hwDecodingTest` host op); the rest needs the
/// `test-hooks` feature.
#[doc(hidden)]
pub mod test_hooks {
    #[cfg(feature = "test-hooks")]
    use std::sync::atomic::AtomicU64;
    use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

    pub(crate) static DECLINE: AtomicBool = AtomicBool::new(false);
    pub(crate) static SOFTWARE: AtomicU8 = AtomicU8::new(0);
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) static MISSING_CODEC: AtomicBool = AtomicBool::new(false);

    /// The current overrides: (missing codec, software platform decoders: `None` default).
    pub fn overrides() -> (bool, Option<bool>) {
        (
            MISSING_CODEC.load(Ordering::Relaxed),
            match SOFTWARE.load(Ordering::Relaxed) {
                1 => Some(false),
                2 => Some(true),
                _ => None,
            },
        )
    }

    /// Ask the platform for a codec type no device has (MediaCodec), so the factory's real
    /// decline path runs: the stream goes to FilmCraft's decoder.
    pub fn missing_codec(on: bool) {
        MISSING_CODEC.store(on, Ordering::Relaxed);
    }

    /// Override the policy for platform decoders without hardware: `Some(false)` declines them,
    /// `Some(true)` uses them, `None` restores the default.
    pub fn allow_software_platform_decoder(on: Option<bool>) {
        SOFTWARE.store(
            match on {
                None => 0,
                Some(false) => 1,
                Some(true) => 2,
            },
            Ordering::Relaxed,
        );
    }
    #[cfg(feature = "test-hooks")]
    pub(crate) static FAIL_AT: AtomicU64 = AtomicU64::new(u64::MAX);
    #[cfg(feature = "test-hooks")]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) static CODECS_CREATED: AtomicU64 = AtomicU64::new(0);

    /// MediaCodec decoders created by MIME type so far (process-wide).
    #[cfg(feature = "test-hooks")]
    pub fn codecs_created() -> u64 {
        CODECS_CREATED.load(Ordering::Relaxed)
    }
    #[cfg(feature = "test-hooks")]
    static CODEC_NAME: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);

    /// MediaCodec: create decoders by this codec name (as `c2.android.avc.decoder`) instead of
    /// the platform's first decoder for the type; `None` restores the default.
    #[cfg(feature = "test-hooks")]
    pub fn use_codec(name: Option<&str>) {
        *CODEC_NAME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = name.map(str::to_owned);
    }

    #[cfg(feature = "test-hooks")]
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn codec_name() -> Option<String> {
        CODEC_NAME
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// Make the hardware factory decline every stream (as for an unsupported profile).
    pub fn force_decline(on: bool) {
        DECLINE.store(on, Ordering::Relaxed);
    }

    /// Hardware decoders created from now on fail at their `n`-th sample (0-based) and every
    /// sample after it, as a lost session would; `None` turns the hook off.
    #[cfg(feature = "test-hooks")]
    pub fn fail_at_sample(n: Option<u64>) {
        FAIL_AT.store(n.unwrap_or(u64::MAX), Ordering::Relaxed);
    }
}
