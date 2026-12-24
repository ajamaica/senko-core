//! What the iOS and Android editors send, replayed against the command checks.
//!
//! The editors build commands three ways: the catalog's forms (`controls.json`, filled in by a person and turned into
//! parameters by `DeckTools.swift` and `DeckTools.kt`), the galleries (one tile per entry of `ui.catalog`'s
//! galleries), and commands written out by hand in Swift and Kotlin (the ribbon, the rails, the menus, the keys).
//! Each is run twice from the same presentation: once the way the pinned engine takes it, once through
//! [`Deck::execute`]. A command the engine takes and acts on must still be taken, and must leave the same presentation.
use crate::{Deck, Result};
use serde_json::{Value, json};
use std::collections::BTreeMap;

const RIBBON: &str = include_str!("../../../../decks/ui/ribbon-cases.json");
const SHORTCUTS: &str = include_str!("../../../../decks/ui/shortcuts.json");

/// The forms that send only the fields a person changed (`DeckTools.swift` and `DeckTools.kt` hold the same list).
const SENDS_ONLY_CHANGES: [&str; 14] = [
    "shape.line",
    "shape.effects",
    "picture.crop",
    "picture.adjust",
    "table.options",
    "chart.options",
    "transition.timing",
    "animation.timing",
    "animation.options",
    "format.paragraph",
    "format.margins",
    "show.setup",
    "file.properties",
    "media.options",
];

fn png(color: [u8; 4]) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(8, 8, image::Rgba(color)))
        .write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

fn run(deck: &mut Deck, id: &str, params: Value) -> Value {
    let revision = deck.revision();
    deck.execute(id, &params, revision).unwrap_or_else(|error| panic!("{id} {params}: {error}"))
}

fn top(deck: &Deck) -> Value {
    deck.query("slide.inspect", &json!({})).unwrap()["shapes"].as_array().unwrap().last().unwrap()["id"].clone()
}

/// The presentations an editor is in when it sends a command: nothing selected, one object of each kind selected,
/// several selected, text being edited, the master open.
fn states() -> Vec<(&'static str, Deck)> {
    let mut deck = Deck::create(&json!({"title":"Host"})).unwrap();
    run(&mut deck, "slide.new", json!({"layout":"titleAndContent","title":"Second"}));
    run(&mut deck, "slide.new", json!({"layout":"blank"}));
    run(&mut deck, "shape.insert", json!({"preset":"rect","rect":[40,40,200,120],"text":"One"}));
    let one = top(&deck);
    run(&mut deck, "shape.insert", json!({"preset":"ellipse","rect":[300,40,200,120],"text":"Two"}));
    let two = top(&deck);
    run(&mut deck, "shape.insert", json!({"preset":"star5","rect":[560,40,100,100]}));
    let star = top(&deck);
    run(&mut deck, "shape.insert", json!({"preset":"triangle","rect":[700,40,100,100]}));
    let triangle = top(&deck);
    run(&mut deck, "arrange.group", json!({"ids":[star, triangle]}));
    let group = top(&deck);
    run(&mut deck, "insert.table", json!({"rows":3,"cols":3,"rect":[40,200,300,120]}));
    let table = top(&deck);
    run(&mut deck, "insert.chart", json!({"type":"column","rect":[380,200,300,200]}));
    let chart = top(&deck);
    let revision = deck.revision();
    deck.import_media(&json!({"id":"insert.picture","name":"p.png"}), &png([194, 103, 66, 255]), revision).unwrap();
    let picture = top(&deck);
    let revision = deck.revision();
    deck.import_media(&json!({"id":"insert.video","name":"clip.mp4"}), include_bytes!("../tests/fixtures/clip-h264.mp4"), revision)
        .unwrap();
    let video = top(&deck);
    run(&mut deck, "animation.add", json!({"ids":[one],"effect":"fade","class":"entrance"}));
    run(&mut deck, "transition.set", json!({"kind":"fade"}));
    run(&mut deck, "comment.add", json!({"text":"Check this","x":50,"y":50}));
    run(&mut deck, "section.add", json!({"name":"Opening","at":0}));
    run(&mut deck, "shape.insert", json!({"preset":"roundRect","rect":[700,200,160,90]}));
    let rounded = top(&deck);
    run(&mut deck, "insert.smartArt", json!({"kind":"process","items":["Plan","Build","Ship"]}));
    let diagram = top(&deck);
    // A picture with a plain border around its subject, which Remove Background can tell apart.
    let mut framed = image::RgbaImage::from_pixel(32, 32, image::Rgba([255, 255, 255, 255]));
    for (x, y, pixel) in framed.enumerate_pixels_mut() {
        if (8..24).contains(&x) && (8..24).contains(&y) {
            *pixel = image::Rgba([194, 103, 66, 255]);
        }
    }
    let mut bytes = Vec::new();
    image::DynamicImage::ImageRgba8(framed).write_to(&mut std::io::Cursor::new(&mut bytes), image::ImageFormat::Png).unwrap();
    let revision = deck.revision();
    deck.import_media(&json!({"id":"insert.picture","name":"framed.png"}), &bytes, revision).unwrap();
    let framed = top(&deck);
    let body = deck.query("document.inspect", &json!({})).unwrap();
    assert_eq!(body["slides"].as_array().unwrap().len(), 3);
    run(&mut deck, "edit.select", json!({"ids":[one]}));
    run(&mut deck, "edit.copy", json!({}));
    run(&mut deck, "format.painter", json!({}));
    run(&mut deck, "animation.painter", json!({}));
    run(&mut deck, "edit.select", json!({"ids":[]}));

    let with = |steps: &[(&str, Value)]| {
        let mut state = deck.fork().unwrap();
        for (id, params) in steps {
            run(&mut state, id, params.clone());
        }
        state
    };
    vec![
        ("nothing selected", with(&[])),
        ("a shape", with(&[("edit.select", json!({"ids":[one]}))])),
        ("two shapes", with(&[("edit.select", json!({"ids":[one, two]}))])),
        ("a group", with(&[("edit.select", json!({"ids":[group]}))])),
        ("text being edited", with(&[("text.edit", json!({"id":one})), ("text.selectAll", json!({}))])),
        ("a table", with(&[("edit.select", json!({"ids":[table]}))])),
        ("table cells", with(&[("edit.select", json!({"ids":[table]})), ("table.selectCells", json!({"from":[0,0],"to":[1,1]}))])),
        ("a table cell being edited", with(&[("text.edit", json!({"id":table,"cell":[1,1]}))])),
        ("a chart", with(&[("edit.select", json!({"ids":[chart]}))])),
        ("a picture", with(&[("edit.select", json!({"ids":[picture]}))])),
        ("a video", with(&[("edit.select", json!({"ids":[video]}))])),
        ("a rounded rectangle", with(&[("edit.select", json!({"ids":[rounded]}))])),
        ("merged cells", with(&[("table.merge", json!({"id":table,"from":[0,0],"to":[1,1]})), ("edit.select", json!({"ids":[table]}))])),
        ("a group taken apart", with(&[("edit.select", json!({"ids":[group]})), ("arrange.ungroup", json!({}))])),
        ("the first slide", with(&[("slide.go", json!({"index":0}))])),
        ("the master", with(&[("view.slideMaster", json!({"master":0}))])),
        ("a layout of its own", with(&[("view.slideMaster", json!({"master":0})), ("master.insertLayout", json!({"name":"Spare"}))])),
        (
            "a diagram",
            with(&[("edit.select", json!({"ids":[diagram]})), ("smartArt.addNode", json!({"index":0,"position":"below","text":"Draft"}))]),
        ),
        ("a framed picture", with(&[("edit.select", json!({"ids":[framed]}))])),
        ("guides", with(&[("guide.add", json!({"vertical":true})), ("guide.add", json!({"vertical":false,"pos":120}))])),
        (
            "a comment on an earlier slide",
            with(&[
                ("slide.go", json!({"index":0})),
                ("comment.add", json!({"text":"First","x":10,"y":10})),
                ("slide.go", json!({"index":2})),
            ]),
        ),
        ("a title and its text", {
            let mut state = with(&[("slide.go", json!({"index":1}))]);
            let body = state.query("slide.inspect", &json!({})).unwrap()["shapes"][1]["id"].clone();
            run(&mut state, "text.set", json!({"id":body,"text":"First point\nSecond point"}));
            state
        }),
    ]
}

