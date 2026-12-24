//! What the editors' chrome runs since WordCraft v0.22.0, command by command, and the `editor`
//! object of `WD_INSPECT` their contextual tools follow.
use senko_docs_engine::editor::{READ_ASPECT, READ_COLUMN};
use senko_docs_engine::{DocsDocument, HitRequest, PageOutput, PageRequest};
use serde_json::{Value, json};

fn run(document: &mut DocsDocument, id: &str, params: Value) -> Value {
    let revision = document.revision();
    document.run(revision, id, params).unwrap_or_else(|e| panic!("{id}: {}", e.message))["result"].clone()
}

fn refused(document: &mut DocsDocument, id: &str, params: Value) -> String {
    let revision = document.revision();
    document.run(revision, id, params).expect_err(id).message
}

fn text(document: &mut DocsDocument) -> String {
    run(document, "document.text", json!({}))["text"].as_str().expect("text").to_string()
}

fn editor(document: &mut DocsDocument) -> Value {
    document.inspect().expect("inspect")["editor"].clone()
}

fn page(document: &mut DocsDocument) -> Value {
    match document.page(&PageRequest { page: 0, raster: None }).expect("page") {
        PageOutput::Display(page) => page,
        PageOutput::Raster { .. } => unreachable!(),
    }
}

fn pixel(document: &mut DocsDocument) -> Vec<u8> {
    let raster = serde_json::from_value(json!({"x": 1.0, "y": 1.0, "width": 1.0, "height": 1.0, "scale": 1.0})).expect("raster");
    match document.page(&PageRequest { page: 0, raster: Some(raster) }).expect("raster") {
        PageOutput::Raster { pixels, .. } => pixels,
        PageOutput::Display(_) => unreachable!(),
    }
}

fn caret(document: &mut DocsDocument, pos: Value) -> (f32, f32) {
    let caret = document.hit(&HitRequest::Caret { pos, page_hint: Some(0) }).expect("caret")["caret"].clone();
    (caret["x"].as_f64().expect("x") as f32, caret["top"].as_f64().expect("top") as f32)
}

fn outline_document() -> DocsDocument {
    let mut document = DocsDocument::create().expect("create");
    for (line, style) in [("Chapter", Some("Heading 1")), ("First body.", None), ("Section", Some("Heading 2")), ("Second body.", None)] {
        run(&mut document, "text.insert", json!({"text": line}));
        if let Some(style) = style {
            run(&mut document, "para.style", json!({"style": style}));
        }
        if line != "Second body." {
            run(&mut document, "text.newParagraph", json!({}));
        }
    }
    document
}

#[test]
fn a_plain_document_has_a_plain_editor_context() {
    let mut document = DocsDocument::create().expect("create");
    let context = editor(&mut document);
    assert_eq!(context["story"], "body");
    assert_eq!((context["view"]["mode"].as_str(), context["view"]["readMode"].as_bool()), (Some("print"), Some(false)));
    assert!(context["view"]["outline"].is_null() && context["control"].is_null() && context["object"].is_null());
    assert_eq!(context["trackChanges"], false);
    assert_eq!(context["undoSteps"], json!([]));
    assert_eq!(context["view"]["read"], json!({"textSize": 100.0, "lineSpacing": null, "pageColor": "none"}));
}

#[test]
fn find_takes_its_options() {
    let mut document = outline_document();
    let count = |document: &mut DocsDocument, params: Value| run(document, "edit.find", params)["count"].as_u64();
    assert_eq!(count(&mut document, json!({"text": "body"})), Some(2));
    assert_eq!(count(&mut document, json!({"text": "Body", "matchCase": true})), Some(0));
    assert_eq!(count(&mut document, json!({"text": "bod", "wholeWord": true})), Some(0));
    assert_eq!(count(&mut document, json!({"text": "b?dy", "wildcards": true})), Some(2));
    assert_eq!(run(&mut document, "edit.replaceAll", json!({"text": "BODY", "with": "x", "matchCase": true}))["replaced"], 0);
    assert_eq!(run(&mut document, "edit.replaceAll", json!({"text": "body", "with": "text", "wholeWord": true}))["replaced"], 2);
    assert_eq!(text(&mut document), "Chapter\nFirst text.\nSection\nSecond text.");
}

