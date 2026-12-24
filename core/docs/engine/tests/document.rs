//! Sessions, revisions, batches as one undo step, prepared agent edits, the page and hit queries,
//! and host fonts: the same semantics as Sheets (design rulings 12 and 13).
use senko_docs_engine::document::{EDIT_LABEL, MAX_BATCH, MAX_RASTER_PIXELS};
use senko_docs_engine::{Command, DocsDocument, ErrorCode, HitRequest, PageOutput, PageRequest};
use serde_json::{Value, json};

fn text(document: &mut DocsDocument) -> String {
    let revision = document.revision();
    document.run(revision, "document.text", json!({})).expect("text")["result"]["text"].as_str().expect("text").to_string()
}

fn command(id: &str, params: Value) -> Command {
    Command { id: id.into(), params }
}

fn typed(s: &str) -> Command {
    command("text.insert", json!({"text": s}))
}

fn undo_label(document: &mut DocsDocument) -> Value {
    document.inspect().expect("inspect")["undo"].clone()
}

#[test]
fn revisions_move_only_when_the_document_changes() {
    let mut document = DocsDocument::create().expect("create");
    assert_eq!((document.revision(), document.name()), (1, "Document1.docx"));
    let typed = document.run(1, "text.insert", json!({"text": "Hello"})).expect("type");
    assert_eq!((typed["revision"].as_u64(), document.revision()), (Some(2), 2));
    // Caret moves, selection, view changes and queries keep it.
    for (id, params) in
        [("caret.docStart", json!({})), ("select.all", json!({})), ("view.zoom", json!({"value": 150})), ("document.text", json!({}))]
    {
        document.run(2, id, params).unwrap_or_else(|e| panic!("{id}: {}", e.message));
        assert_eq!(document.revision(), 2, "{id}");
    }
    // A stale revision is refused and changes nothing.
    let stale = document.run(1, "text.insert", json!({"text": "late"})).unwrap_err();
    assert_eq!(stale.code, ErrorCode::Stale);
    assert_eq!(text(&mut document), "Hello");
    // Blocked commands and file paths never reach WordCraft.
    assert_eq!(document.run(2, "review.readAloud", json!({})).unwrap_err().code, ErrorCode::Blocked);
    assert_eq!(document.run(2, "insert.picture", json!({"path": "/etc/hosts"})).unwrap_err().code, ErrorCode::Blocked);
    // WordCraft's own refusals: an unknown command or bad parameters are the caller's.
    assert_eq!(document.run(2, "no.such", json!({})).unwrap_err().code, ErrorCode::Invalid);
    assert_eq!(document.run(2, "text.insert", json!({})).unwrap_err().code, ErrorCode::Invalid);
    assert_eq!(document.revision(), 2);
    // Requests a command queues for the host come back with its result.
    let find = document.run(2, "edit.find", json!({})).expect("find");
    assert!(find["requests"].as_array().is_some_and(|r| !r.is_empty()), "{find}");
}

#[test]
fn a_batch_is_one_undo_step_or_nothing() {
    let mut document = DocsDocument::create().expect("create");
    document.run(1, "text.insert", json!({"text": "Start. "})).expect("type");
    let edited = document
        .edit(
            2,
            &[
                typed("One. "),
                command("text.newParagraph", json!({})),
                typed("Two."),
                command("select.all", json!({})),
                command("format.bold", json!({})),
            ],
        )
        .expect("edit");
    assert_eq!((edited["revision"].as_u64(), edited["results"].as_array().map(Vec::len)), (Some(3), Some(5)));
    assert_eq!(text(&mut document), "Start. One. \nTwo.");
    assert_eq!(undo_label(&mut document), EDIT_LABEL);
    // One undo takes the whole batch back, and only it.
    document.run(3, "edit.undo", json!({})).expect("undo");
    assert_eq!(text(&mut document), "Start. ");
    document.run(4, "edit.redo", json!({})).expect("redo");
    assert_eq!(text(&mut document), "Start. One. \nTwo.");
    // A failing command anywhere leaves everything as it was.
    let failed = document.edit(5, &[typed("Lost"), command("table.merge", json!({}))]).unwrap_err();
    assert!(failed.message.starts_with("Command 2 of 2 (`table.merge`) failed, so nothing was changed: "), "{}", failed.message);
    assert_eq!((document.revision(), text(&mut document)), (5, "Start. One. \nTwo.".to_string()));
    // Checked before any runs: size, blocked ids, file paths.
    assert_eq!(document.edit(5, &[]).unwrap_err().code, ErrorCode::Invalid);
    let many: Vec<Command> = (0..=MAX_BATCH).map(|_| typed("x")).collect();
    assert_eq!(document.edit(5, &many).unwrap_err().code, ErrorCode::Invalid);
    assert_eq!(document.edit(5, &[typed("x"), command("file.open", json!({}))]).unwrap_err().code, ErrorCode::Blocked);
    assert_eq!(text(&mut document), "Start. One. \nTwo.");
    // A batch of queries changes nothing and keeps the revision.
    document.edit(5, &[command("document.text", json!({})), command("caret.docStart", json!({}))]).expect("queries");
    assert_eq!(document.revision(), 5);
}

