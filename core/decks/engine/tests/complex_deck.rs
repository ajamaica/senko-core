//! One large company presentation, built the way Ask Senko and the editor build one: batches of commands that are all
//! or nothing, with the slide read back to find what was made. It is then saved, reopened, exported, rendered,
//! presented and undone. Everything here once worked by accident or failed quietly; it is kept as a regression test.
use senko_decks_engine::{Deck, SENKO_EDIT};
use serde_json::{Value, json};
use std::sync::OnceLock;

/// What a host does with SD_PREPARE and SD_COMMIT: the edits run on a copy, become one undo step, and replace the
/// presentation only if every one of them succeeded.
fn batch(deck: &mut Deck, ops: &[(&str, Value)]) -> Result<(), String> {
    assert!((1..=100).contains(&ops.len()), "a host sends 1 to 100 edits");
    let mut draft = deck.fork()?;
    for (index, (id, params)) in ops.iter().enumerate() {
        let revision = draft.revision();
        draft.execute(id, params, revision).map_err(|error| format!("edit {} `{id}` {params}: {error}", index + 1))?;
    }
    if ops.len() > 1 {
        draft.coalesce_history(deck)?;
    }
    *deck = draft;
    Ok(())
}

fn edit(deck: &mut Deck, ops: &[(&str, Value)]) {
    batch(deck, ops).unwrap_or_else(|error| panic!("{error}"));
}

fn slide(deck: &Deck) -> Value {
    deck.query("slide.inspect", &json!({})).unwrap()
}

fn document(deck: &Deck) -> Value {
    deck.query("document.inspect", &json!({})).unwrap()
}

/// One edit, then the id of the object it left on top of the slide, read from the slide as an assistant reads it.
fn add(deck: &mut Deck, id: &str, params: Value) -> Value {
    let before = slide(deck)["shapes"].as_array().map_or(0, Vec::len);
    edit(deck, &[(id, params.clone())]);
    let shapes = slide(deck)["shapes"].clone();
    assert_eq!(shapes.as_array().unwrap().len(), before + 1, "{id} {params} adds one object");
    shapes[before]["id"].clone()
}

fn new_slide(deck: &mut Deck, layout: &str, title: &str) {
    edit(deck, &[("slide.new", json!({"layout":layout,"title":title}))]);
    assert_eq!(slide(deck)["title"], if layout == "blank" { "" } else { title }, "{layout}");
}

fn png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(width, height, image::Rgba(color)))
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
        for i in 0..4 {
            out.push(if i <= chunk.len() { ALPHABET[(n >> (18 - 6 * i) & 63) as usize] as char } else { '=' });
        }
    }
    out
}

const LAYOUTS: [&str; 9] = [
    "title",
    "titleAndContent",
    "sectionHeader",
    "twoContent",
    "comparison",
    "titleOnly",
    "blank",
    "contentWithCaption",
    "pictureWithCaption",
];
const CHARTS: [&str; 27] = [
    "column",
    "bar",
    "line",
    "pie",
    "doughnut",
    "area",
    "scatter",
    "stackedColumn",
    "stackedBar",
    "stackedArea",
    "percentColumn",
    "percentBar",
    "lineMarkers",
    "stackedLine",
    "bubble",
    "radar",
    "filledRadar",
    "surface",
    "stock",
    "waterfall",
    "funnel",
    "histogram",
    "pareto",
    "treemap",
    "sunburst",
    "boxWhisker",
    "combo",
];
const SCRIPTS: &str = "Latin café, naïve, Zürich\n日本語のテキストと漢字、かな\n中文简体 繁體中文 한국어\nالعربية مع English في سطر واحد\nעברית עם מספרים 123\n👩‍👩‍👧‍👦 👨🏽‍💻 🏳️‍🌈 family, coder, flag\ne\u{301} a\u{308} n\u{303} o\u{302}\u{323} combining marks";

