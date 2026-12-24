//! DeckCraft on-device adapter. No filesystem or desktop UI dispatch crosses this API.
#![forbid(unsafe_code)]

use deckcraft_engine::{DocState, PointerEvent, Session, ToolKind, model, render};
use serde_json::{Value, json};
use std::{
    io::{Cursor, Read, Write},
    sync::Arc,
};

mod admit;
mod forms;
#[cfg(test)]
mod host_commands;
mod ink;
mod playback;
mod show;
pub use playback::DeckPlayback;
mod native_text;
pub use show::DeckShow;

pub const UPSTREAM_REV: &str = "99f845c691382f9d6e38d224cd19b617ac49096d";
pub const MAX_FILE: usize = 128 << 20;
const MAX_INFLATED: u64 = 256 << 20;
const MAX_COMMAND: usize = 16 << 20;
pub type Result<T> = std::result::Result<T, String>;
pub fn register_font(bytes: &[u8]) -> Result<()> {
    if deckcraft_fonts::FontDb::global().add_font(bytes.to_vec()) == 0 {
        return Err("This font could not be read.".into());
    }
    Ok(())
}

pub struct Deck {
    session: Session,
    revision: u64,
    clock: std::time::Instant,
    gif_clock: std::collections::HashMap<model::ShapeId, (Option<f64>, f64)>,
}

/// The history label of the one step an Ask Senko request leaves (spec 2026-10-15 §5).
pub const SENKO_EDIT: &str = "Senko edit";

/// The undo history as it stood when Ask Senko began changing the deck (SD_HISTORY_MARK). The bridge keeps one per session.
#[derive(Clone, Debug)]
pub struct HistoryMark {
    depth: usize,
    doc: Arc<model::Presentation>,
    selection: deckcraft_engine::Selection,
    vertex_kind: Option<(model::ShapeId, usize, usize, String)>,
}

impl HistoryMark {
    /// Undo steps when the mark was taken.
    pub fn depth(&self) -> usize {
        self.depth
    }
}

impl Deck {
    pub fn create(params: &Value) -> Result<Self> {
        validate_params(params, 0)?;
        let mut session = Session::new();
        session.execute("file.new", params).map_err(|e| e.to_string())?;
        if let Some(title) = params["title"].as_str() {
            let state = session.doc_mut().map_err(|e| e.to_string())?;
            Arc::make_mut(&mut state.doc).props.title = title.to_owned();
            state.saved_doc = state.doc.clone();
        }
        session.prefs.undo_limit = 100;
        session.doc_mut().map_err(|e| e.to_string())?.history.limit = 100;
        let deck = Self { session, revision: 1, clock: std::time::Instant::now(), gif_clock: Default::default() };
        deck.validate_document()?;
        Ok(deck)
    }

    pub fn open(name: &str, bytes: &[u8]) -> Result<Self> {
        if bytes.len() > MAX_FILE {
            return Err("Presentation exceeds the 128 MiB import budget.".into());
        }
        if bytes.starts_with(b"PK") {
            validate_archive(bytes)?;
        }
        let mut document = deckcraft_engine::cmd::file::open_presentation(name, bytes).map_err(|e| e.to_string())?;
        ink::flatten_stepped_runs(&mut document);
        let mut session = Session::new();
        session.add_document(DocState::new(document, None, name.to_owned()));
        session.prefs.undo_limit = 100;
        session.doc_mut().map_err(|e| e.to_string())?.history.limit = 100;
        let deck = Self { session, revision: 1, clock: std::time::Instant::now(), gif_clock: Default::default() };
        deck.validate_document()?;
        Ok(deck)
    }