#[test]
fn a_prepared_edit_waits_to_be_kept_or_discarded() {
    let mut document = DocsDocument::create().expect("create");
    document.run(1, "text.insert", json!({"text": "Draft"})).expect("type");
    let bytes = document.prepare_edit(2, &[typed(" by Senko")]).expect("prepare");
    let mut saved = DocsDocument::open("prepared.docx", &bytes, None).expect("the prepared bytes open");
    assert_eq!(text(&mut saved), "Draft by Senko");
    assert!(document.is_pending());
    // Until kept or discarded, writes are stale; reads still work.
    assert_eq!(document.run(2, "text.insert", json!({"text": "x"})).unwrap_err().code, ErrorCode::Stale);
    assert_eq!(document.edit(2, &[typed("x")]).unwrap_err().code, ErrorCode::Stale);
    assert!(document.save_as("txt").is_ok());
    assert_eq!(document.commit_edit(1).unwrap_err().code, ErrorCode::Stale);
    // Discarding puts the document back; the revision never moved.
    document.cancel_edit().expect("cancel");
    assert_eq!((document.revision(), text(&mut document)), (2, "Draft".to_string()));
    assert_eq!(document.commit_edit(2).unwrap_err().code, ErrorCode::Invalid, "nothing to keep");
    // Keeping it moves the revision once, and the edit is one undo step.
    document.prepare_edit(2, &[typed(" kept")]).expect("prepare");
    assert_eq!(document.commit_edit(2).expect("commit")["revision"], 3);
    assert_eq!(text(&mut document), "Draft kept");
    assert_eq!(undo_label(&mut document), EDIT_LABEL);
}

#[test]
fn saves_refuse_unknown_formats() {
    let mut document = DocsDocument::create().expect("create");
    assert_eq!(document.save_as("xlsx").unwrap_err().code, ErrorCode::Invalid);
    assert_eq!(document.save_as("json").unwrap_err().code, ErrorCode::Invalid);
}

#[test]
fn pages_draw_as_a_display_list_or_pixels() {
    let mut document = DocsDocument::create().expect("create");
    document.run(1, "text.insert", json!({"text": "Hello, page."})).expect("type");
    let PageOutput::Display(list) = document.page(&PageRequest { page: 0, raster: None }).expect("page") else { panic!("a display list") };
    assert_eq!((list["page"].as_u64(), list["pages"].as_u64()), (Some(0), Some(1)));
    assert!(list["width"].as_f64().is_some_and(|w| w > 500.0), "{}", list["width"]);
    let glyphs: Vec<&Value> = list["items"].as_array().expect("items").iter().filter(|i| i["t"] == "glyphs").collect();
    assert!(glyphs.iter().any(|g| g["text"].as_str().is_some_and(|t| t.contains("Hello"))), "{list}");
    assert!(glyphs[0]["font"]["family"].is_string() && glyphs[0]["glyphs"][0].as_array().map(Vec::len) == Some(3));
    let raster =
        serde_json::from_value(json!({"page": 0, "raster": {"x": 0, "y": 0, "width": 100.5, "height": 50, "scale": 2}})).expect("request");
    let PageOutput::Raster { meta, pixels } = document.page(&raster).expect("raster") else { panic!("pixels") };
    assert_eq!((meta["width"].as_u64(), meta["height"].as_u64()), (Some(201), Some(100)));
    assert_eq!(pixels.len(), 201 * 100 * 4);
    let too_big =
        serde_json::from_value(json!({"page": 0, "raster": {"x": 0, "y": 0, "width": 2049, "height": 2048, "scale": 1}})).expect("request");
    assert_eq!(document.page(&too_big).err().map(|e| e.code), Some(ErrorCode::Limit));
    const { assert!(2049 * 2048 > MAX_RASTER_PIXELS) };
    let bad =
        serde_json::from_value(json!({"page": 0, "raster": {"x": 0, "y": 0, "width": 10, "height": 10, "scale": 0}})).expect("request");
    assert_eq!(document.page(&bad).err().map(|e| e.code), Some(ErrorCode::Invalid));
    assert_eq!(document.page(&PageRequest { page: 1, raster: None }).err().map(|e| e.code), Some(ErrorCode::Invalid));
}