/// The engine as the editors had it before the checks: [`Deck::execute`] without [`Deck::admit`].
fn unchecked(deck: &Deck, id: &str, params: &Value) -> Result<Deck> {
    let mut draft = deck.fork()?;
    draft.execute_with(id, params, deck.revision(), |_, _, params| Ok(params.clone()))?;
    Ok(draft)
}

fn checked(deck: &Deck, id: &str, params: &Value) -> Result<Deck> {
    let mut draft = deck.fork()?;
    draft.execute(id, params, deck.revision())?;
    Ok(draft)
}

/// Whether two presentations hold the same slides, with the same things selected.
fn same(a: &Deck, b: &Deck) -> bool {
    let (a, b) = (a.session.doc().unwrap(), b.session.doc().unwrap());
    (std::sync::Arc::ptr_eq(&a.doc, &b.doc) || a.doc == b.doc)
        && a.selection.slide == b.selection.slide
        && a.selection.shapes == b.selection.shapes
        && a.selection.text.is_some() == b.selection.text.is_some()
}

/// Where a command comes from.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Source {
    /// A form sent as it opened.
    Opened,
    /// A form with one choice, switch, colour or slide list picked.
    Picked,
    /// A form with one number or text typed in.
    Typed,
    Gallery,
    Written,
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
enum Verdict {
    /// The engine took it and changed something; the checks refuse it.
    Lost,
    /// The engine took it and changed nothing; the checks refuse it.
    NoLongerQuiet,
    /// Both take it and the presentations differ.
    Differs,
    /// The engine refused it; the checks let it through and the engine now takes it.
    NowWorks,
    Same,
}

/// The verdict, what the checks said when they refused, and whether the command was taken.
fn compare(deck: &Deck, id: &str, params: &Value) -> (Verdict, String, bool) {
    let before = unchecked(deck, id, params);
    let after = checked(deck, id, params);
    let taken = after.is_ok();
    let (verdict, error) = match (before, after) {
        (Ok(old), Ok(new)) => {
            if same(&old, &new) {
                (Verdict::Same, String::new())
            } else {
                (Verdict::Differs, String::new())
            }
        }
        (Ok(old), Err(error)) => {
            if same(&old, deck) {
                (Verdict::NoLongerQuiet, error)
            } else {
                (Verdict::Lost, error)
            }
        }
        (Err(_), Ok(_)) => (Verdict::NowWorks, String::new()),
        (Err(_), Err(_)) => (Verdict::Same, String::new()),
    };
    (verdict, error, taken)
}

fn catalog(deck: &Deck) -> Value {
    deck.query("ui.catalog", &json!({})).unwrap()
}

/// A choice field's values, as `DeckTools` lists them: the field's own options, or a gallery's entries.
fn options(catalog: &Value, control: &Value, field: &Value, values: &BTreeMap<String, Value>) -> Vec<Value> {
    let gallery = field["gallery"].as_str().unwrap_or("");
    let animation = control["id"].as_str().unwrap().starts_with("animation.");
    if field["key"] == "option" {
        let entries = &catalog["galleries"][if animation { "animations" } else { "transitions" }];
        let chosen = values.get(if animation { "effect" } else { "kind" }).cloned().unwrap_or_default();
        if let Some(entry) = entries.as_array().into_iter().flatten().find(|entry| entry["id"] == chosen) {
            return entry["options"].as_array().cloned().unwrap_or_default();
        }
    }
    if gallery.is_empty() {
        return field["options"].as_array().cloned().unwrap_or_default();
    }
    let mut entries = catalog["galleries"][gallery].as_array().cloned().unwrap_or_default();
    if gallery == "animations" {
        let class = match values.get("class").and_then(Value::as_str).unwrap_or("entrance") {
            "emphasis" => "emph",
            "exit" => "exit",
            "motionPath" => "path",
            "media" => "mediacall",
            _ => "entr",
        };
        entries.retain(|entry| entry["class"] == class);
    }
    let key = if ["transitions", "animations", "layouts", "objects"].contains(&gallery) { "id" } else { "name" };
    entries.into_iter().map(|entry| if entry.is_string() { entry } else { entry[key].clone() }).collect()
}

/// The values a form opens with: the field's default or first choice, then what `ui.formValues` reads from the
/// selection.
fn opening_values(deck: &Deck, catalog: &Value, control: &Value) -> BTreeMap<String, Value> {
    let mut values = BTreeMap::new();
    for field in control["fields"].as_array().unwrap() {
        let key = field["key"].as_str().unwrap().to_owned();
        let value = if !field["default"].is_null() {
            field["default"].clone()
        } else {
            match field["type"].as_str().unwrap() {
                "choice" => options(catalog, control, field, &values).first().cloned().unwrap_or_default(),
                "gradient" => json!({"angle":0,"kind":"linear","stops":[[0,"#FFFFFF"],[1,"#C26742"]]}),
                "series" => json!([{"name":"Series 1","values":[10,20,30]}]),
                "points" => json!([[72, 72], [300, 200]]),
                _ => Value::Null,
            }
        };
        if !value.is_null() {
            values.insert(key, value);
        }
    }
    let current = deck.query("ui.formValues", &json!({"id":control["id"]})).unwrap_or_default();
    for field in control["fields"].as_array().unwrap() {
        let key = field["key"].as_str().unwrap();
        if !current[key].is_null() {
            values.insert(key.to_owned(), current[key].clone());
        }
    }
    for key in ["kind", "effect"] {
        if !current[key].is_null() {
            values.insert(key.to_owned(), current[key].clone());
        }
    }
    values
}

/// A number as both platforms write it: `JSONEncoder` and `org.json` write a whole `Double` without a fraction.
fn wire(n: f64) -> Value {
    if n.fract() == 0.0 && n.abs() < 1e15 { json!(n as i64) } else { json!(n) }
}

