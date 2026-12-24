use senko_decks_engine::Deck;
use serde_json::json;

fn run(deck: &mut Deck, id: &str, params: serde_json::Value) -> serde_json::Value {
    deck.execute(id, &params, deck.revision()).unwrap()
}

#[test]
fn offline_edit_undo_native_and_powerpoint_roundtrip() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let shape = run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[10,10,100,100]}));
    let id = shape["id"].as_u64().unwrap();
    run(&mut deck, "shape.fill", json!({"id":id,"color":"#C26742"}));
    let rendered = deck.render(&json!({"maxSide":960})).unwrap();
    assert_eq!(rendered.pixel(50, 50), [194, 103, 66, 255]);
    run(&mut deck, "shape.fill", json!({"id":id,"color":"#227733"}));
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.render(&json!({"maxSide":960})).unwrap().pixel(50, 50), [194, 103, 66, 255]);
    run(&mut deck, "edit.redo", json!({}));
    let native = deck.native_bytes().unwrap();
    let pptx = deck.export("pptx", &json!({})).unwrap();
    drop(deck);
    for (name, bytes) in [("deck.deckcraft", native), ("deck.pptx", pptx)] {
        let mut reopened = Deck::open(name, &bytes).unwrap();
        assert_eq!(reopened.inspect().unwrap()["slide"]["shapes"][0]["id"], json!(id));
        assert_eq!(reopened.render(&json!({"maxSide":960})).unwrap().pixel(50, 50), [34, 119, 51, 255]);
        let png = reopened.export("png", &json!({"maxSide":960})).unwrap();
        let image = image::load_from_memory(&png).unwrap().to_rgba8();
        assert_eq!(image.get_pixel(50, 50).0, [34, 119, 51, 255]);
    }
}

#[test]
fn stale_invalid_and_host_edits_preserve_state() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let before = deck.native_bytes().unwrap();
    let revision = deck.revision();
    for (id, params, expected) in [
        ("slide.new", json!({}), revision + 1),
        ("file.open", json!({"path":"/etc/passwd"}), revision),
        ("insert.picture", json!({"path":"/etc/passwd"}), revision),
        ("design.theme", json!({"name":"missing-theme"}), revision),
        ("insert.table", json!({"rows":1_000_000,"cols":1_000_000}), revision),
    ] {
        assert!(deck.execute(id, &params, expected).is_err(), "{id}");
        assert_eq!(deck.revision(), revision);
        assert_eq!(deck.native_bytes().unwrap(), before);
    }
}

#[test]
fn notes_themes_transitions_and_text_survive_reopen() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "slide.notes", json!({"text":"Speaker notes"}));
    let themes = run(&mut deck, "design.themes", json!({}));
    let theme = themes["themes"][1]["name"].clone();
    run(&mut deck, "design.theme", json!({"name":theme}));
    run(&mut deck, "transition.set", json!({"kind":"fade","duration":1.0}));
    run(&mut deck, "insert.textBox", json!({"text":"Hello PowerPoint","rect":[100,100,200,80]}));
    let native = deck.native_bytes().unwrap();
    let mut reopened = Deck::open("deck.deckcraft", &native).unwrap();
    let state = reopened.inspect().unwrap();
    assert_eq!(state["slide"]["notes"], "Speaker notes");
    assert_eq!(state["document"]["theme"], theme);
    assert!(state["slide"]["shapes"].as_array().unwrap().iter().any(|s| s["text"] == "Hello PowerPoint"));
    assert!(!state["slide"]["transition"].is_null());
    let pdf = reopened.export("pdf", &json!({"dpi":72})).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
}

#[test]
fn inventory_matches_every_pinned_runtime_command() {
    let inventory: serde_json::Value = serde_json::from_str(include_str!("../../parity/upstream-features.json")).unwrap();
    let deck = Deck::create(&json!({})).unwrap();
    let runtime = deck.commands();
    let actual: std::collections::BTreeSet<_> = runtime.as_array().unwrap().iter().map(|c| c["id"].as_str().unwrap()).collect();
    let expected: std::collections::BTreeSet<_> = inventory["features"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| ["edit", "noundo", "query"].contains(&row["kind"].as_str().unwrap()))
        .map(|row| row["id"].as_str().unwrap())
        .collect();
    assert_eq!(actual, expected);
}

#[test]
fn pointer_selection_and_drag_use_the_shared_undo_history() {
    use deckcraft_engine::{PointerEvent, PointerKind};
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let id = run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[10,10,100,100]}))["id"].clone();
    run(&mut deck, "edit.deselect", json!({}));
    let original = deck.inspect().unwrap()["slide"]["shapes"][0]["box"].clone();
    for (kind, x, y) in [(PointerKind::Down, 50.0, 50.0), (PointerKind::Drag, 80.0, 90.0), (PointerKind::Up, 80.0, 90.0)] {
        let revision = deck.revision();
        deck.pointer(PointerEvent { kind, x, y, tol: 4.0, ..Default::default() }, revision).unwrap();
    }
    let changed = deck.inspect().unwrap();
    assert_eq!(changed["document"]["selection"]["shapes"][0], id);
    assert_ne!(changed["slide"]["shapes"][0]["box"], original);
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.inspect().unwrap()["slide"]["shapes"][0]["box"], original);
}

#[test]
fn queries_never_change_revision_document_selection_or_undo() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "insert.textBox", json!({"text":"teh"}));
    let before = deck.native_bytes().unwrap();
    let revision = deck.revision();
    let state = deck.inspect().unwrap();
    for id in [
        "ui.catalog",
        "shape.presets",
        "design.themes",
        "transition.list",
        "animation.list",
        "animation.get",
        "comment.list",
        "review.accessibility",
        "review.spelling",
        "text.get",
        "format.state",
    ] {
        assert!(deck.query(id, &json!({})).is_ok(), "{id}");
        assert_eq!(deck.revision(), revision);
        assert_eq!(deck.native_bytes().unwrap(), before);
        assert_eq!(deck.inspect().unwrap()["document"]["selection"], state["document"]["selection"]);
        assert_eq!(deck.inspect().unwrap()["document"]["undo"], state["document"]["undo"]);
    }
    assert!(deck.query("shape.fill", &json!({"color":"#FF0000"})).is_err());
    assert!(deck.query("file.open", &json!({"path":"/etc/passwd"})).is_err());
}