/// Builds the presentation. Checks along the way that each edit did what it was asked.
fn build(deck: &mut Deck) {
    // The title slide every new presentation starts with.
    let opening = slide(deck);
    edit(
        deck,
        &[
            ("text.set", json!({"id":opening["shapes"][0]["id"],"text":"Northwind Annual Review"})),
            ("text.set", json!({"id":opening["shapes"][1]["id"],"text":"Fiscal year 2026 · Board edition"})),
            ("slide.notes", json!({"text":"Welcome everyone.\nTwo paragraphs of notes — with ünïcödé and 日本語."})),
            (
                "file.properties",
                json!({"title":"Northwind Annual Review","author":"Finance","keywords":"board, annual","company":"Northwind"}),
            ),
        ],
    );
    assert_eq!(slide(deck)["title"], "Northwind Annual Review");

    // Every layout, by kind.
    for layout in LAYOUTS {
        edit(
            deck,
            &[("slide.new", json!({"layout":layout,"title":format!("Layout {layout}"),"body":"First point\nSecond point\nThird point"}))],
        );
        let made = slide(deck);
        if layout != "blank" {
            assert_eq!(made["title"], format!("Layout {layout}"));
        }
    }
    let layouts: Vec<String> =
        document(deck)["slides"].as_array().unwrap().iter().map(|s| s["layout"].as_str().unwrap().to_owned()).collect();
    assert_eq!(layouts.iter().collect::<std::collections::BTreeSet<_>>().len(), 9, "{layouts:?}");

    // Text: rich runs, lists, alignment, spacing, autofit, overflow and an empty box.
    new_slide(deck, "titleOnly", "Typography");
    let rich = add(
        deck,
        "insert.textBox",
        json!({"text":"Bold italic underline strike\nSuperscript and subscript\nColor and highlight","rect":[40,120,420,120]}),
    );
    edit(
        deck,
        &[
            ("text.edit", json!({"id":rich})),
            ("text.select", json!({"anchor":[0, 0],"caret":[0, 4]})),
            ("format.bold", json!({"on":true})),
            ("text.select", json!({"anchor":[0, 5],"caret":[0, 11]})),
            ("format.italic", json!({"on":true})),
            ("text.select", json!({"anchor":[0, 12],"caret":[0, 21]})),
            ("format.underline", json!({"on":true,"style":"dbl"})),
            ("text.select", json!({"anchor":[0, 22],"caret":[0, 28]})),
            ("format.strikethrough", json!({"on":true})),
            ("text.select", json!({"anchor":[1, 0],"caret":[1, 11]})),
            ("format.superscript", json!({"on":true})),
            ("text.select", json!({"anchor":[1, 16],"caret":[1, 25]})),
            ("format.subscript", json!({"on":true})),
            ("text.select", json!({"anchor":[2, 0],"caret":[2, 5]})),
            ("format.color", json!({"color":"#C26742"})),
            ("format.font", json!({"family":"Liberation Serif"})),
            ("format.size", json!({"size":28})),
            ("text.select", json!({"anchor":[2, 10],"caret":[2, 19]})),
            ("format.highlight", json!({"color":"#FFFF00"})),
            ("text.exit", json!({})),
        ],
    );
    let runs = deck.query("shape.inspect", &json!({"id":rich})).unwrap()["shape"]["text"]["paragraphs"].clone();
    assert!(runs[0]["runs"].as_array().unwrap().len() >= 4, "{runs}");
    assert_eq!(runs[0]["runs"][0]["text"], "Bold");
    assert_eq!(runs[0]["runs"][0]["props"]["bold"], true);
    for (i, align) in ["left", "center", "right", "justify", "distributed"].iter().enumerate() {
        let id = add(
            deck,
            "insert.textBox",
            json!({"text":format!("Aligned {align} with enough words to wrap in the box"),"rect":[480, 120 + 70 * i, 200, 60]}),
        );
        edit(
            deck,
            &[
                ("format.align", json!({"id":id,"align":align})),
                ("format.lineSpacing", json!({"id":id,"lines":1.0 + 0.25 * i as f64})),
                ("format.paragraph", json!({"id":id,"spaceBefore":3 * i,"spaceAfter":2 * i})),
                ("format.spacing", json!({"id":id,"pt":i})),
            ],
        );
    }
    let long = "This box is far too small for the text it holds, which goes on and on. ".repeat(12);
    for (i, mode) in ["none", "shrink", "resize"].iter().enumerate() {
        let id = add(deck, "insert.textBox", json!({"text":long,"rect":[700, 120 + 110 * i, 220, 60]}));
        edit(
            deck,
            &[
                ("format.autofit", json!({"id":id,"mode":mode})),
                ("format.anchor", json!({"id":id,"anchor":(["top", "middle", "bottom"][i])})),
            ],
        );
    }
    let empty = add(deck, "insert.textBox", json!({"text":"","rect":[40,460,200,40]}));
    edit(deck, &[("text.exit", json!({})), ("format.bold", json!({"id":empty,"on":true}))]);

    new_slide(deck, "titleAndContent", "Scripts");
    let body = slide(deck)["shapes"][1]["id"].clone();
    edit(deck, &[("text.set", json!({"id":body,"text":SCRIPTS})), ("slide.notes", json!({"text":SCRIPTS}))]);
    assert_eq!(slide(deck)["shapes"][1]["text"], SCRIPTS);
    assert_eq!(slide(deck)["notes"], SCRIPTS);
    let rtl = add(deck, "insert.textBox", json!({"text":"مرحبا بالعالم","rect":[500,400,300,60]}));
    edit(deck, &[("format.rtl", json!({"id":rtl,"on":true})), ("format.alignRight", json!({"id":rtl}))]);

    new_slide(deck, "titleAndContent", "Lists");
    let body = slide(deck)["shapes"][1]["id"].clone();
    edit(
        deck,
        &[
            ("text.set", json!({"id":body,"text":"Revenue grew\nMargins held\nCosts fell"})),
            ("format.numbering", json!({"id":body,"on":true,"scheme":"romanUcPeriod","start":3})),
        ],
    );
    let bullets = add(deck, "insert.textBox", json!({"text":"Checked\nAlso checked","rect":[500,300,300,100]}));
    edit(
        deck,
        &[("format.bullets", json!({"id":bullets,"on":true,"char":"✓"})), ("format.columns", json!({"id":bullets,"count":2,"spacing":12}))],
    );
    edit(
        deck,
        &[(
            "slide.fromOutline",
            json!({"text":"Roadmap\n\tShip the reader\n\t\tThen the editor\n\tOpen two markets\nRisks\n\tSupply\nAsks 日本語 🙂"}),
        )],
    );

    for quarter in 1..=4 {
        new_slide(deck, "comparison", &format!("Quarter {quarter}"));
        let placeholders: Vec<Value> = slide(deck)["shapes"].as_array().unwrap().iter().skip(1).map(|s| s["id"].clone()).collect();
        assert_eq!(placeholders.len(), 4, "two headings and two bodies");
        let ops: Vec<(&str, Value)> = placeholders
            .iter()
            .enumerate()
            .map(|(i, id)| ("text.set", json!({"id":id,"text":format!("Q{quarter} part {i}\nDetail {}", i * quarter)})))
            .collect();
        edit(deck, &ops);
    }

    // Shapes: fills, outlines, effects, geometry, connectors, text on shapes.
    new_slide(deck, "titleOnly", "Shapes");
    let presets =
        ["rect", "roundRect", "ellipse", "triangle", "diamond", "hexagon", "star5", "rightArrow", "cloud", "heart", "can", "cube"];
    let mut shapes = Vec::new();
    for (i, preset) in presets.iter().enumerate() {
        shapes.push(add(
            deck,
            "shape.insert",
            json!({"preset":preset,"rect":[40 + 150 * (i % 6), 130 + 150 * (i / 6), 120, 100],"text":format!("{preset}")}),
        ));
    }
    edit(
        deck,
        &[
            ("shape.fill", json!({"id":shapes[0],"color":"accent2"})),
            (
                "shape.fill",
                json!({"id":shapes[1],"gradient":{"kind":"linear","angle":45,"stops":[[0, "#C26742"], [0.5, "#FFFFFF"], [1, "accent1"]]}}),
            ),
            ("shape.fill", json!({"id":shapes[2],"gradient":{"kind":"radial","stops":[[0, "#FFFFFF"], [1, "#203040"]]}})),
            ("shape.fill", json!({"id":shapes[3],"pattern":{"preset":"dkDnDiag","fg":"#C26742","bg":"#FFFFFF"}})),
            ("shape.fill", json!({"id":shapes[4],"picture":base64(&png(16, 16, [32, 96, 160, 255]))})),
            ("shape.fill", json!({"id":shapes[5],"none":true})),
            ("shape.line", json!({"id":shapes[5],"color":"#203040","width":3,"dash":"lgDashDot","cap":"round","join":"bevel"})),
            ("shape.line", json!({"id":shapes[6],"none":true})),
            ("shape.effects", json!({"id":shapes[7],"shadow":"outer"})),
            (
                "shape.effects",
                json!({"id":shapes[8],"shadow":{"color":"#000000","blur":6,"dist":4,"dir":45},"glow":{"color":"accent1","radius":6}}),
            ),
            ("shape.effects", json!({"id":shapes[9],"reflection":"half","softEdges":4,"bevel":"circle"})),
            ("shape.adjust", json!({"id":shapes[1],"index":0,"value":40000})),
            ("shape.quickStyle", json!({"id":shapes[10],"index":17})),
            ("shape.change", json!({"id":shapes[11],"preset":"octagon"})),
            ("shape.rename", json!({"id":shapes[0],"name":"Hero ✓"})),
            ("shape.altText", json!({"id":shapes[0],"text":"A copper rectangle"})),
            ("shape.lock", json!({"ids":[shapes[10]],"locked":true})),
        ],
    );
    let looked = deck.query("shape.inspect", &json!({"id":shapes[0]})).unwrap()["shape"].clone();
    assert_eq!((looked["name"].clone(), looked["descr"].clone()), (json!("Hero ✓"), json!("A copper rectangle")));
    let straight = add(deck, "shape.connect", json!({"from":shapes[0],"to":shapes[7]}));
    add(deck, "shape.connect", json!({"from":shapes[1],"to":shapes[8],"preset":"bentConnector3"}));
    add(deck, "shape.connect", json!({"from":shapes[2],"to":shapes[9],"preset":"curvedConnector3"}));
    edit(deck, &[("shape.line", json!({"id":straight,"width":2,"head":"oval","tail":"triangle"}))]);
    add(deck, "shape.freeform", json!({"points":[[700, 440], [780, 450], [760, 500], [710, 490]],"closed":true,"smooth":true}));

    new_slide(deck, "titleOnly", "Arrange");
    let mut boxes = Vec::new();
    for i in 0..6 {
        boxes.push(add(
            deck,
            "shape.insert",
            json!({"preset":"rect","rect":[60 + 37 * i * i, 140 + 23 * i, 80, 50],"text":format!("{i}")}),
        ));
    }
    edit(
        deck,
        &[
            ("arrange.align", json!({"ids":[boxes[0], boxes[1], boxes[2]],"edge":"top"})),
            ("arrange.distribute", json!({"ids":[boxes[0], boxes[1], boxes[2]],"dir":"horizontal"})),
            ("arrange.align", json!({"ids":[boxes[3]],"edge":"center","to":"slide"})),
            ("shape.rotate", json!({"ids":[boxes[3]],"deg":30})),
            ("shape.flip", json!({"ids":[boxes[4]],"axis":"horizontal"})),
            ("shape.flip", json!({"ids":[boxes[4]],"axis":"vertical"})),
            ("arrange.bringToFront", json!({"ids":[boxes[0]]})),
            ("arrange.sendToBack", json!({"ids":[boxes[5]]})),
            ("arrange.reorder", json!({"id":boxes[2],"index":1})),
            ("shape.resize", json!({"ids":[boxes[1]],"w":120,"h":60})),
            ("shape.move", json!({"ids":[boxes[1]],"dx":10,"dy":-5})),
        ],
    );
    let order: Vec<Value> = slide(deck)["shapes"].as_array().unwrap().iter().map(|s| s["id"].clone()).collect();
    assert_eq!(order.last(), Some(&boxes[0]), "brought to front");
    assert_eq!((&order[0], &order[1]), (&boxes[5], &boxes[2]), "sent to the back, and placed second from the back");
    let tops: Vec<f64> =
        (0..3).map(|i| deck.query("shape.inspect", &json!({"id":boxes[i]})).unwrap()["box"]["y"].as_f64().unwrap()).collect();
    assert!(tops[0] == tops[2], "aligned to one top edge: {tops:?}");
    let before_group = slide(deck)["shapes"].as_array().unwrap().len();
    edit(deck, &[("arrange.group", json!({"ids":[boxes[0], boxes[1], boxes[2]]}))]);
    assert_eq!(slide(deck)["shapes"].as_array().unwrap().len(), before_group - 2);
    let group = slide(deck)["shapes"].as_array().unwrap().iter().find(|s| s["kind"] == "group").unwrap()["id"].clone();
    edit(
        deck,
        &[("shape.rotate", json!({"ids":[group],"deg":15})), ("arrange.ungroup", json!({"ids":[group]})), ("arrange.regroup", json!({}))],
    );
    assert_eq!(slide(deck)["shapes"].as_array().unwrap().len(), before_group - 2, "regrouped");

    new_slide(deck, "blank", "Edges");
    for rect in [
        json!([-300, -200, 200, 100]),
        json!([2000, 2000, 50, 50]),
        json!([100, 100, 0, 0]),
        json!([400, 300, -120, -60]),
        json!([900, 500, 400, 300]),
    ] {
        add(deck, "shape.insert", json!({"preset":"rect","rect":rect,"text":"edge"}));
    }
    let edges = slide(deck)["shapes"].clone();
    assert_eq!(edges[3]["box"], json!([400.0, 300.0, 120.0, 60.0]), "a negative size is its absolute value");

    // Pictures.
    new_slide(deck, "titleOnly", "Pictures");
    let picture =
        add(deck, "insert.picture", json!({"data":base64(&png(64, 48, [194, 103, 66, 255])),"name":"copper.png","rect":[60,140,320,240]}));
    edit(
        deck,
        &[
            ("picture.crop", json!({"id":picture,"left":0.1,"top":0.2,"right":0.1,"bottom":0.2})),
            ("picture.adjust", json!({"id":picture,"brightness":0.2,"contrast":-0.1,"saturation":1.5})),
            ("shape.altText", json!({"id":picture,"text":"A copper swatch"})),
            ("picture.change", json!({"id":picture,"data":base64(&png(32, 32, [32, 96, 160, 255])),"name":"blue.png"})),
        ],
    );
    let second =
        add(deck, "insert.picture", json!({"data":base64(&png(40, 40, [0, 0, 0, 0])),"name":"clear.png","rect":[420,140,200,200]}));
    edit(deck, &[("shape.rotate", json!({"ids":[second],"deg":-20})), ("shape.line", json!({"id":second,"color":"#203040","width":4}))]);

    // Tables.
    new_slide(deck, "titleOnly", "Tables");
    let table = add(deck, "insert.table", json!({"rows":4,"cols":5,"rect":[40,130,880,260]}));
    let mut fill = Vec::new();
    for row in 0..4 {
        for col in 0..5 {
            fill.push(("text.set", json!({"id":table,"cell":[row, col],"text":if row == 0 { format!("Q{}", col + 1) } else { format!("{}", (row * 7 + col * 13) % 97) }})));
        }
    }
    edit(deck, &fill);
    edit(
        deck,
        &[
            ("table.insertRowBelow", json!({"id":table,"row":3})),
            ("table.insertColumnRight", json!({"id":table,"col":4})),
            ("table.insertRowAbove", json!({"id":table,"row":0})),
            ("table.insertColumnLeft", json!({"id":table,"col":0})),
            ("table.deleteRow", json!({"id":table,"row":5})),
            ("table.deleteColumn", json!({"id":table,"col":6})),
            ("table.merge", json!({"id":table,"from":[0, 0],"to":[0, 5]})),
            ("text.set", json!({"id":table,"cell":[0, 0],"text":"Quarterly revenue, 百万円"})),
            ("format.bold", json!({"id":table,"cell":[0, 0],"on":true})),
            ("format.align", json!({"id":table,"cell":[0, 0],"align":"center"})),
            ("table.cellFill", json!({"id":table,"color":"#FFEEAA","cells":[[1, 1], [1, 2], [2, 2]]})),
            ("table.columnWidth", json!({"id":table,"col":0,"width":60})),
            ("table.rowHeight", json!({"id":table,"row":0,"height":48})),
            ("table.options", json!({"id":table,"headerRow":true,"bandedRows":true,"firstColumn":true})),
            ("table.style", json!({"id":table,"style":"medium2-accent1"})),
        ],
    );
    let cells = slide(deck)["shapes"][1]["table"]["cells"].clone();
    assert_eq!((cells.as_array().unwrap().len(), cells[1].as_array().unwrap().len()), (5, 6), "{cells}");
    assert_eq!(cells[0][0], "Quarterly revenue, 百万円");
    assert_eq!(cells[1][1], "Q1");

    // Charts: every type, then data and options edits.
    let mut charts = Vec::new();
    for (i, kind) in CHARTS.iter().enumerate() {
        if i % 9 == 0 {
            new_slide(deck, "titleOnly", &format!("Charts {}", i / 9 + 1));
        }
        let rect = json!([30 + 305 * (i % 3), 120 + 135 * (i % 9 / 3), 290, 125]);
        let series = json!([{"name":"Revenue","values":[1.5, 2.5, -3.0, 4.0]}, {"name":"Cost 日本","values":[1, 2, 3, 4]}]);
        charts.push(add(deck, "insert.chart", json!({"type":kind,"rect":rect,"categories":["Q1", "Q2", "Q3", "Q4"],"series":series})));
        let made = deck.query("shape.inspect", &json!({"id":charts[i]})).unwrap()["shape"]["kind"].clone();
        assert_eq!(made["kind"], *kind, "chart type {kind}");
        assert_eq!(made["series"][1]["values"], json!([1.0, 2.0, 3.0, 4.0]));
    }
    let last = charts[26].clone();
    edit(
        deck,
        &[
            (
                "chart.data",
                json!({"id":last,"categories":["2024", "2025", "2026"],"series":[{"name":"Units","values":[10, 20, 35]}, {"name":"Margin","values":[0.2, 0.25, 0.31]}]}),
            ),
            ("chart.options", json!({"id":last,"title":"Units and margin ✓","legend":"bottom","dataLabels":true,"gridlines":false})),
            ("chart.type", json!({"id":charts[25],"type":"line with markers"})),
        ],
    );
    let made = deck.query("shape.inspect", &json!({"id":last})).unwrap()["shape"]["kind"].clone();
    assert_eq!(
        (made["categories"].clone(), made["legend"].clone(), made["title"].clone()),
        (json!(["2024", "2025", "2026"]), json!("b"), json!("Units and margin ✓"))
    );

    // An equation, a pen stroke, a video.
    new_slide(deck, "titleOnly", "Math");
    add(deck, "insert.textBox", json!({"_equation":true,"text":"x = (-b +- sqrt(b^2 - 4ac)) / 2a","rect":[80,160,700,80]}));
    assert!(slide(deck)["shapes"][1]["text"].as_str().unwrap().contains('√'), "{}", slide(deck)["shapes"][1]);
    edit(deck, &[("text.exit", json!({}))]);

    new_slide(deck, "blank", "Ink");
    let pen = serde_json::from_value(json!({"kind":"ink","mode":"pen","color":{"r":194,"g":103,"b":66,"a":255},"width":2.0})).unwrap();
    let revision = deck.revision();
    deck.set_tool(pen, revision).unwrap();
    let stroke: Vec<Value> = (0..200)
        .map(|i| json!([100.0 + f64::from(i) * 3.0, 270.0 + 80.0 * (f64::from(i) / 12.0).sin(), f64::from(i % 20) / 20.0]))
        .collect();
    let revision = deck.revision();
    deck.ink(&stroke, revision).unwrap();
    let revision = deck.revision();
    deck.set_tool(serde_json::from_value(json!({"kind":"select"})).unwrap(), revision).unwrap();
    assert_eq!(slide(deck)["shapes"].as_array().unwrap().len(), 1, "one stroke is one object");

    new_slide(deck, "titleOnly", "Media");
    let revision = deck.revision();
    deck.import_media(&json!({"id":"insert.video","name":"clip.mp4"}), include_bytes!("fixtures/clip-h264.mp4"), revision).unwrap();
    let video = slide(deck)["shapes"][1]["id"].clone();
    edit(
        deck,
        &[
            ("media.options", json!({"ids":[video],"autoplay":true,"loop":true,"volume":0.5})),
            ("media.posterFrame", json!({"id":video,"ms":0})),
        ],
    );

    // Links, buttons, diagrams, fields.
    new_slide(deck, "titleOnly", "Links");
    let link = add(deck, "insert.textBox", json!({"text":"Read the full report","rect":[60,140,300,40]}));
    edit(
        deck,
        &[
            ("text.exit", json!({})),
            ("insert.hyperlink", json!({"id":link,"url":"https://example.com/report?year=2026&lang=é","tooltip":"Opens the site"})),
        ],
    );
    let home = add(deck, "shape.insert", json!({"preset":"roundRect","rect":[60,200,160,40],"text":"Back to the start"}));
    edit(deck, &[("insert.hyperlink", json!({"id":home,"slide":0}))]);
    for (i, kind) in
        ["back", "forward", "beginning", "end", "home", "information", "return", "movie", "document", "sound", "help", "custom"]
            .iter()
            .enumerate()
    {
        add(deck, "insert.actionButton", json!({"kind":kind,"rect":[60 + 50 * i, 260, 40, 40]}));
    }
    add(deck, "insert.wordArt", json!({"text":"Thank you","style":2}));
    edit(
        deck,
        &[
            ("text.exit", json!({})),
            ("edit.deselect", json!({})),
            ("insert.smartArt", json!({"kind":"process","items":["Plan", "Build 日本", "Ship"]})),
        ],
    );
    edit(
        deck,
        &[(
            "design.headerFooter",
            json!({"date":true,"slideNumber":true,"footer":true,"footerText":"Confidential — 機密","hideOnTitle":true,"all":true}),
        )],
    );

    // Comments.
    new_slide(deck, "titleAndContent", "Review");
    let body = slide(deck)["shapes"][1]["id"].clone();
    edit(
        deck,
        &[
            ("text.set", json!({"id":body,"text":"Numbers to confirm before the board meets"})),
            ("comment.add", json!({"text":"Is this the audited figure? ✓","x":50,"y":50})),
            ("comment.add", json!({"text":"Check the wording","id":body})),
            ("comment.reply", json!({"index":0,"text":"Yes, signed off Tuesday."})),
            ("comment.resolve", json!({"index":0,"resolved":true})),
        ],
    );
    assert_eq!(slide(deck)["comments"], 2);

    // Animations: every effect in the gallery, on its own object, with timing and order changes.
    new_slide(deck, "blank", "Motion");
    let gallery = deck.query("animation.list", &json!({})).unwrap();
    let gallery: Vec<Value> = gallery.as_array().unwrap().iter().filter(|a| a["class"] != "mediacall").cloned().collect();
    assert!(gallery.len() > 55, "{}", gallery.len());
    let mut animate = Vec::new();
    for (i, effect) in gallery.iter().enumerate() {
        let id = add(
            deck,
            "shape.insert",
            json!({"preset":"ellipse","rect":[20 + 46 * (i % 20), 40 + 60 * (i / 20), 40, 40],"text":format!("{i}")}),
        );
        let start = ["onClick", "withPrevious", "afterPrevious"][i % 3];
        animate.push(("animation.add", json!({"ids":[id],"effect":effect["id"],"class":effect["class"],"duration":20,"start":start})));
    }
    // The gallery holds more effects than one batch may carry.
    for part in animate.chunks(100) {
        edit(deck, part);
    }
    edit(
        deck,
        &[
            ("animation.timing", json!({"index":0,"start":"onClick","duration":30,"delay":5,"repeat":2})),
            ("animation.move", json!({"index":0,"to":3})),
            ("animation.options", json!({"index":2,"textBuild":"byParagraph"})),
            ("animation.remove", json!({"index":1})),
        ],
    );
    let animations = slide(deck)["animations"].clone();
    assert_eq!(animations.as_array().unwrap().len(), gallery.len() - 1);
    let classes: std::collections::BTreeSet<String> = animations.as_array().unwrap().iter().map(|a| a["class"].to_string()).collect();
    assert_eq!(classes.len(), 4, "entrance, emphasis, exit and motion path: {classes:?}");

    // Backgrounds.
    let backgrounds = [
        json!({"color":"#102030"}),
        json!({"gradient":{"stops":[[0, "#C26742"], [1, "#203040"]],"angle":45}}),
        json!({"pattern":{"preset":"smGrid","fg":"#C26742","bg":"#FFFFFF"}}),
        json!({"picture":base64(&png(32, 18, [240, 230, 210, 255]))}),
        json!({"style":7}),
    ];
    for (i, background) in backgrounds.iter().enumerate() {
        new_slide(deck, "titleOnly", &format!("Background {}", i + 1));
        edit(deck, &[("design.background", background.clone())]);
    }

    // A layout of our own on the master, with a watermark every slide inherits.
    edit(
        deck,
        &[
            ("view.slideMaster", json!({"master":0})),
            ("insert.textBox", json!({"text":"NORTHWIND","rect":[820,505,130,24]})),
            ("text.exit", json!({})),
        ],
    );
    edit(
        deck,
        &[
            ("master.insertLayout", json!({"name":"KPI"})),
            ("master.insertPlaceholder", json!({"kind":"chart","rect":[60,140,400,300]})),
            ("view.closeMaster", json!({})),
        ],
    );
    edit(deck, &[("slide.new", json!({"layout":"KPI","title":"Custom layout"}))]);
    assert_eq!(slide(deck)["layout"], "KPI");

    // Slide operations: duplicate, move, delete, hide, sections.
    let count = |deck: &Deck| document(deck)["slides"].as_array().unwrap().len();
    let index_of =
        |deck: &Deck, title: &str| document(deck)["slides"].as_array().unwrap().iter().position(|s| s["title"] == title).unwrap();
    let before = count(deck);
    let shapes_at = index_of(deck, "Shapes");
    edit(
        deck,
        &[
            ("slide.duplicate", json!({"index":shapes_at})),
            ("slide.duplicate", json!({"index":shapes_at})),
            ("slide.rename", json!({"name":"Shapes again"})),
        ],
    );
    assert_eq!(count(deck), before + 2);
    let last = count(deck) - 1;
    edit(deck, &[("slide.move", json!({"from":shapes_at + 1,"to":last})), ("slide.delete", json!({"index":shapes_at + 1}))]);
    assert_eq!(count(deck), before + 1);
    assert_eq!(document(deck)["slides"][last - 1]["title"], "Shapes");
    let edges_at = index_of(deck, "");
    edit(deck, &[("slide.hide", json!({"index":edges_at,"hidden":true}))]);
    let (typography, charts_at, review) = (index_of(deck, "Typography"), index_of(deck, "Charts 1"), index_of(deck, "Review"));
    edit(
        deck,
        &[
            ("section.add", json!({"name":"Opening","at":0})),
            ("section.add", json!({"name":"Content","at":typography})),
            ("section.add", json!({"name":"Numbers","at":charts_at})),
            ("section.add", json!({"name":"Appendix","at":review})),
            ("section.rename", json!({"index":1,"name":"Story"})),
        ],
    );
    let sections: Vec<Value> = document(deck)["sections"].as_array().unwrap().iter().map(|s| s["name"].clone()).collect();
    assert_eq!(sections, ["Opening", "Story", "Numbers", "Appendix"]);

    // Every transition, one after the other on one slide, then a spread of them across the deck.
    let transitions = deck.query("transition.list", &json!({})).unwrap();
    let transitions = transitions.as_array().unwrap();
    assert!(transitions.len() > 40);
    edit(deck, &[("slide.go", json!({"index":1}))]);
    for transition in transitions {
        for option in transition["options"].as_array().unwrap().iter().chain([&Value::Null]) {
            edit(deck, &[("transition.set", json!({"kind":transition["id"],"option":option,"duration":40}))]);
            let set = slide(deck)["transition"].clone();
            if transition["id"] == "none" {
                continue;
            }
            assert_eq!(set["kind"], transition["id"]);
            if !option.is_null() {
                assert_eq!(set["option"], *option, "{}", transition["id"]);
            }
        }
    }
    let slides = count(deck);
    let spread: Vec<(&str, Value)> = (0..slides)
        .map(|i| ("transition.set", json!({"kind":transitions[1 + i % (transitions.len() - 1)]["id"],"index":i,"duration":40})))
        .collect();
    edit(deck, &spread);
    edit(deck, &[("transition.timing", json!({"index":2,"duration":60,"onClick":true,"after":50}))]);

    // The theme, its colors and fonts, and the slide size, all after the content exists.
    edit(
        deck,
        &[
            ("design.theme", json!({"name":"Harbor"})),
            ("design.colors", json!({"colors":{"accent1":"#C26742","accent2":"#203040"}})),
            ("design.fonts", json!({"major":"Liberation Serif","minor":"Liberation Sans"})),
            ("design.slideSize", json!({"preset":"Standard (4:3)","scale":"ensureFit"})),
            ("design.slideSize", json!({"preset":"Widescreen (16:9)","scale":"maximize"})),
            ("show.setup", json!({"type":"speaker","loop":false,"useTimings":false})),
            ("show.customShow", json!({"name":"Board short","slides":[0, charts_at, review]})),
            ("slide.go", json!({"index":0})),
        ],
    );
    assert!(count(deck) >= 40, "{}", count(deck));
}

