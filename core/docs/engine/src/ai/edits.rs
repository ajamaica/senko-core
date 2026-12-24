//! The agent's edit operations (SPEC "Agent tool and Draft with Senko" D) over WordCraft's model:
//! parsed from the ops file as the agent wrote it, validated and applied to a copy, all or
//! nothing.
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use wordcraft_doc::numbering::ListKind as WordListKind;
use wordcraft_doc::para::Float;
use wordcraft_doc::props::{Border, BorderStyle, Borders, Highlight, LineSpacing, NumRef, Underline};
use wordcraft_doc::{Align, Block, CharProps, Document, InlineObject, Paragraph, Rgb, StyleKind, TextColor};

use super::import::{self, ListKind, ListRequest, Target};
use super::{ListInfo, MAX_DEPTH, carry, direction, ids, is_table, labels, list_info, markdown, on_twips};
use crate::{Error, ErrorCode, Result};

pub const MAX_OPS: usize = 200;
pub const START: &str = "start";
pub const STALE_MESSAGE: &str = "Document changed, run `senko-docs read` again";
const MAX_IMAGE_BYTES: usize = 20 << 20;
const MAX_ALT_LENGTH: usize = 500;
const UNDERLINES: &[&str] = &["single", "double", "none"];
const HIGHLIGHTS: &[&str] = &[
    "yellow",
    "green",
    "cyan",
    "magenta",
    "blue",
    "red",
    "darkBlue",
    "darkCyan",
    "darkGreen",
    "darkMagenta",
    "darkRed",
    "darkYellow",
    "darkGray",
    "lightGray",
    "black",
    "white",
    "none",
];
const SIZES: std::ops::RangeInclusive<i64> = 2..=3276;
const MAX_FONT_LENGTH: usize = 64;