#[test]
fn table_chart_gradient_review_and_master_edits_survive_powerpoint() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let table = run(&mut deck, "insert.table", json!({"rows":2,"cols":2}))["id"].clone();
    run(&mut deck, "text.set", json!({"id":table,"cell":[0,1],"text":"Table cell"}));
    run(&mut deck, "table.selectCells", json!({"from":[0,0],"to":[1,1]}));
    run(&mut deck, "table.cellFill", json!({"color":"#C26742"}));
    let chart =
        run(&mut deck, "insert.chart", json!({"type":"lineMarkers","categories":["A","B"],"series":[{"name":"Revenue","values":[12,24]}]}))
            ["id"]
            .clone();
    run(&mut deck, "chart.options", json!({"title":"Revenue","legend":"b","dataLabels":true}));
    run(&mut deck, "shape.altText", json!({"text":"Revenue doubles"}));
    let shape = run(&mut deck, "shape.insert", json!({"preset":"star5","rect":[10,10,100,100]}))["id"].clone();
    run(&mut deck, "shape.fill", json!({"gradient":{"stops":[[0,"#C26742"],[1,"#FFFFFF"]],"angle":30}}));
    run(&mut deck, "animation.add", json!({"effect":"fade","duration":500}));
    run(&mut deck, "comment.add", json!({"text":"Review me"}));
    run(&mut deck, "comment.reply", json!({"index":0,"text":"Reviewed"}));
    run(&mut deck, "comment.resolve", json!({"index":0}));
    run(&mut deck, "view.slideMaster", json!({"master":0}));
    let master_shape = run(&mut deck, "insert.textBox", json!({"text":"Master footer"}))["id"].clone();
    assert!(deck.inspect().unwrap()["slide"]["shapes"].as_array().unwrap().iter().any(|s| s["id"] == master_shape));
    assert!(!deck.render(&json!({"maxSide":256})).unwrap().pixels.is_empty());
    run(&mut deck, "view.closeMaster", json!({}));
    let native = deck.native_bytes().unwrap();
    let native_reopened = Deck::open("roundtrip.deckcraft", &native).unwrap();
    assert_eq!(native_reopened.query("comment.list", &json!({})).unwrap()[0]["replies"][0]["text"], "Reviewed");
    assert_eq!(native_reopened.query("comment.list", &json!({})).unwrap()[0]["resolved"], true);
    let pptx = deck.export("pptx", &json!({})).unwrap();
    let mut reopened = Deck::open("roundtrip.pptx", &pptx).unwrap();
    let state = reopened.inspect().unwrap();
    let shapes = state["slide"]["shapes"].as_array().unwrap();
    assert_eq!(shapes.iter().find(|s| s["id"] == table).unwrap()["table"]["cells"][0][1], "Table cell");
    assert_eq!(shapes.iter().find(|s| s["id"] == chart).unwrap()["chart"]["series"][0]["values"], json!([12.0, 24.0]));
    assert_eq!(shapes.iter().find(|s| s["id"] == shape).unwrap()["fill"], "gradient");
    let comments = reopened.query("comment.list", &json!({})).unwrap();
    assert_eq!((comments[0]["text"].clone(), comments[0]["resolved"].clone()), (json!("Review me"), json!(true)));
    assert_eq!(comments[0]["replies"][0]["text"], "Reviewed");
    assert!(!state["slide"]["animations"].as_array().unwrap().is_empty());
    assert!(!reopened.render(&json!({"maxSide":512})).unwrap().pixels.is_empty());
}

#[test]
fn presenter_uses_hidden_slide_order_animation_steps_notes_and_blanking() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "slide.notes", json!({"text":"First notes"}));
    run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[10,10,100,100]}));
    run(&mut deck, "shape.fill", json!({"color":"#C26742"}));
    run(&mut deck, "animation.add", json!({"effect":"appear","duration":1}));
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "slide.hide", json!({"hidden":true}));
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    let revision = deck.revision();
    let bytes = deck.native_bytes().unwrap();
    let mut show = deck.start_show(None).unwrap();
    assert_eq!(show.control(&json!({"action":"tick"})).unwrap()["notes"], "First notes");
    assert_eq!(show.frame(960).unwrap().pixel(50, 50), [255, 255, 255, 255]);
    let a = show.control(&json!({"action":"next"})).unwrap();
    assert!(a["playing"].as_bool().unwrap());
    show.control(&json!({"action":"next"})).unwrap();
    assert_eq!(show.frame(960).unwrap().pixel(50, 50), [194, 103, 66, 255]);
    assert_eq!(show.control(&json!({"action":"next"})).unwrap()["slide"], 2);
    show.control(&json!({"action":"white"})).unwrap();
    assert_eq!(show.frame(64).unwrap().pixel(0, 0), [255, 255, 255, 255]);
    show.control(&json!({"action":"black"})).unwrap();
    assert_eq!(show.frame(64).unwrap().pixel(0, 0), [0, 0, 0, 255]);
    assert_eq!(deck.revision(), revision);
    assert_eq!(deck.native_bytes().unwrap(), bytes);
}

#[test]
fn binary_media_import_is_undoable_and_linked_media_never_requires_host_paths() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let mut image = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([194, 103, 66, 255])))
        .write_to(&mut std::io::Cursor::new(&mut image), image::ImageFormat::Png)
        .unwrap();
    let revision = deck.revision();
    deck.import_media(&json!({"id":"insert.picture","name":"example.png"}), &image, revision).unwrap();
    assert!(deck.inspect().unwrap()["slide"]["shapes"].as_array().unwrap().iter().any(|s| s["kind"] == "picture"));
    run(&mut deck, "edit.undo", json!({}));
    assert!(!deck.inspect().unwrap()["slide"]["shapes"].as_array().unwrap().iter().any(|s| s["kind"] == "picture"));
    assert!(deck.import_media(&json!({"id":"file.open","name":"evil.png"}), &image, deck.revision()).is_err());
}