#[test]
fn hits_turn_points_into_positions_and_positions_into_carets() {
    let mut document = DocsDocument::create().expect("create");
    document.run(1, "text.insert", json!({"text": "Hello"})).expect("type");
    let caret =
        document.hit(&serde_json::from_value::<HitRequest>(json!({"pos": {"block": 0, "off": 5}})).expect("request")).expect("caret");
    let (x, top, height) = (
        caret["caret"]["x"].as_f64().expect("x"),
        caret["caret"]["top"].as_f64().expect("top"),
        caret["caret"]["height"].as_f64().expect("h"),
    );
    let point = json!({"page": 0, "x": x + 50.0, "y": top + height / 2.0});
    let hit = document.hit(&serde_json::from_value::<HitRequest>(point).expect("request")).expect("hit");
    assert_eq!(hit["pos"]["off"], 5, "{hit}");
    let start =
        document.hit(&serde_json::from_value::<HitRequest>(json!({"pos": {"block": 0, "off": 0}})).expect("request")).expect("caret");
    assert!(start["caret"]["x"].as_f64().expect("x") < x);
}

/// D2 (review I-9): a point on a picture names it (its position, kind and frame), so a tap can select it; a point on
/// text names none.
#[test]
fn a_point_on_a_picture_names_the_picture() {
    let path = format!("{}/../../../docs/fixtures/08-image.docx", env!("CARGO_MANIFEST_DIR"));
    let mut document = DocsDocument::open("08-image.docx", &std::fs::read(path).expect("fixture"), None).expect("open");
    let hit = |document: &mut DocsDocument, x: f64, y: f64| {
        document.hit(&serde_json::from_value::<HitRequest>(json!({"page": 0, "x": x, "y": y})).expect("request")).expect("hit")
    };
    let found = (0..80).map(|i| f64::from(i) * 10.0).find_map(|y| {
        (0..12).map(|i| 72.0 + f64::from(i) * 40.0).find_map(|x| Some(hit(&mut document, x, y)["object"].clone()).filter(|o| !o.is_null()))
    });
    let object = found.expect("the fixture's picture is somewhere on page 0");
    assert_eq!(object["kind"], "picture", "{object}");
    assert!(object["width"].as_f64().expect("width") > 0.0);
    let pos = object["pos"].clone();
    let (x, y) = (object["x"].as_f64().expect("x"), object["y"].as_f64().expect("y"));
    assert_eq!(hit(&mut document, x + 1.0, y + 1.0)["object"]["pos"], pos, "its corner is on it");
    assert!(hit(&mut document, 600.0, 780.0)["object"].is_null(), "the margin names no object");
}

#[test]
fn fonts_from_the_host_are_checked_and_kept() {
    use senko_docs_engine::fonts::{MAX_FONT_BYTES, add_font};
    assert_eq!(add_font(Vec::new()).unwrap_err().code, ErrorCode::Invalid);
    assert_eq!(add_font(vec![0; MAX_FONT_BYTES + 1]).unwrap_err().code, ErrorCode::Limit);
    assert_eq!(add_font(b"not a font".to_vec()).expect("added nothing")["faces"], 0);
    // A face already in the database (a bundled one) isn't added twice.
    let bundled = wordcraft_fonts::bundled()[0].to_vec();
    assert_eq!(add_font(bundled).expect("known")["faces"], 0);
}

/// The editors' Replace: Find selects the first match, Replace changes the selected match and
/// selects the next, and reports the matches left.
#[test]
fn replace_changes_the_match_find_selected_and_goes_to_the_next() {
    let mut document = DocsDocument::create().expect("create");
    document.run(1, "text.insert", json!({"text": "tea and tea and tea"})).expect("type");
    document.run(2, "caret.docStart", json!({})).expect("start");
    let found = document.run(2, "edit.find", json!({"text": "tea"})).expect("find");
    assert_eq!(found["result"]["count"], 3, "{found}");
    let replaced = document.run(2, "edit.replace", json!({"text": "tea", "with": "coffee"})).expect("replace");
    assert_eq!(replaced["result"]["remaining"], 2, "{replaced}");
    assert_eq!(text(&mut document), "coffee and tea and tea");
    let replaced = document.run(3, "edit.replace", json!({"text": "tea", "with": "coffee"})).expect("replace");
    assert_eq!(replaced["result"]["remaining"], 1, "{replaced}");
    assert_eq!(text(&mut document), "coffee and coffee and tea");
    let all = document.run(4, "edit.replaceAll", json!({"text": "tea", "with": "coffee"})).expect("replace all");
    assert_eq!(all["result"]["replaced"], 1, "{all}");
    assert_eq!(text(&mut document), "coffee and coffee and coffee");
}
