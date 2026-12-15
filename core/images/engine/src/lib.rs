//! Bounded, bytes-only PhotoCraft adapter. Call serially on a worker thread.
#![forbid(unsafe_code)]

use photocraft_engine::{
    Session,
    doc::{ColorMode, Document, PixelFormat, SampleType},
};
use photocraft_format::manifest::{ContentM, Manifest};
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::Cursor;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub mod outline;
pub mod workspace;

pub const MAX_SIDE: u32 = 2048;
pub const MAX_INPUT_BYTES: usize = 32 << 20;
const MAX_MANIFEST_BYTES: usize = 1 << 20;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("stale revision {expected}; current revision is {current}; refresh and retry")]
    Stale { expected: u64, current: u64 },
    #[error("invalid or unsupported input: {0}")]
    Invalid(String),
    #[error("PhotoCraft: {0}")]
    Upstream(String),
    #[error("upstream panic caught; operation was not committed")]
    Panic,
}
pub type Result<T> = std::result::Result<T, Error>;

/// Strict allowlist; numeric values are validated before any upstream dispatch.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Resize { width: f64, height: f64 },
    Rotate { degrees: f64 },
    FlipHorizontal,
    FlipVertical,
    Invert,
    Undo,
    Redo,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Preview {
    pub width: u32,
    pub height: u32,
    /// Row-major straight-alpha RGBA8, upstream CPU compositor conversion.
    pub rgba: Vec<u8>,
    pub revision: u64,
}

/// Owns exactly one private upstream session/document. Dropping releases history and pixels.
/// Revisions belong to this instance; reopening starts a new revision sequence and history.
pub struct ImageSession {
    session: Session,
    revision: u64,
    warnings: Vec<String>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::Invalid(message.into())
}
fn upstream(error: impl std::fmt::Display) -> Error {
    Error::Upstream(error.to_string())
}
fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).map_err(|_| Error::Panic)?
}
fn dimensions(width: f64, height: f64) -> Result<(u32, u32)> {
    if [width, height]
        .iter()
        .any(|v| !v.is_finite() || v.fract() != 0.0 || *v < 1.0 || *v > MAX_SIDE as f64)
    {
        return Err(invalid("dimensions must be integers in 1..=2048"));
    }
    Ok((width as u32, height as u32))
}
fn input_limit(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_INPUT_BYTES {
        return Err(invalid("input must contain 1..=32 MiB"));
    }
    Ok(())
}

impl ImageSession {
    /// Imports static RGB/RGBA 8-bit PNG only. Compressed metadata, animation and other
    /// depths/models are rejected rather than silently converted. No caller paths are accepted.
    pub fn import_png(bytes: &[u8]) -> Result<Self> {
        input_limit(bytes)?;
        guarded(|| {
            validate_png(bytes)?;
            let imported = photocraft_io::import("image.png", bytes).map_err(upstream)?;
            Self::from_document(imported.document, imported.warnings)
        })
    }

    /// Opens a bounded single-raster .pcraft ZIP. Advanced native documents are unsupported.
    pub fn open_native(bytes: &[u8]) -> Result<Self> {
        input_limit(bytes)?;
        guarded(|| {
            let zip = photocraft_format::zip::ZipReader::new(bytes).map_err(upstream)?;
            let raw = zip
                .read_by_name("manifest.json", MAX_MANIFEST_BYTES)
                .map_err(upstream)?;
            // Default serde recursion limit deliberately remains enabled here.
            let manifest: Manifest =
                serde_json::from_slice(&raw).map_err(|e| invalid(e.to_string()))?;
            validate_manifest(&manifest)?;
            let opts = photocraft_format::LoadOptions {
                max_manifest_bytes: MAX_MANIFEST_BYTES,
                max_blob_bytes: 1 << 20,
                max_total_bytes: 32 << 20,
                preserve_ids: false,
            };
            let doc = photocraft_format::load_from_bytes_with(bytes, &opts).map_err(upstream)?;
            Self::from_document(doc, Vec::new())
        })
    }

