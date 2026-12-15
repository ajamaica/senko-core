//! MediaCodec (Android) H.264 / HEVC decoding through the NDK's `AMediaCodec`.
//!
//! Rules: every `unsafe` block has a `// SAFETY:` comment; every failure is a `Result` the caller
//! ([`super::fallback::FallbackDecoder`]) answers by switching to FilmCraft's software decoder.
//!
//! The codec is the platform's first decoder for the MIME type (`createDecoderByType`), configured
//! from the sample entry's parameter sets (`csd-0` / `csd-1`, Annex B) with ByteBuffer output (no
//! surface), and driven synchronously: each length-prefixed access unit is rewritten to Annex B
//! and queued, and decoded pictures are dequeued as they come. MediaCodec returns pictures in
//! presentation order with the timestamps they were queued with. Decoded buffers are described by
//! the output format: its `image-data` (`MediaImage2`, the layout Java's `getOutputImage` reads,
//! which covers `COLOR_FormatYUV420Flexible`), or else `color-format` 19 (planar), 21
//! (semi-planar) or 54 (P010) with `stride` / `slice-height`; they are copied, cropped to the
//! output rectangle, into planar [`PixelData::Yuv8`] / [`PixelData::Yuv16`] 4:2:0.
//!
//! Codecs that are not a device's hardware decoder report `is_hardware() == false`: Google's
//! software codecs (`c2.android.*` / `OMX.google.*`) and the emulator's host-backed goldfish
//! codecs (`c2.goldfish.*`, flagged hardware-accelerated by Android but decoding on the emulator's
//! host, and slower than FilmCraft's decoder there: task-4-report.md). The name is the only
//! signal from the NDK (`MediaCodecInfo.isHardwareAccelerated` is Java only), and
//! `AMediaCodec_getName` is API 28, so it is looked up at run time (minSdk is 26). On API 26–27
//! there is no name, so every codec counts as hardware, Google's software ones and an old
//! emulator's goldfish ones included: the policy only takes effect from API 28 (the benchmark
//! emulator is API 34).
//!
//! A software codec the policy declines is dropped right after it is created, before it is
//! configured, and the answer is remembered per MIME type, so later decoders for that type are
//! declined without touching MediaCodec (FilmCraft makes decoders often: after trimming, for
//! nested requests, as spares).

use std::ffi::{CStr, c_char, c_void};
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use filmcraft_codecs::hw::{NalCodec, NalStreamInfo};
use filmcraft_codecs::{CodecError, DecodedFrame, Result, VideoDecoder};
use filmcraft_frame::{Chroma, PixelData, VideoFrame, pool};
use ndk_sys as sys;

/// `MediaCodecInfo.CodecCapabilities` colour formats read without `image-data`.
const COLOR_YUV420_PLANAR: i32 = 19;
const COLOR_YUV420_SEMIPLANAR: i32 = 21;
const COLOR_YUV_P010: i32 = 54;

/// Added to queued presentation times (MediaCodec takes them unsigned).
const PTS_BIAS: i64 = 1 << 32;
/// Access units queued beyond the stream's reorder depth before `decode` waits for a picture.
const MAX_IN_FLIGHT: usize = 2;
/// How long `decode` waits for a picture once that many are queued. A codec that holds more
/// (some vendor decoders keep their whole DPB) raises the decoder's allowance, kept across runs,
/// so it is waited on once, not on every sample.
const LATENCY_WAIT: Duration = Duration::from_millis(60);
/// The most extra pictures a codec may hold beyond the reorder depth before `decode` waits.
const MAX_EXTRA_LATENCY: usize = 16;
/// How long MediaCodec may take no input, or take to finish a flush, before it counts as failed.
const STALL: Duration = Duration::from_secs(3);
/// Poll interval while waiting (microseconds).
const POLL_US: i64 = 2_000;

/// NDK functions newer than the app's minSdk (26), looked up at run time.
struct Optional {
    get_name: Option<unsafe extern "C" fn(*mut sys::AMediaCodec, *mut *mut c_char) -> i32>,
    release_name: Option<unsafe extern "C" fn(*mut sys::AMediaCodec, *mut c_char)>,
    buffer_format:
        Option<unsafe extern "C" fn(*mut sys::AMediaCodec, usize) -> *mut sys::AMediaFormat>,
}

fn optional() -> &'static Optional {
    static API: OnceLock<Optional> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: dlopen / dlsym with NUL-terminated names; libmediandk is already loaded (this
        // library links it), so this only takes a reference to it, kept for the process.
        unsafe {
            let lib = libc::dlopen(c"libmediandk.so".as_ptr(), libc::RTLD_NOW);
            let sym = |name: &CStr| {
                if lib.is_null() {
                    std::ptr::null_mut()
                } else {
                    libc::dlsym(lib, name.as_ptr())
                }
            };
            let (n, r, f) = (
                sym(c"AMediaCodec_getName"),
                sym(c"AMediaCodec_releaseName"),
                sym(c"AMediaCodec_getBufferFormat"),
            );
            // SAFETY: the symbols have these C signatures (NDK media/NdkMediaCodec.h, API 28).
            Optional {
                get_name: (!n.is_null()).then(|| std::mem::transmute(n)),
                release_name: (!r.is_null()).then(|| std::mem::transmute(r)),
                buffer_format: (!f.is_null()).then(|| std::mem::transmute(f)),
            }
        }
    })
}

/// An `AMediaFormat` owned by us.
struct Format(NonNull<sys::AMediaFormat>);

