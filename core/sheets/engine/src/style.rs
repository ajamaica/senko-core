//! A cell's style as a native grid draws it: font, fill, the four borders and alignment, with
//! colours as `#RRGGBB` and every field that is the workbook default left out. A viewport lists
//! each drawn style once, in a table its cells point into.
//!
//! - Theme colours and tints resolve against the workbook's theme with GridCraft's ECMA-376
//!   tint (in HSL, tints to a thousandth); indexed colours were resolved against the file's
//!   palette (or the default one) when it was read. An automatic colour is left out: black text
//!   and borders, no fill.
//! - A pattern fill draws as its foreground colour (its background when the foreground is
//!   automatic); GridCraft reads a gradient as its first stop.
//! - General horizontal alignment is resolved by the cell's kind, as Excel does: numbers right,
//!   booleans and errors centred, everything else left. Left is the default and is left out.
//! - Rotation is in degrees, counterclockwise from -90 to 90; `stacked` is vertical text.
//! - Accounting underlines draw as single and double.
use std::collections::HashMap;

use gridcraft_core::Value;
use gridcraft_model::{BorderLine, BorderStyle, HAlign, Style, StyleId, Theme, Underline, VAlign, Workbook};
use serde_json::{Map, Value as Json, json};

/// The resolved horizontal alignment of a cell, by its kind when the style says General.
fn horizontal(style: &Style, value: &Value) -> HAlign {
    match style.align.h {
        HAlign::General => match value {
            Value::Number(_) => HAlign::Right,
            Value::Bool(_) | Value::Error(_) => HAlign::Center,
            _ => HAlign::Left,
        },
        h => h,
    }
}

fn h_name(h: HAlign) -> Option<&'static str> {
    match h {
        HAlign::General | HAlign::Left => None,
        HAlign::Center => Some("center"),
        HAlign::Right => Some("right"),
        HAlign::Fill => Some("fill"),
        HAlign::Justify => Some("justify"),
        HAlign::CenterAcross => Some("centerContinuous"),
        HAlign::Distributed => Some("distributed"),
    }
}

fn v_name(v: VAlign) -> Option<&'static str> {
    match v {
        VAlign::Bottom => None,
        VAlign::Top => Some("top"),
        VAlign::Center => Some("center"),
        VAlign::Justify => Some("justify"),
        VAlign::Distributed => Some("distributed"),
    }
}

fn border_name(style: BorderStyle) -> Option<&'static str> {
    Some(match style {
        BorderStyle::None => return None,
        BorderStyle::Thin => "thin",
        BorderStyle::Medium => "medium",
        BorderStyle::Thick => "thick",
        BorderStyle::Dashed => "dashed",
        BorderStyle::Dotted => "dotted",
        BorderStyle::Double => "double",
        BorderStyle::Hair => "hair",
        BorderStyle::MediumDashed => "mediumDashed",
        BorderStyle::DashDot => "dashDot",
        BorderStyle::MediumDashDot => "mediumDashDot",
        BorderStyle::DashDotDot => "dashDotDot",
        BorderStyle::MediumDashDotDot => "mediumDashDotDot",
        BorderStyle::SlantDashDot => "slantDashDot",
    })
}

/// The colour a fill draws, if any.
fn fill_color(style: &Style, theme: &Theme) -> Option<String> {
    if style.fill.pattern == gridcraft_model::PatternType::None {
        return None;
    }
    style.fill.fg.hex(theme).or_else(|| style.fill.bg.hex(theme))
}

fn put(map: &mut Map<String, Json>, key: &str, value: Json) {
    map.insert(key.to_string(), value);
}

fn font(style: &Style, base: &gridcraft_model::Font, theme: &Theme) -> Map<String, Json> {
    let f = &style.font;
    let mut out = Map::new();
    if f.name != base.name {
        put(&mut out, "family", json!(f.name));
    }
    if f.size != base.size {
        put(&mut out, "size", json!(f64::from(f.size)));
    }
    if f.bold {
        put(&mut out, "bold", json!(true));
    }
    if f.italic {
        put(&mut out, "italic", json!(true));
    }
    match f.underline {
        Underline::None => {}
        Underline::Single | Underline::SingleAccounting => put(&mut out, "underline", json!("single")),
        Underline::Double | Underline::DoubleAccounting => put(&mut out, "underline", json!("double")),
    }
    if f.strike {
        put(&mut out, "strike", json!(true));
    }
    if let Some(color) = f.color.hex(theme) {
        put(&mut out, "color", json!(color));
    }
    out
}