    /// Host acknowledges that these bytes were persisted atomically.
    pub fn mark_saved(&mut self) -> Result<()> {
        let state = self.session.doc_mut().map_err(|e| e.to_string())?;
        state.saved_doc = state.doc.clone();
        Ok(())
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    /// Copy-on-write fork retains selection, clipboard, history and active pointer interaction. It leaves the
    /// engine's journal behind: a list of every command run with its parameters, a pasted picture's bytes included,
    /// which nothing here reads and every edit and every query would otherwise copy.
    pub fn fork(&self) -> Result<Self> {
        let mut session = Session::new();
        session.add_document(self.session.doc().map_err(|e| e.to_string())?.clone());
        session.prefs = self.session.prefs.clone();
        session.clipboard = self.session.clipboard.clone();
        session.tool = self.session.tool.clone();
        session.painter = self.session.painter.clone();
        session.anim_painter = self.session.anim_painter.clone();
        session.default_look = self.session.default_look.clone();
        session.media_status = self.session.media_status.clone();
        session.gif_paused = self.session.gif_paused.clone();
        session.mac_keys = self.session.mac_keys;
        session.ui_requests = self.session.ui_requests.clone();
        Ok(Self { session, revision: self.revision, clock: self.clock, gif_clock: self.gif_clock.clone() })
    }

    pub fn inspect(&mut self) -> Result<Value> {
        let mut document = self.session.execute("document.inspect", &json!({})).map_err(|e| e.to_string())?;
        let state = self.session.doc().map_err(|e| e.to_string())?;
        document["masters"] = json!(state.doc.masters.iter().enumerate().map(|(i,m)|json!({"index":i,"name":m.name,"layouts":m.layouts.iter().enumerate().map(|(j,l)|json!({"index":j,"id":l.id,"name":l.name})).collect::<Vec<_>>()})).collect::<Vec<_>>());
        document["customShows"] = json!(state.doc.custom_shows);
        document["showSettings"] = json!(state.doc.show);
        document["guides"] = json!(state.doc.guides);
        document["media"] = json!(
            state
                .doc
                .media
                .iter()
                .map(|m| json!({"id":m.id,"name":m.name,"type":m.content_type,"bytes":m.data.len(),"linked":m.link.is_some()}))
                .collect::<Vec<_>>()
        );
        let mut slide = if state.selection.target != deckcraft_engine::Target::Slides {
            let (shapes, ctx, name) = match state.selection.target {
                deckcraft_engine::Target::Master { master } => {
                    let m = state.doc.masters.get(master).ok_or("Master no longer exists.")?;
                    (&m.shapes, model::resolve::Ctx::for_master(&state.doc, m), m.name.clone())
                }
                deckcraft_engine::Target::Layout { master, layout } => {
                    let m = state.doc.masters.get(master).ok_or("Master no longer exists.")?;
                    let l = m.layouts.get(layout).ok_or("Layout no longer exists.")?;
                    (&l.shapes, model::resolve::Ctx::for_layout(&state.doc, m, l), l.name.clone())
                }
                page @ (deckcraft_engine::Target::Handout | deckcraft_engine::Target::NotesMaster) => {
                    let m = deckcraft_engine::page_master(&state.doc, page).ok_or("Master no longer exists.")?;
                    (&m.shapes, model::resolve::Ctx::for_master(&state.doc, m), m.name.clone())
                }
                deckcraft_engine::Target::Slides => return Err("Invalid editing target.".into()),
            };
            json!({"title": name, "shapes": shapes.iter().map(|sh| deckcraft_engine::cmd::inspect::shape_summary(Some(&ctx), sh, 0)).collect::<Vec<_>>()})
        } else if state.doc.slides.is_empty() {
            Value::Null
        } else {
            self.session.execute("slide.inspect", &json!({})).map_err(|e| e.to_string())?
        };
        let state = self.session.doc().map_err(|e| e.to_string())?;
        if let Some(shapes) = slide["shapes"].as_array_mut() {
            for summary in shapes {
                if let Some(shape) =
                    summary["id"].as_u64().and_then(|id| u32::try_from(id).ok()).and_then(|id| state.shape(model::ShapeId(id)))
                {
                    let x = deckcraft_engine::cmd::xfrm_of(&state.doc, &state.selection, shape);
                    let (handles, rotate) = deckcraft_engine::tools::box_handles(&x);
                    summary["handles"] = json!(handles.map(|p| [p.x, p.y]));
                    summary["rotationHandle"] = json!([rotate.x, rotate.y]);
                    summary["adjustments"] = json!(
                        render::shape_geometry(shape, x.w, x.h)
                            .handles
                            .iter()
                            .map(|h| {
                                let p = x.affine() * h.pos;
                                json!({"index":h.index,"point":[p.x,p.y]})
                            })
                            .collect::<Vec<_>>()
                    );
                }
            }
        }
        Ok(json!({"revision": self.revision, "document": document, "slide": slide,
            "gifs": self.gif_info(), "canvas": self.canvas_state(), "requests": std::mem::take(&mut self.session.ui_requests)}))
    }

    pub fn clipboard(&self) -> deckcraft_engine::Clipboard {
        self.session.clipboard.clone()
    }
    pub fn set_clipboard(&mut self, clipboard: deckcraft_engine::Clipboard) {
        self.session.clipboard = clipboard;
    }
    pub fn clipboard_bytes(&self) -> Result<Vec<u8>> {
        let clip = &self.session.clipboard;
        let mut doc = (*self.session.doc().map_err(|e| e.to_string())?.doc).clone();
        doc.media = clip.media.clone();
        if !clip.slides.is_empty() {
            doc.slides = clip.slides.iter().cloned().map(Arc::new).collect();
        } else {
            let mut slide = doc.slides.first().map(|s| (**s).clone()).ok_or("Create a slide before copying.")?;
            slide.shapes = clip.shapes.clone();
            slide.notes = Default::default();
            slide.animations.clear();
            slide.comments.clear();
            doc.slides = vec![Arc::new(slide)];
        }
        doc.props.category = "SenkoClipboard".into();
        doc.props.comments = serde_json::to_string(&json!({"slides":!clip.slides.is_empty(),"text":clip.text,"plain":clip.plain}))
            .map_err(|e| e.to_string())?;
        let bytes = deckcraft_format::save(&doc).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_FILE {
            return Err("Clipboard exceeds the on-device budget.".into());
        }
        Ok(bytes)
    }
    pub fn clipboard_from_bytes(&mut self, bytes: &[u8]) -> Result<()> {
        let loaded = Self::open("Clipboard.deckcraft", bytes)?;
        let doc = &loaded.session.doc().map_err(|e| e.to_string())?.doc;
        if doc.props.category != "SenkoClipboard" {
            return Err("This is not a Slides clipboard item.".into());
        }
        let meta: Value = serde_json::from_str(&doc.props.comments).map_err(|e| e.to_string())?;
        self.session.clipboard = deckcraft_engine::Clipboard {
            shapes: if meta["slides"] == true { Vec::new() } else { doc.slides.first().map(|s| s.shapes.clone()).unwrap_or_default() },
            slides: if meta["slides"] == true { doc.slides.iter().map(|s| (**s).clone()).collect() } else { Vec::new() },
            media: doc.media.clone(),
            text: serde_json::from_value(meta["text"].clone()).map_err(|e| e.to_string())?,
            plain: meta["plain"].as_str().unwrap_or("").to_string(),
            ..Default::default()
        };
        Ok(())
    }
    fn gif_info(&self) -> Value {
        let Some(state) = self.session.active() else { return json!([]) };
        let mut gifs = Vec::new();
        model::walk(state.shapes(), &mut |shape, _| {
            if let model::ShapeKind::Picture { fill } = &shape.kind
                && state.doc.media(fill.media).is_some_and(|media| media.content_type == "image/gif")
            {
                gifs.push(json!({"id":shape.id,"name":shape.name,"paused":self.session.gif_paused.contains(&shape.id)}));
            }
        });
        json!(gifs)
    }
    fn gif_time(&self, id: model::ShapeId) -> f64 {
        self.gif_clock
            .get(&id)
            .map(|(paused, offset)| paused.unwrap_or(self.clock.elapsed().as_secs_f64() - offset))
            .unwrap_or(self.clock.elapsed().as_secs_f64())
    }
    pub fn sync_playback(&self, playback: &mut DeckPlayback) -> Result<bool> {
        playback.sync_document(&self.session.doc().map_err(|e| e.to_string())?.doc)
    }
    pub fn canvas_state(&self) -> Value {
        let tool = &self.session.tool;
        json!({"kind":tool.kind,"drawingFreeform":tool.drawing_freeform(),"preview":tool.preview,"marquee":tool.marquee,
            "guides":tool.guides,"sites":tool.sites.iter().map(|p|[p.x,p.y]).collect::<Vec<_>>(),
            "glue":tool.glue.map(|p|[p.x,p.y]),"path":tool.path_preview.iter().map(|p|[p.x,p.y]).collect::<Vec<_>>(),
            "smooth":tool.path_smooth,"closing":tool.path_closing,"ink":tool.ink_preview,"hasGifs":self.gif_info().as_array().is_some_and(|gifs|gifs.iter().any(|gif|gif["paused"]!=true))})
    }
    pub fn resume_tool(&mut self, tool: ToolKind, expected: u64) -> Result<()> {
        self.check_revision(expected)?;
        if self.session.tool.kind != tool {
            self.set_tool(tool, expected)?;
        }
        Ok(())
    }
    pub fn finish_path(&mut self, closed: bool, cancel: bool, expected: u64) -> Result<()> {
        self.check_revision(expected)?;
        let mut draft = self.fork()?;
        if !cancel {
            draft.session.finish_freeform(closed).map_err(|e| e.to_string())?;
        }
        draft.session.set_tool(ToolKind::Select);
        draft.session.tool.path_preview.clear();
        draft.validate_document()?;
        draft.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        *self = draft;
        Ok(())
    }
    /// Queries run on a fork: galleries, inspectors and review never dirty a document or consume
    /// an undo step. Only commands explicitly declared read-only by upstream can use this API.
    pub fn query(&self, id: &str, params: &Value) -> Result<Value> {
        validate_params(params, 0)?;
        host_files(id, params)?;
        if id == "ui.clipboardText" {
            return Ok(json!({"text":self.session.clipboard.plain}));
        }
        if id == "ui.table" {
            let state = self.session.doc().map_err(|e| e.to_string())?;
            let shape = picked_shape(state, params)?;
            let model::ShapeKind::Table(table) = &shape.kind else { return Err("Select a table first.".into()) };
            return Ok(json!({"id":shape.id,"revision":self.revision,"columns":table.cols,
                "rows":table.rows.iter().map(|row|json!({"height":row.height,"cells":row.cells.iter().map(|cell|json!({"text":cell.text.paragraphs.iter().map(|p|p.text()).collect::<Vec<_>>().join("\n"),"covered":cell.is_covered(),"colSpan":cell.grid_span.max(1),"rowSpan":cell.row_span.max(1)})).collect::<Vec<_>>()})).collect::<Vec<_>>()}));
        }
        if id == "ui.outline" {
            let doc = &self.session.doc().map_err(|e| e.to_string())?.doc;
            return Ok(json!(
                doc.slides
                    .iter()
                    .enumerate()
                    .map(|(index, slide)| {
                        let mut items = Vec::new();
                        model::walk(&slide.shapes, &mut |shape, depth| {
                            if let Some(text) = &shape.text {
                                items.push(json!({"id":shape.id,"name":shape.name,"depth":depth,
                            "title":shape.ph_type().is_some_and(|k|k.is_title()),
                            "text":text.paragraphs.iter().map(|p|p.text()).collect::<Vec<_>>().join("\n")}));
                            }
                        });
                        json!({"index":index,"id":slide.id,"title":slide.title(),"hidden":slide.hidden,"items":items})
                    })
                    .collect::<Vec<_>>()
            ));
        }
        if id == "ui.textDraft" {
            return self.text_draft(params);
        }
        if id == "ui.gradientPresets" {
            return self.gradient_presets(params);
        }
        if id == "ui.formValues" {
            return self.form_values(params);
        }
        if id == "ui.prefs" {
            return serde_json::to_value(&self.session.prefs).map_err(|e| e.to_string());
        }
        if id == "ui.fonts" {
            return Ok(json!(deckcraft_fonts::FontDb::global().families()));
        }
        if id == "ui.fontRequests" {
            let doc = &self.session.doc().map_err(|e| e.to_string())?.doc;
            let mut names = std::collections::BTreeSet::new();
            let mut visit = |shape: &model::Shape, _: usize| {
                if let Some(text) = &shape.text {
                    for p in &text.paragraphs {
                        for r in &p.runs {
                            for font in [&r.props.font, &r.props.font_ea, &r.props.font_cs, &r.props.font_sym].into_iter().flatten() {
                                if !font.starts_with('+') {
                                    names.insert(font.clone());
                                }
                            }
                        }
                    }
                }
            };
            for slide in &doc.slides {
                model::walk(&slide.shapes, &mut visit);
            }
            for master in &doc.masters {
                model::walk(&master.shapes, &mut visit);
                for layout in &master.layouts {
                    model::walk(&layout.shapes, &mut visit);
                }
            }
            for master in &doc.masters {
                names.insert(master.theme.fonts.major.latin.clone());
                names.insert(master.theme.fonts.minor.latin.clone());
            }
            return Ok(json!(names));
        }
        if id == "ui.icons" {
            return Ok(self.icons());
        }
        if id == "ui.find" {
            return self.find(params);
        }
        if id == "ui.catalog" {
            let mut catalog: Value = serde_json::from_str(include_str!("../controls.json")).map_err(|e| e.to_string())?;
            let themes = self.query("design.themes", &json!({}))?;
            let state = self.session.doc().map_err(|e| e.to_string())?;
            catalog["galleries"] = json!({
                "shapes": self.query("shape.presets", &json!({}))?, "fonts": self.query("ui.fonts", &json!({}))?,
                "themes": themes["themes"], "fontSchemes": themes["fontSchemes"], "colorSchemes": themes["colorSchemes"],
                "objects": ({let mut objects=Vec::new();model::walk(state.shapes(),&mut |shape,depth| objects.push(json!({"id":shape.id,"label":format!("{}{}", "  ".repeat(depth),shape.name)})));objects}),
                "tableStyles": model::table::table_styles().iter().map(|(id,label)|json!({"name":id,"label":label})).collect::<Vec<_>>(),
                "transitions": self.query("transition.list", &json!({}))?,
                "animations": self.query("animation.list", &json!({}))?,
                "layouts": state.doc.masters.iter().flat_map(|m| m.layouts.iter().map(move |l| json!({"name":l.name,"label":format!("{} · {}",m.name,l.name),"id":l.id}))).collect::<Vec<_>>()
            });
            for (name, entries) in self.form_galleries() {
                catalog["galleries"][name] = entries;
            }
            return Ok(catalog);
        }
        let spec = deckcraft_engine::find_command(id).ok_or("Unknown presentation query.")?;
        if spec.journal || spec.undoable {
            return Err("Use an editing transaction for this command.".into());
        }
        self.fork()?.session.execute(id, params).map_err(|e| e.to_string())
    }

    pub fn commands(&self) -> Value {
        json!(
            self.session
                .commands()
                .into_iter()
                .map(|info| {
                    let mut value = serde_json::to_value(&info).unwrap_or(Value::Null);
                    // The pinned engine handles patterns here, but omits them from its help string.
                    if info.id == "design.background" {
                        value["params"] = json!(format!("{} | pattern?: {{preset, fg, bg}}", info.params));
                    }
                    // Here these also take the objects to format; the pinned engine only formats the selection.
                    if admit::formats_named_objects(info.id) {
                        value["params"] =
                            json!(format!("{} + id? | ids?: objects to format, cell?: [row, col] of a table `id`", info.params));
                    }
                    if let Some(spec) = deckcraft_engine::find_command(info.id) {
                        value["readOnly"] = json!(!spec.journal && !spec.undoable);
                    }
                    if let Some(state) = self.session.active() {
                        let selected: Vec<_> = state.selection.shapes.iter().filter_map(|id| state.shape(*id)).collect();
                        let required = if info.id.starts_with("table.") {
                            Some("table")
                        } else if info.id.starts_with("chart.") {
                            Some("chart")
                        } else if info.id.starts_with("picture.") {
                            Some("picture")
                        } else if info.id == "media.options" || info.id == "media.posterFrame" {
                            Some("media")
                        } else {
                            None
                        };
                        if let Some(kind) = required
                            && !selected.iter().any(|shape| {
                                if kind == "media" { matches!(shape.kind, model::ShapeKind::Media(_)) } else { shape.kind_name() == kind }
                            })
                        {
                            value["enabled"] = json!(false);
                            value["disabled_reason"] = json!(format!("Select a {kind} object."));
                        }
                    }
                    if let Some(reason) = self.session.active().and_then(|state| nothing_to_do(state, info.id)) {
                        value["enabled"] = json!(false);
                        value["disabled_reason"] = json!(reason);
                    }
                    if let Err(reason) = command_policy(info.id) {
                        value["enabled"] = json!(false);
                        value["hostRequired"] = json!(true);
                        value["disabled_reason"] = json!(reason);
                    }
                    value
                })
                .collect::<Vec<_>>()
        )
    }

    /// All changes execute on a fork. Failure leaves the original session, view and history intact.
    pub fn execute(&mut self, id: &str, params: &Value, expected: u64) -> Result<Value> {
        self.execute_with(id, params, expected, Self::admit)
    }

    /// `admit` is [`Deck::admit`]; the tests also run a command the way the engine alone would take it.
    fn execute_with(
        &mut self,
        id: &str,
        params: &Value,
        expected: u64,
        admit: fn(&mut Self, &str, &Value) -> Result<Value>,
    ) -> Result<Value> {
        self.check_revision(expected)?;
        command_policy(id)?;
        host_files(id, params)?;
        validate_params(params, 0)?;
        if id == "insert.table"
            && params
                .get("rows")
                .and_then(Value::as_u64)
                .unwrap_or(3)
                .saturating_mul(params.get("cols").and_then(Value::as_u64).unwrap_or(3))
                > 100_000
        {
            return Err("Choose at most 100,000 table cells.".into());
        }
        if serde_json::to_vec(params).map_err(|e| e.to_string())?.len() > MAX_COMMAND {
            return Err("Editing parameters exceed 16 MiB.".into());
        }
        let mut draft = self.fork()?;
        let mut adapted = admit(&mut draft, id, params)?;
        if id == "insert.textBox" && params["_equation"] == true {
            adapted["text"] = json!(pretty_equation(params["text"].as_str().unwrap_or("")));
        }
        let result = draft.session.execute(id, &adapted).map_err(|e| e.to_string())?;
        if admit::formats_named_objects(id)
            && params.get("cell").is_some_and(|cell| !cell.is_null())
            && draft.session.doc().is_ok_and(|s| s.selection.text.is_some())
        {
            draft.session.execute("text.exit", &json!({})).map_err(|e| e.to_string())?;
        }
        if id == "insert.textBox" && params["_equation"] == true {
            for (command, options) in [
                ("text.exit", json!({})),
                ("format.font", json!({"family":"Liberation Serif"})),
                ("format.italic", json!({"on":true})),
                ("format.size", json!({"size":28})),
            ] {
                draft.session.execute(command, &options).map_err(|e| e.to_string())?;
            }
            draft.coalesce_history(self)?;
        }
        if id == "media.gifPlay" {
            for gif in draft.gif_info().as_array().into_iter().flatten() {
                let id = model::ShapeId(gif["id"].as_u64().unwrap_or(0) as u32);
                let old_paused = self.session.gif_paused.contains(&id);
                let paused = draft.session.gif_paused.contains(&id);
                if old_paused != paused {
                    let t = self.gif_time(id);
                    draft.gif_clock.insert(id, if paused { (Some(t), 0.0) } else { (None, draft.clock.elapsed().as_secs_f64() - t) });
                }
            }
        }
        if id == "shape.effects" && params["_nativeForm"] == true {
            draft.preserve_native_effect_colors(self, params)?;
            draft.coalesce_history(self)?;
        }
        draft.preserve_native_fill_colors(self, id, params)?;
        draft.validate_document()?;
        draft.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        *self = draft;
        Ok(result)
    }

    /// Binary picker payloads avoid the command JSON budget and host paths. Relinking embeds a
    /// user-chosen file; importing a deck never reads the external paths stored in that deck.
    pub fn import_media(&mut self, meta: &Value, bytes: &[u8], expected: u64) -> Result<()> {
        self.check_revision(expected)?;
        let id = meta["id"].as_str().ok_or("Choose the media operation.")?;
        if !["insert.picture", "insert.audio", "insert.video", "picture.change", "shape.fill", "design.background", "media.relink"]
            .contains(&id)
            && !TAKES_A_PRESENTATION_EDIT.contains(&id)
        {
            return Err("Unsupported media operation.".into());
        }
        if bytes.is_empty() || bytes.len() > MAX_FILE {
            return Err("Choose a media file of at most 128 MiB.".into());
        }
        let name = meta["name"].as_str().ok_or("Choose a media file name.")?;
        if name.len() > 240 {
            return Err("Choose a shorter media file name.".into());
        }
        let mut draft = self.fork()?;
        if TAKES_A_PRESENTATION_EDIT.contains(&id) {
            // The picked file, with the choices its sheet made (which slides, whose formatting).
            let mut params = if meta["params"].is_object() { meta["params"].clone() } else { json!({}) };
            params["name"] = json!(name);
            params["data"] = json!(deckcraft_engine::cmd::base64_encode(bytes));
            host_files(id, &params)?;
            let params = draft.admit(id, &params)?;
            draft.session.execute(id, &params).map_err(|e| e.to_string())?;
        } else if id == "media.relink" {
            let content_type = deckcraft_engine::cmd::insert::content_type(name, bytes);
            let media = meta["media"].as_u64().ok_or("Choose the media item to relink.")?;
            draft
                .session
                .edit(|doc, _| {
                    let m = doc
                        .media
                        .iter_mut()
                        .find(|m| u64::from(m.id.0) == media)
                        .ok_or_else(|| deckcraft_engine::EngineError::Other("Media item no longer exists.".into()))?;
                    if m.content_type.split('/').next() != content_type.split('/').next() || content_type == "application/octet-stream" {
                        return Err(deckcraft_engine::EngineError::Other("Choose a replacement of the same media type.".into()));
                    }
                    m.content_type = content_type.to_owned();
                    m.data = Arc::new(bytes.to_vec());
                    m.name = name.to_owned();
                    m.link = None;
                    Ok(())
                })
                .map_err(|e| e.to_string())?;
        } else {
            let data = deckcraft_engine::cmd::base64_encode(bytes);
            let field = if ["shape.fill", "design.background"].contains(&id) { "picture" } else { "data" };
            let mut params = json!({"name":name});
            params[field] = json!(data);
            draft.session.execute(id, &params).map_err(|e| e.to_string())?;
        }
        draft.validate_document()?;
        draft.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        *self = draft;
        Ok(())
    }

    pub fn set_preferences(&mut self, params: &Value) -> Result<()> {
        let prefs = parse_preferences(params)?;
        self.session.doc_mut().map_err(|e| e.to_string())?.history.limit = prefs.undo_limit;
        self.session.prefs = prefs;
        Ok(())
    }
    pub fn pointer(&mut self, event: PointerEvent, expected: u64) -> Result<Value> {
        self.check_revision(expected)?;
        if !event.x.is_finite()
            || !event.y.is_finite()
            || !event.tol.is_finite()
            || event.x.abs() > 100_000.0
            || event.y.abs() > 100_000.0
            || !(0.0..=200.0).contains(&event.tol)
        {
            return Err("Invalid pointer coordinates.".into());
        }
        let mut draft = self.fork()?;
        let result = draft.session.pointer(event).map_err(|e| e.to_string())?;
        draft.validate_document()?;
        draft.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        *self = draft;
        Ok(result)
    }

    pub fn set_tool(&mut self, tool: ToolKind, expected: u64) -> Result<()> {
        self.check_revision(expected)?;
        validate_params(&serde_json::to_value(&tool).map_err(|e| e.to_string())?, 0)?;
        self.session.set_tool(tool);
        self.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        Ok(())
    }

    /// Assistant batches are one undo step; pointer batches already coalesce in upstream.
    pub fn coalesce_history(&mut self, original: &Self) -> Result<()> {
        let before = original.session.doc().map_err(|e| e.to_string())?;
        let after = self.session.doc_mut().map_err(|e| e.to_string())?;
        if !Arc::ptr_eq(&before.doc, &after.doc) {
            after.history = before.history.clone();
            push_history(
                after,
                deckcraft_engine::HistoryEntry {
                    label: "Edit presentation".into(),
                    doc: before.doc.clone(),
                    selection: before.selection.clone(),
                    vertex_kind: original.session.tool.vertex_kind.clone(),
                },
            );
        }
        Ok(())
    }

    /// SD_HISTORY_MARK: the undo depth, document and selection now, for a later `squash_history`. Changes nothing.
    pub fn history_mark(&self) -> Result<HistoryMark> {
        let state = self.session.doc().map_err(|e| e.to_string())?;
        Ok(HistoryMark {
            depth: state.history.undo.len(),
            doc: state.doc.clone(),
            selection: state.selection.clone(),
            vertex_kind: self.session.tool.vertex_kind.clone(),
        })
    }

    /// SD_HISTORY_SQUASH. When the deck is still at `expected`, replaces every undo step pushed since `mark` with one step
    /// named `label` that returns to the mark's document and selection, clears redo and bumps the revision (Ok(true)).
    /// Ok(false) when nothing changed since the mark. A stale `expected` fails with the stale-revision error and changes
    /// nothing. The first step after the mark is found by its document (the Arc of the mark's, which upstream pushes as the
    /// step's before-document), so steps the undo limit dropped don't shift it; when the limit dropped that step too, every
    /// step left came after the mark.
    pub fn squash_history(&mut self, mark: &HistoryMark, expected: u64, label: &str) -> Result<bool> {
        self.check_revision(expected)?;
        let state = self.session.doc_mut().map_err(|e| e.to_string())?;
        if Arc::ptr_eq(&state.doc, &mark.doc) {
            return Ok(false);
        }
        let history = &mut state.history;
        let start = match history.undo.iter().position(|entry| Arc::ptr_eq(&entry.doc, &mark.doc)) {
            Some(index) => index,
            None if history.undo.len() >= history.limit.max(1) => 0,
            // A mark from another document or history: merge nothing rather than guess.
            None => return Ok(false),
        };
        let next = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        history.undo.truncate(start);
        push_history(
            state,
            deckcraft_engine::HistoryEntry {
                label: label.to_owned(),
                doc: mark.doc.clone(),
                selection: mark.selection.clone(),
                vertex_kind: mark.vertex_kind.clone(),
            },
        );
        self.revision = next;
        Ok(true)
    }

    pub fn check_revision(&self, expected: u64) -> Result<()> {
        if self.revision != expected { Err("Presentation changed. Refresh before applying this edit.".into()) } else { Ok(()) }
    }

    pub fn native_bytes(&self) -> Result<Vec<u8>> {
        let bytes = deckcraft_format::save(&self.session.doc().map_err(|e| e.to_string())?.doc).map_err(|e| e.to_string())?;
        if bytes.len() > MAX_FILE {
            return Err("Presentation exceeds the 128 MiB save budget.".into());
        }
        Ok(bytes)
    }

    pub fn export(&self, format: &str, options: &Value) -> Result<Vec<u8>> {
        let doc = &self.session.doc().map_err(|e| e.to_string())?.doc;
        let output = match format {
            "pptx" | "potx" | "ppsx" | "deckcraft" | "outline" => {
                deckcraft_engine::cmd::file::save_bytes(doc, format).map_err(|e| e.to_string())?
            }
            "pdf" => {
                let opts: deckcraft_pdf::PdfOptions = serde_json::from_value(options.clone()).map_err(|e| e.to_string())?;
                if !opts.dpi.is_finite() || !(36.0..=300.0).contains(&opts.dpi) || doc.slides.len() > 500 {
                    return Err("Choose 36–300 DPI and at most 500 slides per PDF export.".into());
                }
                if !opts.paper.0.is_finite()
                    || !opts.paper.1.is_finite()
                    || !(72.0..=2000.0).contains(&opts.paper.0)
                    || !(72.0..=2000.0).contains(&opts.paper.1)
                {
                    return Err("Invalid PDF paper size.".into());
                }
                if doc.slide_size.width.max(doc.slide_size.height) * opts.dpi / 72.0 > 4096.0 {
                    return Err("Reduce PDF DPI so each slide fits the 4096-pixel rendering budget.".into());
                }
                deckcraft_pdf::export(doc, &opts).map_err(|e| e.to_string())?
            }
            "png" | "jpeg" => {
                if options["all"].as_bool().unwrap_or(false) || options["slides"].is_array() {
                    let indices: Vec<usize> = if let Some(slides) = options["slides"].as_array() {
                        slides
                            .iter()
                            .filter_map(Value::as_u64)
                            .filter_map(|i| usize::try_from(i).ok())
                            .filter(|i| *i < doc.slides.len())
                            .collect()
                    } else {
                        (0..doc.slides.len())
                            .filter(|i| options["includeHidden"].as_bool().unwrap_or(false) || !doc.slides[*i].hidden)
                            .collect()
                    };
                    if indices.is_empty() {
                        return Err("Choose at least one slide to export.".into());
                    }
                    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
                    let mut total = 0usize;
                    for index in indices {
                        let mut frame = options.clone();
                        frame["slide"] = json!(index);
                        frame["target"] = json!("slides");
                        let image = self.render(&frame)?;
                        let bytes = if format == "png" { image.to_png() } else { image.to_jpeg(95) };
                        total = total.saturating_add(bytes.len());
                        if total > MAX_FILE - (1 << 20) {
                            return Err("Export the presentation in smaller slide ranges.".into());
                        }
                        archive
                            .start_file(
                                format!("Slide-{:04}.{format}", index + 1),
                                zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored),
                            )
                            .map_err(|e| e.to_string())?;
                        archive.write_all(&bytes).map_err(|e| e.to_string())?;
                    }
                    let bytes = archive.finish().map_err(|e| e.to_string())?.into_inner();
                    if bytes.len() > MAX_FILE {
                        return Err("Export the presentation in smaller slide ranges.".into());
                    }
                    return Ok(bytes);
                }
                let mut options = options.clone();
                options["target"] = json!("slides");
                let image = self.render(&options)?;
                if format == "png" { image.to_png() } else { image.to_jpeg(95) }
            }
            _ => return Err("Choose PPTX, DeckCraft, PDF, PNG, JPEG or outline.".into()),
        };
        if output.len() > MAX_FILE {
            return Err("Export exceeds the 128 MiB buffer budget.".into());
        }
        Ok(output)
    }

