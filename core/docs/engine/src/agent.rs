//! The AI actions on an open document (design §7.3 D3): the agent tool's read, outline, edit and
//! create-from-Markdown, the Markdown export, and Draft with Senko's request and Keep. The rules
//! live in [`crate::ai`]; this file runs them on the session, with the bridge's revisions, undo
//! steps and prepared edits.
use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use wordcraft_doc::{Block, Document, Paragraph, Pos, StoryRef};
use wordcraft_engine::{EditSnapshot, Selection};

use crate::ai::{direction, draft, edits, import, markdown, read};
use crate::document::{DocsDocument, EDIT_LABEL, guarded};
use crate::{Error, ErrorCode, Result, worker};

/// `WD_READ_BLOCKS`'s input.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    /// `markdown` (default) or `json`.
    #[serde(default)]
    pub format: Option<String>,
    /// Only these blocks, in document order.
    #[serde(default)]
    pub blocks: Option<Vec<String>>,
    /// Only this block and those after it (B.4); `stale_ids` when it isn't current.
    #[serde(default)]
    pub from: Option<String>,
    /// Code points of content shown at most, whole blocks ([`READ_LIMIT`] by default; tests lower it).
    #[serde(default)]
    pub limit: Option<usize>,
}

/// B.4: `read` shows whole blocks up to this many code points of content, so a long document
/// never overruns what one tool result can carry; `next` names the first block left out.
pub const READ_LIMIT: usize = 12_000;

/// `WD_DRAFT_KEEP`'s input: the target `WD_DRAFT_REQUEST` returned and the model's answer.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeepRequest {
    pub target: draft::Target,
    pub answer: String,
}

/// F.3: a body position before the replaced blocks stays, one after them shifts by the change
/// in length, and one inside moves to the start of the first new block.
fn moved(pos: &Pos, prefix: usize, old_len: usize, new_len: usize, suffix: usize) -> Pos {
    let Some(&first) = pos.path.0.first() else { return pos.clone() };
    let index = first as usize;
    if pos.story != StoryRef::Body || index < prefix {
        return pos.clone();
    }
    if index >= old_len - suffix {
        let mut moved = pos.clone();
        moved.path.0[0] = (index + new_len - old_len) as u32;
        return moved;
    }
    Pos::body(prefix.min(new_len.saturating_sub(1)), 0)
}

impl DocsDocument {
    /// The ids of the body's blocks (SPEC "Block ids"). Only blocks not seen by the call before
    /// are hashed.
    fn body_ids(&mut self) -> Vec<String> {
        self.ids.ids(&self.session.doc.body)
    }

    /// How many blocks reads and outlines have hashed for their ids so far: a read of the next
    /// page, or after an edit, hashes only the blocks that are new.
    #[doc(hidden)]
    pub fn hashed_blocks(&self) -> u64 {
        self.ids.hashed()
    }

    /// How many times reads and exports have counted the lists' numbers so far: once for as
    /// long as the document stays the same.
    #[doc(hidden)]
    pub fn counted_lists(&self) -> u64 {
        self.numbers.counts()
    }