#[test]
fn native_unicode_edits_preserve_rich_runs_and_share_one_undo_step() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let old = "Hello 🙂 world\n日本語";
    let id = run(&mut deck, "insert.textBox", json!({"text":old}))["id"].clone();
    run(&mut deck, "text.edit", json!({"id":id}));
    run(&mut deck, "text.select", json!({"anchor":[0,0],"caret":[0,5]}));
    run(&mut deck, "format.bold", json!({"on":true}));
    let original = deck.query("ui.textDraft", &json!({"id":id})).unwrap();
    let new = "Hello 🙂 beautiful world\n日本語";
    deck.native_text(
        &json!({"shape":id,"oldText":old,"newText":new,"selection":[9,9],"format":{"id":"format.italic","params":{"on":true}}}),
        deck.revision(),
    )
    .unwrap();
    let current = deck.query("ui.textDraft", &json!({"id":id})).unwrap();
    assert_eq!(current["text"], new);
    let runs = current["runs"].as_array().unwrap();
    assert!(runs.iter().any(|r| r["text"] == "Hello" && r["bold"] == true));
    assert!(runs.iter().any(|r| r["text"] == "beautiful" && r["italic"] == true));
    assert!(runs.iter().any(|r| r["text"].as_str().unwrap().contains("world") && r["italic"] == false));
    let revision = deck.revision();
    let bytes = deck.native_bytes().unwrap();
    assert!(deck.native_text(&json!({"shape":id,"oldText":old,"newText":"Bad","selection":[0,0]}), revision).is_err());
    assert_eq!(deck.native_bytes().unwrap(), bytes);
    assert_eq!(deck.revision(), revision);
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.query("ui.textDraft", &json!({"id":id})).unwrap()["body"], original["body"]);
}

#[test]
fn shared_audio_mixer_plays_pauses_seeks_and_applies_clip_volume() {
    let mut bytes = Vec::new();
    let frames = 48000u32;
    let data_size = frames * 2;
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_size).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&48000u32.to_le_bytes());
    bytes.extend_from_slice(&96000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_size.to_le_bytes());
    for i in 0..frames {
        let sample = ((i as f64 * 440.0 * 2.0 * std::f64::consts::PI / 48000.0).sin() * 10000.0) as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let mut deck = Deck::create(&json!({})).unwrap();
    deck.import_media(&json!({"id":"insert.audio","name":"tone.wav"}), &bytes, deck.revision()).unwrap();
    let id = deck.inspect().unwrap()["slide"]["shapes"].as_array().unwrap().iter().find(|s| s["kind"] == "audio").unwrap()["id"]
        .as_u64()
        .unwrap();
    let mut playback = senko_decks_engine::DeckPlayback::default();
    deck.playback_control(&mut playback, &json!({"action":"play","id":id})).unwrap();
    assert!(playback.wait_loaded(id as u32));
    let pcm = playback.mix(&json!({"frames":4800})).unwrap();
    let energy: f64 = pcm
        .chunks_exact(4)
        .map(|b| {
            let v = f32::from_le_bytes(b.try_into().unwrap()) as f64;
            v * v
        })
        .sum();
    assert!(energy > 100.0);
    deck.playback_control(&mut playback, &json!({"action":"pause","id":id})).unwrap();
    let position = playback.status()["voices"][0]["positionMs"].as_f64().unwrap();
    assert!(playback.mix(&json!({"frames":4800})).unwrap().iter().all(|b| *b == 0));
    assert_eq!(playback.status()["voices"][0]["positionMs"].as_f64().unwrap(), position);
    deck.playback_control(&mut playback, &json!({"action":"seek","id":id,"ms":500})).unwrap();
    assert!((playback.status()["voices"][0]["positionMs"].as_f64().unwrap() - 500.0).abs() < 1.0);
    run(&mut deck, "media.options", json!({"volume":0.0}));
    deck.playback_control(&mut playback, &json!({"action":"play","id":id})).unwrap();
    assert!(playback.mix(&json!({"frames":4800})).unwrap().iter().all(|b| *b == 0));
}

#[test]
fn shared_h264_video_feed_returns_real_codec_frames() {
    let mut deck = Deck::create(&json!({})).unwrap();
    deck.import_media(&json!({"id":"insert.video","name":"clip.mp4"}), include_bytes!("fixtures/clip-h264.mp4"), deck.revision()).unwrap();
    let id = deck.inspect().unwrap()["slide"]["shapes"].as_array().unwrap().iter().find(|s| s["kind"] == "video").unwrap()["id"]
        .as_u64()
        .unwrap();
    let mut playback = senko_decks_engine::DeckPlayback::default();
    deck.playback_control(&mut playback, &json!({"action":"play","id":id})).unwrap();
    let start = std::time::Instant::now();
    let png = loop {
        let png = playback.frame(&json!({"id":id,"ms":0,"maxSide":256})).unwrap();
        if !png.is_empty() {
            break png;
        }
        assert!(start.elapsed().as_secs() < 10);
        std::thread::sleep(std::time::Duration::from_millis(10));
    };
    let image = image::load_from_memory(&png).unwrap().to_rgba8();
    assert!(image.width() > 0 && image.width() <= 256 && image.height() > 0);
    assert!(image.pixels().any(|p| p.0[0] != p.0[1] || p.0[1] != p.0[2]));
}

#[test]
fn image_zip_pdf_handouts_and_master_without_slides_have_valid_outputs() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "view.slideMaster", json!({"master":0}));
    assert!(!deck.render(&json!({"maxSide":128})).unwrap().pixels.is_empty());
    run(&mut deck, "view.closeMaster", json!({}));
    for title in ["First", "Second", "Third"] {
        run(&mut deck, "slide.new", json!({"title":title}));
    }
    let bytes = deck.export("png", &json!({"all":true,"maxSide":256})).unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    assert_eq!(archive.len(), 3);
    use std::io::Read;
    let mut image = Vec::new();
    archive.by_name("Slide-0002.png").unwrap().read_to_end(&mut image).unwrap();
    assert_eq!(image::load_from_memory(&image).unwrap().width(), 256);
    assert!(deck.export("pdf", &json!({"layout":{"kind":"handouts","per_page":3},"dpi":72})).unwrap().starts_with(b"%PDF-"));
    assert!(deck.export("pdf", &json!({"layout":{"kind":"notes"},"dpi":72})).unwrap().starts_with(b"%PDF-"));
    let revision = deck.revision();
    let bytes = deck.native_bytes().unwrap();
    deck.set_preferences(&json!({"snapToGrid":false,"smartQuotes":false,"author":"Senko","undoLimit":100})).unwrap();
    assert_eq!(deck.query("ui.prefs", &json!({})).unwrap()["author"], "Senko");
    assert_eq!(deck.revision(), revision);
    assert_eq!(deck.native_bytes().unwrap(), bytes);
}