    fn from_document(doc: Document, warnings: Vec<String>) -> Result<Self> {
        dimensions(doc.size.width as f64, doc.size.height as f64)?;
        let surface = doc
            .layers
            .first()
            .and_then(|layer| layer.surface())
            .ok_or_else(|| invalid("missing raster surface"))?;
        // Tile indices alone cannot detect populated pixels beyond a partial edge tile.
        // Reject, rather than clip, so imported pixels are never silently discarded.
        let content = surface.content_bounds();
        if !content.is_empty() && !doc.bounds().contains_rect(&content) {
            return Err(invalid("native raster pixels lie outside the canvas"));
        }
        let mut session = Session::new();
        session.add_document(doc, None);
        let state = session
            .active_mut()
            .ok_or_else(|| invalid("missing document"))?;
        state.history.max_states = 32;
        state.history.max_bytes = 64 << 20;
        Ok(Self {
            session,
            revision: 1,
            warnings,
        })
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn import_warnings(&self) -> &[String] {
        &self.warnings
    }
    fn document(&self) -> Result<&Document> {
        self.session
            .active()
            .map(|state| state.doc.as_ref())
            .ok_or_else(|| invalid("closed session"))
    }
    fn check_revision(&self, expected: u64) -> Result<()> {
        if expected != self.revision {
            return Err(Error::Stale {
                expected,
                current: self.revision,
            });
        }
        Ok(())
    }
    pub fn apply_json(&mut self, expected_revision: u64, json: &str) -> Result<u64> {
        self.check_revision(expected_revision)?;
        if json.len() > 1024 {
            return Err(invalid("command exceeds 1024 bytes"));
        }
        let raw: Value = serde_json::from_str(json).map_err(|e| invalid(e.to_string()))?;
        let fields = raw
            .as_object()
            .ok_or_else(|| invalid("command must be an object"))?;
        let allowed: &[&str] = match fields.get("op").and_then(Value::as_str) {
            Some("resize") => &["op", "width", "height"],
            Some("rotate") => &["op", "degrees"],
            _ => &["op"],
        };
        if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
            return Err(invalid("unknown command parameter"));
        }
        let op = serde_json::from_str(json).map_err(|e| invalid(e.to_string()))?;
        self.apply(expected_revision, op)
    }
    pub fn apply(&mut self, expected_revision: u64, operation: Operation) -> Result<u64> {
        self.check_revision(expected_revision)?;
        let next = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("revision exhausted"))?;
        let (id, params) = command(operation)?;
        let backup = self
            .session
            .active()
            .cloned()
            .ok_or_else(|| invalid("closed session"))?;
        let result = guarded(|| self.session.execute(id, params).map_err(upstream));
        // This API exposes neither Fade nor scripting. Release their per-command side state,
        // and the journal, so they cannot grow outside the bounded history.
        self.session.journal.clear();
        self.session.edit_state = Default::default();
        self.session.file_menu = Default::default();
        match result {
            Ok(_) => {
                self.revision = next;
                Ok(next)
            }
            Err(error) => {
                if let Some(state) = self.session.active_mut() {
                    *state = backup;
                }
                Err(error)
            }
        }
    }
    pub fn preview(&self) -> Result<Preview> {
        guarded(|| {
            let doc = self.document()?;
            let image = photocraft_compose::render(doc, doc.bounds()).to_rgba8();
            Ok(Preview {
                width: doc.size.width,
                height: doc.size.height,
                rgba: image.pixels,
                revision: self.revision,
            })
        })
    }
    /// Native editable bytes. Does not mark saved or write disk; platform stores must atomically
    /// persist the returned bytes and associate them with this instance/revision.
    pub fn save_native(&self) -> Result<Vec<u8>> {
        guarded(|| {
            photocraft_format::save_to_bytes(self.document()?, &Default::default())
                .map_err(upstream)
        })
    }
    /// Flat PNG copy, with XMP/free-form text disabled; the editable document is unchanged.
    pub fn export_png(&self) -> Result<Vec<u8>> {
        guarded(|| {
            let options = photocraft_io::ExportOptions {
                xmp: photocraft_io::XmpEmbed::None,
                ..Default::default()
            };
            let result =
                photocraft_io::export(self.document()?, "png", &options).map_err(upstream)?;
            if !result.warnings.is_empty() {
                return Err(upstream(result.warnings.join("; ")));
            }
            Ok(result.bytes)
        })
    }
}

pub(crate) fn command(operation: Operation) -> Result<(&'static str, Value)> {
    let id = match operation {
        Operation::Resize { width, height } => {
            let (width, height) = dimensions(width, height)?;
            return Ok((
                "image.imageSize",
                json!({"width":width,"height":height,"resample":"nearest"}),
            ));
        }
        Operation::Rotate { degrees } => match degrees {
            90.0 => "image.imageRotation.90cw",
            180.0 => "image.imageRotation.180",
            270.0 => "image.imageRotation.90ccw",
            _ => return Err(invalid("rotation must be 90, 180 or 270 clockwise degrees")),
        },
        Operation::FlipHorizontal => "image.imageRotation.flipCanvasHorizontal",
        Operation::FlipVertical => "image.imageRotation.flipCanvasVertical",
        Operation::Invert => "image.adjustments.invert",
        Operation::Undo => "edit.undo",
        Operation::Redo => "edit.redo",
    };
    Ok((id, json!({})))
}

