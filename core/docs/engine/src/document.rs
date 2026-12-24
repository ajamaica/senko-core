//! One open document: a WordCraft `Session` (which always holds exactly one document), a Senko
//! revision, the notes from opening it, and at most one prepared (uncommitted) agent edit.
//!
//! Every method that runs WordCraft code runs it on a [`worker`] with 16 MiB of stack: in place
//! when the caller is on one, otherwise on a scoped worker for the length of the call. Dropping a
//! `DocsDocument` frees it on a worker too.
use std::panic::{AssertUnwindSafe, catch_unwind};

use serde::Deserialize;
use serde_json::{Value, json};
use wordcraft_doc::{Document, StoryRef};
use wordcraft_engine::{CmdError, EditSnapshot, Password, Session};
use wordcraft_layout::display::{DisplayOptions, page_display};

use crate::{Error, ErrorCode, Reason, Result, commands, display, editor, policy, worker};

/// Most commands in one EDIT or PREPARE_EDIT batch.
pub const MAX_BATCH: usize = 256;
/// The undo label of a batch.
pub const EDIT_LABEL: &str = "Senko Edit";
/// Largest raster `WD_PAGE` draws, in pixels (16 MiB of RGBA).
pub const MAX_RASTER_PIXELS: u64 = 1 << 22;
/// Highest raster scale, in pixels per point.
pub const MAX_RASTER_SCALE: f32 = 16.0;
/// The formats `save_as` writes.
pub const SAVE_FORMATS: &[&str] = &["docx", "pdf", "md", "odt", "rtf", "html", "txt"];

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub id: String,
    #[serde(default)]
    pub params: Value,
}

/// Bytes of a saved file, with notes the host shows before sharing or overwriting.
#[derive(Clone, Debug)]
pub struct SaveOutput {
    pub format: String,
    pub bytes: Vec<u8>,
    pub warnings: Vec<String>,
    /// Saved encrypted with the document's password.
    pub encrypted: bool,
}

/// `WD_PAGE`'s request: a page's display list, or with `raster` an area of it as pixels.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageRequest {
    /// 0-based.
    pub page: usize,
    #[serde(default)]
    pub raster: Option<RasterRequest>,
}

/// An area of a page, in points from its top left, drawn at `scale` pixels per point.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RasterRequest {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
    pub scale: f32,
}

/// What `WD_PAGE` returns.
pub enum PageOutput {
    Display(Value),
    /// Premultiplied RGBA, row by row, with its size in `meta`.
    Raster {
        meta: Value,
        pixels: Vec<u8>,
    },
}

/// `WD_HIT`'s request: a point on a page (to a position), a position (to its caret), or a range
/// (to its selection rectangles, D2).
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum HitRequest {
    Selection {
        anchor: Value,
        focus: Value,
        #[serde(default, rename = "pageHint")]
        page_hint: Option<usize>,
    },
    Point {
        page: usize,
        x: f32,
        y: f32,
        #[serde(default)]
        story: Option<Value>,
    },
    Caret {
        pos: Value,
        #[serde(default, rename = "pageHint")]
        page_hint: Option<usize>,
    },
}

pub struct DocsDocument {
    pub(crate) session: Session,
    name: String,
    pub(crate) revision: u64,
    warnings: Vec<String>,
    /// A prepared edit: the state before it, and whether it changed the document.
    pub(crate) pending: Option<(EditSnapshot, bool)>,
    /// Ask Senko's history mark (`WD_HISTORY_MARK`), until a squash or unmark uses it up.
    /// WordCraft's place in the undo history, with the document and selection there.
    mark: Option<(u64, wordcraft_doc::Document, wordcraft_engine::Selection)>,
    /// The digests behind the block ids of the last read or outline.
    pub(crate) ids: crate::ai::ids::Cache,
    /// The list numbers of the last read or export.
    pub(crate) numbers: crate::ai::markdown::NumbersCache,
}

pub(crate) fn guarded<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(Error::engine("WordCraft stopped unexpectedly; nothing was changed.")))
}