fn on_the_wire(value: &mut Value) {
    match value {
        Value::Number(n) if n.is_f64() => *value = wire(n.as_f64().unwrap()),
        Value::Array(items) => items.iter_mut().for_each(on_the_wire),
        Value::Object(fields) => fields.values_mut().for_each(on_the_wire),
        _ => {}
    }
}

fn number(value: &Value) -> Option<Value> {
    match value {
        Value::Number(_) => Some(value.clone()),
        Value::String(text) => text.trim().parse::<f64>().ok().filter(|n| n.is_finite()).map(wire),
        _ => None,
    }
}

fn numbers(value: &Value) -> Option<Value> {
    match value {
        Value::Array(items) => items.iter().map(number).collect::<Option<Vec<_>>>().map(Value::Array),
        Value::String(text) => text
            .split([',', '\n'])
            .filter(|part| !part.trim().is_empty())
            .map(|part| number(&json!(part)))
            .collect::<Option<Vec<_>>>()
            .map(Value::Array),
        _ => None,
    }
}

fn form_color(value: &Value) -> bool {
    let text = value.as_str().unwrap_or("");
    let hex = text.strip_prefix('#').is_some_and(|hex| [6, 8].contains(&hex.len()) && hex.bytes().all(|b| b.is_ascii_hexdigit()));
    hex || [
        "accent1", "accent2", "accent3", "accent4", "accent5", "accent6", "tx1", "tx2", "bg1", "bg2", "dk1", "dk2", "lt1", "lt2", "hlink",
        "folHlink",
    ]
    .contains(&text)
}

/// `DeckTools.parameters()` and `DeckParameters.build`: the parameters a form sends, or `None` where the form itself
/// stops ("Required field", "Enter a number", the colour hint) and sends nothing.
fn form_params(control: &Value, values: &BTreeMap<String, Value>, original: &BTreeMap<String, Value>) -> Option<Value> {
    let id = control["id"].as_str().unwrap();
    let mut output = if control["params"].is_object() { control["params"].clone() } else { json!({}) };
    if ["shape.effects", "shape.fill", "design.background"].contains(&id) {
        output["_nativeForm"] = json!(true);
    }
    for field in control["fields"].as_array().unwrap() {
        let key = field["key"].as_str().unwrap();
        let kind = field["type"].as_str().unwrap();
        let mut value = values.get(key).cloned().unwrap_or_default();
        if SENDS_ONLY_CHANGES.contains(&id) && !key.contains('.') && original.get(key) == values.get(key) {
            continue;
        }
        if value.is_null() || value == "" {
            if field["optional"] == true {
                continue;
            }
            if !["text", "lines", "numbers"].contains(&kind) {
                return None;
            }
            value = json!("");
        }
        value = match kind {
            "number" => number(&value)?,
            "choice" if field["valueType"] == "number" => number(&value)?,
            "pair" | "rect" | "numbers" | "slides" => numbers(&value)?,
            "lines" => json!(value.as_str()?.lines().filter(|line| !line.is_empty()).collect::<Vec<_>>()),
            "points" => Value::Array(value.as_array()?.iter().map(numbers).collect::<Option<Vec<_>>>()?),
            "series" => Value::Array(
                value
                    .as_array()?
                    .iter()
                    .map(|row| Some(json!({"name":row["name"],"values":numbers(&row["values"])?})))
                    .collect::<Option<Vec<_>>>()?,
            ),
            "gradient" => {
                let mut gradient = json!({"angle":number(&value["angle"])?,"kind":value["kind"],"stops":[]});
                for stop in value["stops"].as_array()? {
                    if !form_color(&stop[1]) {
                        return None;
                    }
                    gradient["stops"].as_array_mut()?.push(json!([number(&stop[0])?, stop[1]]));
                }
                if !value["focus"].is_null() {
                    gradient["focus"] = numbers(&value["focus"])?;
                }
                gradient["rotateWithShape"] =
                    if value["rotateWithShape"].is_null() { json!(true) } else { value["rotateWithShape"].clone() };
                gradient
            }
            "color" if !form_color(&value) => return None,
            _ => value,
        };
        match key.split_once('.') {
            Some((group, part)) => output[group][part] = value,
            None => output[key] = value,
        }
    }
    Some(output)
}

/// Every shape of command a form can send for one presentation: as it opens, with every field sent, with each
/// number, colour, text and choice a person can put in it.
fn form_commands(deck: &Deck) -> Vec<(Source, String, Value)> {
    let catalog = catalog(deck);
    let mut commands = Vec::new();
    for control in catalog["controls"].as_array().unwrap() {
        let id = control["id"].as_str().unwrap();
        let opening = opening_values(deck, &catalog, control);
        let untouched = BTreeMap::new();
        let mut send = |source: Source, values: &BTreeMap<String, Value>, original: &BTreeMap<String, Value>| {
            if let Some(params) = form_params(control, values, original) {
                commands.push((source, id.to_owned(), params));
            }
        };
        send(Source::Opened, &opening, &opening);
        send(Source::Opened, &opening, &untouched);
        for field in control["fields"].as_array().unwrap() {
            let key = field["key"].as_str().unwrap();
            let text = |values: &[&str]| values.iter().map(|text| json!(text)).collect::<Vec<_>>();
            let (source, values) = match field["type"].as_str().unwrap() {
                "number" => (Source::Typed, text(&["13.5", "0.75", "-1", "0", "1", "3", "50", "400"])),
                "text" => (Source::Typed, text(&["", " ", "Text — ünïcödé 🎉\nsecond line"])),
                "pair" => (Source::Typed, vec![json!([0, 0]), json!([1, 2]), json!(["1", "1"]), json!([5, 5])]),
                "rect" => {
                    (Source::Typed, vec![json!([10.5, 20.25, 300.75, 80.5]), json!(["10", "20", "300", "80"]), json!([-50, -50, 100, 100])])
                }
                "lines" => (Source::Typed, text(&["", "One\nTwo\n\nThree"])),
                "color" => (
                    Source::Picked,
                    text(&[
                        "#c26742",
                        "#C26742",
                        "#C26742FF",
                        "#C2674280",
                        "#c2674200",
                        "accent1",
                        "accent6",
                        "tx1",
                        "tx2",
                        "bg1",
                        "bg2",
                        "dk1",
                        "lt2",
                        "hlink",
                        "folHlink",
                    ]),
                ),
                "choice" => (Source::Picked, options(&catalog, control, field, &opening)),
                "bool" => (Source::Picked, vec![json!(true), json!(false)]),
                "slides" => (Source::Picked, vec![json!([]), json!([0]), json!([0, 2, 1])]),
                _ => (Source::Picked, Vec::new()),
            };
            for value in values {
                let mut values = opening.clone();
                values.insert(key.to_owned(), value);
                send(source, &values, &opening);
            }
        }
    }
    commands
}