#[test]
fn clipboard_transfers_rich_text_shapes_and_media_between_native_sessions() {
    let mut source = Deck::create(&json!({})).unwrap();
    let shape = run(&mut source, "insert.textBox", json!({"text":"Portable 日本語 🙂","rect":[80,80,240,100]}))["id"].clone();
    run(&mut source, "format.bold", json!({"on":true}));
    run(&mut source, "edit.copy", json!({}));
    let bytes = source.clipboard_bytes().unwrap();
    let mut target = Deck::create(&json!({})).unwrap();
    target.clipboard_from_bytes(&bytes).unwrap();
    run(&mut target, "edit.paste", json!({}));
    let inserted = target.inspect().unwrap();
    assert!(inserted["slide"]["shapes"].as_array().unwrap().iter().any(|s| s["text"] == "Portable 日本語 🙂"));
    assert_eq!(target.query("format.state", &json!({})).unwrap()["bold"], true);
    run(&mut source, "edit.select", json!({"ids":[shape]}));
    run(&mut source, "text.edit", json!({}));
    run(&mut source, "text.selectAll", json!({}));
    run(&mut source, "edit.copy", json!({}));
    target.clipboard_from_bytes(&source.clipboard_bytes().unwrap()).unwrap();
    assert_eq!(target.query("ui.clipboardText", &json!({})).unwrap()["text"], "Portable 日本語 🙂");
    assert!(target.clipboard_from_bytes(&target.native_bytes().unwrap()).is_err());
}

#[test]
fn presenter_follows_safe_links_records_rehearsal_and_keeps_ink_transient() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "slide.go", json!({"index":0}));
    run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[10,10,100,100]}));
    run(&mut deck, "insert.hyperlink", json!({"url":"https://example.com/slides"}));
    let original = deck.native_bytes().unwrap();
    let revision = deck.revision();
    let mut show = deck.start_show(Some(0)).unwrap();
    show.configure(&json!({"rehearse":true})).unwrap();
    assert_eq!(show.control(&json!({"action":"click","x":50,"y":50})).unwrap()["openUrl"], "https://example.com/slides");
    show.control(&json!({"action":"ink","points":[[10,10],[50,50]]})).unwrap();
    assert_eq!(show.control(&json!({"action":"tick"})).unwrap()["ink"].as_array().unwrap().len(), 1);
    show.control(&json!({"action":"clearInk"})).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(2));
    let next = show.control(&json!({"action":"next"})).unwrap();
    assert_eq!(next["slide"], 1);
    assert!(next["timings"][0]["ms"].as_u64().unwrap() > 0);
    let ended = show.control(&json!({"action":"end"})).unwrap();
    assert!(!ended["active"].as_bool().unwrap());
    assert_eq!(ended["timings"].as_array().unwrap().len(), 2);
    assert_eq!(deck.revision(), revision);
    assert_eq!(deck.native_bytes().unwrap(), original);
    run(&mut deck, "insert.hyperlink", json!({"url":"javascript:alert(1)"}));
    let mut unsafe_link = deck.start_show(Some(0)).unwrap();
    assert!(unsafe_link.control(&json!({"action":"click","x":50,"y":50})).unwrap()["openUrl"].is_null());
}

#[test]
fn table_touch_query_tracks_merge_coverage_and_native_cell_text() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let table = run(&mut deck, "insert.table", json!({"rows":3,"cols":3}))["id"].clone();
    run(&mut deck, "text.set", json!({"id":table,"cell":[1,1],"text":"Cell 日本語"}));
    let cells = deck.query("ui.table", &json!({})).unwrap();
    assert_eq!(cells["rows"][1]["cells"][1]["text"], "Cell 日本語");
    run(&mut deck, "table.merge", json!({"from":[1,1],"to":[2,2]}));
    let cells = deck.query("ui.table", &json!({})).unwrap();
    assert_eq!(cells["rows"][2]["cells"][2]["covered"], true);
    assert_eq!(cells["rows"][1]["cells"][1]["rowSpan"], 2);
    run(&mut deck, "table.split", json!({"cell":[1,1]}));
    assert_eq!(deck.query("ui.table", &json!({})).unwrap()["rows"][2]["cells"][2]["covered"], false);
}

#[test]
fn typed_control_fields_match_pinned_command_contracts() {
    let deck = Deck::create(&json!({})).unwrap();
    let catalog = deck.query("ui.catalog", &json!({})).unwrap();
    let commands = deck.commands();
    let mut unknown = Vec::new();
    for control in catalog["controls"].as_array().unwrap() {
        let id = control["id"].as_str().unwrap();
        let spec = commands.as_array().unwrap().iter().find(|c| c["id"] == id).unwrap();
        let params = spec["params"].as_str().unwrap();
        for field in control["fields"].as_array().unwrap() {
            let key = field["key"].as_str().unwrap().split('.').next().unwrap();
            if !params.contains(key) {
                unknown.push(format!("{id}.{key}: {params}"));
            }
        }
    }
    assert!(unknown.is_empty(), "Unknown fields in shared native controls:\n{}", unknown.join("\n"));
}