/// A WordCraft command error: an unknown command or bad parameters are the caller's (`invalid`),
/// anything else WordCraft's (`engine`).
fn command_error(error: CmdError) -> Error {
    match error {
        CmdError::Unknown(_) | CmdError::Params(_) => Error::invalid(error.to_string()),
        CmdError::Disabled(_) | CmdError::Failed(_) | CmdError::ClipboardEmpty => Error::engine(error),
    }
}

impl DocsDocument {
    /// A blank document named `Document1.docx`.
    pub fn create() -> Result<DocsDocument> {
        worker::run(|| guarded(|| Ok(DocsDocument::wrap(Session::new(Document::new()), "Document1.docx".into(), Vec::new()))))
    }

    /// Opens file bytes after the mobile checks. `name` picks the format, as in WordCraft.
    /// `password` opens a Word document protected with one.
    pub fn open(name: &str, bytes: &[u8], password: Option<&str>) -> Result<DocsDocument> {
        worker::run(|| {
            guarded(|| {
                let opened = policy::open(name, bytes, password)?;
                let mut session = Session::new(opened.doc);
                session.password = opened.password.as_deref().map(Password::new);
                Ok(DocsDocument::wrap(session, name.to_string(), opened.warnings))
            })
        })
    }

    fn wrap(session: Session, name: String, warnings: Vec<String>) -> DocsDocument {
        DocsDocument {
            session,
            name,
            revision: 1,
            warnings,
            pending: None,
            mark: None,
            ids: Default::default(),
            numbers: Default::default(),
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn name(&self) -> &str {
        &self.name
    }
    /// What the host shows about the file before overwriting it.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }
    pub fn is_pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn is_encrypted(&self) -> bool {
        self.session.password.is_some()
    }
    pub fn document(&self) -> &Document {
        &self.session.doc
    }
    /// The number of undo steps.
    pub fn undo_depth(&self) -> usize {
        self.session.undo_depth()
    }

    fn ready(&self) -> Result<()> {
        if self.pending.is_some() {
            return Err(Error::new(ErrorCode::Stale, "An edit is waiting to be kept or discarded."));
        }
        Ok(())
    }

    pub(crate) fn check(&self, revision: u64) -> Result<()> {
        self.ready()?;
        if revision != self.revision {
            return Err(Error::new(
                ErrorCode::Stale,
                format!("The document changed (revision {} is now {}). Read it again and retry.", revision, self.revision),
            ));
        }
        Ok(())
    }

    /// Runs one command at the caller's revision. The revision goes up only when WordCraft
    /// changed the document (its own revision moved); selection, view and queries keep it. A
    /// failed command leaves the document, selection and history as they were.
    pub fn run(&mut self, revision: u64, id: &str, params: Value) -> Result<Value> {
        self.check(revision)?;
        commands::authorize(id, &params)?;
        worker::run(|| self.run_here(id, &params))
    }

    fn run_here(&mut self, id: &str, params: &Value) -> Result<Value> {
        let snapshot = self.session.edit_snapshot();
        let (rev, document) = (self.session.rev(), self.session.document_id());
        let result = guarded(|| self.session.run(id, params).map_err(command_error));
        let requests = std::mem::take(&mut self.session.ui_requests);
        let replaced = self.session.document_id() != document;
        let result = result.and_then(|value| {
            if replaced { Err(Error::engine(format!("`{id}` replaced the document, which Senko doesn't allow."))) } else { Ok(value) }
        });
        match result {
            Ok(value) => {
                if self.session.rev() != rev {
                    self.revision += 1;
                }
                editor::size_reading_page(&mut self.session);
                Ok(json!({"result": value, "revision": self.revision, "requests": requests}))
            }
            Err(error) => {
                if replaced || self.session.rev() != rev {
                    self.session.restore(snapshot);
                    self.session.relayout();
                }
                Err(error)
            }
        }
    }

    /// The size, blocked-command and path checks of a batch, before any runs.
    fn authorize_batch(commands: &[Command]) -> Result<()> {
        if commands.is_empty() || commands.len() > MAX_BATCH {
            return Err(Error::invalid(format!("Send 1 to {MAX_BATCH} commands.")));
        }
        commands.iter().try_for_each(|c| commands::authorize(&c.id, &c.params))
    }

    /// Runs a batch on the current thread (a worker): all or none, as one undo step labelled
    /// [`EDIT_LABEL`] holding the document as it was before the batch. Returns the state before
    /// it (for a prepared edit to go back to), the results, and whether the document changed.
    fn apply_batch(&mut self, commands: &[Command]) -> Result<(EditSnapshot, Vec<Value>, bool)> {
        let (to_rebuild, before) = (self.session.edit_snapshot(), self.session.edit_snapshot());
        let (rev, document, depth) = (self.session.rev(), self.session.document_id(), self.session.undo_depth());
        let mut results = Vec::with_capacity(commands.len());
        for (index, c) in commands.iter().enumerate() {
            // At most one undo step for the batch while it runs, so a long batch never pushes
            // older steps out of a full undo stack.
            if self.session.undo_depth() > depth {
                self.session.join_next_undo();
            }
            let result = guarded(|| self.session.run(&c.id, &c.params).map_err(command_error));
            self.session.ui_requests.clear();
            let result = result.and_then(|value| {
                if self.session.document_id() != document {
                    Err(Error::engine(format!("`{}` replaced the document, which Senko doesn't allow.", c.id)))
                } else {
                    Ok(value)
                }
            });
            match result {
                Ok(value) => results.push(value),
                Err(error) => {
                    self.session.restore(before);
                    self.session.relayout();
                    let message = format!(
                        "Command {} of {} (`{}`) failed, so nothing was changed: {}",
                        index + 1,
                        commands.len(),
                        c.id,
                        error.message
                    );
                    return Err(Error { message, ..error });
                }
            }
        }
        let changed = self.session.rev() != rev;
        if changed {
            // One step, "Senko Edit", back to the document before the batch; redo is cleared.
            let (doc, sel) = (self.session.doc.clone(), self.session.sel.clone());
            self.session.restore(to_rebuild);
            self.session.checkpoint(EDIT_LABEL);
            self.session.doc = doc;
            self.session.sel = sel;
            self.session.touch();
            self.session.clamp_selection();
        }
        Ok((before, results, changed))
    }

    /// All commands or none, as one undo step labelled "Senko Edit".
    pub fn edit(&mut self, revision: u64, commands: &[Command]) -> Result<Value> {
        self.check(revision)?;
        Self::authorize_batch(commands)?;
        worker::run(|| {
            let (before, results, changed) = self.apply_batch(commands)?;
            worker::free(before);
            if changed {
                self.revision += 1;
            }
            Ok(json!({"results": results, "revision": self.revision}))
        })
    }

    /// Applies a batch and returns the `.docx` bytes the host saves before calling
    /// [`commit_edit`](Self::commit_edit). Until then only reads, commit and cancel are allowed.
    pub fn prepare_edit(&mut self, revision: u64, commands: &[Command]) -> Result<Vec<u8>> {
        self.check(revision)?;
        Self::authorize_batch(commands)?;
        worker::run(|| {
            let (before, _, changed) = self.apply_batch(commands)?;
            match self.save_here("docx") {
                Ok(saved) => {
                    self.pending = Some((before, changed));
                    Ok(saved.bytes)
                }
                Err(error) => {
                    self.session.restore(before);
                    self.session.relayout();
                    Err(error)
                }
            }
        })
    }

    pub fn commit_edit(&mut self, revision: u64) -> Result<Value> {
        let Some((before, changed)) = self.pending.take() else {
            return Err(Error::invalid("There is no edit to keep."));
        };
        if revision != self.revision {
            self.pending = Some((before, changed));
            return Err(Error::new(ErrorCode::Stale, "Keep the edit at the revision it was prepared on."));
        }
        if changed {
            self.revision += 1;
        }
        // The snapshot can hold the last reference to the document as it was before the edit.
        worker::free(before);
        Ok(json!({"revision": self.revision}))
    }

    /// Discards a prepared edit. The revision stays where it was. If no worker can start, the
    /// edit stays pending.
    pub fn cancel_edit(&mut self) -> Result<()> {
        let mut pending = self.pending.take();
        if pending.is_none() {
            return Ok(());
        }
        let restored = worker::run(|| {
            if let Some((before, _)) = pending.take() {
                self.session.restore(before);
                self.session.relayout();
            }
            Ok(())
        });
        if pending.is_some() {
            self.pending = pending;
        }
        restored
    }

    /// WD_HISTORY_MARK: remembers where the undo history stands, so a later
    /// [`history_squash`](Self::history_squash) folds every step after it into one. Changes
    /// nothing; a mark already there is replaced. Refused while an edit is prepared.
    pub fn history_mark(&mut self) -> Result<Value> {
        self.ready()?;
        let old = self.mark.replace((self.session.undo_mark(), self.session.doc.clone(), self.session.sel.clone()));
        worker::free(old);
        Ok(json!({"revision": self.revision}))
    }

    /// WD_HISTORY_SQUASH: at `expected`, replaces every undo step since the mark with one step
    /// labelled `label` (default [`EDIT_LABEL`]) that goes back to the document and selection at
    /// the mark, and clears redo. The revision goes up when a step was folded. A missing mark is
    /// `invalid`; a prepared edit or another revision is `stale` and keeps the mark.
    pub fn history_squash(&mut self, expected: u64, label: Option<&str>) -> Result<Value> {
        let label = label.unwrap_or(EDIT_LABEL);
        if label.is_empty() || label.len() > 200 {
            return Err(Error::invalid("The label must be 1 to 200 bytes."));
        }
        self.check(expected)?;
        let (session, mark) = (&mut self.session, &self.mark);
        let Some((at, doc, sel)) = mark else { return Err(Error::invalid("Mark the history before squashing it.")) };
        // WordCraft counts the steps its undo limit pushed out since the mark, so none of the
        // folded steps stays under the new one (patch 0004). If no worker starts, the mark stays.
        let squashed = worker::run(|| guarded(|| Ok(session.squash_undo(*at, doc.clone(), sel.clone(), label))))?;
        worker::free(self.mark.take());
        if squashed > 0 {
            self.revision += 1;
        }
        Ok(json!({"revision": self.revision, "squashed": squashed}))
    }

    /// WD_HISTORY_UNMARK: drops the mark (if any) without folding anything.
    pub fn history_unmark(&mut self) {
        worker::free(self.mark.take());
    }

    /// `docx`, `pdf`, `md`, `odt`, `rtf`, `html` or `txt`. Never touches the file system.
    ///
    /// A file in a format Senko opens is first put through Senko's own open checks
    /// (`policy::check_input`, under the name it is saved as). If Senko couldn't open it again
    /// (a package over 128 MiB uncompressed, say), the save is refused as `limit`/`save_check`
    /// and no bytes come back. A Word document opened with a password is saved encrypted with it.
    pub fn save_as(&mut self, format: &str) -> Result<SaveOutput> {
        worker::run(|| self.save_here(format))
    }

    pub(crate) fn save_here(&mut self, format: &str) -> Result<SaveOutput> {
        if !SAVE_FORMATS.contains(&format) {
            return Err(Error::invalid(format!("Senko can't save as '{format}'. Use {}.", SAVE_FORMATS.join(", "))));
        }
        let name = format!("document.{format}");
        let mut bytes = guarded(|| wordcraft_engine::io::save_bytes(&name, &self.session.doc).map_err(Error::engine))?;
        if format != "pdf" {
            policy::check_input(&name, &bytes).map_err(|e| {
                Error::limit(format!("Senko didn't save this document as {format}, because it couldn't open the file again: {}", e.message))
                    .because(Reason::SaveCheck)
            })?;
        }
        let mut warnings = self.warnings.clone();
        let encrypted = match self.session.password.as_ref() {
            Some(password) if format == "docx" => {
                let plain = zeroize::Zeroizing::new(bytes);
                bytes = guarded(|| wordcraft_docx::encrypt(&plain, password.as_str()).map_err(Error::engine))?;
                true
            }
            Some(_) => {
                warnings.push(format!("This .{format} copy isn't protected with the document's password."));
                false
            }
            None => false,
        };
        Ok(SaveOutput { format: format.into(), bytes, warnings, encrypted })
    }

    pub fn inspect(&mut self) -> Result<Value> {
        worker::run(|| {
            guarded(|| {
                let document = self.session.run("document.inspect", &json!({})).map_err(command_error)?;
                self.session.ui_requests.clear();
                let editor = editor::context(&mut self.session, &document);
                let pages = self.session.layout().pages.len();
                Ok(json!({
                    "name": self.name,
                    "revision": self.revision,
                    "pending": self.pending.is_some(),
                    "warnings": self.warnings,
                    "encrypted": self.session.password.is_some(),
                    "pages": pages,
                    "words": self.session.word_count(),
                    "selection": {"anchor": self.session.sel.anchor, "focus": self.session.sel.focus},
                    "undo": self.session.undo_label(),
                    "redo": self.session.redo_label(),
                    "editor": editor,
                    "document": document,
                }))
            })
        })
    }

    /// WordCraft's catalog without the commands Senko blocks.
    pub fn commands(&self) -> Result<Value> {
        let all = self.session.registry.describe();
        let list: Vec<Value> = all
            .as_array()
            .map(|a| a.iter().filter(|c| c["id"].as_str().is_none_or(|id| commands::blocked_reason(id).is_none())).cloned().collect())
            .unwrap_or_default();
        Ok(Value::Array(list))
    }

    /// `in_header`: the caret is in a header or footer, so the body is dimmed instead of them, as in Word.
    fn display_options(&self, in_header: bool) -> DisplayOptions {
        let view = &self.session.view;
        DisplayOptions {
            dim_header: !in_header,
            dim_body: in_header,
            marks: view.marks,
            markup: view.show_markup,
            hide_ink: view.hide_ink,
            revisions: self.session.prefs.markup.clone(),
            ..DisplayOptions::default()
        }
    }

    /// A page's display list, or an area of it drawn as pixels (at most [`MAX_RASTER_PIXELS`]).
    pub fn page(&mut self, request: &PageRequest) -> Result<PageOutput> {
        if let Some(r) = &request.raster {
            let finite = [r.x, r.y, r.width, r.height, r.scale].iter().all(|v| v.is_finite());
            if !finite || r.width <= 0.0 || r.height <= 0.0 || r.scale <= 0.0 || r.scale > MAX_RASTER_SCALE {
                return Err(Error::invalid(format!("Give a positive width, height and a scale up to {MAX_RASTER_SCALE}.")));
            }
            let pixels = (f64::from(r.width) * f64::from(r.scale)).ceil() * (f64::from(r.height) * f64::from(r.scale)).ceil();
            if pixels > MAX_RASTER_PIXELS as f64 {
                return Err(Error::limit(format!("Draw at most {MAX_RASTER_PIXELS} pixels at once.")));
            }
        }
        worker::run(|| {
            guarded(|| {
                let layout = self.session.layout();
                let pages = layout.pages.len();
                let page = layout
                    .pages
                    .get(request.page)
                    .ok_or_else(|| Error::invalid(format!("The document has {pages} pages; page {} doesn't exist.", request.page)))?;
                let in_header = match self.session.sel.focus.story {
                    StoryRef::Part(id) => layout.pages.iter().any(|p| p.header_story == Some(id) || p.footer_story == Some(id)),
                    StoryRef::Body => false,
                };
                let options = self.display_options(in_header);
                match &request.raster {
                    None => {
                        let draws = page_display(&self.session.doc, page, &options);
                        Ok(PageOutput::Display(json!({
                            "page": request.page,
                            "pages": pages,
                            "number": page.number,
                            "width": page.w,
                            "height": page.h,
                            "items": display::page(&draws),
                        })))
                    }
                    Some(r) => {
                        // The reading view's paper: sepia, or the page drawn dark for inverse.
                        let reading = self.session.view.read_mode.then(|| editor::read_page_color(&self.session));
                        let render = wordcraft_render::RenderOptions {
                            display: options,
                            dark: self.session.view.dark_mode || reading.as_deref() == Some("inverse"),
                            read_paper: (reading.as_deref() == Some("sepia")).then_some(wordcraft_render::SEPIA_PAPER),
                            ..wordcraft_render::RenderOptions::default()
                        };
                        let image = wordcraft_render::render_area(
                            &self.session.doc,
                            page,
                            wordcraft_geom::Rect { x: r.x, y: r.y, w: r.width, h: r.height },
                            r.scale,
                            &render,
                        );
                        let meta = json!({
                            "page": request.page,
                            "pages": pages,
                            "width": image.width,
                            "height": image.height,
                            "format": "rgba8",
                            "premultiplied": true,
                        });
                        Ok(PageOutput::Raster { meta, pixels: image.pixels })
                    }
                }
            })
        })
    }

    /// A point on a page to the document position under it, or a position to its caret.
    pub fn hit(&mut self, request: &HitRequest) -> Result<Value> {
        worker::run(|| {
            guarded(|| {
                let layout = self.session.layout();
                match request {
                    HitRequest::Point { page, x, y, story } => {
                        let story = match story {
                            Some(s) => {
                                serde_json::from_value::<StoryRef>(s.clone()).map_err(|e| Error::invalid(format!("`story`: {e}")))?
                            }
                            // No story given: the header or footer being edited, over its own band of the
                            // page; else the text box under the point; else the body.
                            None => {
                                let edited = match self.session.sel.focus.story {
                                    StoryRef::Part(id) => layout.pages.get(*page).and_then(|p| {
                                        let header = p.header_story == Some(id) && *y < p.body.y;
                                        let footer = p.footer_story == Some(id) && *y > p.body.y + p.body.h;
                                        (header || footer).then_some(StoryRef::Part(id))
                                    }),
                                    StoryRef::Body => None,
                                };
                                edited
                                    .or_else(|| layout.story_at(*page, *x, *y).filter(|s| matches!(s, StoryRef::Part(_))))
                                    .unwrap_or(StoryRef::Body)
                            }
                        };
                        let pos = layout.hit(*page, *x, *y, story);
                        // D2 (review I-9): the picture, chart, diagram or shape under the point, so a tap
                        // selects it (its U+FFFC).
                        let object = layout.object_at_in(*page, *x, *y, 0.0, story).filter(|o| o.text_box.is_none()).and_then(|o| {
                            let at = wordcraft_doc::Pos { story: o.story, path: o.path.clone(), off: o.off };
                            let (kind, alt) = match self.session.doc.para_at(&at)?.object_at(o.off)? {
                                wordcraft_doc::InlineObject::Image { alt, .. } => ("picture", alt.clone()),
                                wordcraft_doc::InlineObject::Graphic { graphic, alt, .. } if graphic.chart.is_some() => {
                                    ("chart", alt.clone())
                                }
                                wordcraft_doc::InlineObject::Graphic { graphic, alt, .. } if graphic.smart_art.is_some() => {
                                    ("diagram", alt.clone())
                                }
                                _ => ("shape", String::new()),
                            };
                            Some(json!({"pos": at, "kind": kind, "alt": alt, "page": o.page, "x": o.rect.x, "y": o.rect.y,
                                        "width": o.rect.w, "height": o.rect.h}))
                        });
                        Ok(json!({"pos": pos, "object": object}))
                    }
                    HitRequest::Selection { anchor, focus, page_hint } => {
                        let parse = |v: &Value| {
                            wordcraft_engine::cmd::parse_pos(v)
                                .ok_or_else(|| Error::invalid("`anchor` and `focus` must be document positions."))
                        };
                        let (a, b) = (self.session.doc.clamp(&parse(anchor)?), self.session.doc.clamp(&parse(focus)?));
                        let rects: Vec<Value> = layout
                            .selection_rects(&self.session.doc, &a, &b, page_hint.unwrap_or(0))
                            .into_iter()
                            .map(|(page, r)| json!({"page": page, "x": r.x, "y": r.y, "width": r.w, "height": r.h}))
                            .collect();
                        Ok(json!({"rects": rects}))
                    }
                    HitRequest::Caret { pos, page_hint } => {
                        let pos =
                            wordcraft_engine::cmd::parse_pos(pos).ok_or_else(|| Error::invalid("`pos` isn't a document position."))?;
                        let caret = layout.caret_on(&self.session.doc.clamp(&pos), page_hint.unwrap_or(0));
                        Ok(
                            json!({"caret": caret.map(|c| json!({"page": c.page, "x": c.x, "top": c.top, "height": c.height, "width": c.width}))}),
                        )
                    }
                }
            })
        })
    }

    /// Fonts were added (`WD_ADD_FONT`): lay the document out again with them.
    pub fn fonts_changed(&mut self) {
        self.session.relayout();
    }
}

impl Drop for DocsDocument {
    /// Frees the document, its history and any pending snapshot on a worker (or leaks them if
    /// none can start; see [`worker::free`]).
    fn drop(&mut self) {
        let session = std::mem::replace(&mut self.session, Session::new(Document::default()));
        worker::free((session, self.pending.take(), self.mark.take(), std::mem::take(&mut self.ids), std::mem::take(&mut self.numbers)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// D2: a range's selection rectangles, one per line it covers, from WordCraft's layout.
    #[test]
    fn a_range_hits_to_its_selection_rectangles() {
        let mut document = DocsDocument::create().expect("create");
        document.run(1, "text.insert", json!({"text": "First line of the paragraph"})).expect("type");
        document.run(2, "text.newParagraph", json!({})).expect("enter");
        document.run(3, "text.insert", json!({"text": "Second"})).expect("type");
        let hit = |request: Value| serde_json::from_value::<HitRequest>(request).expect("request");
        let one = document.hit(&hit(json!({"anchor": {"block": 0, "off": 0}, "focus": {"block": 0, "off": 5}}))).expect("hit");
        let rects = one["rects"].as_array().expect("rects");
        assert_eq!(rects.len(), 1, "{one}");
        assert!(rects[0]["width"].as_f64().unwrap_or(0.0) > 0.0 && rects[0]["page"] == 0);
        // Two paragraphs, backwards: one rectangle per line, top to bottom.
        let two = document.hit(&hit(json!({"anchor": {"block": 1, "off": 3}, "focus": {"block": 0, "off": 2}}))).expect("hit");
        let rects = two["rects"].as_array().expect("rects");
        assert_eq!(rects.len(), 2, "{two}");
        assert!(rects[0]["y"].as_f64() < rects[1]["y"].as_f64());
        // A caret request still answers a caret.
        assert!(document.hit(&hit(json!({"pos": {"block": 0, "off": 1}}))).expect("caret")["caret"].is_object());
        assert!(document.hit(&hit(json!({"anchor": "x", "focus": {"block": 0, "off": 0}}))).is_err());
    }

    /// The commands that replace the session's document are blocked, but one that did anyway is
    /// undone: the document and selection are as they were, and the command fails. (Its undo
    /// history isn't: `Session::set_document` clears it, which a snapshot can't bring back.)
    #[test]
    fn a_command_that_replaces_the_document_is_undone() {
        let mut document = DocsDocument::create().expect("create");
        document.run(1, "text.insert", json!({"text": "kept"})).expect("type");
        worker::run(|| {
            let error = document.run_here("file.new", &json!({})).unwrap_err();
            assert!(error.message.contains("replaced the document"), "{}", error.message);
            let batch = [
                Command { id: "text.insert".into(), params: json!({"text": "x"}) },
                Command { id: "file.new".into(), params: Value::Null },
            ];
            assert!(document.apply_batch(&batch).is_err());
            Ok(())
        })
        .expect("worker");
        assert_eq!(document.revision(), 2);
        assert_eq!(document.document().plain_text(StoryRef::Body), "kept");
    }
}