#[test]
fn paragraph_clean_up_runs_on_the_whole_document() {
    let mut document = DocsDocument::create().expect("create");
    run(&mut document, "text.insert", json!({"text": "  One   two"}));
    run(&mut document, "text.newParagraph", json!({}));
    run(&mut document, "text.newParagraph", json!({}));
    run(&mut document, "text.insert", json!({"text": "Three"}));
    let all = json!({"scope": "all"});
    run(&mut document, "para.removeBlank", all.clone());
    assert_eq!(text(&mut document), "  One   two\nThree");
    run(&mut document, "para.trimLeadingSpaces", all.clone());
    run(&mut document, "para.removeExtraSpaces", all.clone());
    assert_eq!(text(&mut document), "One two\nThree");
    run(&mut document, "para.blankBetween", all.clone());
    assert_eq!(text(&mut document), "One two\n\nThree");
    for id in ["para.convertBreaks", "para.separateParagraphs", "para.spacesToIndent", "para.indentToSpaces", "para.removeLineBreaks"] {
        run(&mut document, id, all.clone());
    }
}

#[test]
fn the_outline_view_lays_out_one_page_and_its_tools_move_headings() {
    let mut document = outline_document();
    let print = page(&mut document)["width"].as_f64();
    assert_eq!(run(&mut document, "view.outline", json!({}))["mode"], "outline");
    let context = editor(&mut document);
    assert_eq!(context["view"]["mode"], "outline");
    assert_eq!(context["view"]["outline"]["levels"], json!([1, 10, 2, 10]));
    assert_ne!(page(&mut document)["width"].as_f64(), print, "the outline view has its own page");
    run(&mut document, "caret.set", json!({"pos": {"story": "body", "path": [2], "off": 0}}));
    run(&mut document, "outline.promote", json!({}));
    assert_eq!(editor(&mut document)["view"]["outline"]["levels"], json!([1, 10, 1, 10]));
    run(&mut document, "outline.demote", json!({}));
    run(&mut document, "outline.demoteToBody", json!({}));
    assert_eq!(editor(&mut document)["view"]["outline"]["levels"], json!([1, 10, 10, 10]));
    run(&mut document, "outline.promoteToHeading1", json!({}));
    run(&mut document, "outline.level", json!({"level": 2}));
    run(&mut document, "outline.moveUp", json!({}));
    assert_eq!(text(&mut document), "Chapter\nSection\nFirst body.\nSecond body.");
    run(&mut document, "outline.moveDown", json!({}));
    run(&mut document, "caret.docStart", json!({}));
    // Collapse hides the lowest level under the heading first, as Word's does.
    run(&mut document, "outline.collapse", json!({}));
    assert_eq!(editor(&mut document)["view"]["outline"]["shown"], json!([0, 1, 2]));
    run(&mut document, "outline.expand", json!({}));
    assert_eq!(editor(&mut document)["view"]["outline"]["shown"], json!([0, 1, 2, 3]));
    assert_eq!(run(&mut document, "outline.showLevel", json!({"level": 1}))["showLevel"], 1);
    assert_eq!(editor(&mut document)["view"]["outline"]["shown"], json!([0]));
    run(&mut document, "outline.showAll", json!({}));
    assert_eq!(run(&mut document, "outline.firstLineOnly", json!({"value": true}))["value"], true);
    assert_eq!(run(&mut document, "outline.close", json!({}))["mode"], "print");
    assert!(editor(&mut document)["view"]["outline"].is_null());
    assert_eq!(page(&mut document)["width"].as_f64(), print);
}

#[test]
fn the_reading_view_sizes_its_page_from_the_text_size_and_takes_its_paper() {
    let mut document = outline_document();
    let white = pixel(&mut document);
    assert_eq!(run(&mut document, "view.readMode", json!({}))["readMode"], true);
    let size = |document: &mut DocsDocument| {
        let page = page(document);
        (page["width"].as_f64().expect("width") as f32, page["height"].as_f64().expect("height") as f32)
    };
    assert_eq!(size(&mut document), (READ_COLUMN, READ_COLUMN * READ_ASPECT));
    run(&mut document, "view.readTextSize", json!({"value": 150}));
    assert_eq!(size(&mut document).0, READ_COLUMN / 1.5);
    assert_eq!(editor(&mut document)["view"]["read"]["textSize"], 150.0);
    run(&mut document, "view.readLineSpacing", json!({"value": 2.0}));
    assert_eq!(editor(&mut document)["view"]["read"]["lineSpacing"], 2.0);
    assert_eq!(pixel(&mut document), white);
    run(&mut document, "view.readPageColor", json!({"value": "sepia"}));
    let sepia = pixel(&mut document);
    assert_ne!(sepia, white);
    run(&mut document, "view.readPageColor", json!({"value": "inverse"}));
    assert!(pixel(&mut document)[0] < 0x80, "inverse draws the page dark");
    assert_eq!(editor(&mut document)["view"]["read"]["pageColor"], "inverse");
    run(&mut document, "view.readPageColor", json!({"value": "none"}));
    assert_eq!(run(&mut document, "view.printLayout", json!({}))["readMode"], false);
    assert_eq!(size(&mut document), (612.0, 792.0));
    assert_eq!(pixel(&mut document), white);
}