impl Format {
    fn new() -> std::result::Result<Self, String> {
        // SAFETY: a plain constructor; null on failure.
        Self::owned(unsafe { sys::AMediaFormat_new() })
            .ok_or_else(|| "AMediaFormat_new failed".into())
    }

    /// Takes over a format the NDK returned owned (`getOutputFormat`, `getBufferFormat`).
    fn owned(p: *mut sys::AMediaFormat) -> Option<Self> {
        NonNull::new(p).map(Self)
    }

    fn set_str(&self, key: &CStr, value: &CStr) {
        // SAFETY: valid format and NUL-terminated strings; the format copies the value.
        unsafe { sys::AMediaFormat_setString(self.0.as_ptr(), key.as_ptr(), value.as_ptr()) }
    }

    fn set_i32(&self, key: &CStr, value: i32) {
        // SAFETY: valid format and NUL-terminated key.
        unsafe { sys::AMediaFormat_setInt32(self.0.as_ptr(), key.as_ptr(), value) }
    }

    fn set_buffer(&self, key: &CStr, data: &[u8]) {
        // SAFETY: valid format; `data` is readable for its length; the format copies it.
        unsafe {
            sys::AMediaFormat_setBuffer(
                self.0.as_ptr(),
                key.as_ptr(),
                data.as_ptr() as *const c_void,
                data.len(),
            )
        }
    }

    fn i32(&self, key: &CStr) -> Option<i32> {
        let mut v = 0;
        // SAFETY: valid format, NUL-terminated key, out pointer to a local.
        unsafe { sys::AMediaFormat_getInt32(self.0.as_ptr(), key.as_ptr(), &mut v) }.then_some(v)
    }

    fn buffer(&self, key: &CStr) -> Option<Vec<u8>> {
        let (mut data, mut size) = (std::ptr::null_mut(), 0usize);
        // SAFETY: valid format and key; on success `data` points at `size` bytes owned by the
        // format, copied out before the format can change or be freed.
        unsafe {
            if !sys::AMediaFormat_getBuffer(self.0.as_ptr(), key.as_ptr(), &mut data, &mut size)
                || data.is_null()
            {
                return None;
            }
            Some(std::slice::from_raw_parts(data as *const u8, size).to_vec())
        }
    }
}

impl Drop for Format {
    fn drop(&mut self) {
        // SAFETY: we own the format; it is not used after this.
        unsafe { sys::AMediaFormat_delete(self.0.as_ptr()) };
    }
}

/// An `AMediaCodec` owned by us, stopped and released on drop.
struct Codec(NonNull<sys::AMediaCodec>);

// SAFETY: an AMediaCodec may be used from any thread, one call at a time; the decoder owning it is
// used through `&mut self` only.
unsafe impl Send for Codec {}

impl Codec {
    fn ptr(&self) -> *mut sys::AMediaCodec {
        self.0.as_ptr()
    }
}

impl Drop for Codec {
    fn drop(&mut self) {
        // SAFETY: we own the codec; stopping an unstarted one is a harmless error.
        unsafe {
            sys::AMediaCodec_stop(self.ptr());
            sys::AMediaCodec_delete(self.ptr());
        }
    }
}

/// Where each plane's samples are in a decoded buffer (`MediaImage2` style: byte offsets and
/// increments).
#[derive(Clone, Copy, Debug)]
struct Plane {
    offset: usize,
    col: usize,
    row: usize,
}

/// The layout of the codec's decoded buffers.
#[derive(Clone, Debug)]
struct Layout {
    planes: [Plane; 3],
    /// Bytes per sample (1, or 2 with the significant bits at the top).
    bytes: usize,
    bits: u32,
    /// The output rectangle's top-left corner in the buffer (luma samples).
    origin: (usize, usize),
}

/// A `MediaImage2` (frameworks/native media/hardware/VideoAPI.h): 6 u32 then 4 planes of
/// offset, colInc, rowInc, horizSubsampling, vertSubsampling.
fn media_image(b: &[u8]) -> Option<([Plane; 3], usize, u32)> {
    let word = |i: usize| -> Option<u32> {
        Some(u32::from_ne_bytes(
            b.get(i * 4..i * 4 + 4)?.try_into().ok()?,
        ))
    };
    let (kind, planes, depth, alloc) = (word(0)?, word(1)?, word(4)?, word(5)?);
    // MEDIA_IMAGE_TYPE_YUV with three planes, 8 or 16 bits per sample.
    if kind != 1 || planes != 3 || !matches!(alloc, 8 | 16) || depth == 0 || depth > alloc {
        return None;
    }
    let mut out = [Plane {
        offset: 0,
        col: 0,
        row: 0,
    }; 3];
    for (i, p) in out.iter_mut().enumerate() {
        let at = 6 + i * 5;
        let (offset, col, row) = (word(at)?, word(at + 1)? as i32, word(at + 2)? as i32);
        let sub = if i == 0 { 1 } else { 2 };
        if col <= 0 || row <= 0 || word(at + 3)? != sub || word(at + 4)? != sub {
            return None;
        }
        *p = Plane {
            offset: offset as usize,
            col: col as usize,
            row: row as usize,
        };
    }
    Some((out, alloc as usize / 8, depth))
}