#[test]
fn native_property_sheets_read_current_outline_text_picture_and_table_values() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "insert.textBox", json!({"text":"Current formatting"}));
    run(&mut deck, "text.exit", json!({}));
    run(
        &mut deck,
        "format.paragraph",
        json!({"align":"distributed","indentLeft":18,"indentFirst":-6,"spaceBefore":12,"spaceAfter":9,"lineSpacing":1.5}),
    );
    run(&mut deck, "format.margins", json!({"left":14,"top":8,"right":16,"bottom":10}));
    run(&mut deck, "format.columns", json!({"count":2,"spacing":20}));
    run(
        &mut deck,
        "shape.line",
        json!({"color":"accent2","width":3,"cap":"square","join":"bevel","dash":"lgDashDotDot","head":"diamond","tail":"arrow"}),
    );
    let before = deck.native_bytes().unwrap();
    let values = deck.query("ui.formValues", &json!({"id":"format.paragraph"})).unwrap();
    for (key, value) in [("indentLeft", 18.0), ("indentFirst", -6.0), ("spaceBefore", 12.0), ("spaceAfter", 9.0), ("lineSpacing", 1.5)] {
        assert_eq!(values[key], value);
    }
    assert_eq!(values["align"], "distributed");
    assert_eq!(
        deck.query("ui.formValues", &json!({"id":"format.margins"})).unwrap(),
        json!({"left":14.0,"top":8.0,"right":16.0,"bottom":10.0})
    );
    assert_eq!(deck.query("ui.formValues", &json!({"id":"format.columns"})).unwrap(), json!({"count":2,"spacing":20.0}));
    let values = deck.query("ui.formValues", &json!({"id":"shape.line"})).unwrap();
    assert_eq!(values["cap"], "square");
    assert_eq!(values["join"], "bevel");
    assert_eq!(values["width"], 3.0);
    assert_eq!(values["dash"], "lgDashDotDot");
    assert_eq!(values["head"], "diamond");
    assert_eq!(values["tail"], "arrow");
    assert_eq!(deck.native_bytes().unwrap(), before);
    run(&mut deck, "format.lineSpacing", json!({"pt":30}));
    assert_eq!(deck.query("ui.formValues", &json!({"id":"format.lineSpacing"})).unwrap()["pt"], 30.0);
    let mut png = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([194, 103, 66, 255])))
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .unwrap();
    deck.import_media(&json!({"id":"insert.picture","name":"picture.png"}), &png, deck.revision()).unwrap();
    run(&mut deck, "picture.crop", json!({"left":0.1,"top":0.2,"right":0.3,"bottom":0.4}));
    run(&mut deck, "picture.adjust", json!({"brightness":0.25,"contrast":-0.5,"saturation":2.0,"grayscale":true,"transparency":0.25}));
    let crop = deck.query("ui.formValues", &json!({"id":"picture.crop"})).unwrap();
    for (key, value) in [("left", 0.1), ("top", 0.2), ("right", 0.3), ("bottom", 0.4)] {
        assert_eq!(crop[key], value);
    }
    let values = deck.query("ui.formValues", &json!({"id":"picture.adjust"})).unwrap();
    for (key, value) in [("brightness", 0.25), ("contrast", -0.5), ("saturation", 2.0), ("transparency", 0.25)] {
        assert_eq!(values[key], value);
    }
    assert_eq!(values["grayscale"], true);
    run(&mut deck, "insert.table", json!({"rows":2,"cols":2}));
    run(
        &mut deck,
        "table.options",
        json!({"headerRow":false,"totalRow":true,"bandedRows":false,"firstColumn":true,"lastColumn":true,"bandedColumns":true}),
    );
    let values = deck.query("ui.formValues", &json!({"id":"table.options"})).unwrap();
    for (key, value) in [
        ("headerRow", false),
        ("totalRow", true),
        ("bandedRows", false),
        ("firstColumn", true),
        ("lastColumn", true),
        ("bandedColumns", true),
    ] {
        assert_eq!(values[key], value);
    }
}

#[test]
fn native_slide_sizes_and_line_cap_choices_execute_their_actual_variants() {
    let deck = Deck::create(&json!({})).unwrap();
    let catalog = deck.query("ui.catalog", &json!({})).unwrap();
    let controls = catalog["controls"].as_array().unwrap();
    let sizes = controls.iter().find(|control| control["id"] == "design.slideSize" && control["fields"][0]["key"] == "preset").unwrap();
    let options = sizes["fields"][0]["options"].as_array().unwrap();
    assert_eq!(options.len(), deckcraft_engine::model::defaults::SLIDE_SIZES.len());
    for (option, (label, w, h)) in options.iter().zip(deckcraft_engine::model::defaults::SLIDE_SIZES) {
        assert_eq!(option, label);
        let mut draft = deck.fork().unwrap();
        run(&mut draft, "design.slideSize", json!({"preset":option,"scale":"none"}));
        let document = deckcraft_format::load(&draft.native_bytes().unwrap()).unwrap();
        assert_eq!(document.slide_size.width, *w);
        assert_eq!(document.slide_size.height, *h);
    }
    let cap = controls.iter().find(|control|control["id"] == "shape.line" && !control["fields"].as_array().unwrap().is_empty()).unwrap()["fields"]
        .as_array().unwrap().iter().find(|field|field["key"] == "cap").unwrap();
    assert_eq!(cap["options"], json!(["flat", "round", "square"]));
    for option in cap["options"].as_array().unwrap() {
        let mut draft = deck.fork().unwrap();
        run(&mut draft, "shape.insert", json!({"preset":"rect"}));
        run(&mut draft, "shape.line", json!({"cap":option}));
        assert_eq!(draft.query("ui.formValues", &json!({"id":"shape.line"})).unwrap()["cap"], *option);
    }
}

#[test]
fn native_background_and_pattern_edits_preserve_theme_transforms_and_undo() {
    use deckcraft_engine::model::{Background, Fill};
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "design.background", json!({"gradient":{"stops":[[0,{"scheme":"accent2","lumMod":50000}],[1,"bg1"]],"angle":20}}));
    let before = deck.native_bytes().unwrap();
    let old = deckcraft_format::load(&before).unwrap();
    let values = deck.query("ui.formValues", &json!({"id":"design.background"})).unwrap();
    let mut gradient = values["gradient"].clone();
    gradient["angle"] = json!(80);
    run(&mut deck, "design.background", json!({"gradient":gradient,"_nativeForm":true}));
    let doc = deckcraft_format::load(&deck.native_bytes().unwrap()).unwrap();
    let (Some(Background::Fill { fill: Fill::Gradient(old) }), Some(Background::Fill { fill: Fill::Gradient(new) })) =
        (&old.slides[0].background, &doc.slides[0].background)
    else {
        panic!("Expected gradient backgrounds")
    };
    assert_eq!(old.stops, new.stops);
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.native_bytes().unwrap(), before);
    for command in ["design.background", "shape.fill"] {
        if command == "shape.fill" {
            run(&mut deck, "shape.insert", json!({"preset":"rect"}));
        }
        run(
            &mut deck,
            command,
            json!({"pattern":{"preset":"pct5","fg":{"scheme":"accent1","lumMod":50000},"bg":{"scheme":"bg1","lumOff":20000}}}),
        );
        let before = deck.native_bytes().unwrap();
        let old = deckcraft_format::load(&before).unwrap();
        let values = deck.query("ui.formValues", &json!({"id":command})).unwrap();
        run(
            &mut deck,
            command,
            json!({"pattern":{"preset":"weave","fg":values["pattern.fg"],"bg":values["pattern.bg"]},"_nativeForm":true}),
        );
        let doc = deckcraft_format::load(&deck.native_bytes().unwrap()).unwrap();
        let pattern = |doc: &deckcraft_engine::model::Presentation| -> deckcraft_engine::model::style::PatternFill {
            let fill = if command == "shape.fill" {
                doc.slides[0].shapes[0].fill.as_ref().unwrap()
            } else {
                let Some(Background::Fill { fill }) = &doc.slides[0].background else { panic!("Expected background") };
                fill
            };
            let Fill::Pattern(pattern) = fill else { panic!("Expected pattern") };
            pattern.clone()
        };
        assert_eq!(pattern(&old).fg, pattern(&doc).fg);
        assert_eq!(pattern(&old).bg, pattern(&doc).bg);
        assert_eq!(pattern(&doc).preset, "weave");
        run(&mut deck, "edit.undo", json!({}));
        assert_eq!(deck.native_bytes().unwrap(), before);
    }
}