/// One tile of every gallery (`SlideGallery.tiles` on both platforms).
fn gallery_commands(deck: &Deck) -> Vec<(String, Value)> {
    let galleries = catalog(deck)["galleries"].clone();
    let entries = |name: &str| galleries[name].as_array().cloned().unwrap_or_default();
    let mut commands = Vec::new();
    for entry in entries("shapes") {
        commands.push(("shape.insert".to_owned(), json!({"preset":entry["name"],"rect":[380.5,210.25,200.0,120.0]})));
    }
    for entry in entries("layouts") {
        commands.push(("slide.new".to_owned(), json!({"layout":entry["id"]})));
        commands.push(("slide.layout".to_owned(), json!({"layout":entry["id"]})));
    }
    for entry in entries("themes") {
        commands.push(("design.theme".to_owned(), json!({"name":entry["name"]})));
    }
    for entry in entries("colorSchemes") {
        commands.push(("design.colors".to_owned(), json!({"name":entry})));
    }
    for entry in entries("fontSchemes") {
        commands.push(("design.fonts".to_owned(), json!({"name":entry["name"]})));
    }
    for entry in entries("transitions") {
        commands.push(("transition.set".to_owned(), json!({"kind":entry["id"]})));
    }
    for entry in entries("animations") {
        let class = match entry["class"].as_str().unwrap_or("") {
            "entr" => "entrance",
            "emph" => "emphasis",
            "exit" => "exit",
            "path" => "motionPath",
            _ => continue,
        };
        commands.push(("animation.set".to_owned(), json!({"effect":entry["id"],"class":class})));
    }
    for entry in entries("tableStyles") {
        commands.push(("table.style".to_owned(), json!({"style":entry["name"]})));
    }
    commands
}

/// The commands written out in Swift and Kotlin, with the values those lines produce. A Swift `Double` and a Kotlin
/// `toDouble()` arrive as `3.0`; a Kotlin `Int` or `Long` as `3`; `optLong` of a missing id as `0`.
fn written_commands(deck: &Deck) -> Vec<(String, Value)> {
    // The objects the editor lists: the slide's, or the master's while it is open.
    let slide = deck.fork().unwrap().inspect().unwrap()["slide"].clone();
    let shapes: Vec<Value> = slide["shapes"].as_array().unwrap().iter().map(|shape| shape["id"].clone()).collect();
    let selected = deck.session.doc().unwrap().selection.shapes.iter().map(|id| json!(id.0)).collect::<Vec<_>>();
    let mut commands: Vec<(String, Value)> = Vec::new();
    let mut add = |id: &str, params: Value| commands.push((id.to_owned(), params));
    // The rails, the sorter and the outline.
    for index in [0.0, 1.0, 2.0] {
        add("slide.go", json!({"index":index}));
        add("slide.go", json!({"index":index as u64}));
        add("slide.move", json!({"to":index}));
        add("slide.move", json!({"from":index,"to":(index + 1.0) % 3.0}));
        add("slide.move", json!({"from":index as u64,"to":((index + 1.0) % 3.0) as u64}));
        add("slide.new", json!({"at":index + 1.0}));
        add("slide.new", json!({"at":index as u64 + 1}));
        add("view.slideMaster", json!({"master":0,"layout":index}));
        add("comment.resolve", json!({"index":index,"resolved":true}));
        add("comment.resolve", json!({"index":index as u64,"resolved":false}));
        add("comment.delete", json!({"index":index}));
        add("transition.timing", json!({"index":index,"after":2500.0,"onClick":true}));
        add("transition.timing", json!({"index":index as u64,"after":0,"onClick":true}));
    }
    for id in ["slide.duplicate", "slide.hide", "slide.delete", "view.closeMaster", "text.exit"] {
        add(id, json!({}));
    }
    add("view.slideMaster", json!({"master":0}));
    add("view.slideMaster", json!({"master":0.0}));
    add("slide.selectSlides", json!({"ids":[]}));
    let slides = deck.query("document.inspect", &json!({})).unwrap()["slides"]
        .as_array()
        .unwrap()
        .iter()
        .map(|slide| slide["id"].clone())
        .collect::<Vec<_>>();
    add("slide.selectSlides", json!({"ids":slides}));
    add("slide.selectSlides", json!({"ids":[slides[0]]}));
    for text in ["", "Speaker notes\nwith two lines"] {
        add("slide.notes", json!({"text":text}));
    }
    // The canvas, the selection pane and the menus.
    add("edit.select", json!({"ids":[],"toggle":false}));
    add("edit.select", json!({"ids":selected,"toggle":false}));
    for shape in &shapes {
        add("edit.select", json!({"ids":[shape]}));
        add("edit.select", json!({"ids":[shape],"toggle":true}));
        add("edit.select", json!({"ids":[shape],"toggle":false}));
        add("shape.visible", json!({"id":shape,"visible":false}));
        add("shape.visible", json!({"id":shape,"visible":true}));
        add("media.gifPlay", json!({"id":shape}));
    }
    add("media.gifPlay", json!({"id":0}));
    for id in [
        "edit.cut",
        "edit.copy",
        "edit.paste",
        "edit.pasteText",
        "edit.duplicate",
        "edit.delete",
        "edit.undo",
        "edit.redo",
        "edit.selectAll",
        "arrange.bringToFront",
        "arrange.bringForward",
        "arrange.sendBackward",
        "arrange.sendToBack",
        "arrange.group",
        "arrange.ungroup",
        "format.painter",
        "format.painterApply",
        "animation.painter",
        "animation.painterApply",
    ] {
        add(id, json!({}));
    }
    add("edit.pasteText", json!({"text":"Pasted from another app\nsecond line"}));
    add("edit.pasteText", json!({"text":""}));
    for (dx, dy) in [(-1.0, 0.0), (1.0, 0.0), (0.0, -1.0), (0.0, 1.0), (-10.0, 0.0), (0.0, 10.0)] {
        add("arrange.nudge", json!({"dx":dx,"dy":dy}));
        add("arrange.nudge", json!({"dx":dx as i64,"dy":dy as i64}));
    }
    // The ribbon, the Aa sheet and the keyboard bar.
    for id in ["format.bold", "format.italic", "format.underline", "format.strikethrough", "format.bullets", "format.numbering"] {
        add(id, json!({}));
        add(id, json!({"on":true}));
        add(id, json!({"on":false}));
    }
    for family in ["Liberation Sans", "Helvetica Neue", "Hiragino Sans", ""] {
        add("format.font", json!({"family":family}));
    }
    for size in [8, 9, 10, 11, 12, 14, 16, 18, 20, 24, 28, 32, 36, 40, 44, 48, 54, 60, 66, 72, 80, 88, 96] {
        add("format.size", json!({"size":size}));
        add("format.size", json!({"size":f64::from(size)}));
    }
    for lines in [1.0, 1.15, 1.5, 2.0, 2.5, 3.0] {
        add("format.lineSpacing", json!({"lines":lines}));
    }
    for id in ["format.color", "format.highlight", "shape.fill", "shape.line", "table.cellFill", "design.background"] {
        for hex in ["000000", "FFFFFF", "C26742", "FFFF00", "E8F1EA"] {
            add(id, json!({"color":format!("#{hex}")}));
        }
    }
    add("format.color", json!({"color":"tx1"}));
    add("format.highlight", json!({}));
    for id in ["shape.fill", "shape.line", "table.cellFill"] {
        add(id, json!({"none":true}));
    }
    add("design.background", json!({"reset":true}));
    for (rows, cols) in [(1, 1), (3, 3), (8, 10)] {
        add("insert.table", json!({"rows":rows,"cols":cols}));
        add("insert.table", json!({"rows":f64::from(rows),"cols":f64::from(cols)}));
    }
    add("insert.textBox", json!({"text":"Typed in the sheet","rect":[240.0,246.0,480.0,48.0]}));
    add("insert.textBox", json!({"text":"","rect":[240.5,246.25,480.0,48.0]}));
    // The table editor.
    for (row, col) in [(0.0, 0.0), (1.0, 2.0), (2.0, 2.0)] {
        add("table.merge", json!({"from":[0.0,0.0],"to":[row,col]}));
        add("table.selectCells", json!({"from":[0,0],"to":[row as u64,col as u64]}));
        add("table.selectCells", json!({"from":[row,col],"to":[row,col]}));
        add("table.split", json!({"cell":[row,col]}));
        for id in ["table.insertRowAbove", "table.insertRowBelow", "table.deleteRow"] {
            add(id, json!({"row":row}));
            add(id, json!({"row":row as u64}));
        }
        for id in ["table.insertColumnLeft", "table.insertColumnRight", "table.deleteColumn"] {
            add(id, json!({"col":col}));
            add(id, json!({"col":col as u64}));
        }
    }
    // Ask Senko placing a picture it made.
    add(
        "insert.picture",
        json!({"name":"made.png","data":deckcraft_engine::cmd::base64_encode(&png([1, 2, 3, 255])),"rect":[100.0,100.0,320.0,180.0]}),
    );
    add("insert.picture", json!({"name":"made.png","data":deckcraft_engine::cmd::base64_encode(&png([1, 2, 3, 255]))}));
    // Find and Replace, the icon and variant galleries, the review of a compared presentation and a photo album.
    add("text.replace", json!({"text":"One","with":"Uno","matchCase":false,"wholeWords":false}));
    add(
        "text.replace",
        json!({"text":"One","with":"Uno","matchCase":true,"wholeWords":true,"at":{"slide":2,"shape":shapes.first(),"cell":null,"para":0,"start":0,"end":3}}),
    );
    add("insert.icon", json!({"name":"star"}));
    add("insert.icon", json!({"name":"arrow-right","rect":[380.5,210.25,120.0,120.0]}));
    for index in 0..4 {
        add("design.variant", json!({"index":index}));
    }
    for id in ["review.accept", "review.reject"] {
        add(id, json!({"index":0}));
        add(id, json!({"all":true}));
    }
    add("review.endCompare", json!({}));
    let photo = deckcraft_engine::cmd::base64_encode(&png([20, 40, 60, 255]));
    add(
        "insert.photoAlbum",
        json!({"pictures":[{"name":"one.png","data":photo},{"name":"two.png","data":photo}],"layout":"2title","frame":"rounded","captions":true,"grayscale":false}),
    );
    // The ribbon's tools and the keys, as the shared cases pin them.
    let ribbon: Value = serde_json::from_str(RIBBON).unwrap();
    for tool in ribbon["tools"].as_object().unwrap().values() {
        for id in tool["commands"].as_array().unwrap() {
            add(id.as_str().unwrap(), json!({}));
        }
    }
    let shortcuts: Value = serde_json::from_str(SHORTCUTS).unwrap();
    for case in shortcuts["perform"].as_array().unwrap() {
        if let Some(id) = case["expect"]["run"].as_str() {
            add(id, case["expect"]["params"].clone());
        }
    }
    commands
}