/// The decoded-buffer layout an output format describes.
fn layout(format: &Format, info: &NalStreamInfo) -> std::result::Result<Layout, String> {
    let (width, height) = (
        format
            .i32(c"width")
            .ok_or("output format without a width")?,
        format
            .i32(c"height")
            .ok_or("output format without a height")?,
    );
    let (cx, cy, w, h) = info.crop;
    let crop = (
        format.i32(c"crop-left"),
        format.i32(c"crop-top"),
        format.i32(c"crop-right"),
        format.i32(c"crop-bottom"),
    );
    let origin = match crop {
        (Some(l), Some(t), Some(r), Some(b)) if l >= 0 && t >= 0 => {
            if ((r - l + 1) as u32, (b - t + 1) as u32) != (w, h) {
                return Err(format!(
                    "decoded picture is {}x{}, expected {w}x{h}",
                    r - l + 1,
                    b - t + 1
                ));
            }
            (l as usize, t as usize)
        }
        _ if (width as u32, height as u32) == (w, h) => (0, 0),
        _ if (width as u32, height as u32) == info.coded => (cx as usize, cy as usize),
        _ => {
            return Err(format!(
                "decoded picture is {width}x{height}, expected {w}x{h}"
            ));
        }
    };
    let (planes, bytes, bits) = match format.buffer(c"image-data").and_then(|b| media_image(&b)) {
        Some(image) => image,
        None => {
            let stride = format.i32(c"stride").filter(|&s| s > 0).unwrap_or(width) as usize;
            let slice = format
                .i32(c"slice-height")
                .filter(|&s| s > 0)
                .unwrap_or(height) as usize;
            let luma = stride * slice;
            let p = |offset, col, row| Plane { offset, col, row };
            match format.i32(c"color-format") {
                Some(COLOR_YUV420_PLANAR) => (
                    [
                        p(0, 1, stride),
                        p(luma, 1, stride.div_ceil(2)),
                        p(
                            luma + stride.div_ceil(2) * slice.div_ceil(2),
                            1,
                            stride.div_ceil(2),
                        ),
                    ],
                    1,
                    8,
                ),
                Some(COLOR_YUV420_SEMIPLANAR) => (
                    [p(0, 1, stride), p(luma, 2, stride), p(luma + 1, 2, stride)],
                    1,
                    8,
                ),
                Some(COLOR_YUV_P010) => (
                    [p(0, 2, stride), p(luma, 4, stride), p(luma + 2, 4, stride)],
                    2,
                    10,
                ),
                c => return Err(format!("decoded pictures in colour format {c:?}")),
            }
        }
    };
    if bits != info.bit_depth_luma {
        return Err(format!(
            "{bits}-bit decoded pictures for a {}-bit stream",
            info.bit_depth_luma
        ));
    }
    Ok(Layout {
        planes,
        bytes,
        bits,
        origin,
    })
}

/// Copy one decoded 4:2:0 buffer into a planar frame of the stream's output size.
fn copy_out(
    buf: &[u8],
    l: &Layout,
    info: &NalStreamInfo,
) -> std::result::Result<VideoFrame, String> {
    let (w, h) = (info.crop.2 as usize, info.crop.3 as usize);
    let (cw, ch) = (w.div_ceil(2), h.div_ceil(2));
    let (ox, oy) = l.origin;
    let geometry = [
        (w, h, ox, oy),
        (cw, ch, ox / 2, oy / 2),
        (cw, ch, ox / 2, oy / 2),
    ];
    for (p, &(pw, ph, px, py)) in l.planes.iter().zip(&geometry) {
        let last = p.offset + (py + ph - 1) * p.row + (px + pw - 1) * p.col + l.bytes;
        if last > buf.len() {
            return Err(format!(
                "decoded buffer of {} bytes is smaller than the picture",
                buf.len()
            ));
        }
    }
    let data = if l.bytes == 1 {
        let plane = |p: &Plane, (pw, ph, px, py): (usize, usize, usize, usize)| {
            let mut out = pool::take_u8(pw * ph);
            for y in 0..ph {
                let start = p.offset + (py + y) * p.row + px * p.col;
                if p.col == 1 {
                    out.extend_from_slice(&buf[start..start + pw]);
                } else {
                    out.extend((0..pw).map(|x| buf[start + x * p.col]));
                }
            }
            Arc::new(out)
        };
        PixelData::Yuv8 {
            planes: [
                plane(&l.planes[0], geometry[0]),
                plane(&l.planes[1], geometry[1]),
                plane(&l.planes[2], geometry[2]),
            ],
            chroma: Chroma::C420,
            alpha: None,
        }
    } else {
        let shift = 16 - l.bits;
        let plane = |p: &Plane, (pw, ph, px, py): (usize, usize, usize, usize)| {
            let mut out = pool::take_u16(pw * ph);
            for y in 0..ph {
                let start = p.offset + (py + y) * p.row + px * p.col;
                out.extend((0..pw).map(|x| {
                    let i = start + x * p.col;
                    u16::from_ne_bytes([buf[i], buf[i + 1]]) >> shift
                }));
            }
            Arc::new(out)
        };
        PixelData::Yuv16 {
            planes: [
                plane(&l.planes[0], geometry[0]),
                plane(&l.planes[1], geometry[1]),
                plane(&l.planes[2], geometry[2]),
            ],
            chroma: Chroma::C420,
            bits: l.bits,
            alpha: None,
        }
    };
    Ok(VideoFrame {
        width: w as u32,
        height: h as u32,
        data,
        color: info.color,
        par: info.par,
        pts: filmcraft_engine::time::Tick::ZERO,
    })
}

/// Streams MediaCodec is not asked to take (as VideoToolbox's `layout`).
fn check_stream(info: &NalStreamInfo) -> std::result::Result<(), String> {
    if info.interlaced {
        return Err("field-coded H.264".into());
    }
    if info.chroma_format_idc != 1 {
        return Err(format!("chroma_format_idc {}", info.chroma_format_idc));
    }
    if info.bit_depth_luma != info.bit_depth_chroma || !matches!(info.bit_depth_luma, 8 | 10) {
        return Err(format!(
            "{}-bit luma / {}-bit chroma",
            info.bit_depth_luma, info.bit_depth_chroma
        ));
    }
    let (cx, cy, w, h) = info.crop;
    if w == 0
        || h == 0
        || w > 8192
        || h > 8192
        || cx.saturating_add(w) > info.coded.0
        || cy.saturating_add(h) > info.coded.1
    {
        return Err(format!("picture size {w}x{h}"));
    }
    Ok(())
}