#[test]
fn headers_and_footers_are_edited_in_their_own_story() {
    let mut document = outline_document();
    assert!(run(&mut document, "insert.createHeader", json!({}))["story"].is_number());
    assert_eq!(editor(&mut document)["story"], "header");
    run(&mut document, "text.insert", json!({"text": "Running head"}));
    // A point with no story lands in the header being edited over its band, in the body under it.
    let in_header = document.hit(&HitRequest::Point { page: 0, x: 100.0, y: 40.0, story: None }).expect("hit");
    assert!(in_header["pos"]["story"]["part"].is_number(), "{in_header}");
    let in_body = document.hit(&HitRequest::Point { page: 0, x: 100.0, y: 300.0, story: None }).expect("hit");
    assert_eq!(in_body["pos"]["story"], "body");
    run(&mut document, "insert.createFooter", json!({}));
    assert_eq!(editor(&mut document)["story"], "footer");
    run(&mut document, "insert.pageNumber", json!({"position": "current"}));
    run(&mut document, "insert.closeHeader", json!({}));
    run(&mut document, "insert.removeEmptyHeaders", json!({}));
    assert_eq!(editor(&mut document)["story"], "body");
    // With the caret back in the body, the same point is the body's.
    let closed = document.hit(&HitRequest::Point { page: 0, x: 100.0, y: 40.0, story: None }).expect("hit");
    assert_eq!(closed["pos"]["story"], "body");
    let texts: Vec<String> =
        page(&mut document)["items"].as_array().expect("items").iter().filter_map(|i| i["text"].as_str().map(String::from)).collect();
    assert!(texts.iter().any(|t| t.contains("Running head")), "{texts:?}");
}

#[test]
fn tracked_changes_are_accepted_and_rejected_one_after_another() {
    let mut document = DocsDocument::create().expect("create");
    run(&mut document, "text.insert", json!({"text": "Base."}));
    assert_eq!(run(&mut document, "review.trackChanges", json!({"value": true}))["value"], true);
    assert_eq!(editor(&mut document)["trackChanges"], true);
    run(&mut document, "text.insert", json!({"text": " Kept."}));
    run(&mut document, "caret.docStart", json!({}));
    run(&mut document, "text.insert", json!({"text": "Dropped. "}));
    run(&mut document, "caret.docStart", json!({}));
    run(&mut document, "review.nextChange", json!({}));
    run(&mut document, "review.rejectAndNext", json!({}));
    run(&mut document, "review.acceptAndNext", json!({}));
    run(&mut document, "review.trackChanges", json!({"value": false}));
    assert_eq!(text(&mut document), "Base. Kept.");
    run(&mut document, "review.previousChange", json!({}));
    run(&mut document, "review.acceptAll", json!({}));
    run(&mut document, "review.rejectAll", json!({}));
}