    pub fn render(&self, options: &Value) -> Result<render::Image> {
        self.render_document(options, None)
    }
    pub fn render_playback(&self, options: &Value, playback: &mut DeckPlayback) -> Result<render::Image> {
        let doc = playback.render_document(&self.session.doc().map_err(|e| e.to_string())?.doc, false)?;
        self.render_document(options, doc.as_ref())
    }
    fn render_document(&self, options: &Value, override_doc: Option<&model::Presentation>) -> Result<render::Image> {
        let state = self.session.doc().map_err(|e| e.to_string())?;
        let doc = override_doc.unwrap_or(&state.doc);
        // A number the caller wrote must be used or refused, never swapped for the selected slide or the default size.
        let whole = |key: &str, error: &str| match options.get(key) {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value
                .as_u64()
                .or_else(|| value.as_f64().filter(|n| *n >= 0.0 && n.fract() == 0.0 && *n <= 1e9).map(|n| n as u64))
                .map(Some)
                .ok_or_else(|| error.to_owned()),
        };
        let index = whole("slide", "Select an existing slide.")?.unwrap_or(state.selection.slide as u64) as usize;
        if (state.selection.target == deckcraft_engine::Target::Slides || options.get("slide").is_some() || options["target"] == "slides")
            && index >= doc.slides.len()
        {
            return Err("Select an existing slide.".into());
        }
        let max_side = whole("maxSide", "Preview size must be 64–4096 pixels.")?.unwrap_or(1200);
        if !(64..=4096).contains(&max_side) {
            return Err("Preview size must be 64–4096 pixels.".into());
        }
        let scale = max_side as f64 / doc.slide_size.width.max(doc.slide_size.height);
        let gif_times: Vec<_> = self
            .gif_info()
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|gif| {
                gif["id"].as_u64().map(|id| {
                    let id = model::ShapeId(id as u32);
                    (id, self.gif_time(id))
                })
            })
            .collect();
        let opts = render::RenderOpts {
            gif_times: &gif_times,
            scale,
            edit: options.get("edit").and_then(Value::as_bool).unwrap_or(true),
            threads: 0,
            ..Default::default()
        };
        if options.get("slide").is_some() || options["target"] == "slides" {
            return Ok(render::render_slide(doc, index, &opts));
        }
        Ok(match state.selection.target {
            deckcraft_engine::Target::Slides => render::render_slide(doc, index, &opts),
            deckcraft_engine::Target::Master { master } => render::render_layout(doc, master, None, &opts),
            deckcraft_engine::Target::Layout { master, layout } => render::render_layout(doc, master, Some(layout), &opts),
            // The handout and notes masters are pages of their own size, drawn as a one-master presentation.
            page @ (deckcraft_engine::Target::Handout | deckcraft_engine::Target::NotesMaster) => {
                let page = deckcraft_engine::master_page(doc, page).ok_or("Master no longer exists.")?;
                let opts = render::RenderOpts { scale: max_side as f64 / page.slide_size.width.max(page.slide_size.height), ..opts };
                render::render_layout(&page, 0, None, &opts)
            }
        })
    }

    fn validate_document(&self) -> Result<()> {
        let doc = &self.session.doc().map_err(|e| e.to_string())?.doc;
        if doc.slides.len() > 2000 || doc.masters.len() > 100 || doc.media.iter().map(|m| m.data.len()).sum::<usize>() > MAX_FILE {
            return Err("Presentation exceeds the mobile document budget.".into());
        }
        for media in &doc.media {
            if media.content_type.starts_with("image/") && !media.data.is_empty() {
                let reader =
                    image::ImageReader::new(Cursor::new(media.data.as_slice())).with_guessed_format().map_err(|e| e.to_string())?;
                if reader.format().is_some() {
                    let (width, height) = reader.into_dimensions().map_err(|e| e.to_string())?;
                    if u64::from(width) * u64::from(height) > 16_777_216 {
                        return Err("An embedded image exceeds the 64 MiB decoded-image budget. Resize a copy before importing.".into());
                    }
                }
            }
        }
        let size = doc.slide_size;
        if !size.width.is_finite()
            || !size.height.is_finite()
            || !(1.0..=4000.0).contains(&size.width)
            || !(1.0..=4000.0).contains(&size.height)
        {
            return Err("Slide dimensions must be 1–4000 points.".into());
        }
        let mut count = 0;
        for slide in &doc.slides {
            model::walk(&slide.shapes, &mut |_, _| {
                count += 1;
            });
        }
        if count > 100_000 {
            return Err("Too many objects in this presentation.".into());
        }
        Ok(())
    }
}