/// Annex B start code.
const START: [u8; 4] = [0, 0, 0, 1];

/// The record's parameter sets as MediaCodec's codec-specific data: H.264 `csd-0` = SPS,
/// `csd-1` = PPS; HEVC `csd-0` = VPS + SPS + PPS. All of them in Annex B, in record order.
fn csd(info: &NalStreamInfo) -> (Vec<u8>, Vec<u8>, Vec<u8>) {
    let (mut csd0, mut csd1, mut all) = (Vec::new(), Vec::new(), Vec::new());
    for p in info.parameter_sets.iter().filter(|p| !p.is_empty()) {
        let t = info.nal_type(p[0]);
        let to = if info.codec == NalCodec::H264 && t == 8 {
            &mut csd1
        } else {
            &mut csd0
        };
        for out in [to, &mut all] {
            out.extend_from_slice(&START);
            out.extend_from_slice(p);
        }
    }
    (csd0, csd1, all)
}

/// Google's software codecs (what `MediaCodecInfo.isSoftwareOnly` reports for them) and the
/// emulator's goldfish codecs (Codec2 and the older OMX names).
fn is_software_codec(name: &str) -> bool {
    [
        "c2.android.",
        "OMX.google.",
        "c2.goldfish.",
        "OMX.android.goldfish.",
    ]
    .iter()
    .any(|p| name.starts_with(p))
}

fn codec_name(codec: &Codec) -> Option<String> {
    let api = optional();
    let get = api.get_name?;
    let mut out: *mut c_char = std::ptr::null_mut();
    // SAFETY: valid codec; on success `out` is a NUL-terminated name we release below.
    unsafe {
        if get(codec.ptr(), &mut out) != 0 || out.is_null() {
            return None;
        }
        let name = CStr::from_ptr(out).to_string_lossy().into_owned();
        if let Some(release) = api.release_name {
            release(codec.ptr(), out);
        }
        Some(name)
    }
}

/// Per codec type (H.264, HEVC): whether the platform's first decoder is a software one (0
/// unknown, 1 hardware, 2 software). What the codec is does not change with the policy, so the
/// memo stays valid when the overrides change; test hooks that pick another codec bypass it.
static DEFAULT_IS_SOFTWARE: [AtomicU8; 2] = [AtomicU8::new(0), AtomicU8::new(0)];

/// The memo slot for the codec `create` makes, `None` when a test hook picks another codec.
fn default_slot(info: &NalStreamInfo) -> Option<&'static AtomicU8> {
    if super::test_hooks::MISSING_CODEC.load(Ordering::Relaxed) {
        return None;
    }
    #[cfg(feature = "test-hooks")]
    if super::test_hooks::codec_name().is_some() {
        return None;
    }
    Some(
        &DEFAULT_IS_SOFTWARE[match info.codec {
            NalCodec::H264 => 0,
            NalCodec::Hevc => 1,
        }],
    )
}

/// After a latency wait timed out with `in_flight` pictures queued: the raised allowance
/// (`extra`, kept across runs and capped) and the count kept (pictures beyond the cap count as
/// dropped).
fn after_latency_timeout(in_flight: usize, base: usize, extra: usize) -> (usize, usize) {
    let extra = (extra + in_flight.saturating_sub(base + extra)).min(MAX_EXTRA_LATENCY);
    (in_flight.min(base + extra), extra)
}

/// The codec the factory asks for: the platform's first decoder for the MIME type (test hooks
/// may name one, or ask for a type no device has).
fn create(info: &NalStreamInfo) -> std::result::Result<Codec, String> {
    let mime = match info.codec {
        NalCodec::H264 => c"video/avc",
        NalCodec::Hevc => c"video/hevc",
    };
    let mime = if super::test_hooks::MISSING_CODEC.load(Ordering::Relaxed) {
        c"video/x-senko-missing"
    } else {
        mime
    };
    #[cfg(feature = "test-hooks")]
    if let Some(name) = super::test_hooks::codec_name() {
        let name = std::ffi::CString::new(name).map_err(|e| e.to_string())?;
        // SAFETY: NUL-terminated name; null when there is no such codec.
        let p = unsafe { sys::AMediaCodec_createCodecByName(name.as_ptr()) };
        return NonNull::new(p)
            .map(Codec)
            .ok_or_else(|| format!("no MediaCodec named {name:?}"));
    }
    #[cfg(feature = "test-hooks")]
    super::test_hooks::CODECS_CREATED.fetch_add(1, Ordering::Relaxed);
    // SAFETY: NUL-terminated MIME type; null when no decoder takes it.
    let p = unsafe { sys::AMediaCodec_createDecoderByType(mime.as_ptr()) };
    NonNull::new(p)
        .map(Codec)
        .ok_or_else(|| format!("no MediaCodec decoder for {mime:?}"))
}

