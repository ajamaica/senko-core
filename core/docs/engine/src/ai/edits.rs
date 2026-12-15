//! The agent's edit operations (SPEC "Agent tool and Draft with Senko" D) over WordCraft's model:
//! parsed from the ops file as the agent wrote it, validated and applied to a copy, all or
//! nothing.
use std::collections::HashMap;
use std::sync::Arc;

use serde_json::Value;
use wordcraft_doc::numbering::ListKind as WordListKind;
use wordcraft_doc::props::{Highlight, Underline};
use wordcraft_doc::{Block, CharProps, Document, Paragraph, Rgb, StyleKind, TextColor};

use super::import::{self, ListKind, Target};
use super::{MAX_DEPTH, carry, ids, is_table, labels};
use crate::{Error, ErrorCode, Result};

pub const MAX_OPS: usize = 200;
pub const START: &str = "start";
pub const STALE_MESSAGE: &str = "Document changed, run `senko-docs read` again";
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
}

impl Op {
    pub fn id(&self) -> &str {
        match self {
            Op::InsertAfter { id, .. }
            | Op::Replace { id, .. }
            | Op::Delete { id }
            | Op::SetStyle { id, .. }
            | Op::SetRunProps { id, .. } => id,
        }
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
            if parsed.id() == START && !matches!(parsed, Op::InsertAfter { .. }) {
                return Err(invalid(format!("op {n}: \"start\" is only for insert_after")));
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
        other => Err(invalid(format!("op {n}: unknown op \"{other}\""))),
    }
}

fn patch(props: &serde_json::Map<String, Value>, n: usize) -> Result<RunPatch> {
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
        if matches!(op, Op::InsertAfter { id, .. } if id == START) {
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
    let mut numbering = doc.numbering.clone();
    let target = Target::of(doc);
    let mut entries: Vec<Entry> =
        body.iter().enumerate().map(|(i, block)| Entry { uid: i, original: Some(i), block: block.clone(), changed: false }).collect();
    let mut next_uid = body.len();
    let mut removed_by: HashMap<usize, usize> = HashMap::new();
    let mut last_insertion: HashMap<String, usize> = HashMap::new();

    for (offset, op) in ops.iter().enumerate() {
        let n = offset + 1;
        let position = |entries: &[Entry], id: &str| -> Result<usize> {
            let original = index.get(id).copied().unwrap_or(usize::MAX);
            if let Some(by) = removed_by.get(&original) {
                return Err(invalid(format!("op {n}: block {id} was removed by op {by}")));
            }
            entries.iter().position(|e| e.original == Some(original)).ok_or_else(|| invalid(format!("op {n}: block {id} was removed")))
        };
        let mut imported = |markdown: &str, next_uid: &mut usize| -> Result<Vec<Entry>> {
            let mut allocate = |kind: ListKind| {
                Some(numbering.add_list(match kind {
                    ListKind::Bullet => WordListKind::Bullet,
                    ListKind::Number => WordListKind::Numbered,
                }))
            };
            let blocks = import::blocks(markdown, &target, &mut allocate);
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
                let new = imported(markdown, &mut next_uid)?;
                let last = new.last().map(|e| e.uid);
                entries.splice(at..at, new);
                if let Some(last) = last {
                    last_insertion.insert(id.clone(), last);
                }
            }
            Op::Replace { id, markdown } => {
                let at = position(&entries, id)?;
                unprotected(id, "replaced")?;
                let mut new = imported(markdown, &mut next_uid)?;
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
    let mut edited = doc.clone();
    edited.body = entries.iter().map(|e| e.block.clone()).collect();
    edited.numbering = numbering;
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
