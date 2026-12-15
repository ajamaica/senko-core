//! Reject oversized declarations before upstream allocates decoded pixels.
use super::{MAX_DIMENSION, MAX_PIXELS, check_input, check_size};
use crate::{Result, invalid, upstream};
use photocraft_format::manifest::{ContentM, LayerM};
use photocraft_psd::layer::{LayerRecord, MaskData, Rect};
use serde::Deserialize;
#[path = "bounds/affinity.rs"]
mod affinity;
#[path = "bounds/affinity_stream.rs"]
mod affinity_stream;
#[path = "bounds/pdn.rs"]
mod pdn;
#[path = "bounds/pdn_nrbf.rs"]
mod pdn_nrbf;

const MAX_DECODED_BYTES: u64 = 512 << 20;

pub(super) fn native_options() -> photocraft_format::LoadOptions {
    photocraft_format::LoadOptions {
        max_manifest_bytes: 8 << 20,
        max_blob_bytes: 128 << 20,
        max_total_bytes: MAX_DECODED_BYTES,
        preserve_ids: true,
    }
}

fn decode(bytes: &[u8]) -> Result<photocraft_codecs::Image> {
    photocraft_codecs::decode_with(
        bytes,
        &photocraft_codecs::DecodeOptions {
            limits: photocraft_codecs::Limits {
                max_width: MAX_DIMENSION,
                max_height: MAX_DIMENSION,
                max_pixels: MAX_PIXELS,
                max_alloc: MAX_DECODED_BYTES,
            },
            keep_orientation: true,
        },
    )
    .map_err(upstream)
}

fn ora(bytes: &[u8]) -> Result<()> {
    let zip = photocraft_format::zip::ZipReader::new(bytes).map_err(upstream)?;
    let xml = zip.read_by_name("stack.xml", 8 << 20).map_err(upstream)?;
    let tree = roxmltree::Document::parse(std::str::from_utf8(&xml).map_err(upstream)?)
        .map_err(upstream)?;
    let root = tree.root_element();
    let side = |name| {
        root.attribute(name)
            .and_then(|s| s.trim().parse::<u64>().ok())
            .ok_or_else(|| invalid("invalid ORA canvas dimensions"))
    };
    check_size(side("w")?, side("h")?)?;
    let mut count = 0;
    let mut total = 0u64;
    for node in root
        .descendants()
        .filter(|n| n.has_tag_name("layer") || n.has_tag_name("stack"))
    {
        count += 1;
        if count > 2049 {
            return Err(invalid("ORA exceeds 2048 layers"));
        }
        if !node.has_tag_name("layer") {
            continue;
        }
        if let Some(entry) = node.attribute("src").and_then(|s| zip.find(s.trim())) {
            let data = zip.read(entry, 128 << 20).map_err(upstream)?;
            let image = decode(&data)?;
            let (w, h) = image.dimensions();
            total = total.saturating_add(
                u64::from(w)
                    .saturating_mul(u64::from(h))
                    .saturating_mul(8)
                    .max(image.data().len() as u64),
            );
            if total > MAX_DECODED_BYTES {
                return Err(invalid("ORA layers exceed the 512 MiB working budget"));
            }
        }
    }
    Ok(())
}

fn raw(bytes: &[u8]) -> Result<()> {
    let limits = photocraft_raw::Limits {
        max_width: MAX_DIMENSION,
        max_height: MAX_DIMENSION,
        max_pixels: MAX_PIXELS,
        max_alloc: MAX_DECODED_BYTES,
    };
    match photocraft_raw::decode(bytes, &limits) {
        Ok(_) | Err(photocraft_raw::RawError::Unsupported(_)) => (),
        Err(e) => return Err(upstream(e)),
    }
    // Development may choose any embedded JPEG for colour fitting, or use the
    // largest one as an unsupported-sensor fallback. Bound every candidate.
    for preview in photocraft_raw::embedded_previews(bytes) {
        decode(preview.jpeg)?;
    }
    Ok(())
}

fn svg(bytes: &[u8]) -> Result<()> {
    svg_tree(bytes, &mut 0, true)
}

