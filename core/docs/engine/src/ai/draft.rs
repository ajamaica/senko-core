//! Draft with Senko (SPEC "Agent tool and Draft with Senko" H) over WordCraft's model: the mode
//! and target from the body selection, the request the host sends to the model, and how the
//! answer is cleaned and put into the document. The card, the model call and streaming stay in
//! Swift and Kotlin. Lengths count code points.
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wordcraft_doc::para::OBJ;
use wordcraft_doc::{Block, Document, InlineObject, Paragraph, Pos, StoryRef};

use super::import;
use super::markdown::{Numbers, Objects};
use super::{carry, cut, cut_end, direction, ids, is_table, labels, markdown};
use crate::{Error, ErrorCode, Result};

pub const SYSTEM_PROMPT: &str = "You are Senko, writing inside a Word document. Reply with only the text to put in the document, in Markdown: # ## ### headings, paragraphs separated by a blank line, **bold**, *italic*, ~~strike~~, - bullets, 1. numbered items (two spaces of indent per level), tables with | pipes |, and --- for a page break. No code fences around the answer, no preamble, no closing remarks. Write in the language of the instruction unless it asks for another.";
pub const BEFORE_LIMIT: usize = 6_000;
pub const AFTER_LIMIT: usize = 2_000;
pub const SELECTION_LIMIT: usize = 12_000;
pub const ATTACHMENT_LIMIT: usize = 8_000;
pub const MAX_TOKENS: usize = 4_096;
/// The undo step Keep makes.
pub const KEEP_LABEL: &str = "Draft with Senko";
pub const CHANGED_MESSAGE: &str = "The document changed. Retry?";
pub const EMPTY_MESSAGE: &str = "Senko didn't write anything. Retry?";
pub const IN_TABLE_MESSAGE: &str = "Leave the table to draft with Senko.";

/// The quick chips (H.3), by the id the host sends.
pub const INSTRUCTIONS: &[(&str, &str)] = &[
    ("rewrite", "Rewrite the selected text. Keep its meaning, language and approximate length."),
    ("shorten", "Make the selected text about half as long. Keep the key points."),
    ("expand", "Expand the selected text with more detail, about twice as long."),
    ("fixGrammar", "Fix spelling, grammar and punctuation in the selected text. Change nothing else."),
    ("tone.professional", "Rewrite the selected text in a professional tone."),
    ("tone.friendly", "Rewrite the selected text in a friendly tone."),
    ("tone.confident", "Rewrite the selected text in a confident tone."),
    ("tone.casual", "Rewrite the selected text in a casual tone."),
    ("summarize", "Summarize the selected text in a few sentences."),
];

pub fn instruction(action: &str) -> Option<&'static str> {
    INSTRUCTIONS.iter().find(|(id, _)| *id == action).map(|(_, text)| *text)
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Attachment {
    pub name: String,
    pub text: String,
}

fn attached(attachments: &[Attachment]) -> String {
    attachments.iter().map(|a| format!("\n\nAttached file {}:\n{}", a.name, cut(&a.text, ATTACHMENT_LIMIT))).collect()
}

pub fn insert_message(before: &str, after: &str, instruction: &str, attachments: &[Attachment]) -> String {
    format!("Document so far (Markdown; ⟦cursor⟧ marks where your text goes):\n\n{before}⟦cursor⟧{after}\n\nInstruction: {instruction}")
        + &attached(attachments)
}

pub fn selection_message(before: &str, selected: &str, after: &str, instruction: &str, attachments: &[Attachment]) -> String {
    format!(
        "Document context (Markdown; ⟦selection⟧ marks the selected text):\n\n{before}⟦selection⟧{after}\n\nSelected text:\n\n{selected}\n\nInstruction: {instruction}"
    ) + &attached(attachments)
}

/// The last 6,000 code points of the blocks' Markdown export. Only as many blocks as the limit
/// needs are exported, walking back from the end.
pub fn before(doc: &Document, blocks: &[Arc<Block>], numbers: &Numbers) -> String {
    let (mut start, mut count) = (blocks.len(), 0);
    while start > 0 && count < BEFORE_LIMIT {
        start -= 1;
        if let Some(text) = markdown::block(doc, &blocks[start], Objects::Omit, numbers) {
            // The block's text and at least one separator or the final newline.
            count += text.chars().count() + 1;
        }
    }
    cut_end(&markdown::export_numbered(doc, &blocks[start..], numbers), BEFORE_LIMIT).to_string()
}