/// The MediaCodec decoder for one `avcC` / `hvcC` stream.
pub struct McDecoder {
    info: NalStreamInfo,
    codec: Codec,
    name: String,
    hardware: bool,
    /// The decoded-buffer layout, from the latest output format (`None` until known).
    layout: Option<Layout>,
    /// Pictures dequeued and not yet returned (presentation order).
    pending: Vec<DecodedFrame>,
    /// Access units queued whose picture has not come out yet.
    in_flight: usize,
    /// Pictures the codec holds beyond the reorder depth (learnt from latency waits that timed
    /// out; kept across runs).
    extra_latency: usize,
    /// The parameter sets in Annex B, sent again in band after a flush.
    params: Vec<u8>,
    resend_params: bool,
    /// The run started at a CRA / BLA picture: its RASL pictures are left out (as the software
    /// decoder does).
    skip_rasl: bool,
    first: bool,
    /// A failure while flushing (taken by [`super::HwDecoder::take_error`]).
    failed: Option<String>,
    /// A failure restarting the codec, reported by the next `decode`.
    broken: Option<String>,
    scratch: Vec<u8>,
}

impl McDecoder {
    /// A started decoder for the stream, or why MediaCodec does not take it (unsupported format,
    /// no decoder for the type, a software codec when `allow_software` is false, configuration
    /// refused).
    pub fn new(info: NalStreamInfo, allow_software: bool) -> std::result::Result<Self, String> {
        check_stream(&info)?;
        let slot = default_slot(&info);
        if !allow_software && slot.is_some_and(|s| s.load(Ordering::Relaxed) == 2) {
            return Err("the platform decoder is a software one".into());
        }
        let codec = create(&info)?;
        let name = codec_name(&codec).unwrap_or_default();
        let hardware = !is_software_codec(&name);
        if let Some(s) = slot.filter(|_| !name.is_empty()) {
            s.store(if hardware { 1 } else { 2 }, Ordering::Relaxed);
        }
        if !hardware && !allow_software {
            // Declined before configuring (dropping the codec only deletes it).
            return Err(format!("{name} is a software codec"));
        }
        let (csd0, csd1, params) = csd(&info);
        let format = Format::new()?;
        let mime = match info.codec {
            NalCodec::H264 => c"video/avc",
            NalCodec::Hevc => c"video/hevc",
        };
        format.set_str(c"mime", mime);
        format.set_i32(c"width", info.crop.2 as i32);
        format.set_i32(c"height", info.crop.3 as i32);
        // Android's own AVC heuristic (3/4 byte per coded pixel, at least 1 MiB); a larger sample
        // errors into the software fallback.
        let (cw, ch) = (info.coded.0 as i32, info.coded.1 as i32);
        format.set_i32(
            c"max-input-size",
            (cw.saturating_mul(ch) / 4 * 3).max(1 << 20),
        );
        if info.bit_depth_luma == 10 {
            // Ask for P010 (honoured from API 33), so codecs that would convert to 8-bit keep
            // 10 bits instead of failing at the first picture.
            format.set_i32(c"color-format", COLOR_YUV_P010);
        }
        format.set_buffer(c"csd-0", &csd0);
        if !csd1.is_empty() {
            format.set_buffer(c"csd-1", &csd1);
        }
        // SAFETY: valid codec and format (copied by configure); no surface, crypto or flags
        // (a decoder with ByteBuffer output).
        let status = unsafe {
            sys::AMediaCodec_configure(
                codec.ptr(),
                format.0.as_ptr(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                0,
            )
        };
        if status != sys::media_status_t::AMEDIA_OK {
            return Err(format!("{name}: configure failed ({})", status.0));
        }
        // SAFETY: a configured codec.
        let status = unsafe { sys::AMediaCodec_start(codec.ptr()) };
        if status != sys::media_status_t::AMEDIA_OK {
            return Err(format!("{name}: start failed ({})", status.0));
        }
        let display = if name.is_empty() {
            "MediaCodec".to_string()
        } else {
            format!("MediaCodec {name}")
        };
        Ok(Self {
            info,
            codec,
            name: display,
            hardware,
            layout: None,
            pending: Vec::new(),
            in_flight: 0,
            extra_latency: 0,
            params,
            resend_params: false,
            skip_rasl: false,
            first: true,
            failed: None,
            broken: None,
            scratch: Vec::new(),
        })
    }

    /// Queue `data` (one Annex B access unit, or nothing with `flags` end of stream), draining
    /// pictures while MediaCodec has no free input buffer.
    fn submit(&mut self, data: &[u8], pts: i64, flags: u32) -> std::result::Result<(), String> {
        let deadline = Instant::now() + STALL;
        let index = loop {
            // SAFETY: a started codec.
            let i = unsafe { sys::AMediaCodec_dequeueInputBuffer(self.codec.ptr(), 0) };
            if i >= 0 {
                break i as usize;
            }
            if i != sys::AMEDIACODEC_INFO_TRY_AGAIN_LATER as isize {
                return Err(format!("{}: no input buffer ({i})", self.name));
            }
            self.drain(POLL_US)?;
            if Instant::now() > deadline {
                return Err(format!("{}: takes no input", self.name));
            }
        };
        let mut capacity = 0usize;
        // SAFETY: `index` is an input buffer we own until it is queued; the NDK returns its
        // address and size.
        let ptr =
            unsafe { sys::AMediaCodec_getInputBuffer(self.codec.ptr(), index, &mut capacity) };
        if ptr.is_null() || capacity < data.len() {
            return Err(format!(
                "{}: a {}-byte sample does not fit a {capacity}-byte input buffer",
                self.name,
                data.len()
            ));
        }
        // SAFETY: the buffer holds `capacity` >= `data.len()` writable bytes and does not overlap
        // `data`.
        unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
        let time = pts.wrapping_add(PTS_BIAS) as u64;
        // SAFETY: queues the buffer we filled (offset 0, `data.len()` bytes).
        let status = unsafe {
            sys::AMediaCodec_queueInputBuffer(self.codec.ptr(), index, 0, data.len(), time, flags)
        };
        if status != sys::media_status_t::AMEDIA_OK {
            return Err(format!(
                "{}: queueing a sample failed ({})",
                self.name, status.0
            ));
        }
        if flags & sys::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM == 0 {
            self.in_flight += 1;
        }
        Ok(())
    }

    /// Dequeue every picture that is ready (the first wait up to `timeout_us`); true once the
    /// end of stream came out.
    fn drain(&mut self, timeout_us: i64) -> std::result::Result<bool, String> {
        let mut timeout = timeout_us;
        loop {
            let mut bi = sys::AMediaCodecBufferInfo {
                offset: 0,
                size: 0,
                presentationTimeUs: 0,
                flags: 0,
            };
            // SAFETY: a started codec and an out pointer to a local.
            let i =
                unsafe { sys::AMediaCodec_dequeueOutputBuffer(self.codec.ptr(), &mut bi, timeout) };
            timeout = 0;
            if i >= 0 {
                let index = i as usize;
                let r = self.take_output(index, &bi);
                // SAFETY: returns the buffer we dequeued (not rendered: there is no surface).
                unsafe { sys::AMediaCodec_releaseOutputBuffer(self.codec.ptr(), index, false) };
                r?;
                if bi.flags & sys::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM != 0 {
                    return Ok(true);
                }
                continue;
            }
            match i as i32 {
                sys::AMEDIACODEC_INFO_OUTPUT_FORMAT_CHANGED => {
                    // SAFETY: a started codec; the returned format is ours.
                    let format = Format::owned(unsafe {
                        sys::AMediaCodec_getOutputFormat(self.codec.ptr())
                    });
                    self.layout = format.and_then(|f| layout(&f, &self.info).ok());
                }
                sys::AMEDIACODEC_INFO_OUTPUT_BUFFERS_CHANGED => {}
                sys::AMEDIACODEC_INFO_TRY_AGAIN_LATER => return Ok(false),
                e => return Err(format!("{}: decoding failed ({e})", self.name)),
            }
        }
    }

    /// Copy out one dequeued output buffer.
    fn take_output(
        &mut self,
        index: usize,
        bi: &sys::AMediaCodecBufferInfo,
    ) -> std::result::Result<(), String> {
        if bi.flags & sys::AMEDIACODEC_BUFFER_FLAG_CODEC_CONFIG != 0 {
            return Ok(());
        }
        if bi.size <= 0 {
            // End of stream or a picture the codec dropped.
            if bi.flags & sys::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM == 0 {
                self.in_flight = self.in_flight.saturating_sub(1);
            }
            return Ok(());
        }
        self.in_flight = self.in_flight.saturating_sub(1);
        if self.layout.is_none() {
            self.layout = self.read_layout(index)?.into();
        }
        let Some(l) = self.layout.as_ref() else {
            return Err(format!("{}: unknown decoded picture layout", self.name));
        };
        let mut capacity = 0usize;
        // SAFETY: `index` is an output buffer we dequeued and have not released.
        let ptr =
            unsafe { sys::AMediaCodec_getOutputBuffer(self.codec.ptr(), index, &mut capacity) };
        let (offset, size) = (bi.offset.max(0) as usize, bi.size as usize);
        if ptr.is_null() || offset.saturating_add(size) > capacity {
            return Err(format!("{}: decoded buffer out of range", self.name));
        }
        // SAFETY: the buffer is mapped for `capacity` bytes until it is released, which happens
        // after this copy.
        let buf = unsafe { std::slice::from_raw_parts(ptr.add(offset), size) };
        let frame = copy_out(buf, l, &self.info).map_err(|e| format!("{}: {e}", self.name))?;
        self.pending.push(DecodedFrame {
            pts: bi.presentationTimeUs.wrapping_sub(PTS_BIAS),
            frame,
            draft: false,
        });
        Ok(())
    }

    /// The layout from the codec's output format, or this buffer's own format (API 28).
    fn read_layout(&self, index: usize) -> std::result::Result<Layout, String> {
        // SAFETY: a started codec; the returned format is ours.
        let output = Format::owned(unsafe { sys::AMediaCodec_getOutputFormat(self.codec.ptr()) });
        let first = output.as_ref().map(|f| layout(f, &self.info));
        if let Some(Ok(l)) = first {
            return Ok(l);
        }
        let from_buffer = optional().buffer_format.and_then(|get| {
            // SAFETY: `index` is a dequeued output buffer; the returned format is ours.
            Format::owned(unsafe { get(self.codec.ptr(), index) })
        });
        match (from_buffer.map(|f| layout(&f, &self.info)), first) {
            (Some(Ok(l)), _) => Ok(l),
            (Some(Err(e)), _) | (None, Some(Err(e))) => Err(format!("{}: {e}", self.name)),
            _ => Err(format!("{}: no output format", self.name)),
        }
    }

    /// Back to the configured, flushed state (references dropped).
    fn restart(&mut self) {
        // SAFETY: a started codec; flushing discards queued input and output.
        let status = unsafe { sys::AMediaCodec_flush(self.codec.ptr()) };
        if status != sys::media_status_t::AMEDIA_OK {
            self.broken = Some(format!("{}: flush failed ({})", self.name, status.0));
        }
        self.in_flight = 0;
        self.resend_params = true;
        self.skip_rasl = false;
        self.first = true;
    }
}

impl VideoDecoder for McDecoder {
    fn decode(&mut self, sample: &[u8], pts: i64) -> Result<Vec<DecodedFrame>> {
        if let Some(e) = self.broken.take() {
            return Err(CodecError::Decode(e));
        }
        if self.info.codec == NalCodec::Hevc {
            let types = self.info.nal_types(sample);
            if types.iter().any(|t| (16..=23).contains(t)) {
                // CRA / BLA starting a run: its RASL pictures reference pictures never decoded.
                self.skip_rasl = self.first
                    && types
                        .iter()
                        .any(|t| (16..=21).contains(t) && !(19..=20).contains(t));
            } else if self.skip_rasl && types.iter().any(|t| matches!(t, 8 | 9)) {
                self.first = false;
                return Ok(Vec::new());
            }
        }
        self.first = false;
        let mut data = std::mem::take(&mut self.scratch);
        data.clear();
        if self.resend_params {
            data.extend_from_slice(&self.params);
        }
        for nal in self.info.nals(sample) {
            data.extend_from_slice(&START);
            data.extend_from_slice(nal);
        }
        let queued = self.submit(&data, pts, 0);
        self.scratch = data;
        queued.map_err(CodecError::Decode)?;
        self.resend_params = false;
        self.drain(0).map_err(CodecError::Decode)?;
        let base = self.info.reorder + MAX_IN_FLIGHT;
        if self.pending.is_empty() && self.in_flight > base + self.extra_latency {
            let deadline = Instant::now() + LATENCY_WAIT;
            while self.pending.is_empty() && self.in_flight > base + self.extra_latency {
                self.drain(POLL_US).map_err(CodecError::Decode)?;
                if Instant::now() > deadline {
                    // The codec holds more pictures than the stream reorders (or dropped one):
                    // allow that many from now on instead of waiting on every sample.
                    (self.in_flight, self.extra_latency) =
                        after_latency_timeout(self.in_flight, base, self.extra_latency);
                    break;
                }
            }
        }
        Ok(std::mem::take(&mut self.pending))
    }