fn svg_tree(bytes: &[u8], total: &mut u64, resolve_images: bool) -> Result<()> {
    use std::io::Read;
    let mut inflated = Vec::new();
    let xml = if bytes.starts_with(&[0x1f, 0x8b]) {
        flate2::read::MultiGzDecoder::new(bytes)
            .take(photocraft_io::svg::MAX_INFLATED_BYTES + 1)
            .read_to_end(&mut inflated)
            .map_err(upstream)?;
        if inflated.len() as u64 > photocraft_io::svg::MAX_INFLATED_BYTES {
            return Err(invalid("SVG exceeds the 128 MiB inflated XML budget"));
        }
        inflated.as_slice()
    } else {
        bytes
    };
    // The XML parser itself recurses; check depth before calling it.
    if nesting_depth(xml, photocraft_io::svg::MAX_XML_DEPTH) > photocraft_io::svg::MAX_XML_DEPTH {
        return Err(invalid("SVG elements are nested beyond 512 levels"));
    }
    let tree = roxmltree::Document::parse_with_options(
        std::str::from_utf8(xml).map_err(upstream)?,
        roxmltree::ParsingOptions {
            allow_dtd: true,
            nodes_limit: 50_000,
        },
    )
    .map_err(upstream)?;
    for node in tree.descendants() {
        if node.ancestors().take(514).count() > 513 {
            return Err(invalid("SVG elements are nested beyond 512 levels"));
        }
        if !resolve_images || !node.has_tag_name("image") {
            continue;
        }
        for attribute in node.attributes().filter(|a| a.name() == "href") {
            // Use the same forgiving data-URL decoder as usvg (including whitespace,
            // percent escapes and unpadded base64). Invalid images are ignored by usvg.
            let Ok(url) = data_url::DataUrl::process(attribute.value()) else {
                continue;
            };
            let Ok((data, _)) = url.decode_to_vec() else {
                continue;
            };
            *total = total.saturating_add(data.len() as u64);
            if *total > MAX_DECODED_BYTES {
                return Err(invalid(
                    "SVG embedded images exceed the 512 MiB working budget",
                ));
            }
            if photocraft_codecs::detect(&data).is_some() {
                let image = decode(&data)?;
                *total = total.saturating_add(image.data().len() as u64);
                if *total > MAX_DECODED_BYTES {
                    return Err(invalid(
                        "SVG embedded images exceed the 512 MiB working budget",
                    ));
                }
            } else if photocraft_io::svg::is_svg(&data) || data.starts_with(&[0x1f, 0x8b]) {
                // The pinned importer disables <image> resolution inside embedded SVGs.
                // Their XML still needs the same depth and node allocation checks.
                svg_tree(&data, total, false)?;
            }
        }
    }
    Ok(())
}

pub(super) fn native(bytes: &[u8]) -> Result<()> {
    let archive = photocraft_format::zip::ZipReader::new(bytes).map_err(upstream)?;
    let raw = archive
        .read_by_name("manifest.json", 8 << 20)
        .map_err(upstream)?;
    // Same bounded nesting as the pinned format loader, including valid groups
    // deeper than serde_json's default 128-level limit.
    let (mut depth, mut quoted, mut escaped) = (0usize, false, false);
    for &b in &raw {
        if quoted {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                quoted = false;
            }
        } else {
            match b {
                b'"' => quoted = true,
                b'[' | b'{' => {
                    depth += 1;
                    if depth > 3 * (photocraft_format::MAX_GROUP_DEPTH + 1) + 64 {
                        return Err(invalid("native manifest nesting exceeds the format limit"));
                    }
                }
                b']' | b'}' => depth = depth.saturating_sub(1),
                _ => (),
            }
        }
    }
    let mut parser = serde_json::Deserializer::from_slice(&raw);
    parser.disable_recursion_limit();
    let value = serde_json::Value::deserialize(&mut parser).map_err(upstream)?;
    parser.end().map_err(upstream)?;
    fn storage(value: &serde_json::Value, total: &mut u64) -> Result<()> {
        match value {
            serde_json::Value::Object(map) => {
                if map.contains_key("default")
                    && let Some(tiles) = map.get("tiles").and_then(serde_json::Value::as_array)
                    && let Some(format) = map.get("format")
                {
                    let format: photocraft_engine::doc::PixelFormat =
                        serde_json::from_value(format.clone()).map_err(upstream)?;
                    *total = total.saturating_add(
                        (tiles.len() as u64)
                            .saturating_mul(256 * 256)
                            .saturating_mul(format.bytes_per_pixel() as u64),
                    );
                    if *total > MAX_DECODED_BYTES {
                        return Err(invalid("native tiles exceed the 512 MiB working budget"));
                    }
                }
                for v in map.values() {
                    storage(v, total)?;
                }
            }
            serde_json::Value::Array(a) => {
                for v in a {
                    storage(v, total)?;
                }
            }
            _ => (),
        }
        Ok(())
    }
    // Decode layers separately using the pinned loader's small recursion frames.
    let manifest = photocraft_format::read_manifest(bytes).map_err(upstream)?;
    check_size(
        manifest.document.size.width.into(),
        manifest.document.size.height.into(),
    )?;
    fn count(layers: &[LayerM], total: &mut usize) -> Result<()> {
        *total += layers.len();
        if *total > 2048 {
            return Err(invalid("document exceeds 2048 layers"));
        }
        for layer in layers {
            if let ContentM::Group { children, .. } = &layer.content {
                count(children, total)?;
            }
        }
        Ok(())
    }
    count(&manifest.document.layers, &mut 0)?;
    storage(&value, &mut 0)
}