/// A property in `set_run_props`: left alone, cleared (`null`) or set.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Field<T> {
    #[default]
    Absent,
    Clear,
    Set(T),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct RunPatch {
    pub bold: Field<bool>,
    pub italic: Field<bool>,
    pub strike: Field<bool>,
    pub underline: Field<String>,
    pub font: Field<String>,
    /// Half-points.
    pub size: Field<i64>,
    /// `RRGGBB` (uppercase) or `auto`.
    pub color: Field<String>,
    pub highlight: Field<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ParaPatch {
    pub align: Field<Align>,
    pub space_before: Field<f32>,
    pub space_after: Field<f32>,
    pub line_spacing: Field<f32>,
    pub indent_left: Field<f32>,
    pub indent_right: Field<f32>,
    pub indent_first: Field<f32>,
    pub shading: Field<Rgb>,
    /// `None` clears the border ("none"); `Some(rgb)` sets a single border in that color.
    pub border_bottom: Field<Option<Rgb>>,
    pub border_left: Field<Option<Rgb>>,
    pub keep_next: Field<bool>,
    pub page_break_before: Field<bool>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ListOpKind {
    Bullet,
    Number,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableBorderPreset {
    All,
    Horizontal,
    None,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct TablePatch {
    pub columns: Option<Vec<f32>>,
    pub header_row: Option<bool>,
    pub header_shading: Field<Rgb>,
    pub stripe_shading: Field<Rgb>,
    pub borders: Option<TableBorderPreset>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// `id` "start" inserts before the first block.
    InsertAfter {
        id: String,
        markdown: String,
    },
    Replace {
        id: String,
        markdown: String,
    },
    Delete {
        id: String,
    },
    SetStyle {
        id: String,
        style: Option<String>,
    },
    SetRunProps {
        id: String,
        props: RunPatch,
    },
    SetParaProps {
        id: String,
        props: ParaPatch,
    },
    SetList {
        id: String,
        kind: ListOpKind,
        level: u8,
        restart: bool,
    },
    SetTableProps {
        id: String,
        props: TablePatch,
    },
    /// `id` "start" inserts before the first block.
    InsertImage {
        id: String,
        data: String,
        width: Option<f32>,
        height: Option<f32>,
        alt: String,
        align: Option<Align>,
    },
}

impl Op {
    pub fn id(&self) -> &str {
        match self {
            Op::InsertAfter { id, .. }
            | Op::Replace { id, .. }
            | Op::Delete { id }
            | Op::SetStyle { id, .. }
            | Op::SetRunProps { id, .. }
            | Op::SetParaProps { id, .. }
            | Op::SetList { id, .. }
            | Op::SetTableProps { id, .. }
            | Op::InsertImage { id, .. } => id,
        }
    }

    fn allows_start(&self) -> bool {
        matches!(self, Op::InsertAfter { .. } | Op::InsertImage { .. })
    }
}

fn invalid(message: impl Into<String>) -> Error {
    Error::new(ErrorCode::InvalidOps, message)
}

// MARK: Parsing (D.1, D.2)

/// The ops file: `{"ops": [...]}` or a bare array of 1 to 200 ops.
pub fn parse(bytes: &[u8]) -> Result<Vec<Op>> {
    let root: Value = serde_json::from_slice(bytes).map_err(|_| invalid("The ops file is not valid JSON."))?;
    let list = match &root {
        Value::Array(list) => list,
        Value::Object(o) => match o.get("ops") {
            Some(Value::Array(list)) => list,
            _ => return Err(invalid(r#"The ops file must be {"ops": [...]} or an array of ops."#)),
        },
        _ => return Err(invalid(r#"The ops file must be {"ops": [...]} or an array of ops."#)),
    };
    if list.is_empty() || list.len() > MAX_OPS {
        return Err(invalid(format!("The ops file must hold 1 to {MAX_OPS} ops; it holds {}.", list.len())));
    }
    list.iter()
        .enumerate()
        .map(|(offset, value)| {
            let n = offset + 1;
            let parsed = op(value, n)?;
            if parsed.id() == START && !parsed.allows_start() {
                return Err(invalid(format!("op {n}: \"start\" is only for insert_after and insert_image")));
            }
            Ok(parsed)
        })
        .collect()
}

fn op(value: &Value, n: usize) -> Result<Op> {
    let Value::Object(object) = value else { return Err(invalid(format!("op {n}: an op must be an object"))) };
    let required = |key: &str| -> Result<String> {
        object.get(key).and_then(Value::as_str).map(str::to_string).ok_or_else(|| invalid(format!("op {n}: \"{key}\" must be a string")))
    };
    let Some(name) = object.get("op").and_then(Value::as_str) else { return Err(invalid(format!("op {n}: \"op\" must be a string"))) };
    match name {
        "insert_after" => Ok(Op::InsertAfter { id: required("id")?, markdown: required("markdown")? }),
        "replace" => Ok(Op::Replace { id: required("id")?, markdown: required("markdown")? }),
        "delete" => Ok(Op::Delete { id: required("id")? }),
        "set_style" => {
            let id = required("id")?;
            match object.get("style") {
                Some(Value::Null) => Ok(Op::SetStyle { id, style: None }),
                Some(Value::String(style)) => Ok(Op::SetStyle { id, style: Some(style.clone()) }),
                _ => Err(invalid(format!("op {n}: \"style\" must be a string or null"))),
            }
        }
        "set_run_props" => {
            let id = required("id")?;
            let Some(Value::Object(props)) = object.get("props") else {
                return Err(invalid(format!("op {n}: \"props\" must be an object")));
            };
            Ok(Op::SetRunProps { id, props: patch(props, n)? })
        }
        "set_para_props" => {
            let id = required("id")?;
            let Some(Value::Object(props)) = object.get("props") else {
                return Err(invalid(format!("op {n}: \"props\" must be an object")));
            };
            Ok(Op::SetParaProps { id, props: para_patch(props, n)? })
        }
        "set_list" => {
            let id = required("id")?;
            let kind = match object.get("kind").and_then(Value::as_str) {
                Some("bullet") => ListOpKind::Bullet,
                Some("number") => ListOpKind::Number,
                Some("none") => ListOpKind::None,
                _ => return Err(invalid(format!("op {n}: \"kind\" must be bullet, number or none"))),
            };
            let level = match object.get("level") {
                None | Some(Value::Null) => 0,
                Some(v) => match v.as_u64() {
                    Some(l) if l <= 8 => l as u8,
                    _ => return Err(invalid(format!("op {n}: \"level\" must be an integer from 0 to 8"))),
                },
            };
            let restart = match object.get("restart") {
                None | Some(Value::Null) => false,
                Some(v) => v.as_bool().ok_or_else(|| invalid(format!("op {n}: \"restart\" must be true or false")))?,
            };
            Ok(Op::SetList { id, kind, level, restart })
        }
        "set_table_props" => {
            let id = required("id")?;
            let Some(Value::Object(props)) = object.get("props") else {
                return Err(invalid(format!("op {n}: \"props\" must be an object")));
            };
            Ok(Op::SetTableProps { id, props: table_patch(props, n)? })
        }
        "insert_image" => {
            let id = required("id")?;
            let data = required("data")?;
            let width = optional_dimension(object, n, "width", 4.0..=2000.0)?;
            let height = optional_dimension(object, n, "height", 4.0..=2000.0)?;
            let alt = match object.get("alt") {
                None | Some(Value::Null) => String::new(),
                Some(Value::String(s)) if s.chars().count() <= MAX_ALT_LENGTH => s.clone(),
                _ => return Err(invalid(format!("op {n}: \"alt\" must be a string of at most {MAX_ALT_LENGTH} characters"))),
            };
            let align = match object.get("align") {
                None | Some(Value::Null) => None,
                Some(v) => Some(parse_align(v).ok_or_else(|| invalid(format!("op {n}: \"align\" must be left, center or right")))?),
            };
            if matches!(align, Some(Align::Justify | Align::Distribute)) {
                return Err(invalid(format!("op {n}: \"align\" must be left, center or right")));
            }
            Ok(Op::InsertImage { id, data, width, height, alt, align })
        }
        other => Err(invalid(format!("op {n}: unknown op \"{other}\""))),
    }
}

const RUN_PROPS: [&str; 8] = ["bold", "italic", "strike", "underline", "size", "font", "color", "highlight"];
const PARA_PROPS: [&str; 12] = [
    "align",
    "space_before",
    "space_after",
    "line_spacing",
    "indent_left",
    "indent_right",
    "indent_first",
    "shading",
    "border_bottom",
    "border_left",
    "keep_next",
    "page_break_before",
];
const TABLE_PROPS: [&str; 5] = ["columns", "header_row", "header_shading", "stripe_shading", "borders"];

/// D.1: a key of `props` that the op doesn't know is refused, by name, with the keys it takes: a
/// misspelt property (`fontSize`) must not pass for a change that was made.
fn known_props(props: &serde_json::Map<String, Value>, n: usize, op: &str, known: &[&str]) -> Result<()> {
    match props.keys().find(|key| !known.contains(&key.as_str())) {
        Some(key) => Err(invalid(format!("op {n}: {op} has no props.{key}. It takes: {}", known.join(", ")))),
        None => Ok(()),
    }
}

fn patch(props: &serde_json::Map<String, Value>, n: usize) -> Result<RunPatch> {
    known_props(props, n, "set_run_props", &RUN_PROPS)?;
    fn field<T>(
        props: &serde_json::Map<String, Value>,
        n: usize,
        key: &str,
        accepted: &str,
        convert: impl Fn(&Value) -> Option<T>,
    ) -> Result<Field<T>> {
        match props.get(key) {
            None => Ok(Field::Absent),
            Some(Value::Null) => Ok(Field::Clear),
            Some(value) => convert(value).map(Field::Set).ok_or_else(|| invalid(format!("op {n}: props.{key} must be {accepted} or null"))),
        }
    }
    let string = |v: &Value| v.as_str().map(str::to_string);
    Ok(RunPatch {
        bold: field(props, n, "bold", "true or false", Value::as_bool)?,
        italic: field(props, n, "italic", "true or false", Value::as_bool)?,
        strike: field(props, n, "strike", "true or false", Value::as_bool)?,
        underline: field(props, n, "underline", "single, double or none", |v| string(v).filter(|s| UNDERLINES.contains(&s.as_str())))?,
        size: field(props, n, "size", "an integer from 2 to 3276", |v| {
            v.as_i64().filter(|s| (v.is_i64() || v.is_u64()) && SIZES.contains(s))
        })?,
        font: field(props, n, "font", "a name of 1 to 64 characters", |v| {
            string(v).filter(|s| (1..=MAX_FONT_LENGTH).contains(&s.chars().count()))
        })?,
        color: field(props, n, "color", "6 hex digits or auto", |v| {
            let text = v.as_str()?;
            if text == "auto" {
                return Some(text.to_string());
            }
            (text.chars().count() == 6 && text.chars().all(|c| c.is_ascii_hexdigit())).then(|| text.to_ascii_uppercase())
        })?,
        highlight: field(props, n, "highlight", "a highlight color name", |v| string(v).filter(|s| HIGHLIGHTS.contains(&s.as_str())))?,
    })
}

fn field<T>(
    props: &serde_json::Map<String, Value>,
    n: usize,
    key: &str,
    accepted: &str,
    convert: impl Fn(&Value) -> Option<T>,
) -> Result<Field<T>> {
    match props.get(key) {
        None => Ok(Field::Absent),
        Some(Value::Null) => Ok(Field::Clear),
        Some(value) => convert(value).map(Field::Set).ok_or_else(|| invalid(format!("op {n}: props.{key} must be {accepted} or null"))),
    }
}

fn parse_align(v: &Value) -> Option<Align> {
    match v.as_str()? {
        "left" => Some(Align::Left),
        "center" => Some(Align::Center),
        "right" => Some(Align::Right),
        "justify" => Some(Align::Justify),
        "distribute" => Some(Align::Distribute),
        _ => None,
    }
}

fn parse_rgb(v: &Value) -> Option<Rgb> {
    let text = v.as_str()?.trim_start_matches('#');
    (text.chars().count() == 6 && text.chars().all(|c| c.is_ascii_hexdigit())).then(|| Rgb::parse(text)).flatten()
}

fn parse_f32_range(v: &Value, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    let f = v.as_f64()? as f32;
    (f.is_finite() && range.contains(&f)).then_some(f)
}

/// A length in points, in `range`, on the twip grid a `.docx` holds.
fn parse_points(v: &Value, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    parse_f32_range(v, range).map(on_twips)
}

/// A line spacing multiple, in `range`, in the 240ths of a line a `.docx` holds.
fn parse_line_multiple(v: &Value, range: std::ops::RangeInclusive<f32>) -> Option<f32> {
    parse_f32_range(v, range).map(|m| (f64::from((m * 240.0).round()) / 240.0) as f32)
}

fn optional_dimension(
    object: &serde_json::Map<String, Value>,
    n: usize,
    key: &str,
    range: std::ops::RangeInclusive<f32>,
) -> Result<Option<f32>> {
    match object.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(v) => parse_points(v, range.clone())
            .map(Some)
            .ok_or_else(|| invalid(format!("op {n}: \"{key}\" must be a number from {} to {}", range.start(), range.end()))),
    }
}

fn para_patch(props: &serde_json::Map<String, Value>, n: usize) -> Result<ParaPatch> {
    known_props(props, n, "set_para_props", &PARA_PROPS)?;
    let parse_border = |v: &Value| -> Option<Option<Rgb>> {
        if v.as_str() == Some("none") {
            return Some(None);
        }
        parse_rgb(v).map(Some)
    };
    Ok(ParaPatch {
        align: field(props, n, "align", "left, center, right, justify or distribute", parse_align)?,
        space_before: field(props, n, "space_before", "a number from 0 to 1584", |v| parse_points(v, 0.0..=1584.0))?,
        space_after: field(props, n, "space_after", "a number from 0 to 1584", |v| parse_points(v, 0.0..=1584.0))?,
        line_spacing: field(props, n, "line_spacing", "a number from 0.5 to 10", |v| parse_line_multiple(v, 0.5..=10.0))?,
        indent_left: field(props, n, "indent_left", "a number from -720 to 720", |v| parse_points(v, -720.0..=720.0))?,
        indent_right: field(props, n, "indent_right", "a number from -720 to 720", |v| parse_points(v, -720.0..=720.0))?,
        indent_first: field(props, n, "indent_first", "a number from -720 to 720", |v| parse_points(v, -720.0..=720.0))?,
        shading: field(props, n, "shading", "6 hex digits", parse_rgb)?,
        border_bottom: field(props, n, "border_bottom", "6 hex digits or none", parse_border)?,
        border_left: field(props, n, "border_left", "6 hex digits or none", parse_border)?,
        keep_next: field(props, n, "keep_next", "true or false", Value::as_bool)?,
        page_break_before: field(props, n, "page_break_before", "true or false", Value::as_bool)?,
    })
}

fn table_patch(props: &serde_json::Map<String, Value>, n: usize) -> Result<TablePatch> {
    known_props(props, n, "set_table_props", &TABLE_PROPS)?;
    let columns = match props.get("columns") {
        None | Some(Value::Null) => None,
        Some(Value::Array(items)) if !items.is_empty() => {
            let mut widths = Vec::with_capacity(items.len());
            for item in items {
                let w = parse_points(item, 12.0..=1440.0)
                    .ok_or_else(|| invalid(format!("op {n}: props.columns entries must be numbers from 12 to 1440")))?;
                widths.push(w);
            }
            Some(widths)
        }
        _ => return Err(invalid(format!("op {n}: props.columns must be a non-empty array of numbers"))),
    };
    let header_row = match props.get("header_row") {
        None | Some(Value::Null) => None,
        Some(v) => Some(v.as_bool().ok_or_else(|| invalid(format!("op {n}: props.header_row must be true or false")))?),
    };
    let borders = match props.get("borders") {
        None | Some(Value::Null) => None,
        Some(v) => Some(match v.as_str() {
            Some("all") => TableBorderPreset::All,
            Some("horizontal") => TableBorderPreset::Horizontal,
            Some("none") => TableBorderPreset::None,
            _ => return Err(invalid(format!("op {n}: props.borders must be all, horizontal or none"))),
        }),
    };
    Ok(TablePatch {
        columns,
        header_row,
        header_shading: field(props, n, "header_shading", "6 hex digits", parse_rgb)?,
        stripe_shading: field(props, n, "stripe_shading", "6 hex digits", parse_rgb)?,
        borders,
    })
}

// MARK: Applying (D.3–D.11)

struct Entry {
    uid: usize,
    original: Option<usize>,
    block: Arc<Block>,
    changed: bool,
}

/// The edited document and the ids, in it, of every inserted, replaced or restyled block.
#[derive(Debug)]
pub struct Outcome {
    pub doc: Document,
    pub changed: Vec<String>,
}

/// Applies `ops` to a copy of `doc`; any failure returns an error and changes nothing.
pub fn apply(doc: &Document, ops: &[Op]) -> Result<Outcome> {
    let body = &doc.body;
    let ids = ids::ids(body);
    let index: HashMap<&str, usize> = ids.iter().enumerate().map(|(i, id)| (id.as_str(), i)).collect();
    let mut stale: Vec<String> = Vec::new();
    for op in ops {
        if op.id() == START && op.allows_start() {
            continue;
        }
        if !index.contains_key(op.id()) && !stale.iter().any(|s| s == op.id()) {
            stale.push(op.id().to_string());
        }
    }
    if !stale.is_empty() {
        return Err(Error { ids: stale, ..Error::new(ErrorCode::StaleIds, STALE_MESSAGE) });
    }

    let protection = labels::protection(body);
    let mut edited = doc.clone();
    let target = Target::of(&edited);
    let mut entries: Vec<Entry> =
        body.iter().enumerate().map(|(i, block)| Entry { uid: i, original: Some(i), block: block.clone(), changed: false }).collect();
    let mut next_uid = body.len();
    let mut removed_by: HashMap<usize, usize> = HashMap::new();
    let mut last_insertion: HashMap<String, usize> = HashMap::new();
    // The blocks that came to stand before another block when the one after them was deleted.
    let mut before_deleted: Vec<usize> = Vec::new();

    for (offset, op) in ops.iter().enumerate() {
        let n = offset + 1;
        let position = |entries: &[Entry], id: &str| -> Result<usize> {
            let original = index.get(id).copied().unwrap_or(usize::MAX);
            if let Some(by) = removed_by.get(&original) {
                return Err(invalid(format!("op {n}: block {id} was removed by op {by}")));
            }
            entries.iter().position(|e| e.original == Some(original)).ok_or_else(|| invalid(format!("op {n}: block {id} was removed")))
        };
        let import_entries = |numbering: &mut wordcraft_doc::numbering::Numbering,
                              markdown: &str,
                              next_uid: &mut usize,
                              neighbor: Option<ListInfo>,
                              replaced: Option<ListInfo>|
         -> Result<Vec<Entry>> {
            let mut reuse = neighbor.filter(|info| {
                let want = if info.bullet { ListKind::Bullet } else { ListKind::Number };
                import::starts_with_list_kind(markdown) == Some(want)
            });
            // A list item replaced with items of its kind stays at its level (D.2): the read
            // writes a nested item with its indent, which alone would be the top level.
            let base_level = replaced.filter(|own| reuse.is_some_and(|info| info.num == own.num)).map_or(0, |own| own.level);
            let mut allocate = |req: ListRequest| {
                if let Some(info) = reuse.take() {
                    let want = if info.bullet { ListKind::Bullet } else { ListKind::Number };
                    if req.kind == want {
                        return Some(info.num);
                    }
                }
                Some(import::allocate_in(numbering, req))
            };
            let mut blocks = import::blocks_at_level(markdown, &target, base_level, &mut allocate);
            direction::mark(&doc.styles, &mut blocks);
            if blocks.is_empty() {
                return Err(invalid(format!("op {n}: the Markdown has no blocks; use delete to remove a block")));
            }
            Ok(blocks
                .into_iter()
                .map(|block| {
                    *next_uid += 1;
                    Entry { uid: *next_uid - 1, original: None, block: Arc::new(block), changed: true }
                })
                .collect())
        };
        let unprotected = |id: &str, verb: &str| -> Result<()> {
            match index.get(id).and_then(|i| protection[*i].as_ref()) {
                Some(label) => Err(Error::new(ErrorCode::ProtectedBlock, format!("op {n}: block {id} holds {label} and can't be {verb}"))),
                None => Ok(()),
            }
        };
        match op {
            Op::InsertAfter { id, markdown } => {
                let mut at = if id == START { 0 } else { position(&entries, id)? + 1 };
                if let Some(last) = last_insertion.get(id)
                    && let Some(after) = entries.iter().position(|e| e.uid == *last)
                {
                    at = after + 1;
                }
                let neighbor = at.checked_sub(1).and_then(|i| entries[i].block.as_para()).and_then(|p| list_info(&edited, p));
                let new = import_entries(Arc::make_mut(&mut edited.numbering), markdown, &mut next_uid, neighbor, None)?;
                let last = new.last().map(|e| e.uid);
                entries.splice(at..at, new);
                if let Some(last) = last {
                    last_insertion.insert(id.clone(), last);
                }
            }
            Op::Replace { id, markdown } => {
                let at = position(&entries, id)?;
                unprotected(id, "replaced")?;
                let own = entries[at].block.as_para().and_then(|p| list_info(&edited, p));
                let neighbor =
                    own.or_else(|| at.checked_sub(1).and_then(|i| entries[i].block.as_para()).and_then(|p| list_info(&edited, p)));
                let mut new = import_entries(Arc::make_mut(&mut edited.numbering), markdown, &mut next_uid, neighbor, own)?;
                // Bookmarks follow their text; ranges that go on past the block stay whole.
                let markers = carry::collect(std::slice::from_ref(&entries[at].block));
                if !markers.is_empty() {
                    let mut blocks: Vec<Arc<Block>> = new.iter().map(|e| e.block.clone()).collect();
                    carry::place(markers, &mut blocks);
                    new.iter_mut().zip(blocks).for_each(|(e, b)| e.block = b);
                }
                if let Some(section) = section_of(&entries[at].block) {
                    // The section break the replaced paragraph ended stays where it was.
                    match new.last_mut().map(|e| Arc::make_mut(&mut e.block)) {
                        Some(Block::Para(p)) => p.section = Some(section),
                        _ => {
                            new.push(Entry { uid: next_uid, original: None, block: section_paragraph(section), changed: true });
                            next_uid += 1;
                        }
                    }
                }
                entries.splice(at..=at, new);
                removed_by.insert(index[id.as_str()], n);
            }
            Op::Delete { id } => {
                let at = position(&entries, id)?;
                unprotected(id, "deleted")?;
                let removed = entries.remove(at);
                removed_by.insert(index[id.as_str()], n);
                before_deleted.extend(at.checked_sub(1).map(|i| entries[i].uid));
                carry_markers(&mut entries, at, &removed.block);
                if let Some(section) = section_of(&removed.block) {
                    carry_section(&mut entries, at, section, &mut next_uid);
                }
            }
            Op::SetStyle { id, style } => {
                let at = position(&entries, id)?;
                if is_table(&entries[at].block) {
                    return Err(invalid(format!("op {n}: set_style applies to paragraphs, and block {id} is a table")));
                }
                if let Some(style) = style {
                    let available: Vec<&str> =
                        doc.styles.styles.iter().filter(|s| s.kind == StyleKind::Paragraph).map(|s| s.id.as_str()).collect();
                    if !available.contains(&style.as_str()) {
                        let list = available.iter().take(20).copied().collect::<Vec<_>>().join(", ");
                        return Err(Error::new(ErrorCode::UnknownStyle, format!("op {n}: unknown style \"{style}\". Available: {list}")));
                    }
                }
                if let Block::Para(p) = Arc::make_mut(&mut entries[at].block) {
                    p.props.style = style.clone();
                    p.touch();
                }
                entries[at].changed = true;
            }
            Op::SetRunProps { id, props } => {
                let at = position(&entries, id)?;
                patch_block(Arc::make_mut(&mut entries[at].block), props, 0);
                entries[at].changed = true;
            }
            Op::SetParaProps { id, props } => {
                let at = position(&entries, id)?;
                if is_table(&entries[at].block) {
                    return Err(invalid(format!("op {n}: set_para_props applies to paragraphs, and block {id} is a table")));
                }
                if let Block::Para(p) = Arc::make_mut(&mut entries[at].block) {
                    patch_para(p, props);
                }
                entries[at].changed = true;
            }
            Op::SetList { id, kind, level, restart } => {
                let at = position(&entries, id)?;
                if is_table(&entries[at].block) {
                    return Err(invalid(format!("op {n}: set_list applies to paragraphs, and block {id} is a table")));
                }
                let neighbor = (!*restart)
                    .then(|| at.checked_sub(1).and_then(|i| entries[i].block.as_para()).and_then(|p| list_info(&edited, p)))
                    .flatten();
                let current = entries[at].block.as_para().and_then(|p| list_info(&edited, p));
                if let Block::Para(p) = Arc::make_mut(&mut entries[at].block) {
                    match kind {
                        ListOpKind::None => {
                            p.props.numbering = None;
                            if p.props.style.as_deref() == Some("ListParagraph") {
                                p.props.style = None;
                            }
                        }
                        ListOpKind::Bullet | ListOpKind::Number => {
                            let is_bullet = *kind == ListOpKind::Bullet;
                            let num = if !*restart && let Some(info) = neighbor.filter(|i| i.bullet == is_bullet) {
                                info.num
                            } else if !*restart && let Some(info) = current.filter(|i| i.bullet == is_bullet) {
                                info.num
                            } else {
                                Arc::make_mut(&mut edited.numbering).add_list(if is_bullet {
                                    WordListKind::Bullet
                                } else {
                                    WordListKind::Numbered
                                })
                            };
                            p.props.numbering = Some(NumRef { num, level: *level });
                            if p.props.style.is_none() && target.styles.contains("ListParagraph") {
                                p.props.style = Some("ListParagraph".into());
                            }
                        }
                    }
                    p.touch();
                }
                entries[at].changed = true;
            }
            Op::SetTableProps { id, props } => {
                let at = position(&entries, id)?;
                let Block::Table(t) = Arc::make_mut(&mut entries[at].block) else {
                    return Err(invalid(format!("op {n}: set_table_props applies to tables, and block {id} is a paragraph")));
                };
                patch_table(t, props, n)?;
                entries[at].changed = true;
            }
            Op::InsertImage { id, data, width, height, alt, align } => {
                let mut at = if id == START { 0 } else { position(&entries, id)? + 1 };
                if let Some(last) = last_insertion.get(id)
                    && let Some(after) = entries.iter().position(|e| e.uid == *last)
                {
                    at = after + 1;
                }
                let bytes = decode_base64(data).ok_or_else(|| invalid(format!("op {n}: \"data\" is not valid base64")))?;
                if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
                    return Err(invalid(format!("op {n}: image must be 1 byte to 20 MiB")));
                }
                let (pw, ph) = wordcraft_render::image_size(&bytes)
                    .ok_or_else(|| invalid(format!("op {n}: unsupported image format (use PNG, JPEG, GIF, WebP or BMP)")))?;
                let ext = match bytes.get(..4) {
                    Some([0x89, b'P', b'N', b'G']) => "png",
                    Some([0xFF, 0xD8, ..]) => "jpeg",
                    Some([b'G', b'I', b'F', _]) => "gif",
                    Some([b'R', b'I', b'F', b'F']) => "webp",
                    Some([b'B', b'M', ..]) => "bmp",
                    _ => "png",
                };
                let max_w = target.text_width.max(72.0);
                let (mut w, mut h) = (pw as f32 * 0.75, ph as f32 * 0.75);
                match (width, height) {
                    (Some(want_w), Some(want_h)) => {
                        w = *want_w;
                        h = *want_h;
                    }
                    (Some(want_w), None) => {
                        w = *want_w;
                        h = *want_w * (ph.max(1) as f32 / pw.max(1) as f32);
                    }
                    (None, Some(want_h)) => {
                        h = *want_h;
                        w = *want_h * (pw.max(1) as f32 / ph.max(1) as f32);
                    }
                    (None, None) => {}
                }
                if w > max_w {
                    h *= max_w / w;
                    w = max_w;
                }
                let (w, h) = (on_twips(w), on_twips(h));
                let key = edited.add_media(bytes, ext);
                let obj = InlineObject::Image {
                    media: key,
                    w,
                    h,
                    alt: alt.clone(),
                    float: Float::default(),
                    crop: [0.0; 4],
                    fx: Default::default(),
                    ole: None,
                };
                let mut p = Paragraph::new();
                p.props.align = *align;
                let _ = p.insert_object(0, obj, &CharProps::default());
                let uid = next_uid;
                next_uid += 1;
                entries.insert(at, Entry { uid, original: None, block: Arc::new(Block::Para(p)), changed: true });
                last_insertion.insert(id.clone(), uid);
            }
        }
    }

    // E.2: the lines of a code block sit flush, and its last line has space after it. A line that
    // was inserted, or that got another block after it, takes the spacing of its place.
    for i in 0..entries.len() {
        let moved = entries[i].original.is_none()
            || entries.get(i + 1).is_some_and(|next| next.original.is_none())
            || before_deleted.contains(&entries[i].uid);
        let Some(p) = entries[i].block.as_para().filter(|p| moved && markdown::code_line(p).is_some()) else { continue };
        let last = entries.get(i + 1).and_then(|next| next.block.as_para()).is_none_or(|next| markdown::code_line(next).is_none());
        let space = if last { import::CODE_SPACE_AFTER } else { 0.0 };
        if p.props.space_after.is_some_and(|now| now != space && (now == 0.0 || now == import::CODE_SPACE_AFTER)) {
            if let Block::Para(p) = Arc::make_mut(&mut entries[i].block) {
                p.props.space_after = Some(space);
                p.touch();
            }
            entries[i].changed = true;
        }
    }

    // D.11: no two tables in a row, never end with a table, and never leave the body empty.
    let mut at = 1;
    while at < entries.len() {
        if is_table(&entries[at - 1].block) && is_table(&entries[at].block) {
            entries.insert(at, Entry { uid: next_uid, original: None, block: empty_paragraph(), changed: true });
            next_uid += 1;
        }
        at += 1;
    }
    if entries.last().is_none_or(|e| is_table(&e.block)) {
        entries.push(Entry { uid: next_uid, original: None, block: empty_paragraph(), changed: true });
    }
    edited.body = entries.iter().map(|e| e.block.clone()).collect();
    let new_ids = ids::ids(&edited.body);
    let changed = entries.iter().zip(new_ids).filter(|(e, _)| e.changed).map(|(_, id)| id).collect();
    Ok(Outcome { doc: edited, changed })
}

/// A deleted block's range markers: an end (and an empty bookmark) goes to the end of the block
/// before it, a start to the start of the block after it; a bookmark around deleted text goes with
/// it. A neighbour that takes a marker counts as changed.
fn carry_markers(entries: &mut [Entry], at: usize, removed: &Arc<Block>) {
    let markers = carry::collect(std::slice::from_ref(removed));
    let mut ends = markers.ends;
    let mut starts = markers.starts;
    for (text, start, end) in markers.wrapped {
        if text.is_empty() {
            ends.push(start);
            ends.push(end);
        }
    }
    let (before, after) = entries.split_at_mut(at);
    if !ends.is_empty()
        && let Some(previous) = before.last_mut()
        && carry::place_ends(std::slice::from_mut(&mut previous.block), std::mem::take(&mut ends))
    {
        previous.changed = true;
    }
    // With nothing before it to take them, ends (and empty bookmarks) open the next block.
    starts.splice(0..0, ends);
    if !starts.is_empty()
        && let Some(next) = after.first_mut()
        && carry::place_starts(std::slice::from_mut(&mut next.block), starts)
    {
        next.changed = true;
    }
}

fn empty_paragraph() -> Arc<Block> {
    Arc::new(Block::Para(Paragraph::new()))
}

fn section_of(block: &Block) -> Option<Box<wordcraft_doc::SectionProps>> {
    block.as_para().and_then(|p| p.section.clone())
}

fn section_paragraph(section: Box<wordcraft_doc::SectionProps>) -> Arc<Block> {
    let mut p = Paragraph::new();
    p.section = Some(section);
    Arc::new(Block::Para(p))
}

/// A deleted paragraph ended a section: the paragraph before it ends it now when it ends none
/// itself; otherwise an empty paragraph takes its place to end it.
fn carry_section(entries: &mut Vec<Entry>, at: usize, section: Box<wordcraft_doc::SectionProps>, next_uid: &mut usize) {
    if let Some(previous) = at.checked_sub(1).and_then(|i| entries.get_mut(i))
        && previous.block.as_para().is_some_and(|p| p.section.is_none())
    {
        if let Block::Para(p) = Arc::make_mut(&mut previous.block) {
            p.section = Some(section);
            p.touch();
        }
        previous.changed = true;
        return;
    }
    entries.insert(at, Entry { uid: *next_uid, original: None, block: section_paragraph(section), changed: true });
    *next_uid += 1;
}

/// D.9: every run of the paragraph, or of every cell paragraph of a table.
fn patch_block(block: &mut Block, patch: &RunPatch, depth: usize) {
    match block {
        Block::Para(p) => {
            for run in &mut p.runs {
                patch_props(&mut run.props, patch);
            }
            p.normalize();
            p.touch();
        }
        Block::Table(t) if depth < MAX_DEPTH => {
            for cell in t.rows.iter_mut().flat_map(|r| &mut r.cells) {
                for b in &mut cell.blocks {
                    patch_block(Arc::make_mut(b), patch, depth + 1);
                }
            }
        }
        Block::Table(_) => {}
    }
}

fn set<F, T>(field: &Field<F>, target: &mut Option<T>, convert: impl Fn(&F) -> Option<T>) {
    match field {
        Field::Absent => {}
        Field::Clear => *target = None,
        Field::Set(v) => *target = convert(v),
    }
}

/// The patch on one run's formatting. The understood property replaces what the run had; a
/// cleared one falls back to the style.
pub fn patch_props(props: &mut CharProps, patch: &RunPatch) {
    set(&patch.bold, &mut props.bold, |v| Some(*v));
    set(&patch.italic, &mut props.italic, |v| Some(*v));
    set(&patch.strike, &mut props.strike, |v| Some(*v));
    set(&patch.underline, &mut props.underline, |v| Some(Underline::from_ooxml(v)));
    set(&patch.font, &mut props.font, |v| Some(v.clone()));
    set(&patch.size, &mut props.size, |half| Some(*half as f32 / 2.0));
    set(&patch.color, &mut props.color, |c| if c == "auto" { Some(TextColor::Auto) } else { Rgb::parse(c).map(TextColor::Rgb) });
    set(&patch.highlight, &mut props.highlight, |h| Some(Highlight::from_ooxml(h)));
}

fn patch_para(p: &mut Paragraph, patch: &ParaPatch) {
    set(&patch.align, &mut p.props.align, |v| Some(*v));
    set(&patch.space_before, &mut p.props.space_before, |v| Some(*v));
    set(&patch.space_after, &mut p.props.space_after, |v| Some(*v));
    set(&patch.line_spacing, &mut p.props.line_spacing, |v| Some(LineSpacing::Multiple(*v)));
    set(&patch.indent_left, &mut p.props.indent_left, |v| Some(*v));
    set(&patch.indent_right, &mut p.props.indent_right, |v| Some(*v));
    set(&patch.indent_first, &mut p.props.indent_first, |v| Some(*v));
    set(&patch.shading, &mut p.props.shading, |v| Some(*v));
    set(&patch.keep_next, &mut p.props.keep_next, |v| Some(*v));
    set(&patch.page_break_before, &mut p.props.page_break_before, |v| Some(*v));
    if !matches!(patch.border_bottom, Field::Absent) || !matches!(patch.border_left, Field::Absent) {
        let mut borders = p.props.borders.unwrap_or_default();
        match &patch.border_bottom {
            Field::Absent => {}
            Field::Clear | Field::Set(None) => borders.bottom = None,
            Field::Set(Some(color)) => {
                borders.bottom = Some(Border { style: BorderStyle::Single, width: 0.75, color: Some(*color), space: 4.0 });
            }
        }
        match &patch.border_left {
            Field::Absent => {}
            Field::Clear | Field::Set(None) => borders.left = None,
            Field::Set(Some(color)) => {
                borders.left = Some(Border { style: BorderStyle::Single, width: 2.25, color: Some(*color), space: 8.0 });
            }
        }
        p.props.borders = borders.any_visible().then_some(borders);
    }
    p.touch();
}

fn patch_table(t: &mut wordcraft_doc::Table, patch: &TablePatch, n: usize) -> Result<()> {
    if let Some(widths) = &patch.columns {
        let cols = t.grid.len().max(t.rows.iter().map(|r| r.cells.len()).max().unwrap_or(0));
        if widths.len() != cols {
            return Err(invalid(format!("op {n}: props.columns has {} entries, but the table has {cols} columns", widths.len())));
        }
        t.grid = widths.clone();
        for row in &mut t.rows {
            let mut col = 0usize;
            for cell in &mut row.cells {
                let span = cell.props.span.max(1) as usize;
                let w: f32 = widths.get(col..col + span).map(|s| s.iter().sum()).unwrap_or(widths[col.min(widths.len() - 1)]);
                cell.props.width = Some(w);
                cell.props.width_pct = None;
                col += span;
            }
        }
    }
    if let Some(header_row) = patch.header_row
        && let Some(first) = t.rows.first_mut()
    {
        first.props.header = header_row;
    }
    if !matches!(patch.header_shading, Field::Absent)
        && let Some(first) = t.rows.first_mut()
    {
        for cell in &mut first.cells {
            set(&patch.header_shading, &mut cell.props.shading, |v| Some(*v));
        }
    }
    if !matches!(patch.stripe_shading, Field::Absent) {
        for (idx, row) in t.rows.iter_mut().enumerate().skip(1) {
            if idx % 2 == 0 {
                for cell in &mut row.cells {
                    set(&patch.stripe_shading, &mut cell.props.shading, |v| Some(*v));
                }
            }
        }
    }
    if let Some(preset) = patch.borders {
        let line = Border { style: BorderStyle::Single, width: 0.5, color: Some(Rgb(0xD0, 0xD7, 0xDE)), space: 0.0 };
        let none = Border { style: BorderStyle::None, width: 0.0, color: None, space: 0.0 };
        t.props.style = None;
        t.props.borders = Some(match preset {
            TableBorderPreset::All => Borders::all(line),
            TableBorderPreset::Horizontal => Borders {
                top: Some(line),
                bottom: Some(line),
                between: Some(line),
                left: Some(none),
                right: Some(none),
                inside_v: Some(none),
            },
            TableBorderPreset::None => Borders::all(none),
        });
    }
    Ok(())
}

fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let mut vals = Vec::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' => vals.push(b - b'A'),
            b'a'..=b'z' => vals.push(b - b'a' + 26),
            b'0'..=b'9' => vals.push(b - b'0' + 52),
            b'+' => vals.push(62),
            b'/' => vals.push(63),
            b'=' => vals.push(64),
            b' ' | b'\t' | b'\r' | b'\n' => {}
            _ => return None,
        }
    }
    if vals.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(vals.len() / 4 * 3);
    for (ci, chunk) in vals.chunks_exact(4).enumerate() {
        let last = ci + 1 == vals.len() / 4;
        if chunk[0] == 64 || chunk[1] == 64 {
            return None;
        }
        if !last && (chunk[2] == 64 || chunk[3] == 64) {
            return None;
        }
        out.push((chunk[0] << 2) | (chunk[1] >> 4));
        if chunk[2] != 64 {
            out.push((chunk[1] << 4) | (chunk[2] >> 2));
            if chunk[3] != 64 {
                out.push((chunk[2] << 6) | chunk[3]);
            }
        } else if chunk[3] != 64 {
            return None;
        }
    }
    Some(out)
}