/// What a form may be told when a person typed a number or a text the presentation cannot take. The engine used
/// to take each of these and do something else: round nothing, use its default, clamp, or store the word.
const TYPED_WRONG: [&str; 14] = [
    "must be a whole number",
    "There is no slide ",
    "There is no slide master ",
    "That slide master has no layout ",
    "counted from 0; there is no ",
    "is one of the theme's ",
    "A table needs at least one row and one column.",
    "Write the comment in `text`.",
    " has no shape adjustments.",
    " transition has no option",
    "This slide has no transition yet.",
    "There is no custom show named ",
    "`from` and `to` are the first and last slide to show",
    " has no adjustment ",
];

/// The forms that are refused when sent exactly as they open, and what they are told.
const OPENS_EMPTY: [(&str, &str); 4] = [
    // The comment's text opens blank; the engine stored a comment with no words.
    ("comment.add", "Write the comment in `text`."),
    ("comment.reply", "Write the comment in `text`."),
    // Opens on adjustment 0 for any selection; the engine stored one on a shape that has none.
    ("shape.adjust", " has no shape adjustments."),
    // The show's name opens blank; the engine deleted nothing and said nothing.
    ("show.customShow", "There is no custom show named ``."),
];

/// Every command the editors can send, in every state they send it from, is taken as the engine alone takes it.
/// What differs is listed: a typed value that cannot apply is now refused with one of [`TYPED_WRONG`], three forms
/// are refused when sent blank ([`OPENS_EMPTY`]), and three forms now do what the person chose (`transition.set` with
/// the last transition's option left in the field, `show.setup` with one end of the range changed, `smartArt.setNodes`
/// with a sub-point indented by two spaces).
#[test]
fn what_the_editors_send_is_still_taken() {
    let states = states();
    let mut total = 0;
    let mut taken: std::collections::BTreeSet<String> = Default::default();
    let mut problems = Vec::new();
    for (state, deck) in &states {
        let mut commands = form_commands(deck);
        if ["nothing selected", "a shape", "a table", "the master"].contains(state) {
            commands.extend(gallery_commands(deck).into_iter().map(|(id, params)| (Source::Gallery, id, params)));
        }
        commands.extend(written_commands(deck).into_iter().map(|(id, params)| (Source::Written, id, params)));
        for (source, id, mut params) in commands {
            on_the_wire(&mut params);
            total += 1;
            let (verdict, error, ok) = compare(deck, &id, &params);
            if ok {
                taken.insert(id.clone());
            }
            let expected = match (verdict, source) {
                (Verdict::Same | Verdict::NowWorks, _) => true,
                (Verdict::Differs, Source::Picked | Source::Typed | Source::Opened) => {
                    ["transition.set", "show.setup", "smartArt.setNodes"].contains(&id.as_str())
                }
                (Verdict::Lost | Verdict::NoLongerQuiet, Source::Typed) => TYPED_WRONG.iter().any(|message| error.contains(message)),
                (Verdict::Lost | Verdict::NoLongerQuiet, Source::Opened) => {
                    OPENS_EMPTY.iter().any(|(form, message)| *form == id && error.contains(message))
                }
                _ => false,
            };
            if !expected {
                problems.push(format!("{verdict:?} {source:?} [{state}] {id} {params}: {error}"));
            }
        }
    }
    assert!(problems.is_empty(), "{} of {total} commands changed:\n{}", problems.len(), problems.join("\n"));
    assert!(total > 30_000, "{total} commands");
    // Every form is taken from some state: none of them is refused wherever it is opened.
    let controls = catalog(&states[0].1)["controls"].clone();
    let never: Vec<&str> =
        controls.as_array().unwrap().iter().filter_map(|control| control["id"].as_str()).filter(|id| !taken.contains(*id)).collect();
    assert!(never.is_empty(), "never taken: {never:?}");
}