    fn flush(&mut self) -> Vec<DecodedFrame> {
        if !self.first {
            let finished = self
                .submit(&[], 0, sys::AMEDIACODEC_BUFFER_FLAG_END_OF_STREAM)
                .and_then(|()| {
                    let deadline = Instant::now() + STALL;
                    while !self.drain(POLL_US * 5)? {
                        if Instant::now() > deadline {
                            return Err(format!("{}: flushing did not finish", self.name));
                        }
                    }
                    Ok(())
                });
            if let Err(e) = finished {
                self.failed.get_or_insert(e);
            }
            // The codec takes no input after the end of stream until it is flushed.
            self.restart();
        }
        std::mem::take(&mut self.pending)
    }

    fn reset(&mut self) {
        if !self.first || self.in_flight > 0 {
            self.restart();
        }
        self.pending.clear();
        self.skip_rasl = false;
        self.first = true;
        self.failed = None;
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn is_random_access(&self, sample: &[u8]) -> Option<bool> {
        self.info.is_random_access(sample)
    }

    fn is_disposable(&self, sample: &[u8]) -> bool {
        self.info.is_disposable(sample)
    }
}

impl super::HwDecoder for McDecoder {
    fn is_hardware(&self) -> bool {
        self.hardware
    }

    fn take_error(&mut self) -> Option<String> {
        self.failed.take()
    }
}

/// Output layouts the emulator's codecs do not produce (they report `image-data` for planar
/// buffers of the display size): semi-planar and P010 buffers of the coded size, with and
/// without crop keys. Run on Android (`cargo test --lib --target aarch64-linux-android`).
#[cfg(test)]
mod tests {
    use super::*;

