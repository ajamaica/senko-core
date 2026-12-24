//! The AI actions that need no document: Markdown import for Draft's preview (and the import
//! cases), and Draft's text helpers (the prompt, cleaning, streaming split, the user message).
use std::collections::BTreeSet;

use serde::Deserialize;
use serde_json::{Value, json};
use wordcraft_doc::numbering::{AbstractNum, ListKind as WordListKind, Num, levels_for};
use wordcraft_doc::{Block, Document};

use super::import::{self, ListKind, Target};
use super::{canonical, draft};
use crate::{Error, Result};

/// The styles a blank WordCraft document defines that the import uses.
const DEFAULT_STYLES: &[&str] = &["Normal", "Title", "Heading1", "Heading2", "Heading3", "Quote", "ListParagraph"];
/// Preview lists are numbered from here, as the import cases' allocator does.
pub const PREVIEW_FIRST_LIST: u32 = 100;

/// `WD_PARSE_MARKDOWN`'s input.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct ParseRequest {
    pub markdown: String,
    /// The paragraph styles the target defines (default: a blank document's).
    #[serde(default)]
    pub styles: Option<Vec<String>>,
    #[serde(default = "yes")]
    pub has_table_grid: bool,
    /// Whether lists can be made (false: items become paragraphs with written markers).
    #[serde(default = "yes")]
    pub numbering: bool,
    /// The section's text width, points (default 468, Letter with 1-inch margins).
    #[serde(default)]
    pub text_width: Option<f32>,
    /// `blocks` (default) or `inlines` (Draft's inline mode).
    #[serde(default)]
    pub mode: Option<String>,
    /// Inline mode: the canonical run properties every run starts from.
    #[serde(default)]
    pub base: Option<Value>,
}

fn yes() -> bool {
    true
}

/// The canonical JSON of the imported blocks (`{"blocks"}`) or runs (`{"inlines"}`).
pub fn parse_markdown(request: &ParseRequest) -> Result<Value> {
    match request.mode.as_deref() {
        None | Some("blocks") => {}
        Some("inlines") => {
            let base = request.base.as_ref().map(canonical::char_props).unwrap_or_default();
            let runs: Vec<Value> =
                import::inlines(&request.markdown, &base, true).iter().map(|(text, props)| canonical::run(text, props)).collect();
            return Ok(json!({"inlines": runs}));
        }
        Some(other) => return Err(Error::invalid(format!("Unknown mode '{other}': use blocks or inlines."))),
    }
    let styles: BTreeSet<String> = match &request.styles {
        Some(list) => list.iter().cloned().collect(),
        None => DEFAULT_STYLES.iter().map(|s| s.to_string()).collect(),
    };
    let width = request.text_width.filter(|w| w.is_finite() && *w > 0.0).unwrap_or(import::DEFAULT_TEXT_WIDTH);
    let target = Target { styles, has_table_grid: request.has_table_grid, text_width: width, hyperlink_style: true };
    // A scratch document holds the preview's lists, numbered 100, 101… in the order they start.
    let mut scratch = Document::new();
    let mut next = 0u32;
    let numbering = request.numbering;
    let mut allocate = |req: import::ListRequest| {
        if !numbering {
            return None;
        }
        let kind = match req.kind {
            ListKind::Bullet => WordListKind::Bullet,
            ListKind::Number => WordListKind::Numbered,
        };
        let id = PREVIEW_FIRST_LIST + next;
        std::sync::Arc::make_mut(&mut scratch.numbering).abstracts.push(AbstractNum {
            id: next,
            name: None,
            levels: levels_for(kind),
            ..AbstractNum::default()
        });
        let mut num = Num { id, abstract_id: next, ..Num::default() };
        if req.kind == ListKind::Number
            && let Some(start) = req.start.filter(|s| *s > 1)
        {
            num.start_overrides.push((req.level, start));
        }
        std::sync::Arc::make_mut(&mut scratch.numbering).nums.push(num);
        next += 1;
        Some(id)
    };
    let blocks: Vec<Block> = import::blocks(&request.markdown, &target, &mut allocate);
    let json: Vec<Value> = blocks.iter().map(|b| canonical::block(&scratch, b)).collect();
    Ok(json!({"blocks": json}))
}

/// `WD_DRAFT_TEXT`'s input.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum DraftText {
    /// The system prompt, the limits and the chips' instructions.
    Prompt,
    /// H.7.
    Clean { text: String },
    /// H.6.
    Split { text: String },
    /// H.4's user message from its parts.
    #[serde(rename_all = "camelCase")]
    Message {
        kind: String,
        before: String,
        after: String,
        #[serde(default)]
        selected: Option<String>,
        instruction: String,
        #[serde(default)]
        attachments: Vec<draft::Attachment>,
    },
}

pub fn draft_text(request: &DraftText) -> Result<Value> {
    Ok(match request {
        DraftText::Prompt => {
            let instructions: serde_json::Map<String, Value> =
                draft::INSTRUCTIONS.iter().map(|(id, text)| (id.to_string(), json!(text))).collect();
            json!({
                "system": draft::SYSTEM_PROMPT,
                "maxTokens": draft::MAX_TOKENS,
                "beforeLimit": draft::BEFORE_LIMIT,
                "afterLimit": draft::AFTER_LIMIT,
                "selectionLimit": draft::SELECTION_LIMIT,
                "attachmentLimit": draft::ATTACHMENT_LIMIT,
                "instructions": instructions,
            })
        }
        DraftText::Clean { text } => json!({"text": draft::clean(text)}),
        DraftText::Split { text } => {
            let (complete, partial) = draft::split(text);
            json!({"complete": complete, "partial": partial})
        }
        DraftText::Message { kind, before, after, selected, instruction, attachments } => {
            let text = match kind.as_str() {
                "insert" => draft::insert_message(before, after, instruction, attachments),
                "selection" => draft::selection_message(before, selected.as_deref().unwrap_or_default(), after, instruction, attachments),
                other => return Err(Error::invalid(format!("Unknown message kind '{other}': use insert or selection."))),
            };
            json!({"text": text})
        }
    })
}