/// The first 2,000 code points of the blocks' Markdown export. Only as many blocks as the limit
/// needs are exported, walking on from the start.
pub fn after(doc: &Document, blocks: &[Arc<Block>], numbers: &Numbers) -> String {
    let (mut end, mut count) = (0, 0);
    while end < blocks.len() && count <= AFTER_LIMIT {
        if let Some(text) = markdown::block(doc, &blocks[end], Objects::Omit, numbers) {
            count += text.chars().count();
        }
        end += 1;
    }
    cut(&markdown::export_numbered(doc, &blocks[..end], numbers), AFTER_LIMIT).to_string()
}

fn trimmed(text: &str) -> &str {
    text.trim_matches(char::is_whitespace)
}

/// H.7: CRLF → LF and trimmed; a single fence wrapping the whole answer is dropped.
pub fn clean(answer: &str) -> String {
    let text = answer.replace("\r\n", "\n");
    let text = trimmed(&text);
    let lines: Vec<&str> = text.split('\n').collect();
    if lines.len() >= 2
        && let Some(fence) = opener(lines[0])
        && is_closer(lines[lines.len() - 1], fence)
        && !lines[1..lines.len() - 1].iter().any(|l| is_closer(l, fence))
    {
        return trimmed(&lines[1..lines.len() - 1].join("\n")).to_string();
    }
    text.to_string()
}

/// 3 or more backticks (with an info string that has no backtick) or tildes.
fn opener(line: &str) -> Option<(char, usize)> {
    let first = line.chars().next().filter(|c| *c == '`' || *c == '~')?;
    let count = line.chars().take_while(|c| *c == first).count();
    if count < 3 || (first == '`' && line.chars().skip(count).any(|c| c == '`')) {
        return None;
    }
    Some((first, count))
}

fn is_closer(line: &str, (mark, count): (char, usize)) -> bool {
    let line = trimmed(line);
    line.chars().count() >= count && line.chars().all(|c| c == mark)
}

/// H.6: the streamed text up to its last blank line (complete blocks, trailing white space
/// dropped) and the rest after it. With no blank line everything is partial.
pub fn split(streamed: &str) -> (String, String) {
    let text = streamed.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let blank = lines.iter().rposition(|l| l.chars().all(|c| c == ' ' || c == '\t'));
    match blank {
        Some(blank) if lines.len() > 1 => {
            let complete = lines[..blank].join("\n");
            (complete.trim_end_matches(char::is_whitespace).to_string(), lines[blank + 1..].join("\n"))
        }
        _ => (String::new(), text),
    }
}

// MARK: Target and request

/// Where the answer goes, decided from the body selection when the request starts (H.2). `keys`
/// fingerprint the blocks the target reads, and Keep refuses when any changed: for an insert or
/// inline target their text and objects (formatting may change meanwhile; offsets don't move), for
/// a blocks target their ids (the whole blocks are replaced).
#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(tag = "mode", rename_all = "camelCase", deny_unknown_fields)]
pub enum Target {
    /// After the caret's paragraph `block`, or in its place when it is empty.
    #[serde(rename_all = "camelCase")]
    Insert { block: usize, replacing_empty: bool, keys: Vec<String> },
    /// Bytes `start..end` of paragraph `block`.
    #[serde(rename_all = "camelCase")]
    Inline { block: usize, start: usize, end: usize, summarize: bool, keys: Vec<String> },
    /// Body blocks `start..end`.
    #[serde(rename_all = "camelCase")]
    Blocks { start: usize, end: usize, summarize: bool, keys: Vec<String> },
}

impl Target {
    /// The blocks the target reads, and their keys.
    fn read(&self) -> (std::ops::Range<usize>, &[String]) {
        match self {
            Target::Insert { block, keys, .. } | Target::Inline { block, keys, .. } => (*block..block + 1, keys),
            Target::Blocks { start, end, keys, .. } => (*start..*end, keys),
        }
    }

