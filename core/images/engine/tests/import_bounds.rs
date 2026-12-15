use senko_images_engine::workspace::Workspace;
use serde_json::json;
#[path = "fixtures/pdn.rs"]
mod pdn;

fn rejected(name: &str, bytes: &[u8], reason: &str) {
    let error = Workspace::import(name, bytes)
        .err()
        .expect("import must reject")
        .to_string();
    assert!(error.contains(reason), "{name}: {error}");
    let mut live =
        Workspace::create(json!({"width":8,"height":8,"background":"transparent"})).unwrap();
    let revision = live.revision();
    let before = live.save_native().unwrap();
    assert!(live.place(revision, name, bytes).is_err());
    assert_eq!(live.revision(), revision);
    assert_eq!(live.save_native().unwrap(), before);
}
fn ora(xml: &str, source: Option<&[u8]>) -> Vec<u8> {
    let mut zip = photocraft_format::zip::ZipWriter::new();
    zip.add("mimetype", b"image/openraster").unwrap();
    zip.add("stack.xml", xml.as_bytes()).unwrap();
    if let Some(bytes) = source {
        zip.add("layer.png", bytes).unwrap();
    }
    zip.finish().unwrap()
}

#[test]
fn ora_preserves_layers_and_rejects_canvas_layer_counts_and_pixel_bombs() {
    let image = Workspace::create(json!({"width":2,"height":2,"background":"#ff0000"}))
        .unwrap()
        .export_png()
        .unwrap();
    let valid = ora(
        "<image w='2' h='2'><stack><layer name='Red' src='layer.png'/></stack></image>",
        Some(&image),
    );
    let mut opened = Workspace::import("layers.ora", &valid).unwrap();
    assert_eq!(opened.inspect().unwrap()["layers"][0]["name"], "Red");
    assert_eq!(
        Workspace::open_native(&opened.save_native().unwrap())
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        opened.preview().unwrap().rgba
    );
    rejected(
        "large.ora",
        &ora("<image w='30000' h='1'><stack/></image>", None),
        "24-megapixel",
    );
    let xml = format!(
        "<image w='2' h='2'><stack>{}</stack></image>",
        "<layer/>".repeat(2049)
    );
    rejected("many.ora", &ora(&xml, None), "2048");
    let mut bomb = image.clone();
    bomb[16..20].copy_from_slice(&40000u32.to_be_bytes());
    let crc = photocraft_format::zip::crc32(&bomb[12..29]);
    bomb[29..33].copy_from_slice(&crc.to_be_bytes());
    rejected(
        "bomb.ora",
        &ora(
            "<image w='2' h='2'><stack><layer src='layer.png'/></stack></image>",
            Some(&bomb),
        ),
        "limit",
    );
}

#[test]
fn raw_sensor_bounds_win_over_tiff_preview_detection() {
    let bytes = photocraft_raw::testgen::DngSpec::cfa(8, 8, vec![1000; 64]).build();
    let opened = Workspace::import("camera.dng", &bytes).unwrap();
    assert_eq!(opened.inspect().unwrap()["width"], 8);
    assert_eq!(opened.inspect().unwrap()["depth"], 16);
    let mut bomb = bytes;
    let mut changed = 0;
    for p in 0..bomb.len().saturating_sub(12) {
        if bomb[p..p + 2] == [0, 1]
            && bomb[p + 2..p + 4] == [4, 0]
            && bomb[p + 4..p + 8] == [1, 0, 0, 0]
            && bomb[p + 8..p + 12] == 8u32.to_le_bytes()
        {
            bomb[p + 8..p + 12].copy_from_slice(&20000u32.to_le_bytes());
            changed += 1;
        }
    }
    assert!(changed > 0);
    rejected("camera.dng", &bomb, "limits");
}

#[test]
fn pdn_keeps_unicode_layers_and_checks_dimensions_and_strides_before_pixels() {
    let valid = pdn::fixture(&[0], false, false);
    let opened = Workspace::import("drawing.pdn", &valid).unwrap();
    assert_eq!(opened.inspect().unwrap()["layers"][0]["name"], "Läyer 0");
    let mut wide = valid.clone();
    let p = wide
        .windows(13)
        .position(|v| v == [2, 0, 0, 0, 2, 0, 0, 0, 9, 2, 0, 0, 0])
        .unwrap();
    wide[p..p + 4].copy_from_slice(&20000i32.to_le_bytes());
    rejected("wide.pdn", &wide, "24-megapixel");
    let mut stride = valid;
    let p = stride
        .windows(13)
        .position(|v| v == [2, 0, 0, 0, 2, 0, 0, 0, 12, 0, 0, 0, 9])
        .unwrap();
    stride[p + 8..p + 12].copy_from_slice(&i32::MAX.to_le_bytes());
    rejected("stride.pdn", &stride, "512 MiB");
}