fn side(line: &BorderLine, theme: &Theme) -> Option<Json> {
    let name = border_name(line.style)?;
    Some(match line.color.hex(theme) {
        Some(hex) => json!({"style": name, "color": hex}),
        None => json!({"style": name}),
    })
}

fn alignment(style: &Style, h: HAlign) -> Map<String, Json> {
    let a = &style.align;
    let mut out = Map::new();
    if let Some(name) = h_name(h) {
        put(&mut out, "h", json!(name));
    }
    if let Some(name) = v_name(a.v) {
        put(&mut out, "v", json!(name));
    }
    if a.wrap {
        put(&mut out, "wrap", json!(true));
    }
    if a.indent > 0 {
        put(&mut out, "indent", json!(a.indent));
    }
    match a.rotation {
        0 => {}
        255 => put(&mut out, "stacked", json!(true)),
        r => put(&mut out, "rotation", json!(r.clamp(-90, 90))),
    }
    if a.shrink {
        put(&mut out, "shrink", json!(true));
    }
    out
}

/// The drawn style of a cell with `style` holding `value`, or `None` when it draws as the
/// default (no table entry).
fn drawn(style: &Style, h: HAlign, wb: &Workbook) -> Option<Json> {
    let theme = &wb.theme;
    let base = &wb.styles.get(StyleId::DEFAULT).font;
    let mut out = Map::new();
    let f = font(style, base, theme);
    if !f.is_empty() {
        put(&mut out, "font", Json::Object(f));
    }
    if let Some(fill) = fill_color(style, theme) {
        put(&mut out, "fill", json!(fill));
    }
    let b = &style.borders;
    let mut borders = Map::new();
    for (key, line) in [("left", &b.left), ("right", &b.right), ("top", &b.top), ("bottom", &b.bottom)] {
        if let Some(drawn) = side(line, theme) {
            put(&mut borders, key, drawn);
        }
    }
    if !borders.is_empty() {
        put(&mut out, "borders", Json::Object(borders));
    }
    let a = alignment(style, h);
    if !a.is_empty() {
        put(&mut out, "align", Json::Object(a));
    }
    (!out.is_empty()).then_some(Json::Object(out))
}

/// Whether an empty cell with this style draws anything: a fill or a border.
pub fn visible_when_empty(style: &Style, theme: &Theme) -> bool {
    let b = &style.borders;
    fill_color(style, theme).is_some() || [b.left, b.right, b.top, b.bottom].iter().any(|l| !l.is_none())
}

/// The per-response style table. Each (style, resolved alignment) is drawn once.
pub struct StyleTable<'a> {
    wb: &'a Workbook,
    seen: HashMap<(StyleId, HAlign), Option<usize>>,
    entries: Vec<Json>,
    /// Drawn style → its index, so two GridCraft styles that draw the same share one entry.
    index: HashMap<String, usize>,
}

impl<'a> StyleTable<'a> {
    pub fn new(wb: &'a Workbook) -> StyleTable<'a> {
        StyleTable { wb, seen: HashMap::new(), entries: Vec::new(), index: HashMap::new() }
    }

    /// The table index of the style `id` on a cell holding `value`, or `None` for the default.
    pub fn index(&mut self, id: StyleId, value: &Value) -> Option<usize> {
        let style = self.wb.styles.get(id);
        let h = horizontal(style, value);
        if let Some(known) = self.seen.get(&(id, h)) {
            return *known;
        }
        let at = drawn(style, h, self.wb).map(|json| {
            let key = json.to_string();
            *self.index.entry(key).or_insert_with(|| {
                self.entries.push(json);
                self.entries.len() - 1
            })
        });
        self.seen.insert((id, h), at);
        at
    }

    pub fn into_json(self) -> Json {
        Json::Array(self.entries)
    }
}