/// The finished presentation as its own file, built once.
fn company() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let mut deck = Deck::create(&json!({})).unwrap();
        build(&mut deck);
        deck.native_bytes().unwrap()
    })
}

/// What a reader would call the content of a slide: no ids, which a file format may renumber.
fn content(deck: &Deck, index: usize) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Object(map) => {
                for key in ["id", "media", "shape", "trigger", "handles", "rotationHandle", "adjustments"] {
                    map.remove(key);
                }
                map.values_mut().for_each(strip);
            }
            Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut slide = deck.query("slide.inspect", &json!({"index":index})).unwrap();
    strip(&mut slide);
    slide
}

fn differences(path: &str, a: &Value, b: &Value, out: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            for key in x.keys().chain(y.keys()).collect::<std::collections::BTreeSet<_>>() {
                differences(&format!("{path}.{key}"), x.get(key).unwrap_or(&Value::Null), y.get(key).unwrap_or(&Value::Null), out);
            }
        }
        (Value::Array(x), Value::Array(y)) if x.len() == y.len() => {
            for (i, (m, n)) in x.iter().zip(y).enumerate() {
                differences(&format!("{path}[{i}]"), m, n, out);
            }
        }
        (Value::Number(x), Value::Number(y)) if (x.as_f64().unwrap_or(0.0) - y.as_f64().unwrap_or(0.0)).abs() < 0.05 => {}
        _ if a == b => {}
        _ => out.push(format!("{path}: {a} => {b}").chars().take(220).collect()),
    }
}