#[test]
fn content_controls_are_inserted_filled_in_and_removed() {
    let mut document = DocsDocument::create().expect("create");
    run(&mut document, "developer.checkBox", json!({"title": "Agree"}));
    let control = editor(&mut document)["control"].clone();
    assert_eq!(
        (control["type"].as_str(), control["title"].as_str(), control["checked"].as_bool()),
        (Some("checkBox"), Some("Agree"), Some(false))
    );
    assert_eq!(run(&mut document, "developer.toggleCheckBox", json!({}))["checked"], true);
    assert_eq!(editor(&mut document)["control"]["checked"], true);
    for (id, params) in [
        ("developer.dropDown", json!({"title": "Size", "items": ["Small", "Large"]})),
        ("developer.comboBox", json!({"title": "Colour", "items": ["Red", "Blue"]})),
        ("developer.datePicker", json!({"title": "When"})),
        ("developer.plainText", json!({"title": "Name"})),
        ("developer.richText", json!({"title": "Notes"})),
    ] {
        run(&mut document, "caret.docEnd", json!({}));
        run(&mut document, "text.newParagraph", json!({}));
        run(&mut document, id, params);
        let control = editor(&mut document)["control"].clone();
        match id {
            "developer.dropDown" | "developer.comboBox" => {
                assert_eq!(control["items"].as_array().map(Vec::len), Some(2), "{control}");
                assert_eq!(control["showingPlaceholder"], true);
                assert_eq!(run(&mut document, "developer.chooseItem", json!({"index": 1}))["display"], control["items"][1]["display"]);
                let chosen = run(&mut document, "developer.control", json!({"control": control["title"]}));
                assert_eq!(
                    (chosen["text"].clone(), chosen["showingPlaceholder"].as_bool()),
                    (control["items"][1]["display"].clone(), Some(false))
                );
            }
            "developer.datePicker" => {
                assert_eq!(run(&mut document, "developer.setDate", json!({"date": "2026-12-24"}))["date"], "2026-12-24");
                assert_eq!(run(&mut document, "developer.control", json!({"control": "When"}))["date"], "2026-12-24");
            }
            _ => {
                run(&mut document, "text.insert", json!({"text": "Ada"}));
                assert_eq!(editor(&mut document)["control"]["text"], "Ada");
            }
        }
    }
    assert_eq!(text(&mut document), "☒\nLarge\nBlue\n12/24/2026\nAda\nAda");
    // The caret of a tap in a control is in it; outside, there is none.
    let (x, y) = caret(&mut document, json!({"story": "body", "path": [1], "off": 3}));
    let tapped = document.hit(&HitRequest::Point { page: 0, x: x + 2.0, y: y + 3.0, story: None }).expect("hit");
    run(&mut document, "caret.set", json!({"pos": tapped["pos"]}));
    assert_eq!(editor(&mut document)["control"]["title"], "Size");
    run(&mut document, "developer.properties", json!({"control": "Size", "title": "Shirt", "items": ["S", "M", "L"]}));
    assert_eq!(editor(&mut document)["control"]["items"].as_array().map(Vec::len), Some(3));
    run(&mut document, "developer.removeControl", json!({}));
    assert!(editor(&mut document)["control"].is_null());
    assert!(refused(&mut document, "developer.toggleCheckBox", json!({})).len() > 1);
}

#[test]
fn a_chart_is_inserted_selected_by_a_tap_and_changed() {
    let mut document = DocsDocument::create().expect("create");
    run(&mut document, "text.insert", json!({"text": "Sales"}));
    run(&mut document, "text.newParagraph", json!({}));
    run(&mut document, "insert.chart", json!({"type": "column"}));
    let object = editor(&mut document)["object"].clone();
    assert_eq!((object["kind"].as_str(), object["chart"]["type"].as_str()), (Some("chart"), Some("column")));
    assert_eq!(object["chart"]["categories"].as_array().map(Vec::len), Some(4));
    assert!(object["chart"]["series"][0]["values"].is_array() && object["chart"]["series"][0]["fill"].is_null());
    // Away from it nothing is selected and the chart commands are refused; a tap on it selects it again.
    run(&mut document, "caret.docStart", json!({}));
    assert!(editor(&mut document)["object"].is_null());
    assert!(refused(&mut document, "chart.type", json!({"type": "pie"})).contains("select a chart"));
    let (x, y) = caret(&mut document, json!({"story": "body", "path": [1], "off": 0}));
    let tapped = document.hit(&HitRequest::Point { page: 0, x: x + 30.0, y: y + 30.0, story: None }).expect("hit")["object"].clone();
    assert_eq!(tapped["kind"], "chart");
    let end = json!({"story": "body", "path": [1], "off": tapped["pos"]["off"].as_u64().expect("off") + 3});
    run(&mut document, "select.range", json!({"anchor": tapped["pos"], "focus": end}));
    assert_eq!(run(&mut document, "chart.type", json!({"type": "pie"}))["chart"]["type"], "pie");
    assert_eq!(run(&mut document, "chart.title", json!({"text": "By quarter"}))["chart"]["title"], "By quarter");
    assert!(run(&mut document, "chart.legend", json!({"pos": "none"}))["chart"]["legend"].is_null());
    assert_eq!(run(&mut document, "chart.legend", json!({"pos": "top"}))["chart"]["legend"], "top");
    assert_eq!(run(&mut document, "chart.dataLabels", json!({"on": true}))["chart"]["dataLabels"], true);
    let data = json!({"categories": ["A", "B"], "series": [{"name": "Units", "values": [3, null]}]});
    run(&mut document, "chart.editData", json!({"data": data}));
    run(&mut document, "object.altText", json!({"text": "Units by region"}));
    let object = editor(&mut document)["object"].clone();
    assert_eq!(object["chart"]["series"], json!([{"name": "Units", "values": [3.0, null]}]));
    assert_eq!((object["alt"].as_str(), object["chart"]["title"].as_str()), (Some("Units by region"), Some("By quarter")));
}