    /// SPEC C and B.4: the body as Markdown with block ids, or as canonical JSON; `blocks` picks
    /// some, in document order (any id that isn't current is `stale_ids`).
    pub fn read_blocks(&mut self, request: &ReadRequest) -> Result<Value> {
        let format = request.format.as_deref().unwrap_or("markdown");
        if format != "markdown" && format != "json" {
            return Err(Error::invalid("The format must be markdown or json."));
        }
        worker::run(|| {
            guarded(|| {
                let ids = self.body_ids();
                let doc = &self.session.doc;
                let mut selected: Vec<usize> = match &request.blocks {
                    None => (0..ids.len()).collect(),
                    Some(wanted) => {
                        if wanted.is_empty() {
                            return Err(Error::invalid("Give at least one block id."));
                        }
                        let mut stale: Vec<String> = Vec::new();
                        let current: std::collections::HashSet<&String> = ids.iter().collect();
                        for id in wanted {
                            if !current.contains(id) && !stale.contains(id) {
                                stale.push(id.clone());
                            }
                        }
                        if !stale.is_empty() {
                            return Err(Error { ids: stale, ..Error::new(ErrorCode::StaleIds, edits::STALE_MESSAGE) });
                        }
                        let wanted: std::collections::HashSet<&String> = wanted.iter().collect();
                        (0..ids.len()).filter(|i| wanted.contains(&ids[*i])).collect()
                    }
                };
                if let Some(from) = &request.from {
                    let Some(start) = ids.iter().position(|id| id == from) else {
                        return Err(Error { ids: vec![from.clone()], ..Error::new(ErrorCode::StaleIds, edits::STALE_MESSAGE) });
                    };
                    selected.retain(|&i| i >= start);
                }
                // Whole blocks up to the limit, the first one always: a page the agent can carry,
                // and `next` to continue from.
                let limit = request.limit.unwrap_or(READ_LIMIT);
                let numbers = self.numbers.of(doc);
                let mut total = 0;
                let mut kept = 0;
                for &i in &selected {
                    let piece = if format == "json" {
                        read::json(doc, &doc.body, &ids, &[i]).to_string().chars().count()
                    } else {
                        read::markdown(doc, &doc.body, &ids, &[i], numbers).chars().count() + 1
                    };
                    if kept > 0 && total + piece > limit {
                        break;
                    }
                    total += piece;
                    kept += 1;
                }
                let next = (kept < selected.len()).then(|| ids[selected[kept]].clone());
                let shown = &selected[..kept];
                let content = if format == "json" {
                    read::json(doc, &doc.body, &ids, shown)
                } else {
                    json!(read::markdown(doc, &doc.body, &ids, shown, numbers))
                };
                let mut out = json!({"format": format, "content": content, "ids": ids});
                if let Some(next) = next {
                    out["next"] = json!(next);
                }
                Ok(out)
            })
        })
    }

    /// B.5: one entry per body block, and the card's plain text.
    pub fn outline(&mut self) -> Result<Value> {
        worker::run(|| {
            guarded(|| {
                let ids = self.body_ids();
                let doc = &self.session.doc;
                Ok(json!({"blocks": read::outline(doc, &doc.body, ids), "plainText": read::plain_text(&doc.body)}))
            })
        })
    }

    /// The Markdown export of the whole body.
    pub fn markdown(&mut self) -> Result<String> {
        worker::run(|| {
            guarded(|| {
                let doc = &self.session.doc;
                Ok(markdown::export_numbered(doc, &doc.body, self.numbers.of(doc)))
            })
        })
    }

    /// What an edit returns: the revision, the body's size and its plain text (for the card).
    fn summary(&self) -> Value {
        let body = &self.session.doc.body;
        json!({"revision": self.revision, "blocks": body.len(), "plainText": read::plain_text(body)})
    }

    /// Puts `doc` in the session as one undo step `label`, the selection moved as F.3 says (or set
    /// to `caret`). Returns the state before, for a prepared edit, and whether anything changed.
    fn replace_document(&mut self, label: &str, doc: Document, caret: Option<Pos>) -> (EditSnapshot, bool) {
        let snapshot = self.session.edit_snapshot();
        if doc.body == self.session.doc.body && doc.numbering == self.session.doc.numbering && doc.media == self.session.doc.media {
            return (snapshot, false);
        }
        let (old, new) = (&self.session.doc.body, &doc.body);
        let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
        let room = old.len().min(new.len()) - prefix;
        let suffix = old.iter().rev().zip(new.iter().rev()).take(room).take_while(|(a, b)| a == b).count();
        let (old_len, new_len) = (old.len(), new.len());
        self.session.checkpoint(label);
        let sel = match caret {
            Some(caret) => Selection::caret(caret),
            None => Selection {
                anchor: moved(&self.session.sel.anchor, prefix, old_len, new_len, suffix),
                focus: moved(&self.session.sel.focus, prefix, old_len, new_len, suffix),
            },
        };
        self.session.doc = doc;
        self.session.sel = sel;
        self.session.touch();
        self.session.close_typing();
        self.session.clamp_selection();
        (snapshot, true)
    }