#[test]
fn the_company_deck_is_built_and_survives_its_own_file() {
    let native = company();
    let deck = Deck::open("review.deckcraft", native).unwrap();
    let doc = document(&deck);
    let slides = doc["slides"].as_array().unwrap();
    assert!(slides.len() >= 40, "{}", slides.len());
    assert_eq!(slides.iter().filter(|s| s["hidden"] == true).count(), 1);
    assert_eq!(doc["sections"].as_array().unwrap().len(), 4);
    assert_eq!(deck.native_bytes().unwrap(), native, "saving what was opened gives the same file");
    // A second save and open changes nothing either, slide by slide.
    let again = Deck::open("review.deckcraft", &deck.native_bytes().unwrap()).unwrap();
    for index in 0..slides.len() {
        assert_eq!(content(&again, index), content(&deck, index), "slide {index}");
    }
}

/// What the pinned engine's PowerPoint writer and reader do not carry, each seen in this deck. These are upstream
/// limits, listed so that a new loss fails the test and a fixed one is noticed.
fn pptx_does_not_carry(difference: &str) -> bool {
    let animation =
        |keys: &[&str]| difference.contains(".animations[") && keys.iter().any(|key| difference.contains(&format!("].{key}: ")));
    // A surface chart comes back as an area chart and a combination chart as its first series' type.
    difference.contains(".chart.type: \"Surface\" => \"Area\"")
        || difference.contains(".chart.type: \"Combo\" => \"Clustered Column\"")
        // Scatter and bubble charts come back with their categories numbered.
        || difference.contains(".chart.categories[")
        // Waterfall, funnel, histogram, Pareto, treemap and sunburst charts plot one series, and one is written.
        || (difference.contains(".chart.series: ") && difference.ends_with("=> [{\"name\":\"Revenue\",\"values\":[1.5,2.5,-3.0,4.0]}]"))
        // A pen stroke comes back as a group of freeform pieces.
        || difference.contains(".kind: \"ink\" => \"group\"") || difference.contains(".children: null => ")
        // The pieces of a diagram come back unnamed and placed from the diagram's corner; they draw where they were.
        || (difference.contains("\"Links\".shapes[16].children[") && (difference.contains("].name: ") || difference.contains("].box[")))
        // An animation comes back with the preset's defaults written out, and a few options are renamed or dropped.
        // An effect with a delay comes back after the effects that start with it, and the wait before the next
        // effect is counted into that effect's delay.
        || animation(&["presetSubtype", "color", "amount", "option", "effect", "durationMs", "delayMs", "repeat", "presetId"])
}