fn state(name: &str) -> Deck {
    states().into_iter().find(|(state, _)| *state == name).unwrap().1
}

fn selected(deck: &Deck) -> Value {
    deck.query("shape.inspect", &json!({})).unwrap()
}

/// The values the editors' sliders, steppers and pickers produce reach the presentation as they are.
#[test]
fn fractions_and_picked_colours_arrive_as_they_were_set() {
    let mut deck = state("a shape");
    run(&mut deck, "format.size", json!({"size":13.5}));
    run(&mut deck, "format.lineSpacing", json!({"lines":1.15}));
    let format = deck.query("format.state", &json!({})).unwrap();
    assert_eq!(format["size"], 13.5);
    assert_eq!(selected(&deck)["shape"]["text"]["paragraphs"][0]["props"]["lineSpacing"], json!({"kind":"pct","v":1.15}), "{format}");
    run(&mut deck, "shape.line", json!({"width":0.75,"color":"#c26742"}));
    run(&mut deck, "shape.rotate", json!({"deg":12.5}));
    run(&mut deck, "shape.fill", json!({"_nativeForm":true,"color":"#C2674280"}));
    run(&mut deck, "arrange.nudge", json!({"dx":-1,"dy":0.5}));
    let shape = selected(&deck);
    assert_eq!(shape["shape"]["line"]["width"], 0.75, "{shape}");
    assert_eq!(shape["shape"]["xfrm"]["rot"], 12.5);
    assert_eq!(shape["shape"]["xfrm"]["x"], 39.0);
    assert_eq!(shape["shape"]["xfrm"]["y"], 40.5);
    assert_eq!(shape["shape"]["fill"]["color"]["base"]["rgb"], json!({"r":194,"g":103,"b":66,"a":128}));
    assert_eq!(shape["shape"]["line"]["fill"]["color"]["base"]["rgb"], json!({"r":194,"g":103,"b":66,"a":255}));
    for color in ["tx1", "bg2", "accent6", "#c26742", "#C26742FF"] {
        run(&mut deck, "format.color", json!({"color":color}));
        run(&mut deck, "shape.fill", json!({"color":color}));
    }
    run(&mut deck, "shape.fill", json!({"transparency":0.35}));
    run(&mut deck, "shape.fill", json!({"none":true}));
    let mut deck = state("a picture");
    run(&mut deck, "picture.crop", json!({"left":0.125,"top":0.25}));
    run(&mut deck, "picture.adjust", json!({"brightness":0.15,"contrast":-0.2}));
    let picture = selected(&deck);
    assert_eq!(picture["shape"]["kind"]["fill"]["crop"], json!([0.125, 0.25, 0.0, 0.0]));
    assert_eq!(picture["shape"]["kind"]["fill"]["adjust"]["brightness"], 0.15);
}

/// A key or a menu entry sent for whatever is selected stays as quiet as it was when there is nothing for it to do.
#[test]
fn a_command_with_nothing_to_do_on_the_selection_stays_quiet() {
    for (name, id, params) in [
        ("a shape", "arrange.ungroup", json!({})),
        ("a shape", "picture.reset", json!({})),
        ("a shape", "picture.crop", json!({})),
        ("a shape", "picture.adjust", json!({})),
        ("a table", "media.options", json!({})),
        ("a picture", "media.posterFrame", json!({"ms":0})),
        ("the first slide", "transition.options", json!({"option":""})),
    ] {
        let deck = state(name);
        let after = checked(&deck, id, &params).unwrap_or_else(|error| panic!("{id} on {name}: {error}"));
        assert!(same(&after, &unchecked(&deck, id, &params).unwrap()), "{id} on {name}");
    }
    // Named, the same objects are still refused: the caller asked for one object in particular.
    let deck = state("a shape");
    let shape = deck.session.doc().unwrap().selection.shapes[0].0;
    assert_eq!(checked(&deck, "arrange.ungroup", &json!({"id":shape})).err().unwrap(), "None of these objects is a group.");
    assert_eq!(checked(&deck, "picture.crop", &json!({"id":shape,"left":0.1})).err().unwrap(), format!("Object {shape} is not a picture."));
}

/// The two forms that used to lose what a person chose.
#[test]
fn a_form_that_sends_part_of_a_choice_gets_the_rest() {
    let mut deck = state("nothing selected");
    let transition = |deck: &Deck| serde_json::to_value(&deck.session.doc().unwrap().doc.slides[2].transition).unwrap();
    assert_eq!(transition(&deck)["kind"], "fade");
    // Transition changed to Push with Fade's option still in the field.
    run(&mut deck, "transition.set", json!({"kind":"push","option":"smoothly","duration":700}));
    assert_eq!(transition(&deck)["kind"], "push");
    assert_eq!(transition(&deck)["option"], "u", "{}", transition(&deck));
    run(&mut deck, "transition.set", json!({"kind":"push","option":"l"}));
    assert_eq!(transition(&deck)["option"], "l");
    let revision = deck.revision();
    let error = deck.execute("transition.set", &json!({"kind":"push","option":"sideways"}), revision).unwrap_err();
    assert_eq!(error, "The push transition has no option \"sideways\". Use one of: u, d, l, r.");
    // Only the last slide of the range changed, then only the first.
    let range = |deck: &Deck| deck.session.doc().unwrap().doc.show.range;
    run(&mut deck, "show.setup", json!({"to":2}));
    assert_eq!(range(&deck), Some((1, 2)));
    run(&mut deck, "show.setup", json!({"from":2}));
    assert_eq!(range(&deck), Some((2, 2)));
    run(&mut deck, "show.setup", json!({"to":3}));
    assert_eq!(range(&deck), Some((2, 3)));
    run(&mut deck, "show.setup", json!({"all":true}));
    run(&mut deck, "show.setup", json!({"from":3}));
    assert_eq!(range(&deck), Some((3, 3)));
    let revision = deck.revision();
    assert!(deck.execute("show.setup", &json!({"from":4}), revision).unwrap_err().contains("slides 1 to 3"));
}