pub fn parse_preferences(params: &Value) -> Result<deckcraft_engine::Prefs> {
    validate_params(params, 0)?;
    let prefs: deckcraft_engine::Prefs = serde_json::from_value(params.clone()).map_err(|e| e.to_string())?;
    if !(10..=1000).contains(&prefs.undo_limit)
        || !prefs.grid_spacing.is_finite()
        || !(0.1..=1000.0).contains(&prefs.grid_spacing)
        || !prefs.duplicate_offset.is_finite()
        || prefs.duplicate_offset.abs() > 1000.0
        || !prefs.recovery_minutes.is_finite()
        || !(0.1..=60.0).contains(&prefs.recovery_minutes)
        || prefs.author.chars().count() > 120
    {
        return Err("Use a 0.1–1000 point grid, 10–1000 undo steps, and a name of at most 120 characters.".into());
    }
    Ok(prefs)
}

/// Commands that reach past the presentation: the engine's own font list and the user's dictionary file.
const HOST_OWNED: [&str; 3] = ["font.add", "font.rescan", "review.addToDictionary"];
/// The pages a presentation prints from. The engine edits them on a page of their own size, which the editors
/// cannot show yet; nothing else leaves these views, so they stay closed until the editors can.
const PAGE_MASTERS: [&str; 4] = ["view.handoutMaster", "view.notesMaster", "handout.placeholders", "notes.placeholders"];