#[test]
fn powerpoint_export_and_reimport_keep_what_the_format_carries() {
    let deck = Deck::open("review.deckcraft", company()).unwrap();
    let pptx = deck.export("pptx", &json!({})).unwrap();
    assert!(pptx.starts_with(b"PK"));
    let back = Deck::open("review.pptx", &pptx).unwrap();
    let (before, after) = (document(&deck), document(&back));
    let titles = |doc: &Value| {
        doc["slides"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| json!([s["title"], s["layout"], s["hidden"], s["notes"], s["transition"]]))
            .collect::<Vec<_>>()
    };
    assert_eq!(titles(&after), titles(&before));
    assert_eq!(after["sections"].to_string().matches("\"name\"").count(), 4);
    assert_eq!(after["slideSize"], before["slideSize"]);
    // Comments come back with their replies under them and their resolved mark.
    let (mut deck, mut back) = (deck, back);
    let review = before["slides"].as_array().unwrap().iter().position(|s| s["title"] == "Review").unwrap();
    let comments = |deck: &mut Deck| {
        edit(deck, &[("slide.go", json!({"index":review}))]);
        let list = deck.query("comment.list", &json!({})).unwrap();
        let said = |c: &Value| {
            json!([c["text"], c["resolved"], c["replies"].as_array().unwrap().iter().map(|r| r["text"].clone()).collect::<Vec<_>>()])
        };
        list.as_array().unwrap().iter().map(said).collect::<Vec<_>>()
    };
    assert_eq!(comments(&mut back), comments(&mut deck));
    assert_eq!(comments(&mut back)[0], json!(["Is this the audited figure? ✓", true, ["Yes, signed off Tuesday."]]));
    let mut lost = Vec::new();
    for index in 0..before["slides"].as_array().unwrap().len() {
        let (a, b) = (content(&deck, index), content(&back, index));
        // Text, tables and notes: exactly.
        let text = |slide: &Value| slide["shapes"].as_array().unwrap().iter().map(|s| json!([s["text"], s["table"]])).collect::<Vec<_>>();
        if a["shapes"].as_array().unwrap().len() == b["shapes"].as_array().unwrap().len() {
            assert_eq!(text(&b), text(&a), "slide {index} {}", a["title"]);
        }
        assert_eq!(b["notes"], a["notes"], "slide {index}");
        assert_eq!(b["animations"].as_array().unwrap().len(), a["animations"].as_array().unwrap().len(), "slide {index}");
        let mut out = Vec::new();
        differences(&format!("slide {index} {}", a["title"]), &a, &b, &mut out);
        lost.extend(out.into_iter().filter(|path| !pptx_does_not_carry(path)));
    }
    assert!(
        lost.is_empty(),
        "{} differences after PowerPoint:\n{}",
        lost.len(),
        lost.iter().take(60).cloned().collect::<Vec<_>>().join("\n")
    );
    // What was reimported saves and reopens as itself.
    let native = back.native_bytes().unwrap();
    assert_eq!(Deck::open("back.deckcraft", &native).unwrap().native_bytes().unwrap(), native);
}