    /// A 4:2:0 stream with a 6×4 picture at (2, 2) of an 8×6 coded picture.
    fn info(bits: u32) -> NalStreamInfo {
        NalStreamInfo {
            codec: NalCodec::H264,
            length_size: 4,
            highest_tid: None,
            parameter_sets: Vec::new(),
            coded: (8, 6),
            crop: (2, 2, 6, 4),
            chroma_format_idc: 1,
            bit_depth_luma: bits,
            bit_depth_chroma: bits,
            interlaced: false,
            profile_idc: 100,
            color: Default::default(),
            par: (1, 1),
            reorder: 2,
        }
    }

    fn format(color: i32, crop: bool) -> Format {
        let f = Format::new().unwrap();
        f.set_i32(c"width", 8);
        f.set_i32(c"height", 6);
        f.set_i32(c"stride", 16);
        f.set_i32(c"slice-height", 8);
        f.set_i32(c"color-format", color);
        if crop {
            for (k, v) in [
                (c"crop-left", 2),
                (c"crop-top", 2),
                (c"crop-right", 7),
                (c"crop-bottom", 5),
            ] {
                f.set_i32(k, v);
            }
        }
        f
    }

    /// Luma sample (x, y) = x + 10 y, Cb = 100 + x + 10 y, Cr = 200 + x + 10 y (chroma units).
    fn expect_yuv8(frame: &VideoFrame) {
        let PixelData::Yuv8 { planes, chroma, .. } = &frame.data else {
            panic!("not 8-bit planar");
        };
        assert_eq!((frame.width, frame.height, *chroma), (6, 4, Chroma::C420));
        let luma: Vec<u8> = (2..6)
            .flat_map(|y| (2..8).map(move |x| (x + 10 * y) as u8))
            .collect();
        let cb: Vec<u8> = (1..3)
            .flat_map(|y| (1..4).map(move |x| (100 + x + 10 * y) as u8))
            .collect();
        let cr: Vec<u8> = cb.iter().map(|v| v + 100).collect();
        assert_eq!(planes[0].as_slice(), luma.as_slice());
        assert_eq!(planes[1].as_slice(), cb.as_slice());
        assert_eq!(planes[2].as_slice(), cr.as_slice());
    }