/// Host file/window commands use native pickers and bytes APIs instead of upstream paths.
pub fn command_policy(id: &str) -> Result<()> {
    if id.starts_with("file.") && id != "file.properties" || id.starts_with("window.") {
        return Err("Use the native presentation library, Save or Export control.".into());
    }
    if HOST_OWNED.contains(&id) {
        return Err("Fonts and dictionaries come from the device.".into());
    }
    if PAGE_MASTERS.contains(&id) {
        return Err("The handout and notes masters cannot be edited here.".into());
    }
    // Edit Points is a mode of the canvas: every touch then moves a point of the outline, and entering it turns a
    // preset shape into a freeform. The editors have no such mode yet; the point commands work without it.
    if id == "shape.editPoints" {
        return Err("Edit the points of a shape with the point commands.".into());
    }
    if deckcraft_engine::find_command(id).is_none() {
        return Err(format!("Unknown presentation command: {id}"));
    }
    Ok(())
}

/// Commands whose `path` is an animation's motion path, drawn as points or as a path string.
const MOTION_PATH: [&str; 3] = ["animation.add", "animation.set", "animation.options"];
/// Commands whose `data` is a whole presentation or theme file, which the engine opens with its file readers.
const TAKES_A_PRESENTATION: [&str; 4] = ["slide.reuse", "slide.reuseList", "review.compare", "design.browseTheme"];