#[test]
fn every_slide_renders_at_the_size_asked_for() {
    let deck = Deck::open("review.deckcraft", company()).unwrap();
    let slides = document(&deck)["slides"].as_array().unwrap().len();
    for index in 0..slides {
        let image = deck.render(&json!({"slide":index,"maxSide":320,"edit":false})).unwrap();
        assert_eq!((image.width, image.height), (320, 180), "slide {index}");
        let pixels = image.to_png();
        let decoded = image::load_from_memory(&pixels).unwrap().to_rgba8();
        let first = *decoded.get_pixel(0, 0);
        let title = content(&deck, index)["title"].clone();
        let flat = decoded.pixels().all(|pixel| *pixel == first);
        assert!(!flat, "slide {index} {title} rendered as one flat color");
    }
    let png = deck.export("png", &json!({"slide":3,"maxSide":640})).unwrap();
    let decoded = image::load_from_memory(&png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (640, 360));
    let jpeg = deck.export("jpeg", &json!({"slide":3,"maxSide":640})).unwrap();
    assert_eq!(image::load_from_memory(&jpeg).unwrap().width(), 640);
    let all = deck.export("png", &json!({"all":true,"maxSide":128})).unwrap();
    assert_eq!(zip::ZipArchive::new(std::io::Cursor::new(all)).unwrap().len(), slides - 1, "every slide but the hidden one");
}

#[test]
fn pdf_and_outline_exports_hold_every_slide() {
    let deck = Deck::open("review.deckcraft", company()).unwrap();
    let doc = document(&deck);
    let slides = doc["slides"].as_array().unwrap();
    let outline = String::from_utf8(deck.export("outline", &json!({})).unwrap()).unwrap();
    for title in slides.iter().filter_map(|s| s["title"].as_str()).filter(|title| !title.is_empty()) {
        assert!(outline.contains(title), "the outline lacks {title}");
    }
    assert!(outline.contains("日本語のテキストと漢字、かな") && outline.contains("👩‍👩‍👧‍👦"), "the outline keeps every script");
    let pdf = deck.export("pdf", &json!({"dpi":36})).unwrap();
    assert!(pdf.starts_with(b"%PDF-"));
    let text = String::from_utf8_lossy(&pdf);
    let pages = text.matches("/Type/Page/").count() + text.matches("/Type /Page\n").count();
    assert!(pages == slides.len() || pages == slides.len() - 1, "{pages} pages for {} slides", slides.len());
    assert_eq!(deck.export("odp", &json!({})).err().as_deref(), Some("Choose PPTX, DeckCraft, PDF, PNG, JPEG or outline."));
}

#[test]
fn the_show_walks_every_visible_slide_and_every_animation_step() {
    let deck = Deck::open("review.deckcraft", company()).unwrap();
    let doc = document(&deck);
    let slides = doc["slides"].as_array().unwrap();
    let hidden = slides.iter().position(|s| s["hidden"] == true).unwrap();
    let motion = slides.iter().position(|s| s["animations"].as_u64().is_some_and(|n| n > 50)).unwrap();
    let mut show = deck.start_show(None).unwrap();
    let mut state = show.control(&json!({"action":"tick"})).unwrap();
    let (mut seen, mut steps_on_motion, mut steps) = (vec![state["slide"].as_u64().unwrap() as usize], 0, 0);
    while state["ended"] != true {
        steps += 1;
        assert!(steps < 2000, "the show does not end");
        state = show.control(&json!({"action":"next"})).unwrap();
        let at = state["slide"].as_u64().unwrap() as usize;
        if state["ended"] != true && seen.last() != Some(&at) {
            seen.push(at);
        }
        steps_on_motion += usize::from(at == motion && state["ended"] != true);
        if steps % 9 == 0 || at == motion && steps_on_motion % 7 == 0 {
            let frame = show.frame(200).unwrap();
            assert_eq!((frame.width, frame.height), (200, 113), "step {steps}");
        }
    }
    let expected: Vec<usize> = (0..slides.len()).filter(|i| *i != hidden).collect();
    assert_eq!(seen, expected, "each visible slide once, in order");
    assert!(steps_on_motion > 15, "the animated slide advances a click at a time: {steps_on_motion}");
    // Going back, jumping and ending.
    assert_eq!(show.control(&json!({"action":"goto","slide":motion})).unwrap()["slide"], motion);
    let mut back = motion;
    for _ in 0..200 {
        back = show.control(&json!({"action":"previous"})).unwrap()["slide"].as_u64().unwrap() as usize;
        if back != motion {
            break;
        }
    }
    assert_eq!(back, motion - 1, "going back leaves the animated slide for the one before it");
    assert_eq!(show.control(&json!({"action":"goto","slide":slides.len()})).err().as_deref(), Some("Select an existing slide."));
    assert_eq!(show.control(&json!({"action":"end"})).unwrap()["active"], false);
}

#[test]
fn a_whole_assistant_turn_is_one_undo_step() {
    let mut deck = Deck::create(&json!({})).unwrap();
    edit(&mut deck, &[("slide.notes", json!({"text":"What the person wrote before asking."}))]);
    let before = deck.native_bytes().unwrap();
    let depth = deck.history_mark().unwrap().depth();
    // SD_HISTORY_MARK before the first change, SD_HISTORY_SQUASH when the answer is done.
    let mark = deck.history_mark().unwrap();
    build(&mut deck);
    let built = deck.native_bytes().unwrap();
    let revision = deck.revision();
    assert!(deck.squash_history(&mark, revision, SENKO_EDIT).unwrap());
    assert_eq!(document(&deck)["undo"], SENKO_EDIT);
    assert_eq!(deck.native_bytes().unwrap(), built, "squashing changes the history, not the presentation");
    edit(&mut deck, &[("edit.undo", json!({}))]);
    assert_eq!(deck.native_bytes().unwrap(), before, "one undo takes the whole turn back, exactly");
    // The turn made more steps than the history keeps (100), so the steps before it were pushed out as it ran.
    assert!(deck.history_mark().unwrap().depth() <= depth);
    edit(&mut deck, &[("edit.redo", json!({}))]);
    assert_eq!(deck.native_bytes().unwrap(), built, "one redo brings it all back, exactly");
}