#[test]
fn native_glow_sheet_preserves_theme_transforms_and_one_undo() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[80,80,100,100]}));
    run(&mut deck, "shape.effects", json!({"glow":{"color":{"scheme":"accent1","alpha":40000},"radius":7}}));
    let before = deck.native_bytes().unwrap();
    let color = deck.query("shape.inspect", &json!({})).unwrap()["shape"]["effects"]["glow"]["color"].clone();
    let sheet = deck.query("ui.formValues", &json!({"id":"shape.effects"})).unwrap();
    run(&mut deck, "shape.effects", json!({"_nativeForm":true,"glow":{"color":sheet["glow.color"],"radius":12}}));
    let changed = deck.query("shape.inspect", &json!({})).unwrap();
    assert_eq!(changed["shape"]["effects"]["glow"]["color"], color);
    assert_eq!(changed["shape"]["effects"]["glow"]["radius"], 12.0);
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.native_bytes().unwrap(), before);
}

#[test]
fn native_equation_matches_desktop_pretty_text_and_is_one_edit() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let before = deck.native_bytes().unwrap();
    run(&mut deck, "insert.textBox", json!({"_equation":true,"text":"x^2 + sqrt(pi)","rect":[80,80,400,80]}));
    assert_eq!(deck.query("text.get", &json!({})).unwrap()["text"], "x² + √(π)");
    assert_eq!(deck.query("format.state", &json!({})).unwrap()["italic"], true);
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.native_bytes().unwrap(), before);
}

fn animated_gif() -> Vec<u8> {
    use image::{
        Delay, Frame, Rgba, RgbaImage,
        codecs::gif::{GifEncoder, Repeat},
    };
    let mut gif = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut gif);
        encoder.set_repeat(Repeat::Infinite).unwrap();
        for color in [[255, 0, 0, 255], [0, 255, 0, 255]] {
            encoder
                .encode_frame(Frame::from_parts(RgbaImage::from_pixel(2, 2, Rgba(color)), 0, 0, Delay::from_numer_denom_ms(100, 1)))
                .unwrap();
        }
    }
    gif
}

#[test]
fn animated_gif_pause_freezes_preview_without_changing_saved_content() {
    let gif = animated_gif();
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    deck.import_media(&json!({"id":"insert.picture","name":"Animation.gif"}), &gif, deck.revision()).unwrap();
    let before = deck.native_bytes().unwrap();
    assert_eq!(deck.inspect().unwrap()["canvas"]["hasGifs"], true);
    run(&mut deck, "media.gifPlay", json!({"play":false}));
    assert_eq!(deck.inspect().unwrap()["canvas"]["hasGifs"], false);
    let first = deck.render(&json!({"maxSide":128})).unwrap().pixels;
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(deck.render(&json!({"maxSide":128})).unwrap().pixels == first, "A paused GIF changed its rendered pixels.");
    assert_eq!(deck.native_bytes().unwrap(), before);
}

#[test]
fn presenter_preserves_gif_transport_and_returns_to_last_slide_without_an_edit() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    deck.import_media(&json!({"id":"insert.picture","name":"Animation.gif"}), &animated_gif(), deck.revision()).unwrap();
    run(&mut deck, "shape.setBounds", json!({"x":0,"y":0,"w":200,"h":200}));
    run(&mut deck, "media.gifPlay", json!({"play":false}));
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "slide.go", json!({"index":0}));
    let before = deck.native_bytes().unwrap();
    let revision = deck.revision();
    let mut show = deck.start_show(None).unwrap();
    assert!(deck.finish_show(&show).is_err());
    let held = show.frame(128).unwrap().pixels;
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(show.frame(128).unwrap().pixels == held, "An editor-paused GIF restarted in the presenter.");
    show.control(&json!({"action":"goto","slide":1})).unwrap();
    show.control(&json!({"action":"goto","slide":0})).unwrap();
    assert!(show.frame(128).unwrap().pixels == held, "Slide navigation reset a paused GIF.");
    show.control(&json!({"action":"click","x":50,"y":50})).unwrap();
    show.control(&json!({"action":"goto","slide":1})).unwrap();
    show.control(&json!({"action":"end"})).unwrap();
    deck.finish_show(&show).unwrap();
    assert_eq!(deck.inspect().unwrap()["document"]["selection"]["slide"], 1);
    run(&mut deck, "slide.go", json!({"index":0}));
    assert_eq!(deck.inspect().unwrap()["canvas"]["hasGifs"], true);
    let mut show = deck.start_show(None).unwrap();
    show.control(&json!({"action":"click","x":50,"y":50})).unwrap();
    let held = show.frame(128).unwrap().pixels;
    show.control(&json!({"action":"end"})).unwrap();
    deck.finish_show(&show).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(deck.render(&json!({"maxSide":128})).unwrap().pixels == held, "A presenter-paused GIF restarted in the editor.");
    assert_eq!(deck.native_bytes().unwrap(), before);
    // The only revision change was our explicit slide.go, not presenter transport or exit.
    assert_eq!(deck.revision(), revision + 1);
}