    /// D: the ops file as the agent wrote it, applied all or nothing as one undo step "Senko Edit".
    pub fn agent_edit(&mut self, revision: u64, ops: &[u8]) -> Result<Value> {
        self.check(revision)?;
        let ops = edits::parse(ops)?;
        worker::run(|| {
            guarded(|| {
                let outcome = edits::apply(&self.session.doc, &ops)?;
                let (before, changed) = self.replace_document(EDIT_LABEL, outcome.doc, None);
                worker::free(before);
                if changed {
                    self.revision += 1;
                }
                let mut out = self.summary();
                out["changed"] = json!(outcome.changed);
                Ok(out)
            })
        })
    }

    /// [`agent_edit`](Self::agent_edit) as a prepared edit: the summary and the `.docx` bytes to
    /// persist, then `commit_edit` or `cancel_edit`.
    pub fn prepare_agent_edit(&mut self, revision: u64, ops: &[u8]) -> Result<(Value, Vec<u8>)> {
        self.check(revision)?;
        let ops = edits::parse(ops)?;
        worker::run(|| {
            guarded(|| {
                let outcome = edits::apply(&self.session.doc, &ops)?;
                let (before, changed) = self.replace_document(EDIT_LABEL, outcome.doc, None);
                match self.save_here("docx") {
                    Ok(saved) => {
                        let mut out = self.summary();
                        out["changed"] = json!(outcome.changed);
                        out["revision"] = json!(self.revision + u64::from(changed));
                        self.pending = Some((before, changed));
                        Ok((out, saved.bytes))
                    }
                    Err(error) => {
                        self.session.restore(before);
                        self.session.relayout();
                        Err(error)
                    }
                }
            })
        })
    }

    /// B.3 `create --from-markdown`: the body becomes the imported blocks (one empty paragraph
    /// when there are none); the section properties stay. One undo step "Senko Edit".
    pub fn set_markdown(&mut self, revision: u64, markdown: &str) -> Result<Value> {
        self.check(revision)?;
        worker::run(|| {
            guarded(|| {
                let mut doc = self.session.doc.clone();
                let target = import::Target::of(&doc);
                let mut allocate = |req: import::ListRequest| Some(import::allocate_in(Arc::make_mut(&mut doc.numbering), req));
                let mut blocks = import::blocks(markdown, &target, &mut allocate);
                direction::mark(&doc.styles, &mut blocks);
                doc.body = blocks.into_iter().map(Arc::new).collect();
                if doc.body.is_empty() {
                    doc.body.push(Arc::new(Block::Para(Paragraph::new())));
                }
                draft::tables_apart(&mut doc.body);
                let (before, changed) = self.replace_document(EDIT_LABEL, doc, Some(Pos::body(0, 0)));
                worker::free(before);
                if changed {
                    self.revision += 1;
                }
                Ok(self.summary())
            })
        })
    }

    /// H.4: Draft's request on the selection (the session's unless the request gives one).
    pub fn draft_request(&mut self, request: &draft::Request) -> Result<Value> {
        let (anchor, focus) = match &request.selection {
            Some(s) => {
                let parse = |v: &Value| {
                    wordcraft_engine::cmd::parse_pos(v).ok_or_else(|| Error::invalid("The selection isn't a document position."))
                };
                (parse(&s.anchor)?, parse(&s.focus)?)
            }
            None => (self.session.sel.anchor.clone(), self.session.sel.focus.clone()),
        };
        worker::run(|| guarded(|| draft::request(&self.session.doc, request, &anchor, &focus)))
    }

    /// H.8: Keep, as one undo step "Draft with Senko". `stale` ("The document changed. Retry?")
    /// when a block the target read changed since the request.
    pub fn draft_keep(&mut self, revision: u64, keep: &KeepRequest) -> Result<Value> {
        self.check(revision)?;
        worker::run(|| {
            guarded(|| {
                let (doc, caret) = draft::keep(&self.session.doc, &keep.target, &keep.answer)?;
                let (before, changed) = self.replace_document(draft::KEEP_LABEL, doc, Some(caret));
                worker::free(before);
                if changed {
                    self.revision += 1;
                }
                Ok(json!({"revision": self.revision, "selection": {"anchor": self.session.sel.anchor, "focus": self.session.sel.focus}}))
            })
        })
    }
}
