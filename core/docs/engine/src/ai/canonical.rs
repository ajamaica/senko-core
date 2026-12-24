//! Senko's canonical JSON of WordCraft blocks: `senko-docs read --format json`, the Markdown
//! import cases and Draft's preview. Unset fields are left out, and only the properties the agent
//! and Markdown know are written:
//!
//! ```text
//! paragraph {"type":"paragraph", "style"?, "align"?, "indent"?, "list"?: {"numId","level","kind"}, "inlines"?}
//! run       {"type":"run", "text", "props"?: {"bold"?, "italic"?, "strike"?, "underline"?, "vertAlign"?,
//!           "font"?, "size"?, "color"?, "highlight"?, "link"?}}
//! image     {"type":"image", "width", "height", "alt"?}
//! object    {"type":"object", "label"}
//! table     {"type":"table", "columns": [twips], "rows": [{"cells": [{"blocks": [block]}]}]}
//! ```
//!
//! `align` is `left`, `center`, `right`, `justify` or `distribute`; `indent` the left indent in
//! points; `size` half-points; `color` `RRGGBB` or `auto`; `underline` and `highlight` their OOXML
//! names; `link` a hyperlink's target (`#NAME` for a bookmark). Run text is WordCraft's: a tab is U+0009, a line break U+000A, a page break U+000C.
//! Markers without a label are left out, and so is text deleted with tracked changes.
use serde_json::{Map, Value, json};
use wordcraft_doc::props::{Underline, VertAlign};
use wordcraft_doc::{Align, Block, CharProps, Document, InlineObject, Paragraph, Table, TextColor};

use super::{MAX_DEPTH, Piece, labels, list_info, pieces};

pub fn block(doc: &Document, block: &Block) -> Value {
    block_at(doc, block, 0)
}

fn block_at(doc: &Document, block: &Block, depth: usize) -> Value {
    match block {
        Block::Para(p) => paragraph(doc, p),
        Block::Table(t) => table(doc, t, depth),
    }
}

pub fn paragraph(doc: &Document, p: &Paragraph) -> Value {
    let mut o = Map::new();
    o.insert("type".into(), json!("paragraph"));
    if let Some(style) = &p.props.style {
        o.insert("style".into(), json!(style));
    }
    if let Some(align) = p.props.align {
        o.insert("align".into(), json!(align_name(align)));
    }
    if let Some(indent) = p.props.indent_left {
        o.insert("indent".into(), json!(indent));
    }
    if let Some(list) = list_info(doc, p) {
        o.insert("list".into(), json!({"numId": list.num, "level": list.level, "kind": if list.bullet { "bullet" } else { "number" }}));
    }
    let inlines = inlines(p);
    if !inlines.is_empty() {
        o.insert("inlines".into(), Value::Array(inlines));
    }
    Value::Object(o)
}

fn align_name(align: Align) -> &'static str {
    match align {
        Align::Left => "left",
        Align::Center => "center",
        Align::Right => "right",
        Align::Justify => "justify",
        Align::Distribute => "distribute",
    }
}

pub fn inlines(p: &Paragraph) -> Vec<Value> {
    let mut out = Vec::new();
    for piece in pieces(p) {
        match piece {
            Piece::Text(_, props) | Piece::Object(_, props) if props.del.is_some() => {}
            Piece::Text(text, props) => out.push(run(text, props)),
            Piece::Object(InlineObject::Image { w, h, alt, .. }, _) => {
                let mut o = json!({"type": "image", "width": w, "height": h});
                if !alt.is_empty() {
                    o["alt"] = json!(alt);
                }
                out.push(o);
            }
            Piece::Object(o, _) => {
                if let Some(label) = labels::object(o) {
                    out.push(json!({"type": "object", "label": label}));
                }
            }
        }
    }
    out
}

pub fn run(text: &str, props: &CharProps) -> Value {
    let mut o = json!({"type": "run", "text": text});
    let props = run_props(props);
    if !props.is_empty() {
        o["props"] = Value::Object(props);
    }
    o
}

pub fn run_props(c: &CharProps) -> Map<String, Value> {
    let mut o = Map::new();
    if let Some(v) = c.bold {
        o.insert("bold".into(), json!(v));
    }
    if let Some(v) = c.italic {
        o.insert("italic".into(), json!(v));
    }
    if let Some(v) = c.strike {
        o.insert("strike".into(), json!(v));
    }
    if let Some(v) = c.underline {
        o.insert("underline".into(), json!(v.ooxml()));
    }
    if let Some(v) = c.vert_align {
        let name = match v {
            VertAlign::Baseline => "baseline",
            VertAlign::Superscript => "superscript",
            VertAlign::Subscript => "subscript",
        };
        o.insert("vertAlign".into(), json!(name));
    }
    // A symbol is shown in its own font, whatever the run's.
    if let Some(v) = super::symbols::font(c) {
        o.insert("font".into(), json!(v));
    }
    if let Some(v) = c.size {
        o.insert("size".into(), json!(half_points(v)));
    }
    if let Some(v) = c.color {
        o.insert(
            "color".into(),
            json!(match v {
                TextColor::Auto => "auto".to_string(),
                TextColor::Rgb(rgb) => rgb.hex(),
            }),
        );
    }
    if let Some(v) = c.highlight {
        o.insert("highlight".into(), json!(v.ooxml()));
    }
    if let Some(v) = &c.link {
        o.insert("link".into(), json!(v));
    }
    o
}

/// Points to whole half-points.
pub fn half_points(points: f32) -> i64 {
    (f64::from(points) * 2.0).round() as i64
}

/// Canonical run properties back to WordCraft's (Draft's inline base, the import cases).
pub fn char_props(v: &Value) -> CharProps {
    let mut c =
        CharProps { bold: v["bold"].as_bool(), italic: v["italic"].as_bool(), strike: v["strike"].as_bool(), ..CharProps::default() };
    c.underline = v["underline"].as_str().map(Underline::from_ooxml);
    c.font = v["font"].as_str().map(str::to_string);
    c.size = v["size"].as_i64().map(|n| n as f32 / 2.0);
    c.color = v["color"]
        .as_str()
        .and_then(|s| if s == "auto" { Some(TextColor::Auto) } else { wordcraft_doc::Rgb::parse(s).map(TextColor::Rgb) });
    c.highlight = v["highlight"].as_str().map(wordcraft_doc::props::Highlight::from_ooxml);
    c.link = v["link"].as_str().map(str::to_string);
    c.vert_align = match v["vertAlign"].as_str() {
        Some("superscript") => Some(VertAlign::Superscript),
        Some("subscript") => Some(VertAlign::Subscript),
        Some("baseline") => Some(VertAlign::Baseline),
        _ => None,
    };
    c
}

fn table(doc: &Document, t: &Table, depth: usize) -> Value {
    let columns: Vec<i64> = t.grid.iter().map(|w| (f64::from(*w) * 20.0).round() as i64).collect();
    let rows: Vec<Value> = t
        .rows
        .iter()
        .map(|row| {
            let cells: Vec<Value> = row
                .cells
                .iter()
                .map(|cell| {
                    let blocks: Vec<Value> =
                        if depth < MAX_DEPTH { cell.blocks.iter().map(|b| block_at(doc, b, depth + 1)).collect() } else { Vec::new() };
                    json!({"blocks": blocks})
                })
                .collect();
            json!({"cells": cells})
        })
        .collect();
    json!({"type": "table", "columns": columns, "rows": rows})
}
