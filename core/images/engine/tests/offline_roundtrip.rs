use senko_images_engine::{Error, ImageSession, Operation};
use std::io::Cursor;

const PIXELS: [u8; 24] = [
    255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255, 0, 255, 255, 255, 255, 0,
    255, 255,
];
fn fixture() -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut bytes, 3, 2);
        enc.set_color(png::ColorType::Rgba);
        enc.set_depth(png::BitDepth::Eight);
        enc.write_header()
            .unwrap()
            .write_image_data(&PIXELS)
            .unwrap();
    }
    bytes
}
fn arranged(indices: &[usize], invert: bool) -> Vec<u8> {
    indices
        .iter()
        .flat_map(|&i| {
            let mut p = PIXELS[i * 4..i * 4 + 4].to_vec();
            if invert {
                for v in &mut p[..3] {
                    *v = 255 - *v;
                }
            }
            p
        })
        .collect()
}
#[test]
fn native_roundtrip_undo_redo_and_exact_png() {
    let mut session = ImageSession::import_png(&fixture()).unwrap();
    let initial = session.preview().unwrap();
    assert_eq!(initial.rgba, PIXELS);
    let rev = session.revision();
    session
        .apply(rev, Operation::Rotate { degrees: 90.0 })
        .unwrap();
    let rotated = session.preview().unwrap();
    assert_eq!((rotated.width, rotated.height), (2, 3));
    assert_eq!(rotated.rgba, arranged(&[3, 0, 4, 1, 5, 2], false));
    session.apply(session.revision(), Operation::Undo).unwrap();
    assert_eq!(session.preview().unwrap().rgba, PIXELS);
    session.apply(session.revision(), Operation::Redo).unwrap();
    assert_eq!(session.preview().unwrap().rgba, rotated.rgba);
    session
        .apply(session.revision(), Operation::Invert)
        .unwrap();
    let expected = arranged(&[3, 0, 4, 1, 5, 2], true);
    assert_eq!(session.preview().unwrap().rgba, expected);
    let native = session.save_native().unwrap();
    assert!(photocraft_format::is_pcraft(&native));
    let doc = photocraft_format::load_from_bytes(&native).unwrap();
    assert_eq!((doc.size.width, doc.size.height), (2, 3));
    drop(session);
    let mut reopened = ImageSession::open_native(&native).unwrap();
    assert_eq!(reopened.preview().unwrap().rgba, expected);
    let exported = reopened.export_png().unwrap();
    let mut png_decoder = png::Decoder::new(Cursor::new(exported));
    png_decoder.set_transformations(png::Transformations::ALPHA);
    let mut decoder = png_decoder.read_info().unwrap();
    let mut pixels = vec![0; decoder.output_buffer_size().unwrap()];
    let info = decoder.next_frame(&mut pixels).unwrap();
    assert_eq!((info.width, info.height), (2, 3));
    assert_eq!(&pixels[..info.buffer_size()], expected);
    reopened
        .apply(reopened.revision(), Operation::Invert)
        .unwrap();
    assert_eq!(reopened.preview().unwrap().rgba, rotated.rgba);
}
#[test]
fn flips_and_nearest_resize_change_real_pixels() {
    let mut s = ImageSession::import_png(&fixture()).unwrap();
    s.apply(s.revision(), Operation::FlipHorizontal).unwrap();
    assert_eq!(
        s.preview().unwrap().rgba,
        arranged(&[2, 1, 0, 5, 4, 3], false)
    );
    s.apply(s.revision(), Operation::FlipVertical).unwrap();
    assert_eq!(
        s.preview().unwrap().rgba,
        arranged(&[5, 4, 3, 2, 1, 0], false)
    );
    s.apply(
        s.revision(),
        Operation::Resize {
            width: 6.0,
            height: 4.0,
        },
    )
    .unwrap();
    let p = s.preview().unwrap();
    assert_eq!((p.width, p.height), (6, 4));
    assert_eq!(
        p.rgba,
        arranged(
            &[
                5, 5, 4, 4, 3, 3, 5, 5, 4, 4, 3, 3, 2, 2, 1, 1, 0, 0, 2, 2, 1, 1, 0, 0
            ],
            false
        )
    );
}
#[test]
fn rejected_commands_leave_pixels_history_and_revision_unchanged() {
    let mut s = ImageSession::import_png(&fixture()).unwrap();
    let rev = s.revision();
    for op in [
        Operation::Resize {
            width: f64::NAN,
            height: 2.0,
        },
        Operation::Resize {
            width: 0.0,
            height: 2.0,
        },
        Operation::Resize {
            width: 999999.0,
            height: 2.0,
        },
        Operation::Resize {
            width: 1.5,
            height: 2.0,
        },
        Operation::Rotate {
            degrees: f64::INFINITY,
        },
        Operation::Rotate { degrees: 45.0 },
    ] {
        assert!(s.apply(rev, op).is_err());
        assert_eq!(s.revision(), rev);
        assert_eq!(s.preview().unwrap().rgba, PIXELS);
    }
    for json in [
        r#"{"op":"file.open","path":"/tmp/a"}"#,
        r#"{"op":"invert","extra":true}"#,
        r#"{"op":"resize","width":"3","height":2}"#,
        r#"{"op":"rotate","degrees":1e999}"#,
        "{",
    ] {
        assert!(s.apply_json(rev, json).is_err());
        assert_eq!(s.revision(), rev);
    }
    assert!(s.apply(rev, Operation::Undo).is_err());
    s.apply(rev, Operation::Invert).unwrap();
    let changed = s.preview().unwrap();
    assert!(matches!(
        s.apply(rev, Operation::FlipHorizontal),
        Err(Error::Stale { .. })
    ));
    assert_eq!(s.preview().unwrap(), changed);
    s.apply(s.revision(), Operation::Undo).unwrap();
    assert_eq!(s.preview().unwrap().rgba, PIXELS);
    assert!(s.apply(s.revision(), Operation::Undo).is_err());
}
#[test]
fn invalid_imports_are_rejected() {
    assert!(ImageSession::import_png(b"not PNG").is_err());
    assert!(ImageSession::open_native(b"not pcraft").is_err());
    let mut truncated = fixture();
    truncated.truncate(40);
    assert!(ImageSession::import_png(&truncated).is_err());
}