fn rectangle(rect: Rect, channels: u64, depth: u16, total: &mut u64) -> Result<()> {
    let width = u64::try_from(rect.width()).map_err(|_| invalid("negative layer width"))?;
    let height = u64::try_from(rect.height()).map_err(|_| invalid("negative layer height"))?;
    // Group delimiters and vector-only layers legitimately have empty bounds.
    if width == 0 || height == 0 {
        return Ok(());
    }
    check_size(width, height)?;
    let bytes = width
        .saturating_mul(height)
        .saturating_mul(channels)
        .saturating_mul(u64::from(depth).div_ceil(8));
    *total = total.saturating_add(bytes);
    if *total > MAX_DECODED_BYTES {
        return Err(invalid("decoded layers exceed the 512 MiB working budget"));
    }
    Ok(())
}

fn layers(records: &[LayerRecord], depth: u16, total: &mut u64) -> Result<()> {
    if records.len() > 2048 {
        return Err(invalid("document exceeds 2048 layers"));
    }
    for layer in records {
        rectangle(layer.rect, layer.channels.len() as u64, depth, total)?;
        if let MaskData::Mask(mask) = &layer.mask {
            rectangle(mask.rect, 1, depth, total)?;
            if let Some(real) = mask.real {
                rectangle(real.rect, 1, depth, total)?;
            }
        }
    }
    Ok(())
}

pub(super) fn preflight(name: &str, bytes: &[u8]) -> Result<()> {
    check_input(bytes)?;
    if photocraft_format::is_pcraft(bytes) || name.to_ascii_lowercase().ends_with(".pcraft") {
        native(bytes)?;
        // Placement and Smart Object contents use IO's default native loader.
        // Validate tiles/blobs under mobile limits before allowing that path.
        photocraft_format::load_from_bytes_with(bytes, &native_options()).map_err(upstream)?;
        return Ok(());
    }
    let extension = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if photocraft_io::is_psd(bytes) {
        // Header parsing reads compressed channel records without decoding them.
        let file = photocraft_psd::PsdFile::from_bytes(bytes).map_err(upstream)?;
        check_size(file.header.width.into(), file.header.height.into())?;
        let mut total = 0;
        rectangle(
            Rect::from_xywh(0, 0, file.header.width, file.header.height),
            file.header.channels.into(),
            file.header.depth,
            &mut total,
        )?;
        layers(file.layers(), file.header.depth, &mut total)?;
    } else if photocraft_io::affinity::is_affinity(bytes)
        || photocraft_io::affinity::has_extension(name)
    {
        affinity::check(bytes)?;
    } else if extension == "ora"
        || (bytes.starts_with(b"PK\x03\x04")
            && photocraft_format::zip::ZipReader::new(bytes).is_ok_and(|z| {
                z.read_by_name("mimetype", 256)
                    .is_ok_and(|m| m.trim_ascii() == b"image/openraster")
            }))
    {
        ora(bytes)?;
    } else if extension == "pdn" || bytes.starts_with(b"PDN3") {
        pdn::check(bytes)?;
    } else if photocraft_raw::is_raw(bytes) {
        // DNG/NEF may also look like TIFF to the flat decoder. Sensor data wins.
        raw(bytes)?;
    } else if photocraft_codecs::detect(bytes).is_some() {
        // IO does not expose codec limits. Validate with its same pinned decoder
        // first, then release the pixels before its metadata-preserving import.
        let image = decode(bytes)?;
        if let Some(raw) = image
            .meta
            .photoshop_layers
            .as_deref()
            .filter(|raw| !raw.is_empty())
        {
            // A TIFF can carry PSD layers whose bounds exceed its composite.
            if let Ok((data, _)) = photocraft_psd::tiff::ImageSourceData::from_bytes(raw) {
                let mut total = 0;
                if let Some(info) = data.layer_info {
                    let depth = match image.sample_type() {
                        photocraft_codecs::SampleType::U8 => 8,
                        photocraft_codecs::SampleType::U16 => 16,
                        _ => 32,
                    };
                    layers(&info.layers, depth, &mut total)?;
                }
            }
        }
    } else if photocraft_io::svg::is_svg(bytes)
        || extension == "svg"
        || (extension == "svgz" && bytes.starts_with(&[0x1f, 0x8b]))
    {
        svg(bytes)?;
    }
    Ok(())
}