#[test]
fn a_diagram_is_inserted_and_its_items_layout_and_colours_change() {
    let mut document = DocsDocument::create().expect("create");
    run(&mut document, "insert.smartArt", json!({"layout": "process", "items": ["Plan", "Build"]}));
    let object = editor(&mut document)["object"].clone();
    assert_eq!((object["kind"].as_str(), object["smartArt"]["layout"].as_str()), (Some("diagram"), Some("process")));
    assert_eq!(object["smartArt"]["items"], json!([{"text": "Plan", "level": 0}, {"text": "Build", "level": 0}]));
    assert_eq!(run(&mut document, "smartArt.addShape", json!({"text": "Ship"}))["smartArt"]["items"].as_array().map(Vec::len), Some(3));
    assert_eq!(run(&mut document, "smartArt.layout", json!({"layout": "cycle"}))["smartArt"]["layout"], "cycle");
    assert_eq!(run(&mut document, "smartArt.colors", json!({"variant": "colorful"}))["smartArt"]["colors"], "colorful");
    assert_eq!(run(&mut document, "smartArt.reset", json!({}))["smartArt"]["colors"], "accent1");
    let items = json!(["One", {"text": "Two", "level": 1}]);
    assert_eq!(run(&mut document, "smartArt.items", json!({"items": items}))["smartArt"]["items"][1]["level"], 1);
    let (x, y) = caret(&mut document, json!({"story": "body", "path": [0], "off": 0}));
    let tapped = document.hit(&HitRequest::Point { page: 0, x: x + 30.0, y: y + 30.0, story: None }).expect("hit");
    assert_eq!(tapped["object"]["kind"], "diagram");
    run(&mut document, "caret.docEnd", json!({}));
    run(&mut document, "text.newParagraph", json!({}));
    run(&mut document, "text.insert", json!({"text": "After"}));
    assert!(refused(&mut document, "smartArt.layout", json!({"layout": "cycle"})).contains("select a diagram"));
}

#[test]
fn wordart_is_a_text_box_a_tap_lands_in() {
    let mut document = DocsDocument::create().expect("create");
    run(&mut document, "text.insert", json!({"text": "Title page"}));
    let story = run(&mut document, "insert.wordArt", json!({"text": "Launch", "style": "gradient"}))["story"].clone();
    assert_eq!(editor(&mut document)["story"], "textBox");
    for (id, params) in [
        ("wordArt.style", json!({"style": "sunset"})),
        ("wordArt.textFill", json!({"fill": "C00000"})),
        ("wordArt.textOutline", json!({"color": "000000", "width": 1})),
        ("wordArt.transform", json!({"preset": "textArchUp"})),
        ("wordArt.transform", json!({"preset": "none"})),
    ] {
        run(&mut document, id, params);
    }
    let (x, y) = caret(&mut document, json!({"story": {"part": story}, "path": [0], "off": 2}));
    run(&mut document, "insert.closeHeader", json!({}));
    run(&mut document, "caret.docStart", json!({}));
    assert_eq!(editor(&mut document)["story"], "body");
    let tapped = document.hit(&HitRequest::Point { page: 0, x, y: y + 4.0, story: None }).expect("hit");
    assert_eq!(tapped["pos"]["story"]["part"], story, "{tapped}");
    // Text effects on ordinary text.
    run(&mut document, "select.all", json!({}));
    run(&mut document, "format.textEffects", json!({"style": "outlined"}));
    run(&mut document, "format.textEffects", json!({"clear": true}));
    run(&mut document, "format.underlineColor", json!({"color": "C00000"}));
    run(&mut document, "format.emphasisMark", json!({"mark": "dot"}));
    assert_eq!(run(&mut document, "format.state", json!({}))["emphasisMark"], "dot");
}