#[test]
fn remaining_rotations_and_json_dispatch() {
    for (degrees, size, order) in [
        (180.0, (3, 2), vec![5, 4, 3, 2, 1, 0]),
        (270.0, (2, 3), vec![2, 5, 1, 4, 0, 3]),
    ] {
        let mut s = ImageSession::import_png(&fixture()).unwrap();
        s.apply_json(
            s.revision(),
            &format!(r#"{{"op":"rotate","degrees":{degrees}}}"#),
        )
        .unwrap();
        let p = s.preview().unwrap();
        assert_eq!((p.width, p.height), size);
        assert_eq!(p.rgba, arranged(&order, false));
        let reopened = ImageSession::open_native(&s.save_native().unwrap()).unwrap();
        assert_eq!(reopened.preview().unwrap().rgba, p.rgba);
    }
}

#[test]
fn transparency_survives_native_and_png() {
    let pixels = [255, 0, 0, 128, 0, 255, 0, 255];
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 2, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&pixels)
            .unwrap();
    }
    let mut s = ImageSession::import_png(&bytes).unwrap();
    s.apply(s.revision(), Operation::FlipHorizontal).unwrap();
    let expected = [0, 255, 0, 255, 255, 0, 0, 128];
    assert_eq!(s.preview().unwrap().rgba, expected);
    let native = s.save_native().unwrap();
    drop(s);
    let reopened = ImageSession::open_native(&native).unwrap();
    let png = reopened.export_png().unwrap();
    let mut decoder = png::Decoder::new(Cursor::new(png)).read_info().unwrap();
    let mut output = vec![0; decoder.output_buffer_size().unwrap()];
    let info = decoder.next_frame(&mut output).unwrap();
    assert_eq!((info.width, info.height), (2, 1));
    assert_eq!(&output[..info.buffer_size()], expected);
}