pub(super) fn contents(
    session: &photocraft_engine::Session,
    params: &serde_json::Value,
) -> Result<()> {
    use photocraft_engine::doc::{LayerContent, SmartSource};
    let state = session.active().ok_or_else(|| invalid("closed document"))?;
    let id = params
        .get("layer")
        .and_then(serde_json::Value::as_u64)
        .or(state.active_layer.map(|layer| layer.0))
        .ok_or_else(|| invalid("no active layer"))?;
    let layer = state
        .doc
        .walk()
        .into_iter()
        .find(|(_, _, layer)| layer.id.0 == id)
        .map(|(_, _, layer)| layer)
        .ok_or_else(|| invalid("missing layer"))?;
    if let LayerContent::Smart(smart) = &layer.content {
        match &smart.source {
            SmartSource::Embedded { file_name, bytes } => preflight(file_name, bytes)?,
            SmartSource::Linked { path } => {
                let embedded = photocraft_io::linked::find_linked_file(&state.doc.metadata, path)
                    .ok_or_else(|| {
                    invalid("linked contents need to be imported through Files")
                })?;
                preflight(&embedded.file_name, &embedded.bytes)?;
            }
        }
    }
    Ok(())
}

// Linear XML depth scanner from PhotoCraft v0.7.0 crates/io/src/svg.rs.
// Copyright 2026 ArtCraft Team and PhotoCraft contributors, MIT OR Apache-2.0.
fn nesting_depth(xml: &[u8], limit: usize) -> usize {
    let after = |from: usize, pat: &[u8]| -> usize {
        xml.get(from..)
            .and_then(|s| s.windows(pat.len()).position(|w| w == pat))
            .map_or(xml.len(), |p| {
                from.saturating_add(p).saturating_add(pat.len())
            })
    };
    // The byte after a tag's closing `>` (outside quotes) and whether the tag ended in `/>`.
    let tag_end = |from: usize| -> (usize, bool) {
        let (mut quote, mut last) = (None, b' ');
        for (k, &b) in xml.iter().enumerate().skip(from) {
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if b == b'"' || b == b'\'' => quote = Some(b),
                None if b == b'>' => return (k.saturating_add(1), last == b'/'),
                None => {
                    if !b.is_ascii_whitespace() {
                        last = b;
                    }
                }
            }
        }
        (xml.len(), false)
    };
    let (mut depth, mut deepest, mut i) = (0usize, 0usize, 0usize);
    while let Some(p) = xml.get(i..).and_then(|s| s.iter().position(|&b| b == b'<')) {
        let at = i.saturating_add(p);
        let rest = xml.get(at..).unwrap_or_default();
        i = if rest.starts_with(b"<!--") {
            after(at.saturating_add(4), b"-->")
        } else if rest.starts_with(b"<![CDATA[") {
            after(at.saturating_add(9), b"]]>")
        } else if rest.starts_with(b"<?") {
            after(at.saturating_add(2), b"?>")
        } else if rest.starts_with(b"<!") {
            tag_end(at.saturating_add(2)).0
        } else if rest.starts_with(b"</") {
            depth = depth.saturating_sub(1);
            tag_end(at.saturating_add(2)).0
        } else {
            let (end, self_closing) = tag_end(at.saturating_add(1));
            if !self_closing {
                depth = depth.saturating_add(1);
                deepest = deepest.max(depth);
                if deepest > limit {
                    return deepest;
                }
            }
            end
        };
    }
    deepest
}