#[test]
fn layout_tools_fit_a_page_turn_text_and_scale_fonts() {
    let mut document = DocsDocument::create().expect("create");
    assert!(refused(&mut document, "layout.fitOnePage", json!({})).contains("already fits"));
    let mut line = 0;
    while document.inspect().expect("inspect")["pages"] == 1 {
        run(&mut document, "text.insert", json!({"text": format!("Line {line}")}));
        run(&mut document, "text.newParagraph", json!({}));
        line += 1;
    }
    assert_eq!(document.inspect().expect("inspect")["pages"], 2);
    run(&mut document, "layout.fitOnePage", json!({}));
    assert_eq!(document.inspect().expect("inspect")["pages"], 1);
    run(&mut document, "layout.textDirection", json!({"value": "down"}));
    run(&mut document, "layout.textDirection", json!({"value": "horizontal"}));
    run(&mut document, "design.scaleFontSizes", json!({"percent": 10}));
    run(&mut document, "design.scaleFontSizes", json!({"percent": -10}));
    run(&mut document, "list.multilevelPreset", json!({"preset": "headings"}));
    // The undo history lists the steps, newest first, and several go at once.
    let steps = editor(&mut document)["undoSteps"].clone();
    assert_eq!(steps[0], "Multilevel List Library");
    assert_eq!(steps.as_array().map(Vec::len), Some(senko_docs_engine::editor::MAX_UNDO_STEPS));
    assert_eq!(run(&mut document, "edit.undoTo", json!({"count": 3}))["undone"], 3);
    assert_eq!(editor(&mut document)["undoSteps"][0], "Text Direction");
}

#[test]
fn table_tools_select_a_column_fit_it_and_describe_the_table() {
    let mut document = DocsDocument::create().expect("create");
    run(&mut document, "insert.table", json!({"rows": 2, "cols": 2}));
    run(&mut document, "text.insert", json!({"text": "ab"}));
    let selected = run(&mut document, "table.selectColumn", json!({}));
    assert_eq!((selected["anchor"]["path"].clone(), selected["focus"]["path"].clone()), (json!([0, 0, 0, 0]), json!([0, 1, 0, 0])));
    run(&mut document, "table.altText", json!({"title": "Totals", "text": "Totals by month"}));
    // A double tap on a column border fits the column to its contents; anywhere else it is refused.
    let (first, y) = caret(&mut document, json!({"story": "body", "path": [0, 0, 0, 0], "off": 0}));
    let (second, _) = caret(&mut document, json!({"story": "body", "path": [0, 0, 1, 0], "off": 0}));
    let border = second - (first - 72.0);
    assert!(
        refused(&mut document, "table.fitColumn", json!({"page": 0, "x": border + 60.0, "y": y + 5.0, "reach": 8}))
            .contains("no column border")
    );
    run(&mut document, "table.fitColumn", json!({"page": 0, "x": border, "y": y + 5.0, "reach": 8}));
    let (fitted, _) = caret(&mut document, json!({"story": "body", "path": [0, 0, 1, 0], "off": 0}));
    assert!(fitted < second - 100.0, "the first column narrowed to its text: {fitted} from {second}");
    // A drag from a border moves it.
    let border = fitted - (first - 72.0);
    run(&mut document, "table.resizeDrag", json!({"page": 0, "x": border, "y": y + 5.0, "toX": border + 80.0, "toY": y + 5.0, "reach": 8}));
    let (moved, _) = caret(&mut document, json!({"story": "body", "path": [0, 0, 1, 0], "off": 0}));
    assert!((moved - fitted - 80.0).abs() < 1.0, "{moved} from {fitted}");
}

/// Senko builds WordCraft without craft-i18n's language data (`CRAFT_I18N_DIR` is unset in
/// `core/scripts/env.sh`): spelling falls back to WordCraft's built-in word list, and automatic
/// hyphenation has no patterns, so it breaks no word. This pins both, so bundling the data
/// (or losing the fallback) shows up here.
#[test]
fn without_language_data_spelling_falls_back_and_nothing_is_hyphenated() {
    let mut document = DocsDocument::create().expect("create");
    let long = "Extraordinarily incomprehensibilities antidisestablishmentarianism characteristically internationalization teh end.";
    run(&mut document, "text.insert", json!({"text": long}));
    let lines = |document: &mut DocsDocument| -> Vec<String> {
        page(document)["items"].as_array().expect("items").iter().filter_map(|i| i["text"].as_str().map(String::from)).collect()
    };
    let before = lines(&mut document);
    assert_eq!(run(&mut document, "layout.hyphenation", json!({"value": true}))["value"], true);
    assert_eq!(lines(&mut document), before);
    assert_eq!(run(&mut document, "layout.manualHyphenation", json!({}))["done"], true);
    let issue = run(&mut document, "review.spelling", json!({}));
    assert_eq!((issue["text"].as_str(), issue["suggestions"][0].as_str()), (Some("teh"), Some("the")));
}