#[test]
fn a_short_assistant_turn_keeps_the_steps_before_it() {
    let mut deck = Deck::create(&json!({})).unwrap();
    edit(&mut deck, &[("slide.notes", json!({"text":"What the person wrote before asking."}))]);
    let before = deck.native_bytes().unwrap();
    let mark = deck.history_mark().unwrap();
    edit(
        &mut deck,
        &[("slide.new", json!({"layout":"titleOnly","title":"One"})), ("shape.insert", json!({"preset":"rect","rect":[10, 10, 100, 50]}))],
    );
    let revision = deck.revision();
    deck.import_media(&json!({"id":"insert.picture","name":"p.png"}), &png(8, 8, [1, 2, 3, 255]), revision).unwrap();
    edit(&mut deck, &[("slide.new", json!({"layout":"blank"}))]);
    let revision = deck.revision();
    assert_eq!(
        deck.squash_history(&mark, revision - 1, SENKO_EDIT).unwrap_err(),
        "Presentation changed. Refresh before applying this edit."
    );
    assert!(deck.squash_history(&mark, revision, SENKO_EDIT).unwrap());
    assert_eq!(deck.history_mark().unwrap().depth(), mark.depth() + 1);
    edit(&mut deck, &[("edit.undo", json!({}))]);
    assert_eq!(deck.native_bytes().unwrap(), before);
    edit(&mut deck, &[("edit.undo", json!({}))]);
    assert_eq!(slide(&deck)["notes"], "", "the person's own step is still there to undo");
}

#[test]
fn a_batch_with_one_bad_edit_changes_nothing() {
    let mut deck = Deck::open("review.deckcraft", company()).unwrap();
    let (before, revision) = (deck.native_bytes().unwrap(), deck.revision());
    let good = ("slide.new", json!({"layout":"titleOnly","title":"Should never appear"}));
    for bad in [
        ("shape.fill", json!({"id":999_999,"color":"#FF0000"})),
        ("comment.add", json!({"text":" "})),
        ("format.align", json!({"align":"sideways"})),
        ("slide.delete", json!({"index":4000})),
        ("insert.picture", json!({"data":base64(b"not a picture")})),
        ("file.save", json!({"path":"/tmp/out.pptx"})),
        ("no.such.command", json!({})),
        ("insert.table", json!({"rows":2000,"cols":2000})),
    ] {
        let mut ops =
            vec![good.clone(), ("insert.textBox", json!({"text":"half applied?","rect":[10,10,200,40]})), ("text.exit", json!({}))];
        ops.push(bad.clone());
        ops.push(("slide.notes", json!({"text":"after the bad edit"})));
        let error = batch(&mut deck, &ops).unwrap_err();
        assert!(error.starts_with(&format!("edit 4 `{}`", bad.0)) && !error.contains("internal error"), "{error}");
        assert_eq!(deck.revision(), revision);
        assert_eq!(deck.native_bytes().unwrap(), before, "{}: the presentation is as it was", bad.0);
    }
    // An edit made against an older state of the presentation is refused, and so is everything after a change.
    assert_eq!(
        deck.execute("slide.notes", &json!({"text":"stale"}), revision - 1).unwrap_err(),
        "Presentation changed. Refresh before applying this edit."
    );
    edit(&mut deck, &[("slide.notes", json!({"text":"fresh"}))]);
    assert_eq!(
        deck.execute("slide.notes", &json!({"text":"stale"}), revision).unwrap_err(),
        "Presentation changed. Refresh before applying this edit."
    );
    assert_eq!(slide(&deck)["notes"], "fresh");
}

#[test]
fn undo_walks_back_to_the_new_presentation_and_redo_returns() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let mut states = vec![deck.native_bytes().unwrap()];
    let mut step = |deck: &mut Deck, ops: &[(&str, Value)]| {
        edit(deck, ops);
        states.push(deck.native_bytes().unwrap());
    };
    for i in 0..12 {
        step(&mut deck, &[("slide.new", json!({"layout":LAYOUTS[i % 9],"title":format!("Slide {i}"),"body":"a\nb"}))]);
        step(&mut deck, &[("shape.insert", json!({"preset":"star5","rect":[40 * i, 30 * i, 120, 90],"text":format!("{i}")}))]);
        step(
            &mut deck,
            &[
                ("shape.fill", json!({"color":"accent3"})),
                ("shape.rotate", json!({"deg":7 * i})),
                ("slide.notes", json!({"text":format!("note {i}")})),
            ],
        );
        step(&mut deck, &[("insert.table", json!({"rows":2,"cols":2}))]);
        step(&mut deck, &[("transition.set", json!({"kind":"push","option":"l"}))]);
        step(&mut deck, &[("design.background", json!({"color":"#F4EDE4"}))]);
    }
    step(&mut deck, &[("slide.move", json!({"from":0,"to":5}))]);
    step(&mut deck, &[("slide.delete", json!({"index":3}))]);
    step(&mut deck, &[("design.theme", json!({"name":"Ember"}))]);
    assert!(states.len() > 70 && states.len() <= 100, "inside the history limit: {}", states.len());
    for expected in states.iter().rev().skip(1) {
        edit(&mut deck, &[("edit.undo", json!({}))]);
        assert!(deck.native_bytes().unwrap() == *expected, "an undo step did not restore the earlier presentation");
    }
    assert_eq!(
        batch(&mut deck, &[("edit.undo", json!({}))]).unwrap_err(),
        "edit 1 `edit.undo` {}: command `edit.undo` is not available right now: nothing to undo"
    );
    for expected in states.iter().skip(1) {
        edit(&mut deck, &[("edit.redo", json!({}))]);
        assert!(deck.native_bytes().unwrap() == *expected, "a redo step did not restore the later presentation");
    }
    assert!(batch(&mut deck, &[("edit.redo", json!({}))]).is_err());
}

fn timed<T>(limit_ms: u128, what: &str, work: impl FnOnce() -> T) -> T {
    let start = std::time::Instant::now();
    let result = work();
    let took = start.elapsed().as_millis();
    assert!(took < limit_ms, "{what} took {took} ms, over {limit_ms} ms: something grows faster than the presentation");
    result
}

#[test]
fn three_hundred_slides_stay_quick_to_edit_save_and_export() {
    let mut deck = Deck::create(&json!({})).unwrap();
    timed(4000, "adding 300 slides", || {
        for chunk in 0..3 {
            let ops: Vec<(&str, Value)> = (0..100)
                .map(|i| {
                    ("slide.new", json!({"layout":LAYOUTS[i % 9],"title":format!("Slide {}", chunk * 100 + i),"body":"alpha\nbeta\ngamma"}))
                })
                .collect();
            edit(&mut deck, &ops);
        }
    });
    assert_eq!(document(&deck)["slides"].as_array().unwrap().len(), 301);
    timed(500, "one more edit on 300 slides", || edit(&mut deck, &[("slide.notes", json!({"index":150,"text":"in the middle"}))]));
    let native = timed(3000, "saving 300 slides", || deck.native_bytes().unwrap());
    let reopened = timed(3000, "opening 300 slides", || Deck::open("big.deckcraft", &native).unwrap());
    assert_eq!(reopened.native_bytes().unwrap(), native);
    let pptx = timed(6000, "exporting 300 slides to PowerPoint", || deck.export("pptx", &json!({})).unwrap());
    let back = timed(6000, "importing 300 slides from PowerPoint", || Deck::open("big.pptx", &pptx).unwrap());
    assert_eq!(document(&back)["slides"].as_array().unwrap().len(), 301);
    assert_eq!(document(&back)["slides"][150]["notes"], "in the middle");
    let outline = String::from_utf8(deck.export("outline", &json!({})).unwrap()).unwrap();
    assert!(outline.contains("Slide 299"));
    for index in [0, 150, 300] {
        let image = deck.render(&json!({"slide":index,"maxSide":160})).unwrap();
        assert_eq!((image.width, image.height), (160, 90));
    }
    // More slides than the engine keeps are refused, and the presentation stays as it is.
    assert_eq!(deck.export("pdf", &json!({"dpi":400})).unwrap_err(), "Choose 36–300 DPI and at most 500 slides per PDF export.");
}