fn affinity(w: f64, h: f64, nodes: Vec<photocraft_affinity::synth::F>) -> Vec<u8> {
    use photocraft_affinity::synth::{F, Method, container, stream, tag};
    let doc = stream(&[(
        tag(b"DocR"),
        F::Obj(
            tag(b"DocR"),
            vec![
                (tag(b"DfSz"), F::F64s(vec![w, h])),
                (
                    tag(b"Chld"),
                    F::Objs(
                        tag(b"Sprd"),
                        vec![vec![
                            (tag(b"SprB"), F::F64s(vec![0.0, 0.0, w, h])),
                            (tag(b"SprT"), F::Bool(true)),
                            (tag(b"Chld"), F::Shared(nodes)),
                        ]],
                    ),
                ),
            ],
        ),
    )]);
    container(&[("doc.dat", &doc, Method::Zlib)], None)
}

#[test]
fn affinity_checks_spreads_bitmaps_shared_nodes_and_packed_metadata() {
    use photocraft_affinity::synth::{F, Method, container, stream, tag};
    let valid = affinity(32.0, 24.0, Vec::new());
    assert_eq!(
        Workspace::import("drawing.afdesign", &valid)
            .unwrap()
            .inspect()
            .unwrap()["width"],
        32
    );
    rejected(
        "wide.afphoto",
        &affinity(30000.0, 1.0, Vec::new()),
        "24-megapixel",
    );
    let bitmap = |w| {
        F::Def(
            1,
            vec![tag(b"Rstr")],
            vec![(
                tag(b"Bitm"),
                F::Obj(
                    tag(b"DyBm"),
                    vec![
                        (tag(b"BmpW"), F::U32(w)),
                        (tag(b"BmpH"), F::U32(2)),
                        (tag(b"Frmt"), F::Enum(0, 0)),
                    ],
                ),
            )],
        )
    };
    rejected(
        "bitmap.afphoto",
        &affinity(32.0, 24.0, vec![bitmap(20000)]),
        "24-megapixel",
    );
    let large = F::Def(
        1,
        vec![tag(b"Rstr")],
        vec![
            (
                tag(b"Xfrm"),
                F::F64s(vec![5000.0, 0.0, 0.0, 0.0, 5000.0, 0.0]),
            ),
            (
                tag(b"Bitm"),
                F::Obj(
                    tag(b"DyBm"),
                    vec![
                        (tag(b"BmpW"), F::U32(1)),
                        (tag(b"BmpH"), F::U32(1)),
                        (tag(b"Frmt"), F::Enum(0, 0)),
                    ],
                ),
            ),
        ],
    );
    let nodes = (1..=4)
        .map(|id| match &large {
            F::Def(_, chain, fields) => F::Def(id, chain.clone(), fields.clone()),
            _ => unreachable!(),
        })
        .collect();
    rejected(
        "resample.afphoto",
        &affinity(5000.0, 4000.0, nodes),
        "512 MiB",
    );
    let n = 1u32 << 21;
    let mut raw = vec![0xa9];
    raw.extend(tag(b"Bool").0.to_le_bytes());
    raw.extend(n.to_le_bytes());
    raw.resize(raw.len() + n as usize / 8, 0);
    let doc = stream(&[(tag(b"RawX"), F::Raw(raw))]);
    rejected(
        "packed.afphoto",
        &container(&[("doc.dat", &doc, Method::Zlib)], None),
        "too many values",
    );
}

#[test]
fn native_tile_budget_is_checked_from_manifest_without_allocating_tiles() {
    use photocraft_format::manifest::{ContentM, TileRef};
    let mut source =
        Workspace::create(json!({"width":8,"height":8,"background":"transparent"})).unwrap();
    source
        .run(source.revision(), "image.mode.bits32", json!({}))
        .unwrap();
    let bytes = source.save_native().unwrap();
    let archive = photocraft_format::zip::ZipReader::new(&bytes).unwrap();
    let mut manifest: photocraft_format::Manifest =
        serde_json::from_slice(&archive.read_by_name("manifest.json", 1 << 20).unwrap()).unwrap();
    let ContentM::Raster { surface } = &mut manifest.document.layers[0].content else {
        panic!("raster fixture");
    };
    surface.tiles = (0..513)
        .map(|tx| TileRef {
            tx,
            ty: 0,
            hash: "0".repeat(64),
        })
        .collect();
    let mut out = photocraft_format::zip::ZipWriter::new();
    out.add("manifest.json", &serde_json::to_vec(&manifest).unwrap())
        .unwrap();
    rejected("tiles.pcraft", &out.finish().unwrap(), "512 MiB");
}