/// The diagram's text form shows a sub-point indented by two spaces, and sends it back the same way.
#[test]
fn a_diagram_keeps_its_levels_through_its_text_form() {
    let mut deck = state("a diagram");
    let nodes = |deck: &Deck| deck.query("smartArt.nodes", &json!({})).unwrap()["nodes"].clone();
    let before = nodes(&deck);
    assert_eq!(before[1], json!({"level":1,"text":"Draft"}));
    let shown = deck.query("ui.formValues", &json!({"id":"smartArt.setNodes"})).unwrap()["lines"].as_str().unwrap().to_owned();
    assert_eq!(shown, "Plan\n  Draft\nBuild\nShip");
    run(&mut deck, "smartArt.setNodes", json!({"lines":shown.lines().collect::<Vec<_>>()}));
    assert_eq!(nodes(&deck), before);
    run(&mut deck, "smartArt.setNodes", json!({"lines":["Plan","  Draft","    Sketch","\tReview","Ship"]}));
    let levels: Vec<u64> = nodes(&deck).as_array().unwrap().iter().map(|node| node["level"].as_u64().unwrap()).collect();
    assert_eq!(levels, [0, 1, 2, 1, 0]);
    // The shapes a form lists for Promote, Demote and Remove are numbered as the commands count them.
    let listed = catalog(&deck)["galleries"]["diagramNodes"].clone();
    assert_eq!(listed[2], json!({"name":2,"label":"    3. Sketch"}));
    run(&mut deck, "smartArt.promote", json!({"index":2}));
    assert_eq!(nodes(&deck)[2]["level"], 1);
}

/// What a form offers from a fixed list is what the engine has: its icons, picture styles, recolors, text transforms
/// and diagram layouts.
#[test]
fn every_fixed_choice_of_the_new_forms_is_one_the_engine_has() {
    let deck = state("nothing selected");
    let controls = catalog(&deck)["controls"].clone();
    let offered = |id: &str, key: &str| -> Vec<String> {
        let control = controls.as_array().unwrap().iter().find(|control| control["id"] == id).unwrap();
        let field = control["fields"].as_array().unwrap().iter().find(|field| field["key"] == key).unwrap();
        field["options"].as_array().unwrap().iter().map(|option| option.as_str().unwrap().to_owned()).collect()
    };
    let listed = |query: &str, key: &str| -> Vec<String> {
        deck.query(query, &json!({})).unwrap().as_array().unwrap().iter().map(|entry| entry[key].as_str().unwrap().to_owned()).collect()
    };
    assert_eq!(offered("insert.icon", "name"), listed("ui.icons", "name"));
    assert_eq!(offered("picture.style", "style")[1..], listed("picture.styles", "id"));
    assert_eq!(offered("picture.recolor", "preset"), listed("picture.recolors", "id"));
    let warps: Vec<&str> = deckcraft_engine::geom::warp::CATALOG.iter().map(|preset| preset.id).collect();
    assert_eq!(offered("format.textWarp", "preset")[1..], warps);
    let layouts: Vec<&str> = deckcraft_engine::cmd::smartart::LAYOUTS.iter().map(|layout| layout.0).collect();
    assert_eq!(offered("smartArt.layout", "kind"), layouts);
    assert_eq!(offered("smartArt.fromText", "kind"), layouts);
    let ideas = offered("design.applyIdea", "id");
    let text = state("a title and its text");
    let for_text = catalog(&text)["galleries"]["designIdeas"].clone();
    assert!(!for_text.as_array().unwrap().is_empty());
    assert!(for_text.as_array().unwrap().iter().all(|idea| ideas.contains(&idea.as_str().unwrap().to_owned())), "{for_text}");
    let effects = deck.query("design.themes", &json!({})).unwrap()["effectSchemes"].clone();
    assert_eq!(json!(offered("design.effects", "name")), effects);
    // Every icon has an outline the editors can draw: moves, lines and curves in a 24 by 24 box.
    for icon in deck.query("ui.icons", &json!({})).unwrap().as_array().unwrap() {
        let path = icon["path"].as_str().unwrap();
        assert!(path.starts_with("M "), "{icon}");
        let numbers = path.split(' ').filter_map(|part| part.parse::<f64>().ok());
        assert!(numbers.clone().count() >= 4 && numbers.clone().all(|n| (-1.0..=25.0).contains(&n)), "{icon}");
    }
}

/// The entries the editors grey out, with the reason they show, are the ones the engine would refuse.
#[test]
fn a_command_with_nowhere_to_apply_says_why() {
    let reason = |deck: &Deck, id: &str| {
        let commands = deck.commands();
        let command = commands.as_array().unwrap().iter().find(|command| command["id"] == id).unwrap().clone();
        (command["enabled"] == true, command["disabled_reason"].as_str().unwrap_or("").to_owned())
    };
    let master = state("the master");
    assert_eq!(reason(&master, "master.insertPlaceholder"), (false, "Open one of the master's layouts to add a placeholder.".to_owned()));
    assert!(checked(&master, "master.insertPlaceholder", &json!({"kind":"content"})).is_err());
    let layout = state("a layout of its own");
    assert!(reason(&layout, "master.insertPlaceholder").0);
    checked(&layout, "master.insertPlaceholder", &json!({"kind":"content"})).unwrap();
    let shape = state("a shape");
    assert_eq!(reason(&shape, "smartArt.layout"), (false, "Select a SmartArt graphic.".to_owned()));
    assert!(checked(&shape, "smartArt.layout", &json!({"kind":"cycle"})).is_err());
    assert!(reason(&shape, "smartArt.fromText").0);
    let diagram = state("a diagram");
    assert!(reason(&diagram, "smartArt.layout").0);
    assert_eq!(reason(&shape, "guide.delete").1, "Add a guide first.");
    assert!(reason(&state("guides"), "guide.delete").0);
    assert_eq!(reason(&shape, "design.applyIdea").1, "Design ideas need a slide with a title and a picture or some text.");
    assert!(reason(&state("a title and its text"), "design.applyIdea").0);
}

/// Find lists each match with its slide's number and the words around it; Replace changes one match or all of them.
#[test]
fn find_lists_matches_with_their_surroundings() {
    let mut deck = state("nothing selected");
    run(&mut deck, "slide.notes", json!({"text":"Say One here"}));
    let found = deck.query("ui.find", &json!({"text":"one"})).unwrap();
    let found = found.as_array().unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    assert_eq!((found[0]["number"].clone(), found[0]["match"].clone(), found[0]["notes"].clone()), (json!(3), json!("One"), json!(false)));
    assert_eq!(
        (found[1]["before"].clone(), found[1]["after"].clone(), found[1]["notes"].clone()),
        (json!("Say "), json!(" here"), json!(true))
    );
    assert_eq!(deck.query("ui.find", &json!({"text":"one","matchCase":true})).unwrap(), json!([]));
    assert_eq!(deck.query("ui.find", &json!({"text":""})).unwrap(), json!([]));
    let at =
        json!({"slide":found[0]["slide"],"shape":found[0]["shape"],"cell":null,"para":0,"start":found[0]["start"],"end":found[0]["end"]});
    assert_eq!(run(&mut deck, "text.replace", json!({"text":"one","with":"Uno","at":at}))["replaced"], 1);
    assert_eq!(deck.query("ui.find", &json!({"text":"one"})).unwrap().as_array().unwrap().len(), 1);
    assert_eq!(run(&mut deck, "text.replace", json!({"text":"one","with":"Uno"}))["replaced"], 1);
    assert_eq!(deck.query("ui.find", &json!({"text":"uno"})).unwrap().as_array().unwrap().len(), 2);
}