    fn key(&self, body: &[Arc<Block>], i: usize) -> String {
        match self {
            Target::Blocks { .. } => ids::id(&body[i], i),
            _ => ids::content(&body[i]),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub anchor: Value,
    pub focus: Value,
}

/// `WD_DRAFT_REQUEST`'s input.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// A typed prompt.
    #[serde(default)]
    pub instruction: Option<String>,
    /// A quick chip: one of [`INSTRUCTIONS`].
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub attachments: Vec<Attachment>,
    /// The body selection; the session's when left out.
    #[serde(default)]
    pub selection: Option<Selection>,
}

fn invalid(message: impl Into<String>) -> Error {
    Error::invalid(message)
}

fn changed() -> Error {
    Error::new(ErrorCode::Stale, CHANGED_MESSAGE)
}

/// Whether the paragraph's bytes `start..end` hold a picture or a chip.
fn holds_chip(p: &Paragraph, start: usize, end: usize) -> bool {
    let mut k = p.text.get(..start).map_or(0, |t| t.matches(OBJ).count());
    for c in p.text.get(start..end).unwrap_or_default().chars() {
        if c == OBJ {
            if p.objects.get(k).is_some_and(|o| labels::object(o).is_some()) {
                return true;
            }
            k += 1;
        }
    }
    false
}

/// What makes the paragraph's bytes `start..end` impossible to rewrite in place: a tracked change
/// on their runs, a field (a marker in them, or text inside one) or a content control whose
/// content isn't ordinary text. Other markers (bookmarks, comment starts, the ends of the other
/// content controls and of editable ranges) are kept by Keep.
fn inline_protection(body: &[Arc<Block>], block: usize, p: &Paragraph, start: usize, end: usize) -> Option<&'static str> {
    if p.run_ranges().any(|(r, props)| r.start < end && r.end > start && labels::is_tracked(props)) {
        return Some(labels::TRACKED_CHANGE);
    }
    let mut open = labels::open_fields_before(body, block);
    let mut k = 0;
    for (off, c) in p.text.char_indices() {
        let inside = off >= start && off < end;
        if c != OBJ {
            if inside && let Some(top) = open.label() {
                return Some(top);
            }
            continue;
        }
        if let Some(label) = p.objects.get(k).and_then(|o| open.pass(o))
            && inside
        {
            return Some(label);
        }
        k += 1;
    }
    None
}

fn protected(label: &str) -> Error {
    Error::new(ErrorCode::ProtectedBlock, format!("The selection holds a {} and Draft with Senko can't rewrite it.", label.to_lowercase()))
}

/// The paragraph's bytes `start..end` as inline Markdown (links as `[TEXT](URL)`).
fn selected_markdown(p: &Paragraph, start: usize, end: usize) -> String {
    let mut part = p.clone();
    let _ = part.delete(end, part.text.len());
    let _ = part.delete(0, start);
    markdown::inline(&part, Objects::Omit)
}

/// The target of a request on `anchor`/`focus`, and the selected text for inline mode.
pub fn target(doc: &Document, anchor: &Pos, focus: &Pos, summarize: bool) -> Result<(Target, Option<String>)> {
    let (a, b) = if anchor <= focus { (anchor, focus) } else { (focus, anchor) };
    if a.story != StoryRef::Body || b.story != StoryRef::Body {
        return Err(invalid("Draft with Senko works in the document's body."));
    }
    if a.path.0.len() != 1 || b.path.0.len() != 1 {
        return Err(invalid(IN_TABLE_MESSAGE));
    }
    let body = &doc.body;
    let (ai, bi) = (a.path.0[0] as usize, b.path.0[0] as usize);
    if bi >= body.len() {
        return Err(invalid("The selection isn't in the document."));
    }
    if a != b
        && ai == bi
        && let Block::Para(p) = &*body[ai]
    {
        let (start, end) = (p.clamp(a.off), p.clamp(b.off));
        if start < end && !(start == 0 && end == p.text.len()) && !holds_chip(p, start, end) {
            if let Some(label) = inline_protection(body, ai, p, start, end) {
                return Err(protected(label));
            }
            let keys = vec![ids::content(&body[ai])];
            return Ok((Target::Inline { block: ai, start, end, summarize, keys }, Some(selected_markdown(p, start, end))));
        }
    }
    let protection = labels::protection(body);
    if a == b || (ai..=bi).any(|i| is_table(&body[i]) || protection[i].is_some()) {
        let replacing_empty = body[bi].as_para().is_some_and(Paragraph::is_empty) && protection[bi].is_none();
        return Ok((Target::Insert { block: bi, replacing_empty, keys: vec![ids::content(&body[bi])] }, None));
    }
    Ok((Target::Blocks { start: ai, end: bi + 1, summarize, keys: (ai..=bi).map(|i| ids::id(&body[i], i)).collect() }, None))
}