fn validate_png(bytes: &[u8]) -> Result<()> {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Err(invalid("expected PNG"));
    }
    // Reject compressed metadata before any upstream decoder can inflate it. Chunk contents
    // and checksums are still decoded/validated by the real codecs, not by this scanner.
    let mut remaining = bytes.get(8..).ok_or_else(|| invalid("truncated PNG"))?;
    while !remaining.is_empty() {
        let header = remaining
            .get(..8)
            .ok_or_else(|| invalid("truncated PNG chunk"))?;
        let length = u32::from_be_bytes(header[..4].try_into().map_err(upstream)?) as usize;
        if !matches!(
            &header[4..8],
            b"IHDR" | b"IDAT" | b"IEND" | b"sRGB" | b"gAMA" | b"cHRM" | b"pHYs"
        ) {
            return Err(invalid(
                "unsupported PNG chunk (metadata, palette, or animation)",
            ));
        }
        remaining = remaining
            .get(
                length
                    .checked_add(12)
                    .ok_or_else(|| invalid("PNG length overflow"))?..,
            )
            .ok_or_else(|| invalid("truncated PNG chunk"))?;
    }
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_limits(png::Limits { bytes: 32 << 20 });
    let reader = decoder.read_info().map_err(upstream)?;
    let info = reader.info();
    dimensions(info.width as f64, info.height as f64)?;
    if info.bit_depth != png::BitDepth::Eight
        || !matches!(info.color_type, png::ColorType::Rgb | png::ColorType::Rgba)
    {
        return Err(invalid("only RGB/RGBA 8-bit PNG is supported"));
    }
    Ok(())
}

fn validate_manifest(manifest: &Manifest) -> Result<()> {
    let d = &manifest.document;
    dimensions(d.size.width as f64, d.size.height as f64)?;
    // Geometry is outside this raster-only API. Finite-but-extreme guides/paths can
    // overflow during a successful resize and make a later native save fail.
    if !d.guides.horizontal.is_empty()
        || !d.guides.vertical.is_empty()
        || !d.paths.is_empty()
        || d.work_path.is_some()
        || d.clipping_path.is_some()
        || !d.notes.is_empty()
        || !d.slices.is_empty()
        || d.measurement != Default::default()
    {
        return Err(invalid("native auxiliary geometry is unsupported"));
    }
    if !d.resolution_dpi.is_finite()
        || !(1.0..=10_000.0).contains(&d.resolution_dpi)
        || !d.global_light.angle.is_finite()
        || !d.global_light.altitude.is_finite()
    {
        return Err(invalid("native resolution/light values are invalid"));
    }
    if d.layers.len() != 1
        || !d.channels.is_empty()
        || d.selection.is_some()
        || d.quick_mask.is_some()
        || !d.patterns.is_empty()
        || !d.layer_comps.is_empty()
        || d.last_document_state.is_some()
        || d.timeline.is_some()
        || d.icc_profile.is_some()
    {
        return Err(invalid(
            "native format scope is one raster layer without auxiliary surfaces or profiles",
        ));
    }
    let layer = d
        .layers
        .first()
        .ok_or_else(|| invalid("missing raster layer"))?;
    if !layer.opacity.is_finite()
        || !(0.0..=1.0).contains(&layer.opacity)
        || !layer.fill_opacity.is_finite()
        || !(0.0..=1.0).contains(&layer.fill_opacity)
        || layer.effects.reference.is_some()
    {
        return Err(invalid(
            "native layer opacity or effect geometry is invalid",
        ));
    }
    if layer.mask.is_some()
        || layer.vector_mask.is_some()
        || !layer.effects.items.is_empty()
        || layer.fill_cache.is_some()
        || layer.video.is_some()
    {
        return Err(invalid(
            "native layer masks, effects, caches and video are unsupported",
        ));
    }
    let ContentM::Raster { surface } = &layer.content else {
        return Err(invalid("native layer must be raster"));
    };
    // Check all raster coordinates before algorithms could iterate huge sparse bounds.
    let max_tx = d.size.width.div_ceil(256) as i32;
    let max_ty = d.size.height.div_ceil(256) as i32;
    if surface.tiles.len() > (max_tx * max_ty) as usize
        || surface
            .tiles
            .iter()
            .any(|t| t.tx < 0 || t.ty < 0 || t.tx >= max_tx || t.ty >= max_ty)
    {
        return Err(invalid("native tiles lie outside the bounded canvas"));
    }
    if surface.format != PixelFormat::RGBA8 || d.mode != ColorMode::Rgb || d.depth != SampleType::U8
    {
        return Err(invalid("native raster must be RGBA8"));
    }
    Ok(())
}