/// The ones of those that edit, which the editors send with the picked file's bytes ([`Deck::import_media`]).
const TAKES_A_PRESENTATION_EDIT: [&str; 3] = ["slide.reuse", "review.compare", "design.browseTheme"];

/// Why a command the engine lists as available would be refused where the session is now. The engine says so only
/// when the command is run; the editors grey the entry out and give the reason instead.
fn nothing_to_do(state: &DocState, id: &str) -> Option<&'static str> {
    match id {
        "master.insertPlaceholder" if matches!(state.selection.target, deckcraft_engine::Target::Master { .. }) => {
            Some("Open one of the master's layouts to add a placeholder.")
        }
        "design.applyIdea"
            if state.selection.target == deckcraft_engine::Target::Slides
                && deckcraft_engine::cmd::ideas::ideas_for(&state.doc, state.selection.slide).is_empty() =>
        {
            Some("Design ideas need a slide with a title and a picture or some text.")
        }
        "guide.move" | "guide.delete" if state.doc.guides.is_empty() => Some("Add a guide first."),
        // A diagram is a group at the top of the slide; its own shapes may be what is selected.
        _ if id.starts_with("smartArt.") && id != "smartArt.fromText" => {
            let selected = state.selection.shapes.first().copied();
            let diagram = selected.is_some_and(|selected| {
                state.shapes().iter().any(|top| top.diagram.is_some() && model::find_shape(std::slice::from_ref(top), selected).is_some())
            });
            (!diagram).then_some("Select a SmartArt graphic.")
        }
        _ => None,
    }
}