/// H.4: the request for the model. `selection` is the body selection.
pub fn request(doc: &Document, request: &Request, anchor: &Pos, focus: &Pos) -> Result<Value> {
    let summarize = request.action.as_deref() == Some("summarize");
    let (target, inline_text) = target(doc, anchor, focus, summarize)?;
    let instruction = match (&request.action, &request.instruction) {
        (Some(action), _) => {
            if matches!(target, Target::Insert { .. }) {
                return Err(invalid("Select some text to use this action."));
            }
            instruction(action).ok_or_else(|| invalid(format!("There is no action '{action}'.")))?.to_string()
        }
        (None, Some(typed)) if !trimmed(typed).is_empty() => typed.clone(),
        _ => return Err(invalid("Give an instruction or an action.")),
    };
    let body = &doc.body;
    let numbers = &Numbers::of(doc);
    let mut out = json!({"system": SYSTEM_PROMPT, "maxTokens": MAX_TOKENS});
    let (before_text, after_text, user, selected) = match &target {
        Target::Insert { block, replacing_empty, .. } => {
            let split = if *replacing_empty { *block } else { block + 1 };
            let (b, a) = (before(doc, &body[..split], numbers), after(doc, &body[block + 1..], numbers));
            let user = insert_message(&b, &a, &instruction, &request.attachments);
            (b, a, user, None)
        }
        Target::Inline { block, .. } => {
            let selected = inline_text.unwrap_or_default();
            let (b, a) = (before(doc, &body[..*block], numbers), after(doc, &body[block + 1..], numbers));
            let user = selection_message(&b, &selected, &a, &instruction, &request.attachments);
            (b, a, user, Some(selected))
        }
        Target::Blocks { start, end, .. } => {
            let selected = markdown::export_numbered(doc, &body[*start..*end], numbers);
            let (b, a) = (before(doc, &body[..*start], numbers), after(doc, &body[*end..], numbers));
            let user = selection_message(&b, &selected, &a, &instruction, &request.attachments);
            (b, a, user, Some(selected))
        }
    };
    out["mode"] = json!(match target {
        Target::Insert { .. } => "insert",
        Target::Inline { .. } => "inline",
        Target::Blocks { .. } => "blocks",
    });
    out["selectionTooLong"] = json!(selected.as_ref().is_some_and(|s| s.chars().count() > SELECTION_LIMIT));
    if let Some(selected) = selected {
        out["selected"] = json!(selected);
    }
    out["before"] = json!(before_text);
    out["after"] = json!(after_text);
    out["user"] = json!(user);
    out["instruction"] = json!(instruction);
    out["target"] = serde_json::to_value(&target).unwrap_or(Value::Null);
    Ok(out)
}

// MARK: Keep (H.8)

/// The answer in place of the paragraph's bytes `start..end`, in the look of their first
/// character (its formatting only: never its link or revision marks); links in the answer become
/// hyperlinks. Bookmarks, comment starts and the markers of content controls and editable ranges
/// in the range are kept around the new text; a content control that only ends in the range ends
/// before it and one that only starts there starts after it, so content controls stay nested.
/// Returns the paragraph and the caret (the end of the new text).
fn keep_inline(p: &Paragraph, start: usize, end: usize, answer: &str, hyperlink_style: bool) -> Result<(Paragraph, usize)> {
    let mut p = p.clone();
    let base = p.props_of_char(start).formatting();
    let (mut starts, mut ends) = (Vec::new(), Vec::new());
    // Content controls nest like brackets: the ones closed and the ones left open in the range.
    let (mut closed, mut opened, mut around): (Vec<InlineObject>, Vec<InlineObject>, Vec<InlineObject>) = Default::default();
    let mut k = p.text.get(..start).map_or(0, |t| t.matches(OBJ).count());
    for c in p.text.get(start..end).unwrap_or_default().chars() {
        if c == OBJ {
            match p.objects.get(k) {
                Some(o @ (InlineObject::BookmarkStart { .. } | InlineObject::CommentStart { .. } | InlineObject::PermStart { .. })) => {
                    starts.push(o.clone());
                }
                Some(o @ (InlineObject::BookmarkEnd { .. } | InlineObject::PermEnd { .. })) => ends.push(o.clone()),
                Some(o @ InlineObject::ControlStart { .. }) => opened.push(o.clone()),
                Some(o @ InlineObject::ControlEnd) => match opened.pop() {
                    // Both ends in the range: the control stays around the new text.
                    Some(start) => {
                        around.insert(0, start);
                        ends.insert(0, o.clone());
                    }
                    None => closed.push(o.clone()),
                },
                _ => {}
            }
            k += 1;
        }
    }
    p.delete(start, end).map_err(|_| changed())?;
    let mut at = start;
    for o in closed {
        p.insert_object(at, o, &base).map_err(|_| changed())?;
        at += OBJ.len_utf8();
    }
    let start = at;
    for (text, props) in import::inlines(answer, &base, hyperlink_style) {
        at += p.insert_text(at, &text, &props).map_err(|_| changed())?;
    }
    // What is typed next goes after the ranges kept here, before the controls that start here.
    for (n, o) in opened.into_iter().enumerate() {
        p.insert_object(at + n * OBJ.len_utf8(), o, &base).map_err(|_| changed())?;
    }
    for o in ends.into_iter().rev() {
        p.insert_object(at, o, &base).map_err(|_| changed())?;
    }
    starts.extend(around);
    for o in starts.into_iter().rev() {
        p.insert_object(start, o, &base).map_err(|_| changed())?;
        at += OBJ.len_utf8();
    }
    p.touch();
    Ok((p, at))
}