#[test]
fn fullscreen_video_escapes_group_coordinates_and_stacking_only_in_presenter() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    deck.import_media(&json!({"id":"insert.video","name":"clip.mp4"}), include_bytes!("fixtures/clip-h264.mp4"), deck.revision()).unwrap();
    let video = deck.inspect().unwrap()["slide"]["shapes"][0]["id"].as_u64().unwrap();
    run(&mut deck, "shape.setBounds", json!({"x":100,"y":100,"w":200,"h":200}));
    run(&mut deck, "media.options", json!({"fullScreen":true,"loop":true}));
    let sibling = run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[350,100,50,50]}))["id"].clone();
    run(&mut deck, "edit.select", json!({"ids":[video,sibling]}));
    run(&mut deck, "arrange.group", json!({}));
    run(&mut deck, "shape.rotate", json!({"deg":30}));
    run(&mut deck, "shape.resize", json!({"w":150,"h":150}));
    run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[0,0,960,540]}));
    run(&mut deck, "shape.fill", json!({"color":"#22AA66"}));
    let before = deck.native_bytes().unwrap();
    let mut playback = senko_decks_engine::DeckPlayback::default();
    deck.playback_control(&mut playback, &json!({"action":"play","id":video})).unwrap();
    let start = std::time::Instant::now();
    while playback.frame(&json!({"id":video,"ms":0})).unwrap().is_empty() {
        assert!(start.elapsed().as_secs() < 10);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(deck.render_playback(&json!({"maxSide":960}), &mut playback).unwrap().pixel(900, 400), [34, 170, 102, 255]);
    let show = deck.start_show(None).unwrap();
    let frame = show.frame_playback(960, &mut playback).unwrap();
    for (x, y) in [(10, 10), (900, 400), (480, 270)] {
        assert_ne!(frame.pixel(x, y), [34, 170, 102, 255], "Full-screen video was occluded or clipped by its parent.");
    }
    deck.playback_control(&mut playback, &json!({"action":"pause","id":video})).unwrap();
    assert_eq!(show.frame_playback(960, &mut playback).unwrap().pixel(900, 400), [34, 170, 102, 255]);
    assert_eq!(deck.native_bytes().unwrap(), before);
}

#[test]
fn live_video_respects_stacking_and_never_changes_saved_bytes() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    deck.import_media(&json!({"id":"insert.video","name":"clip.mp4"}), include_bytes!("fixtures/clip-h264.mp4"), deck.revision()).unwrap();
    let id = deck.inspect().unwrap()["slide"]["shapes"][0]["id"].as_u64().unwrap();
    run(&mut deck, "shape.setBounds", json!({"x":0,"y":0,"w":400,"h":400}));
    run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[0,0,400,400]}));
    run(&mut deck, "shape.fill", json!({"color":"#22AA66"}));
    let before = deck.native_bytes().unwrap();
    let mut playback = senko_decks_engine::DeckPlayback::default();
    deck.playback_control(&mut playback, &json!({"action":"play","id":id})).unwrap();
    let start = std::time::Instant::now();
    while playback.frame(&json!({"id":id,"ms":0})).unwrap().is_empty() {
        assert!(start.elapsed().as_secs() < 10);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(deck.render_playback(&json!({"maxSide":960}), &mut playback).unwrap().pixel(100, 100), [34, 170, 102, 255]);
    assert_eq!(deck.native_bytes().unwrap(), before);
    let show = deck.start_show(None).unwrap();
    assert_eq!(show.frame_playback(960, &mut playback).unwrap().pixel(100, 100), [34, 170, 102, 255]);
    deck.playback_control(&mut playback, &json!({"action":"pauseAll"})).unwrap();
    assert!(!playback.status()["playing"].as_bool().unwrap());
    run(&mut deck, "edit.select", json!({"ids":[id]}));
    run(&mut deck, "edit.delete", json!({}));
    assert!(deck.sync_playback(&mut playback).unwrap());
    assert!(playback.status()["voices"].as_array().unwrap().is_empty());
}
#[test]
fn gradient_sheet_prefills_path_and_preserves_transformed_theme_stops() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "shape.insert", json!({"preset":"rect"}));
    run(
        &mut deck,
        "shape.fill",
        json!({"gradient":{"kind":"shape","focus":[0,0,1,1],"stops":[[0,{"scheme":"accent1","lumMod":60000}],[1,"#224466"]],"rotateWithShape":false}}),
    );
    let original = deck.query("shape.inspect", &json!({})).unwrap()["shape"]["fill"].clone();
    let mut params = deck.query("ui.formValues", &json!({"id":"shape.fill"})).unwrap();
    let presets = deck.query("ui.gradientPresets", &json!({"id":"shape.fill"})).unwrap();
    assert_eq!(presets.as_array().unwrap().len(), 6);
    for preset in presets.as_array().unwrap() {
        run(&mut deck, "shape.fill", preset["params"].clone());
        assert!(deck.query("shape.inspect", &json!({})).unwrap()["shape"]["fill"]["stops"].as_array().unwrap().len() >= 2);
        run(&mut deck, "edit.undo", json!({}));
    }
    assert_eq!(params["gradient"]["kind"], "shape");
    assert_eq!(params["gradient"]["rotateWithShape"], false);
    params["gradient"]["focus"] = json!([0.25, 0.25, 0.75, 0.75]);
    params["_nativeForm"] = json!(true);
    // The gradient variant submits only its own fields.
    params.as_object_mut().unwrap().remove("color");
    run(&mut deck, "shape.fill", params);
    let after = deck.query("shape.inspect", &json!({})).unwrap()["shape"]["fill"].clone();
    assert_eq!(after["stops"], original["stops"]);
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.query("shape.inspect", &json!({})).unwrap()["shape"]["fill"], original);
}
#[test]
fn relink_updates_mime_and_rejects_a_different_media_family_atomically() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([194, 103, 66, 255])))
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    deck.import_media(&json!({"id":"insert.picture","name":"source.png"}), &bytes, deck.revision()).unwrap();
    let media = deck.inspect().unwrap()["document"]["media"][0]["id"].clone();
    let before = deck.native_bytes().unwrap();
    let revision = deck.revision();
    assert!(
        deck.import_media(
            &json!({"id":"media.relink","name":"clip.mp4","media":media}),
            include_bytes!("fixtures/clip-h264.mp4"),
            revision
        )
        .is_err()
    );
    assert_eq!(deck.native_bytes().unwrap(), before);
    assert_eq!(deck.revision(), revision);
    deck.import_media(&json!({"id":"media.relink","name":"renamed.png","media":media}), &bytes, revision).unwrap();
    assert_eq!(deck.inspect().unwrap()["document"]["media"][0]["name"], "renamed.png");
}

fn ember_png() -> Vec<u8> {
    let mut image = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(2, 2, image::Rgba([175, 69, 31, 255])))
        .write_to(&mut std::io::Cursor::new(&mut image), image::ImageFormat::Png)
        .unwrap();
    image
}

fn last_undo(deck: &Deck) -> serde_json::Value {
    deck.query("document.inspect", &json!({})).unwrap()["undo"].clone()
}

fn texts(deck: &mut Deck) -> Vec<String> {
    deck.inspect().unwrap()["slide"]["shapes"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|shape| shape["text"].as_str().map(str::to_owned))
        .collect()
}