/// The pinned engine reads a file from disk wherever a command or a query gives a `path` in words: for a picture, a
/// sound, a video, an album's pictures, a theme, or another presentation. No caller here may name a host file, so
/// such a `path` is refused wherever it sits in the parameters. A number is the outline a point belongs to, and an
/// animation's own `path` is the line it moves along. A presentation handed over as `data` gets the checks an
/// opened one gets.
fn host_files(id: &str, params: &Value) -> Result<()> {
    fn names_a_file(value: &Value, motion_path: bool, depth: usize) -> bool {
        match value {
            Value::Object(map) if depth <= 24 => map.iter().any(|(key, item)| {
                key == "path" && !motion_path && !item.is_number() && !item.is_null() || names_a_file(item, false, depth + 1)
            }),
            Value::Array(items) if depth <= 24 => items.iter().any(|item| names_a_file(item, false, depth + 1)),
            _ => false,
        }
    }
    if names_a_file(params, MOTION_PATH.contains(&id), 0) {
        return Err("Import media through the native file picker.".into());
    }
    if TAKES_A_PRESENTATION.contains(&id)
        && let Some(bytes) = params.get("data").and_then(Value::as_str).and_then(deckcraft_engine::cmd::base64_decode)
    {
        if bytes.len() > MAX_FILE {
            return Err("Presentation exceeds the 128 MiB import budget.".into());
        }
        if bytes.starts_with(b"PK") {
            validate_archive(&bytes)?;
        }
    }
    Ok(())
}