/// The document with the cleaned answer put at `target`, and where the caret goes (the end of
/// the new text). Refused when a block the target read changed, when the inline range came to hold
/// a tracked change or a field, or when the answer cleans to nothing.
pub fn keep(doc: &Document, target: &Target, answer: &str) -> Result<(Document, Pos)> {
    let body = &doc.body;
    let (read, keys) = target.read();
    if read.is_empty() || read.end > body.len() || read.clone().map(|i| target.key(body, i)).collect::<Vec<_>>() != keys {
        return Err(changed());
    }
    let cleaned = clean(answer);
    if cleaned.is_empty() {
        return Err(invalid(EMPTY_MESSAGE));
    }
    let target_styles = import::Target::of(doc);
    let mut edited = doc.clone();
    if let Target::Inline { block, start, end, summarize: false, .. } = target {
        let Block::Para(p) = &*body[*block] else { return Err(changed()) };
        if let Some(label) = inline_protection(body, *block, p, *start, *end) {
            return Err(protected(label));
        }
        let (mut p, caret) = keep_inline(p, *start, *end, &cleaned, target_styles.hyperlink_style)?;
        direction::mark_paragraph(&doc.styles, &mut p);
        edited.body[*block] = Arc::new(Block::Para(p));
        return Ok((edited, Pos::body(*block, caret)));
    }
    let mut allocate = |req: import::ListRequest| Some(import::allocate_in(Arc::make_mut(&mut edited.numbering), req));
    let mut imported = import::blocks(&cleaned, &target_styles, &mut allocate);
    direction::mark(&doc.styles, &mut imported);
    let mut new: Vec<Arc<Block>> = imported.into_iter().map(Arc::new).collect();
    let replaced = match target {
        Target::Insert { block, replacing_empty: true, .. } => *block..block + 1,
        Target::Insert { block, .. } | Target::Inline { block, .. } => block + 1..block + 1,
        Target::Blocks { end, summarize: true, .. } => *end..*end,
        Target::Blocks { start, end, .. } => *start..*end,
    };
    // Bookmarks follow their text into the answer; ranges that go on past it stay whole.
    carry::place(carry::collect(&edited.body[replaced.clone()]), &mut new);
    let last = new.last().cloned();
    // A section break that a replaced paragraph ended stays, on an empty paragraph after the text.
    for section in edited.body[replaced.clone()].iter().filter_map(|b| b.as_para().and_then(|p| p.section.clone())) {
        let mut p = Paragraph::new();
        p.section = Some(section);
        new.push(Arc::new(Block::Para(p)));
    }
    edited.body.splice(replaced, new);
    tables_apart(&mut edited.body);
    let caret = match last.and_then(|last| edited.body.iter().position(|b| Arc::ptr_eq(b, &last))) {
        Some(i) => match &*edited.body[i] {
            Block::Para(p) => Pos::body(i, p.len()),
            Block::Table(_) => Pos::body(i + 1, 0),
        },
        None => Pos::body(0, 0),
    };
    Ok((edited, caret))
}

/// D.11 for the body: an empty paragraph between two tables, after a last table, and in an empty
/// body.
pub fn tables_apart(body: &mut Vec<Arc<Block>>) {
    let mut at = 1;
    while at < body.len() {
        if is_table(&body[at - 1]) && is_table(&body[at]) {
            body.insert(at, Arc::new(Block::Para(Paragraph::new())));
        }
        at += 1;
    }
    if body.last().is_none_or(|b| is_table(b)) {
        body.push(Arc::new(Block::Para(Paragraph::new())));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_drops_a_single_wrapping_fence() {
        assert_eq!(clean("```markdown\n# Title\n\nBody\n```"), "# Title\n\nBody");
        assert_eq!(clean("```\na()\n```\n\nText\n\n```\nb()\n```"), "```\na()\n```\n\nText\n\n```\nb()\n```");
        assert_eq!(clean(" \n\t "), "");
    }

    #[test]
    fn split_keeps_complete_blocks() {
        assert_eq!(split("A\n\nB\n\nC is stream"), ("A\n\nB".into(), "C is stream".into()));
        assert_eq!(split("# A\nPara"), (String::new(), "# A\nPara".into()));
        assert_eq!(split(""), (String::new(), String::new()));
    }
}