    fn nv12() -> Vec<u8> {
        let mut buf = vec![0u8; 16 * 8 * 3 / 2];
        for y in 0..6 {
            for x in 0..8 {
                buf[y * 16 + x] = (x + 10 * y) as u8;
            }
        }
        for y in 0..3 {
            for x in 0..4 {
                buf[128 + y * 16 + 2 * x] = (100 + x + 10 * y) as u8;
                buf[128 + y * 16 + 2 * x + 1] = (200 + x + 10 * y) as u8;
            }
        }
        buf
    }

    #[test]
    fn semi_planar_with_crop_keys() {
        let l = layout(&format(COLOR_YUV420_SEMIPLANAR, true), &info(8)).unwrap();
        assert_eq!(l.origin, (2, 2));
        expect_yuv8(&copy_out(&nv12(), &l, &info(8)).unwrap());
    }

    #[test]
    fn coded_size_without_crop_keys_uses_the_stream_crop() {
        let l = layout(&format(COLOR_YUV420_SEMIPLANAR, false), &info(8)).unwrap();
        assert_eq!(l.origin, (2, 2));
        expect_yuv8(&copy_out(&nv12(), &l, &info(8)).unwrap());
    }

    #[test]
    fn planar() {
        let mut buf = vec![0u8; 16 * 8 * 3 / 2];
        for y in 0..6 {
            for x in 0..8 {
                buf[y * 16 + x] = (x + 10 * y) as u8;
            }
        }
        for y in 0..3 {
            for x in 0..4 {
                buf[128 + y * 8 + x] = (100 + x + 10 * y) as u8;
                buf[128 + 32 + y * 8 + x] = (200 + x + 10 * y) as u8;
            }
        }
        let l = layout(&format(COLOR_YUV420_PLANAR, true), &info(8)).unwrap();
        expect_yuv8(&copy_out(&buf, &l, &info(8)).unwrap());
    }

    #[test]
    fn p010_keeps_the_top_ten_bits() {
        let mut buf = vec![0u8; 32 * 8 * 3 / 2];
        let put = |buf: &mut Vec<u8>, at: usize, v: u16| {
            buf[at..at + 2].copy_from_slice(&(v << 6).to_ne_bytes())
        };
        for y in 0..6 {
            for x in 0..8 {
                put(&mut buf, y * 32 + 2 * x, (x + 100 * y) as u16);
            }
        }
        for y in 0..3 {
            for x in 0..4 {
                put(&mut buf, 256 + y * 32 + 4 * x, (500 + x + 10 * y) as u16);
                put(
                    &mut buf,
                    256 + y * 32 + 4 * x + 2,
                    (900 + x + 10 * y) as u16,
                );
            }
        }
        let f = format(COLOR_YUV_P010, true);
        f.set_i32(c"stride", 32);
        let l = layout(&f, &info(10)).unwrap();
        let frame = copy_out(&buf, &l, &info(10)).unwrap();
        let PixelData::Yuv16 { planes, bits, .. } = &frame.data else {
            panic!("not 16-bit planar");
        };
        assert_eq!(*bits, 10);
        assert_eq!(planes[0][0], 2 + 200);
        assert_eq!(planes[0][23], 7 + 500);
        assert_eq!((planes[1][0], planes[2][0]), (511, 911));
        assert_eq!((planes[1][5], planes[2][5]), (523, 923));
        // An 8-bit codec output for a 10-bit stream is refused (the stream falls back).
        assert!(layout(&format(COLOR_YUV420_SEMIPLANAR, true), &info(10)).is_err());
    }

    #[test]
    fn media_image_describes_semi_planar() {
        let mut image = Vec::new();
        let mut w = |v: u32| image.extend_from_slice(&v.to_ne_bytes());
        for v in [1, 3, 8, 6, 8, 8] {
            w(v);
        }
        for p in [
            [0, 1, 16, 1, 1],
            [128, 2, 16, 2, 2],
            [129, 2, 16, 2, 2],
            [0; 5],
        ] {
            for v in p {
                w(v);
            }
        }
        let f = format(0x7F42_0888, true);
        f.set_buffer(c"image-data", &image);
        let l = layout(&f, &info(8)).unwrap();
        expect_yuv8(&copy_out(&nv12(), &l, &info(8)).unwrap());
        // Too small a buffer is an error, not a read out of bounds.
        assert!(copy_out(&nv12()[..150], &l, &info(8)).is_err());
    }

    #[test]
    fn latency_allowance_grows_once_and_is_capped() {
        // Base 4 (reorder 2 + 2), a codec holding 3 more: one timeout raises the allowance to 3.
        assert_eq!(after_latency_timeout(7, 4, 0), (7, 3));
        // The next sample (8 queued, one out) stays within it: no wait (7 <= 4 + 3).
        assert!(7 <= 4 + after_latency_timeout(7, 4, 0).1);
        // Dropped pictures stop counting at the cap.
        assert_eq!(
            after_latency_timeout(40, 4, 10),
            (4 + MAX_EXTRA_LATENCY, MAX_EXTRA_LATENCY)
        );
    }

    #[test]
    fn unknown_layouts_and_sizes_are_refused() {
        assert!(layout(&format(0x7F42_0888, true), &info(8)).is_err());
        let f = format(COLOR_YUV420_SEMIPLANAR, true);
        f.set_i32(c"crop-right", 6);
        assert!(layout(&f, &info(8)).is_err());
    }
}