fn validate_params(value: &Value, depth: usize) -> Result<()> {
    if depth > 24 {
        return Err("Editing parameters are nested too deeply.".into());
    }
    match value {
        Value::Object(map) => {
            for (key, item) in map {
                if ["rows", "cols", "count"].contains(&key.as_str()) && item.as_u64().is_some_and(|n| n > 1000) {
                    return Err("Choose at most 1000 rows, columns or items.".into());
                }
                validate_params(item, depth + 1)?;
            }
        }
        Value::Array(items) => {
            if items.len() > 100_000 {
                return Err("Too many editing parameters.".into());
            }
            for item in items {
                validate_params(item, depth + 1)?;
            }
        }
        Value::String(text) if text.len() > MAX_COMMAND => return Err("Text exceeds the mobile editing budget.".into()),
        Value::Number(number) if number.as_f64().is_none_or(|n| !n.is_finite() || n.abs() > 1e9) => {
            return Err("Numeric parameter is outside the supported range.".into());
        }
        _ => {}
    }
    Ok(())
}

/// Inflate every member within an aggregate budget before invoking upstream ZIP readers.
fn validate_archive(bytes: &[u8]) -> Result<()> {
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    if archive.len() > 20_000 {
        return Err("Too many presentation archive entries.".into());
    }
    let mut total = 0u64;
    let mut names = std::collections::HashSet::new();
    for index in 0..archive.len() {
        let entry = archive.by_index(index).map_err(|e| e.to_string())?;
        if !names.insert(entry.name().to_ascii_lowercase()) || entry.enclosed_name().is_none() {
            return Err("Presentation contains duplicate or unsafe archive entries.".into());
        }
        let remaining = MAX_INFLATED.saturating_sub(total);
        if entry.size() > remaining {
            return Err("Presentation exceeds the 256 MiB decoded budget.".into());
        }
        let actual = std::io::copy(&mut entry.take(remaining + 1), &mut std::io::sink()).map_err(|e| e.to_string())?;
        total += actual;
        if total > MAX_INFLATED {
            return Err("Presentation exceeds the decoded budget.".into());
        }
    }
    Ok(())
}

/// The theme, colours and placeholders in force where the session is editing: a slide, a master, a layout, or the
/// handout or notes master.
pub(crate) fn target_ctx(state: &DocState) -> Option<model::resolve::Ctx<'_>> {
    use deckcraft_engine::Target;
    use model::resolve::Ctx;
    let doc = &state.doc;
    match state.selection.target {
        Target::Slides => state.current_slide().and_then(|slide| Ctx::for_slide(doc, slide)),
        Target::Master { master } => doc.masters.get(master).map(|master| Ctx::for_master(doc, master)),
        Target::Layout { master, layout } => {
            doc.masters.get(master).and_then(|master| master.layouts.get(layout).map(|layout| Ctx::for_layout(doc, master, layout)))
        }
        page @ (Target::Handout | Target::NotesMaster) => {
            deckcraft_engine::page_master(doc, page).map(|master| Ctx::for_master(doc, master))
        }
    }
}

/// Adds an undo step the way the engine adds its own: its estimated memory is recorded for the engine's undo budget,
/// redo is cleared and the oldest step goes when the count passes the limit.
pub(crate) fn push_history(state: &mut DocState, entry: deckcraft_engine::HistoryEntry) {
    let cost = deckcraft_engine::undo_cost(&entry.doc, &state.doc);
    let history = &mut state.history;
    history.costs.insert(Arc::as_ptr(&entry.doc) as usize, cost);
    history.undo.push(entry);
    history.redo.clear();
    if history.undo.len() > history.limit.max(1) {
        history.undo.remove(0);
    }
}

fn picked_shape<'a>(state: &'a DocState, params: &Value) -> Result<&'a model::Shape> {
    let id = params["id"]
        .as_u64()
        .and_then(|id| u32::try_from(id).ok())
        .map(model::ShapeId)
        .or_else(|| state.selection.shapes.first().copied())
        .ok_or("Select an object first.")?;
    state.shape(id).ok_or_else(|| "This object no longer exists.".into())
}

fn pretty_equation(text: &str) -> String {
    let mut output = String::new();
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '^' {
            while let Some(&ch) = chars.peek() {
                if ch.is_ascii_alphanumeric() || ch == '+' || ch == '-' {
                    chars.next();
                    output.push(match ch {
                        '0' => '⁰',
                        '1' => '¹',
                        '2' => '²',
                        '3' => '³',
                        '4' => '⁴',
                        '5' => '⁵',
                        '6' => '⁶',
                        '7' => '⁷',
                        '8' => '⁸',
                        '9' => '⁹',
                        '+' => '⁺',
                        '-' => '⁻',
                        _ => ch,
                    });
                    if !ch.is_ascii_digit() {
                        break;
                    }
                } else {
                    break;
                }
            }
        } else {
            output.push(if ch == '*' { '·' } else { ch });
        }
    }
    output.replace("sqrt", "√").replace("<=", "≤").replace(">=", "≥").replace("!=", "≠").replace("pi", "π").replace("+-", "±")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An edit and a query each start from a fork. What a fork copies does not grow with the edits already made, nor
    /// with the pictures they carried.
    #[test]
    fn a_fork_does_not_carry_the_commands_already_run() {
        let mut deck = Deck::create(&json!({})).unwrap();
        let mut bytes = Vec::new();
        image::DynamicImage::ImageRgb8(image::RgbImage::from_fn(512, 512, |x, y| image::Rgb([x as u8, y as u8, (x ^ y) as u8])))
            .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Bmp)
            .unwrap();
        let data = deckcraft_engine::cmd::base64_encode(&bytes);
        assert!(data.len() > 1 << 20);
        for index in 0..12 {
            let revision = deck.revision();
            deck.execute("insert.picture", &json!({"name":format!("p{index}.bmp"),"data":data}), revision).unwrap();
            let revision = deck.revision();
            deck.import_media(&json!({"id":"insert.picture","name":format!("q{index}.bmp")}), &bytes, revision).unwrap();
            deck.query("slide.inspect", &json!({})).unwrap();
        }
        let held = |deck: &Deck| deck.session.journal.iter().map(|(_, params)| params.to_string().len()).sum::<usize>();
        assert!(deck.fork().unwrap().session.journal.is_empty());
        assert!(
            deck.session.journal.len() <= 1 && held(&deck) <= 2 * data.len(),
            "{} commands, {} bytes",
            deck.session.journal.len(),
            held(&deck)
        );
        // The pictures themselves are shared with the fork, not copied.
        let fork = deck.fork().unwrap();
        let (ours, theirs) = (&deck.session.doc().unwrap().doc, &fork.session.doc().unwrap().doc);
        assert!(Arc::ptr_eq(ours, theirs));
    }
}