#[test]
fn a_slide_with_five_hundred_shapes_stays_quick() {
    let mut deck = Deck::create(&json!({})).unwrap();
    edit(&mut deck, &[("slide.new", json!({"layout":"blank"}))]);
    timed(6000, "adding 520 shapes", || {
        for chunk in 0..6 {
            let ops: Vec<(&str, Value)> = (0..100)
                .map(|i| chunk * 100 + i)
                .filter(|n| *n < 520)
                .map(|n| ("shape.insert", json!({"preset":(["rect", "ellipse", "star5"][n % 3]),"rect":[n % 40 * 24, n / 40 * 40, 20, 30],"text":format!("{n}")})))
                .collect();
            edit(&mut deck, &ops);
        }
    });
    let ids: Vec<Value> = slide(&deck)["shapes"].as_array().unwrap().iter().map(|s| s["id"].clone()).collect();
    assert_eq!(ids.len(), 520);
    timed(3000, "arranging 520 shapes", || {
        edit(
            &mut deck,
            &[
                ("shape.fill", json!({"ids":ids,"color":"accent4"})),
                ("format.bold", json!({"ids":ids,"on":true})),
                ("arrange.align", json!({"ids":&ids[..40],"edge":"top"})),
                ("arrange.distribute", json!({"ids":&ids[..40],"dir":"horizontal"})),
                ("arrange.group", json!({"ids":&ids[40..200]})),
                ("arrange.ungroup", json!({})),
                ("edit.delete", json!({"ids":&ids[500..]})),
            ],
        );
    });
    assert_eq!(slide(&deck)["shapes"].as_array().unwrap().len(), 500);
    let image = timed(6000, "rendering 500 shapes", || deck.render(&json!({"slide":1,"maxSide":960})).unwrap());
    assert_eq!((image.width, image.height), (960, 540));
    let native = deck.native_bytes().unwrap();
    assert_eq!(Deck::open("shapes.deckcraft", &native).unwrap().native_bytes().unwrap(), native);
    let back = Deck::open("shapes.pptx", &deck.export("pptx", &json!({})).unwrap()).unwrap();
    assert_eq!(back.query("slide.inspect", &json!({"index":1})).unwrap()["shapes"].as_array().unwrap().len(), 500);
}

#[test]
fn a_thirty_by_thirty_table_and_very_long_text_hold() {
    let mut deck = Deck::create(&json!({})).unwrap();
    edit(&mut deck, &[("slide.new", json!({"layout":"blank"}))]);
    let table = add(&mut deck, "insert.table", json!({"rows":30,"cols":30,"rect":[10,10,940,520]}));
    let diagonal: Vec<(&str, Value)> =
        (0..30).map(|i| ("text.set", json!({"id":table,"cell":[i, i],"text":format!("r{i}c{i} ✓")}))).collect();
    timed(8000, "filling 30 cells of a 30 by 30 table", || edit(&mut deck, &diagonal));
    edit(
        &mut deck,
        &[
            ("table.merge", json!({"id":table,"from":[0, 1],"to":[0, 29]})),
            ("table.cellFill", json!({"id":table,"color":"#FFEEAA","cells":[[29, 29], [15, 15]]})),
        ],
    );
    let cells = slide(&deck)["shapes"][0]["table"]["cells"].clone();
    assert_eq!((cells.as_array().unwrap().len(), cells[29].as_array().unwrap().len(), cells[29][29].clone()), (30, 30, json!("r29c29 ✓")));
    assert_eq!(
        batch(&mut deck, &[("insert.table", json!({"rows":1001,"cols":2}))]).unwrap_err(),
        "edit 1 `insert.table` {\"cols\":2,\"rows\":1001}: Choose at most 1000 rows, columns or items."
    );
    edit(&mut deck, &[("slide.new", json!({"layout":"blank"}))]);
    let long = "The quick brown fox jumps over the lazy dog. ".repeat(4000);
    let text =
        timed(6000, "a 180,000 character text box", || add(&mut deck, "insert.textBox", json!({"text":long,"rect":[10,10,600,300]})));
    edit(&mut deck, &[("text.exit", json!({})), ("format.autofit", json!({"id":text,"mode":"shrink"}))]);
    let lines = (0..3000).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
    timed(6000, "3,000 paragraphs", || add(&mut deck, "insert.textBox", json!({"text":lines,"rect":[10,320,600,200]})));
    edit(&mut deck, &[("text.exit", json!({}))]);
    let image = timed(8000, "rendering the long text", || deck.render(&json!({"slide":2,"maxSide":640})).unwrap());
    assert_eq!(image.width, 640);
    let native = deck.native_bytes().unwrap();
    let reopened = Deck::open("long.deckcraft", &native).unwrap();
    assert_eq!(reopened.native_bytes().unwrap(), native);
    assert_eq!(reopened.query("slide.inspect", &json!({"index":2})).unwrap()["shapes"][0]["text"], long.as_str());
    let back = Deck::open("long.pptx", &deck.export("pptx", &json!({})).unwrap()).unwrap();
    assert_eq!(back.query("slide.inspect", &json!({"index":2})).unwrap()["shapes"][0]["text"], long.as_str());
    assert_eq!(back.query("slide.inspect", &json!({"index":1})).unwrap()["shapes"][0]["table"]["cells"][29][29], "r29c29 ✓");
}

/// Writing every cell of a 30 by 30 table one edit at a time takes the pinned engine about 50 ms a cell in a test
/// build: it lays the whole table out again for each cell. That is 45 seconds here, so this runs on request only.
#[test]
#[ignore = "about 45 s in a test build: the pinned engine lays out all 900 cells again for every cell written"]
fn every_cell_of_a_thirty_by_thirty_table_takes_text() {
    let mut deck = Deck::create(&json!({})).unwrap();
    edit(&mut deck, &[("slide.new", json!({"layout":"blank"}))]);
    let table = add(&mut deck, "insert.table", json!({"rows":30,"cols":30,"rect":[10,10,940,520]}));
    for row in 0..30 {
        let ops: Vec<(&str, Value)> =
            (0..30).map(|col| ("text.set", json!({"id":table,"cell":[row, col],"text":format!("r{row}c{col}")}))).collect();
        edit(&mut deck, &ops);
    }
    let cells = slide(&deck)["shapes"][0]["table"]["cells"].clone();
    assert!((0..30).all(|row| (0..30).all(|col| cells[row][col] == format!("r{row}c{col}"))));
    let native = deck.native_bytes().unwrap();
    assert_eq!(Deck::open("table.deckcraft", &native).unwrap().native_bytes().unwrap(), native);
}

/// A PDF of 300 slides, every one rendered.
#[test]
fn three_hundred_slides_export_to_pdf() {
    let mut deck = Deck::create(&json!({})).unwrap();
    for chunk in 0..3 {
        let ops: Vec<(&str, Value)> = (0..100)
            .map(|i| ("slide.new", json!({"layout":"titleAndContent","title":format!("Slide {}", chunk * 100 + i),"body":"alpha\nbeta"})))
            .collect();
        edit(&mut deck, &ops);
    }
    let pdf = timed(30_000, "exporting 300 slides to PDF", || deck.export("pdf", &json!({"dpi":36})).unwrap());
    assert!(pdf.starts_with(b"%PDF-"));
}