/// Another presentation comes in as the bytes of a picked file: its slides, a comparison with it, or its theme.
#[test]
fn another_presentation_is_taken_as_a_picked_file() {
    let mut other = Deck::create(&json!({"title":"Other"})).unwrap();
    run(&mut other, "slide.new", json!({"layout":"titleAndContent","title":"Borrowed"}));
    let file = other.export("pptx", &json!({})).unwrap();
    let mut deck = state("nothing selected");
    let slides = |deck: &Deck| deck.query("document.inspect", &json!({})).unwrap()["slides"].as_array().unwrap().len();
    let listed = deck.query("slide.reuseList", &json!({"name":"other.pptx","data":deckcraft_engine::cmd::base64_encode(&file)})).unwrap();
    assert_eq!(listed["slides"][1]["title"], "Borrowed");
    let revision = deck.revision();
    deck.import_media(&json!({"id":"slide.reuse","name":"other.pptx","params":{"slides":[1],"keepFormatting":true}}), &file, revision)
        .unwrap();
    assert_eq!(slides(&deck), 4);
    run(&mut deck, "edit.undo", json!({}));
    assert_eq!(slides(&deck), 3);
    let revision = deck.revision();
    deck.import_media(&json!({"id":"review.compare","name":"other.pptx"}), &file, revision).unwrap();
    let changes = deck.query("review.revisions", &json!({})).unwrap()["changes"].as_array().unwrap().len();
    assert!(changes > 0);
    run(&mut deck, "review.reject", json!({"index":0}));
    assert_eq!(deck.query("review.revisions", &json!({})).unwrap()["changes"].as_array().unwrap().len(), changes - 1);
    run(&mut deck, "review.endCompare", json!({}));
    let revision = deck.revision();
    deck.import_media(&json!({"id":"design.browseTheme","name":"other.pptx"}), &file, revision).unwrap();
    // A file that is not a presentation, a host path among the choices and a stale revision are all refused.
    let revision = deck.revision();
    assert!(deck.import_media(&json!({"id":"slide.reuse","name":"x.pptx"}), b"not a presentation", revision).is_err());
    let named = json!({"id":"slide.reuse","name":"x.pptx","params":{"path":"/etc/hosts"}});
    assert_eq!(deck.import_media(&named, &file, revision).unwrap_err(), "Import media through the native file picker.");
    assert!(deck.import_media(&json!({"id":"slide.reuse","name":"other.pptx"}), &file, revision + 1).is_err());
    assert!(deck.import_media(&json!({"id":"slide.reuseList","name":"other.pptx"}), &file, revision).is_err());
    assert_eq!(deck.revision(), revision);
}

/// The guides a presentation keeps are part of what the editors are told, so they can draw them.
#[test]
fn guides_are_listed_for_the_editors() {
    let mut deck = state("guides");
    assert_eq!(deck.inspect().unwrap()["document"]["guides"], json!([{"vertical":true,"pos":480.0},{"vertical":false,"pos":120.0}]));
    assert_eq!(catalog(&deck)["galleries"]["guides"], json!([{"name":0,"label":"1: x 480"},{"name":1,"label":"2: y 120"}]));
    run(&mut deck, "guide.move", json!({"index":1,"pos":90.5}));
    run(&mut deck, "guide.delete", json!({"index":0}));
    assert_eq!(catalog(&deck)["galleries"]["guides"], json!([{"name":0,"label":"1: y 90.5"}]));
}

/// The rails, the review list and the table editor name slides, comments, rows and columns by number.
#[test]
fn the_numbers_the_editors_write_pick_what_they_name() {
    let mut deck = state("nothing selected");
    let slides = |deck: &Deck| deck.fork().unwrap().inspect().unwrap()["document"]["slides"].clone();
    let at = |deck: &Deck| deck.session.doc().unwrap().selection.slide;
    let third = slides(&deck)[2]["id"].clone();
    run(&mut deck, "slide.go", json!({"index":1}));
    assert_eq!(at(&deck), 1);
    run(&mut deck, "slide.new", json!({"at":1}));
    assert_eq!((slides(&deck).as_array().unwrap().len(), at(&deck)), (4, 1));
    run(&mut deck, "slide.move", json!({"from":3,"to":0}));
    assert_eq!(slides(&deck)[0]["id"], third);
    run(&mut deck, "slide.go", json!({"index":0}));
    run(&mut deck, "slide.move", json!({"to":3}));
    assert_eq!(slides(&deck)[3]["id"], third);
    let ops = [json!({"index":1,"after":2500,"onClick":true}), json!({"index":3,"after":0,"onClick":true})];
    for params in ops {
        run(&mut deck, "transition.timing", params);
    }
    let timing = |deck: &Deck, index: usize| serde_json::to_value(&deck.session.doc().unwrap().doc.slides[index].transition).unwrap();
    assert_eq!(timing(&deck, 1)["advanceAfterMs"], 2500, "{}", timing(&deck, 1));
    assert_eq!(timing(&deck, 3)["advanceAfterMs"], 0, "{}", timing(&deck, 3));
    run(&mut deck, "comment.resolve", json!({"index":0,"resolved":true}));
    assert_eq!(deck.query("comment.list", &json!({})).unwrap()[0]["resolved"], true);
    run(&mut deck, "comment.delete", json!({"index":0}));
    assert_eq!(deck.query("comment.list", &json!({})).unwrap(), json!([]));

    let mut deck = state("a table");
    let table = |deck: &Deck| deck.query("ui.table", &json!({})).unwrap();
    run(&mut deck, "table.insertRowAbove", json!({"row":0}));
    run(&mut deck, "table.insertColumnRight", json!({"col":2}));
    assert_eq!((table(&deck)["rows"].as_array().unwrap().len(), table(&deck)["columns"].as_array().unwrap().len()), (4, 4));
    run(&mut deck, "table.deleteRow", json!({"row":3}));
    run(&mut deck, "table.merge", json!({"from":[0,0],"to":[1,1]}));
    assert_eq!(table(&deck)["rows"][0]["cells"][0]["colSpan"], 2);
    run(&mut deck, "table.split", json!({"cell":[0,0]}));
    assert_eq!(table(&deck)["rows"][0]["cells"][0]["colSpan"], 1);

    let mut deck = state("a shape");
    let shapes = |deck: &Deck| deck.session.doc().unwrap().selection.shapes.iter().map(|id| id.0).collect::<Vec<_>>();
    let first = shapes(&deck)[0];
    let other = deck.query("slide.inspect", &json!({})).unwrap()["shapes"][1]["id"].as_u64().unwrap() as u32;
    run(&mut deck, "edit.select", json!({"ids":[other],"toggle":true}));
    assert_eq!(shapes(&deck), [first, other]);
    run(&mut deck, "shape.visible", json!({"id":other,"visible":false}));
    assert_eq!(deck.query("shape.inspect", &json!({"id":other})).unwrap()["shape"]["hidden"], true);
    run(&mut deck, "edit.select", json!({"ids":[],"toggle":false}));
    assert_eq!(shapes(&deck), [] as [u32; 0]);
}