#[test]
fn oversized_png_and_native_manifests_rejected_before_rendering() {
    let mut bytes = fixture();
    // Valid IHDR CRC for a hostile dimension, leaving the tiny compressed pixels intact.
    bytes[16..20].copy_from_slice(&999999u32.to_be_bytes());
    let crc = photocraft_format::zip::crc32(&bytes[12..29]);
    bytes[29..33].copy_from_slice(&crc.to_be_bytes());
    assert!(matches!(
        ImageSession::import_png(&bytes),
        Err(Error::Invalid(_))
    ));
    let s = ImageSession::import_png(&fixture()).unwrap();
    let native = s.save_native().unwrap();
    let zip = photocraft_format::zip::ZipReader::new(&native).unwrap();
    let raw = zip.read_by_name("manifest.json", 1 << 20).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    for (pointer, value) in [
        ("/document/size/width", serde_json::json!(999999)),
        (
            "/document/layers/0/content/surface/tiles/0/tx",
            serde_json::json!(999999),
        ),
        ("/document/mode", serde_json::json!("Cmyk")),
        ("/document/resolution_dpi", serde_json::json!(1e308)),
        ("/document/global_light/angle", serde_json::json!(1e308)),
        ("/document/layers/0/opacity", serde_json::json!(1e308)),
        ("/document/layers/0/fill_opacity", serde_json::json!(-1)),
    ] {
        let mut modified = manifest.clone();
        *modified.pointer_mut(pointer).unwrap() = value;
        let mut writer = photocraft_format::zip::ZipWriter::new();
        writer
            .add("manifest.json", &serde_json::to_vec(&modified).unwrap())
            .unwrap();
        assert!(matches!(
            ImageSession::open_native(&writer.finish().unwrap()),
            Err(Error::Invalid(_))
        ));
    }
    let excessive = vec![0; senko_images_engine::MAX_INPUT_BYTES + 1];
    assert!(ImageSession::import_png(&excessive).is_err());
    assert!(ImageSession::open_native(&excessive).is_err());
}

#[test]
fn native_edge_pixels_outside_canvas_are_rejected() {
    let mut s = ImageSession::import_png(&fixture()).unwrap();
    s.apply(
        s.revision(),
        Operation::Resize {
            width: 256.0,
            height: 256.0,
        },
    )
    .unwrap();
    let native = s.save_native().unwrap();
    let mut doc = photocraft_format::load_from_bytes(&native).unwrap();
    // One valid tile index now hides 255 columns/rows outside the declared canvas.
    doc.size.width = 1;
    doc.size.height = 1;
    let hostile = photocraft_format::save_to_bytes(&doc, &Default::default()).unwrap();
    assert!(matches!(
        ImageSession::open_native(&hostile),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn native_auxiliary_geometry_that_can_overflow_is_rejected() {
    let s = ImageSession::import_png(&fixture()).unwrap();
    let native = s.save_native().unwrap();
    let mut doc = photocraft_format::load_from_bytes(&native).unwrap();
    // Finite on intake, but scaling would overflow and break later saves.
    doc.guides.vertical = vec![1e308];
    let hostile = photocraft_format::save_to_bytes(&doc, &Default::default()).unwrap();
    assert!(matches!(
        ImageSession::open_native(&hostile),
        Err(Error::Invalid(_))
    ));
}

#[test]
fn stale_json_and_history_branching() {
    let mut s = ImageSession::import_png(&fixture()).unwrap();
    s.apply(1, Operation::Invert).unwrap();
    s.apply(2, Operation::Undo).unwrap();
    assert!(matches!(
        s.apply_json(1, r#"{"op":"redo"}"#),
        Err(Error::Stale { current: 3, .. })
    ));
    s.apply_json(3, r#"{"op":"flip_vertical"}"#).unwrap();
    let before = s.preview().unwrap();
    assert!(s.apply(4, Operation::Redo).is_err());
    assert_eq!(s.preview().unwrap(), before);
    assert_eq!(before.rgba, arranged(&[3, 4, 5, 0, 1, 2], false));
}