#[test]
fn native_nested_groups_and_compressed_svg_keep_bounded_parsing() {
    use photocraft_engine::doc::{Group, Layer, LayerContent};
    use std::io::Write;
    let mut source = Workspace::create(json!({"width":8,"height":8})).unwrap();
    let mut doc = photocraft_format::load_from_bytes(&source.save_native().unwrap()).unwrap();
    for _ in 0..50 {
        doc.layers = vec![Layer::new(
            "Group",
            LayerContent::Group(Group {
                children: std::mem::take(&mut doc.layers),
                expanded: true,
                artboard: None,
            }),
        )];
    }
    let bytes = photocraft_format::save_to_bytes(&doc, &Default::default()).unwrap();
    assert!(Workspace::open_native(&bytes).is_ok());
    let xml = format!(
        "<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'>{}<rect width='8' height='8'/>{}</svg>",
        "<g>".repeat(600),
        "</g>".repeat(600)
    );
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    gzip.write_all(xml.as_bytes()).unwrap();
    rejected("nested.svgz", &gzip.finish().unwrap(), "nested");
}

#[test]
fn affinity_metadata_limits_preserve_flattened_preview_fallback() {
    use photocraft_affinity::synth::container;
    let png = Workspace::create(json!({"width":2,"height":2,"background":"#ff0000"}))
        .unwrap()
        .export_png()
        .unwrap();
    let mut preview = container(&[], Some(&png));
    let at = u64::from_le_bytes(preview[16..24].try_into().unwrap()) as usize;
    preview[at + 44..at + 48].copy_from_slice(&u32::MAX.to_le_bytes());
    let opened = Workspace::import("preview.afphoto", &preview).unwrap();
    assert_eq!(opened.preview().unwrap().rgba, [255, 0, 0, 255].repeat(4));

    let mut bomb = container(&[], None);
    let at = u64::from_le_bytes(bomb[16..24].try_into().unwrap()) as usize;
    bomb[at + 44..at + 48].copy_from_slice(&32769u32.to_le_bytes());
    for id in 0..32769u32 {
        bomb.extend(id.to_le_bytes());
        bomb.push(2);
    }
    rejected("metadata.afphoto", &bomb, "32768 archive records");
}

#[test]
fn svg_embedded_images_accept_forgiving_urls_and_reject_source_pixel_bombs() {
    use base64::Engine;
    let png = Workspace::create(json!({"width":2,"height":2,"background":"#ff0000"}))
        .unwrap()
        .export_png()
        .unwrap();
    fn drawing(data: &str) -> Vec<u8> {
        format!("<svg xmlns='http://www.w3.org/2000/svg' width='8' height='8'><image width='8' height='8' href='{data}'/></svg>").into_bytes()
    }
    let encoded = base64::engine::general_purpose::STANDARD_NO_PAD.encode(&png);
    let wrapped = encoded
        .as_bytes()
        .chunks(16)
        .map(|p| std::str::from_utf8(p).unwrap())
        .collect::<Vec<_>>()
        .join("&#10;");
    assert!(
        Workspace::import(
            "valid.svg",
            &drawing(&format!("data:image/png;base64,{wrapped}"))
        )
        .is_ok()
    );
    let mut bomb = png;
    bomb[16..20].copy_from_slice(&40000u32.to_be_bytes());
    let crc = photocraft_format::zip::crc32(&bomb[12..29]);
    bomb[29..33].copy_from_slice(&crc.to_be_bytes());
    rejected(
        "bomb.svg",
        &drawing(&format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bomb)
        )),
        "limit",
    );
    let nested = format!(
        "<svg xmlns='http://www.w3.org/2000/svg'>{}{}</svg>",
        "<g>".repeat(600),
        "</g>".repeat(600)
    );
    rejected(
        "sub.svg",
        &drawing(&format!(
            "data:image/svg+xml;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(nested)
        )),
        "nested",
    );
}