#[test]
fn history_squash_merges_batches_and_an_import_into_one_senko_edit() {
    let mut deck = Deck::create(&json!({"blank":true})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "insert.textBox", json!({"text":"Mine","rect":[40,40,200,60]}));
    let before = deck.native_bytes().unwrap();
    let mark = deck.history_mark().unwrap();
    run(&mut deck, "insert.textBox", json!({"text":"Senko one","rect":[40,140,200,60]}));
    run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[300,40,100,100]}));
    let revision = deck.revision();
    deck.import_media(&json!({"id":"insert.picture","name":"senko.png"}), &ember_png(), revision).unwrap();
    let revision = deck.revision();
    assert!(deck.squash_history(&mark, revision, senko_decks_engine::SENKO_EDIT).unwrap());
    assert_eq!(deck.revision(), revision + 1, "a squash is a change the hosts must see");
    assert_eq!(last_undo(&deck), json!("Senko edit"));
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.native_bytes().unwrap(), before, "one undo returns to the mark's document");
    assert_eq!(texts(&mut deck), vec!["Mine".to_string()], "the step before the mark stays its own");
}

#[test]
fn history_squash_refuses_a_stale_revision_and_changes_nothing() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let mark = deck.history_mark().unwrap();
    run(&mut deck, "insert.textBox", json!({"text":"Senko","rect":[40,40,200,60]}));
    let senko = deck.revision();
    run(&mut deck, "insert.textBox", json!({"text":"Someone else","rect":[40,140,200,60]}));
    let bytes = deck.native_bytes().unwrap();
    let revision = deck.revision();
    let refused = deck.squash_history(&mark, senko, senko_decks_engine::SENKO_EDIT).unwrap_err();
    assert!(refused.contains("Presentation changed"), "{refused}");
    assert_eq!(deck.revision(), revision);
    assert_eq!(deck.native_bytes().unwrap(), bytes);
    assert_ne!(last_undo(&deck), json!("Senko edit"));
    run(&mut deck, "edit.undo", json!({}));
    assert!(texts(&mut deck).contains(&"Senko".to_string()), "the steps stayed apart: one undo took back only the newest");
}

#[test]
fn history_squash_with_nothing_since_the_mark_is_a_no_op() {
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "insert.textBox", json!({"text":"Mine","rect":[40,40,200,60]}));
    let mark = deck.history_mark().unwrap();
    assert!(mark.depth() >= 1);
    let revision = deck.revision();
    let undo = last_undo(&deck);
    assert!(!deck.squash_history(&mark, revision, senko_decks_engine::SENKO_EDIT).unwrap());
    assert_eq!(deck.revision(), revision);
    assert_eq!(last_undo(&deck), undo);
}

#[test]
fn history_squash_clears_redo() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let mark = deck.history_mark().unwrap();
    run(&mut deck, "insert.textBox", json!({"text":"One","rect":[40,40,200,60]}));
    run(&mut deck, "insert.textBox", json!({"text":"Two","rect":[40,140,200,60]}));
    run(&mut deck, "edit.undo", json!({}));
    assert!(!deck.query("document.inspect", &json!({})).unwrap()["redo"].is_null(), "Two waits in redo");
    let revision = deck.revision();
    assert!(deck.squash_history(&mark, revision, senko_decks_engine::SENKO_EDIT).unwrap());
    let document = deck.query("document.inspect", &json!({})).unwrap();
    assert!(document["redo"].is_null(), "redo is cleared");
    assert_eq!(document["undo"], json!("Senko edit"));
    let _ = deck.execute("edit.redo", &json!({}), deck.revision());
    assert_eq!(texts(&mut deck), vec!["One".to_string()], "nothing comes back from redo");
}

#[test]
fn history_squash_survives_the_undo_limit_dropping_steps() {
    let mut deck = Deck::create(&json!({})).unwrap();
    deck.set_preferences(&json!({"undoLimit": 10})).unwrap();
    for i in 0..10 {
        run(&mut deck, "insert.textBox", json!({"text":format!("Mine {i}"),"rect":[10,10 + i * 20,100,20]}));
    }
    let before = deck.native_bytes().unwrap();
    let mark = deck.history_mark().unwrap();
    for i in 0..12 {
        run(&mut deck, "insert.textBox", json!({"text":format!("Senko {i}"),"rect":[300,10 + i * 20,100,20]}));
    }
    let revision = deck.revision();
    assert!(deck.squash_history(&mark, revision, senko_decks_engine::SENKO_EDIT).unwrap());
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.native_bytes().unwrap(), before, "12 steps over a 10-step history still undo in one");
}

#[test]
fn history_squash_keeps_surviving_pre_mark_steps_when_the_limit_dropped_only_older_ones() {
    let mut deck = Deck::create(&json!({})).unwrap();
    deck.set_preferences(&json!({"undoLimit": 10})).unwrap();
    for i in 0..8 {
        run(&mut deck, "insert.textBox", json!({"text":format!("Mine {i}"),"rect":[10,10 + i * 20,100,20]}));
    }
    let before = deck.native_bytes().unwrap();
    let mark = deck.history_mark().unwrap();
    for i in 0..5 {
        run(&mut deck, "insert.textBox", json!({"text":format!("Senko {i}"),"rect":[300,10 + i * 20,100,20]}));
    }
    let revision = deck.revision();
    assert!(deck.squash_history(&mark, revision, senko_decks_engine::SENKO_EDIT).unwrap());
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(deck.native_bytes().unwrap(), before, "one undo returns to the mark's document");
    run(&mut deck, "edit.undo", json!({}));
    assert_ne!(deck.native_bytes().unwrap(), before, "a surviving pre-mark step is still its own undo");
    assert!(!texts(&mut deck).contains(&"Mine 7".to_string()));
}

#[test]
fn history_squash_ignores_a_mark_from_another_deck() {
    let mut other = Deck::create(&json!({})).unwrap();
    run(&mut other, "insert.textBox", json!({"text":"Other","rect":[40,40,200,60]}));
    let mark = other.history_mark().unwrap();
    let mut deck = Deck::create(&json!({})).unwrap();
    run(&mut deck, "insert.textBox", json!({"text":"Mine","rect":[40,40,200,60]}));
    run(&mut deck, "insert.textBox", json!({"text":"Mine 2","rect":[40,140,200,60]}));
    let bytes = deck.native_bytes().unwrap();
    let revision = deck.revision();
    assert!(!deck.squash_history(&mark, revision, senko_decks_engine::SENKO_EDIT).unwrap());
    assert_eq!(deck.native_bytes().unwrap(), bytes);
    assert_eq!(deck.revision(), revision);
    assert_ne!(last_undo(&deck), json!("Senko edit"));
}
