//! Full PhotoCraft document/session API shared by touch controls and agent tools.
//! Native file contents remain PhotoCraft data, including layers, masks and text.
use crate::{Error, Preview, Result, guarded, invalid, upstream};
use photocraft_engine::{
    DocState, Session, command_specs,
    doc::{Document, Layer},
    float_cmds,
};
use photocraft_ops::LayerTarget;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

#[path = "border.rs"]
mod border;
#[path = "bounds.rs"]
mod bounds;
#[path = "policy.rs"]
mod policy;
#[path = "view.rs"]
mod view;

pub const MAX_FILE_BYTES: usize = 128 << 20;
pub const MAX_COMMAND_BYTES: usize = 1 << 20;
pub const MAX_PIXELS: u64 = 24_000_000;
pub const MAX_DIMENSION: u32 = 16_384;
/// Longest side of a `Workspace::layer_thumbnail`.
pub const MAX_THUMBNAIL_SIDE: u32 = 256;
/// Host-only History panel jump (`{"index": n}`, an index into inspect's `history` followed by
/// its `redoHistory`). Not listed by `commands()` and refused inside staged batches.
pub const HISTORY_JUMP: &str = "senko.history.jump";
/// Host-only Ask Senko mark (`{}` → `{"historyIndex": n}`): records the active document's state so
/// that `HISTORY_SQUASH` can fold every step after it into one. Not listed by `commands()` and
/// refused inside staged batches. A floating piece drops first, as for any other command.
pub const HISTORY_MARK: &str = "senko.history.mark";
/// Host-only Ask Senko squash (`{}` → `{"squashed": bool, "historyIndex": n}`): replaces the steps
/// since `HISTORY_MARK` with one "Senko Edit" step, so one Undo returns to the marked state. With
/// no net change since the mark (nothing done, or every step undone again) it puts the marked
/// History back, redo steps included, without a new step or revision: the host's hold means every
/// step above the mark was Ask's own, so none of them stays redoable. It uses the mark
/// up, as do `HISTORY_JUMP`, an Undo below the mark and closing the marked document. A failed
/// squash uses the mark up too: the steps stay separate and the host offers no single-step Undo.
pub const HISTORY_SQUASH: &str = "senko.history.squash";
/// Host-only Ask Senko unmark (`{}` → `{}`): drops the mark without folding anything, so the
/// state it holds is freed. Always succeeds (also with no mark) and never changes the revision.
/// Not listed by `commands()` and refused inside staged batches.
pub const HISTORY_UNMARK: &str = "senko.history.unmark";

/// Upstream's Trim, with Senko's own `"basedOn": "border"` (`Workspace::trim_border`).
const TRIM: &str = "image.trim";
const TRIM_PARAMS: &str = r#"{"basedOn":"transparent|topLeft|bottomRight|border"="transparent","top":bool=true,"bottom":bool=true,"left":bool=true,"right":bool=true} (border: finds the plain white or black paper around a scanned photo by itself, allowing for scanner noise, and crops it off → {x,y,width,height}; the others need edges of exactly one colour)"#;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Command {
    pub id: String,
    #[serde(default = "empty_params")]
    pub params: Value,
}
fn empty_params() -> Value {
    json!({})
}

/// Commands that only read the active document (upstream `journal: false`, run through
/// `Session::active()` without `edit`): `Workspace::run` answers them without a new revision,
/// unless a floating selection is up (dispatch drops it first, which is an edit).
pub const READ_ONLY_COMMANDS: &[&str] = &["document.sampleColor", "document.pixel"];

/// Whether `id` with `params` only reads: a `READ_ONLY_COMMANDS` entry, or Move's Auto-Select
/// asking which layer is under a point (`layer.pickAt` with `"select": false`, which upstream
/// answers from a clone of the document). With `select` true or absent the pick selects the
/// layer, an edit.
pub fn reads_only(id: &str, params: &Value) -> bool {
    READ_ONLY_COMMANDS.contains(&id)
        || (id == "layer.pickAt" && params.get("select") == Some(&Value::Bool(false)))
}

/// Session-state commands: `Workspace::run` takes them, a batch refuses them.
fn runs_alone(id: &str) -> bool {
    ["tools.", "prefs.", "actions.", "history."]
        .iter()
        .any(|prefix| id.starts_with(prefix))
        || matches!(
            id,
            HISTORY_JUMP
                | HISTORY_MARK
                | HISTORY_SQUASH
                | HISTORY_UNMARK
                | "edit.undo"
                | "edit.redo"
        )
}

/// Commands that make another document, which a batch refuses.
const SEPARATE_IMAGE_COMMANDS: &[&str] = &["image.duplicate", "channel.split"];

pub struct Workspace {
    session: Session,
    revision: u64,
    warnings: Vec<String>,
    pending: Option<PreparedEdit>,
    /// The marked document's editing state at `HISTORY_MARK`, tied to that document by its id.
    /// History holds `Arc` snapshots and tile counts, so this clone copies pointers, not pixels.
    mark: Option<DocState>,
}

struct PreparedEdit {
    revision: u64,
    staged: Session,
    outputs: Vec<Value>,
}

fn check_input(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() || bytes.len() > MAX_FILE_BYTES {
        return Err(invalid("file must contain 1..=128 MiB"));
    }
    Ok(())
}

pub(super) fn check_size(width: u64, height: u64) -> Result<()> {
    if width == 0
        || height == 0
        || width > u64::from(MAX_DIMENSION)
        || height > u64::from(MAX_DIMENSION)
        || width.checked_mul(height).is_none_or(|n| n > MAX_PIXELS)
    {
        return Err(invalid(
            "document exceeds this device's 24-megapixel working budget",
        ));
    }
    Ok(())
}

fn check_document(doc: &Document) -> Result<()> {
    check_size(u64::from(doc.size.width), u64::from(doc.size.height))?;
    if doc.layer_count() > 2048 {
        return Err(invalid("document exceeds 2048 layers"));
    }
    Ok(())
}

fn check_project(session: &Session) -> Result<()> {
    let mut roots = 0;
    for state in session.documents() {
        check_document(&state.doc)?;
        if !session
            .smart_links
            .iter()
            .any(|link| link.child == state.doc.id)
        {
            roots += 1;
        }
    }
    if roots != 1 {
        return Err(invalid("use project actions to create a separate image"));
    }
    Ok(())
}

/// Whole-layer content bounds of every visible leaf layer, top-most first.
/// Unlike `transform_bounds`, these are never clipped to the selection.
/// `locked`: `edit.transform` would refuse the layer (upstream's own rule,
/// `transform_cmds::locked_for_transform`: its locks plus inherited group locks,
/// never the Background's position lock, which a transform turns into "Layer 0").
/// `background`: Photoshop's locked Background, which Move's Auto-Select never picks;
/// the same test as upstream's crate-private `layer_multi_cmds::is_locked_background`
/// (named "Background", transparency-locked, a raster layer).
fn layer_bounds(doc: &Document) -> Vec<Value> {
    use photocraft_engine::doc::{Layer, LayerContent};
    use photocraft_engine::transform_cmds::locked_for_transform;
    fn walk(doc: &Document, layers: &[Layer], out: &mut Vec<Value>) {
        for layer in layers.iter().rev().filter(|layer| layer.visible) {
            if let LayerContent::Group(group) = &layer.content {
                walk(doc, &group.children, out);
                continue;
            }
            let rect = layer
                .surface()
                .map_or(photocraft_engine::doc::Rect::EMPTY, |surface| {
                    photocraft_compose::bounds::content_bounds(surface)
                });
            if !rect.is_empty() {
                out.push(
                    json!({"id":layer.id.0,"bounds":[rect.x0,rect.y0,rect.x1,rect.y1],
                    "locked":locked_for_transform(doc, layer.id),
                    "background":layer.name == "Background" && layer.locks.transparency
                        && matches!(layer.content, LayerContent::Raster(_))}),
                );
            }
        }
    }
    let mut out = Vec::new();
    walk(doc, &doc.layers, &mut out);
    out
}

/// Closed selection polylines as flat `[x0,y0,x1,y1,...]` arrays, or None
/// without a selection or when the outline exceeds `MAX_OUTLINE_POINTS`.
fn selection_outline(doc: &Document) -> Option<Value> {
    let selection = doc.selection.as_ref()?;
    let (width, height) = (doc.size.width, doc.size.height);
    let step = crate::outline::grid_step(width, height);
    let (cols, rows) = (width.div_ceil(step), height.div_ceil(step));
    // Sample at the grid directly; a full-resolution mask is never built.
    let mut grid = Vec::with_capacity(cols as usize * rows as usize);
    let mut values = vec![0.0f32; cols as usize];
    for j in 0..rows {
        let y = (j * step + step / 2).min(height - 1);
        selection.sample_row_strided(y as i32, (step / 2) as i32, step as i32, 0, &mut values);
        // Clamp the last sample inside the document, matching `outline()`.
        if (cols - 1) * step + step / 2 >= width {
            let last = values.len() - 1;
            selection.sample_row_strided(y as i32, (width - 1) as i32, 1, 0, &mut values[last..]);
        }
        grid.extend(
            values
                .iter()
                .map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8),
        );
    }
    use crate::outline::{MAX_OUTLINE_EDGES, MAX_OUTLINE_POINTS, outline_grid};
    let rings = outline_grid(
        &grid,
        cols,
        rows,
        step,
        width,
        height,
        128,
        MAX_OUTLINE_EDGES,
    )?;
    if rings.iter().map(Vec::len).sum::<usize>() > MAX_OUTLINE_POINTS {
        return None;
    }
    // Each polyline repeats its first point at the end (explicitly closed).
    Some(Value::Array(
        rings
            .iter()
            .map(|ring| json!(ring.iter().flatten().collect::<Vec<_>>()))
            .collect(),
    ))
}

impl Workspace {
    /// Most steps one `layer_preview` applies.
    pub const MAX_PREVIEW_STEPS: usize = 16;

    pub fn create(params: Value) -> Result<Self> {
        check_size(
            params["width"].as_u64().unwrap_or(1920),
            params["height"].as_u64().unwrap_or(1080),
        )?;
        guarded(|| {
            let mut session = Session::new();
            session.execute("file.new", params).map_err(upstream)?;
            Self::from_session(session, Vec::new())
        })
    }

    pub fn import(name: &str, bytes: &[u8]) -> Result<Self> {
        check_input(bytes)?;
        if name.len() > 240 || name.contains(['/', '\\', '\0']) {
            return Err(invalid("import name must be a file name"));
        }
        if photocraft_format::is_pcraft(bytes) || name.to_ascii_lowercase().ends_with(".pcraft") {
            return Self::open_native(bytes);
        }
        guarded(|| {
            bounds::preflight(name, bytes)?;
            let imported = photocraft_io::import(name, bytes).map_err(upstream)?;
            check_document(&imported.document)?;
            let mut session = Session::new();
            session.add_document(imported.document, None);
            Self::from_session(session, imported.warnings)
        })
    }

    pub fn import_png(bytes: &[u8]) -> Result<Self> {
        Self::import("image.png", bytes)
    }

    /// Place owned bytes as an embedded Smart Object. No ambient file access.
    /// Import validation happens before touching the live document or history.
    pub fn place(&mut self, expected: u64, name: &str, bytes: &[u8]) -> Result<Value> {
        self.check_revision(expected)?;
        check_input(bytes)?;
        if name.is_empty() || name.len() > 240 || name.contains(['/', '\\', '\0']) {
            return Err(invalid("image name must be a file name"));
        }
        if self.document()?.layer_count() >= 2048 {
            return Err(invalid("document exceeds 2048 layers"));
        }
        let next = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("revision exhausted"))?;
        guarded(|| {
            bounds::preflight(name, bytes)?;
            let source = photocraft_io::import(name, bytes).map_err(upstream)?;
            check_document(&source.document)?;
            drop(source);
            let backup = self
                .session
                .active()
                .ok_or_else(|| invalid("closed document"))?
                .clone();
            let result = photocraft_engine::file_cmds::place_bytes(
                &mut self.session,
                name,
                bytes.to_vec(),
                None,
                &json!({"fit":true,"smartObject":true}),
            )
            .map_err(upstream)
            .and_then(|output| {
                check_document(self.document()?)?;
                Ok(output)
            });
            match result {
                Ok(output) => {
                    self.pending = None;
                    self.revision = next;
                    Ok(output)
                }
                Err(error) => {
                    if let Some(active) = self.session.active_mut() {
                        *active = backup;
                    }
                    Err(error)
                }
            }
        })
    }

    pub fn open_native(bytes: &[u8]) -> Result<Self> {
        check_input(bytes)?;
        guarded(|| {
            bounds::native(bytes)?;
            let options = bounds::native_options();
            let doc = photocraft_format::load_from_bytes_with(bytes, &options).map_err(upstream)?;
            check_document(&doc)?;
            let mut session = Session::new();
            session.add_document(doc, None);
            Self::from_session(session, Vec::new())
        })
    }

    fn from_session(mut session: Session, warnings: Vec<String>) -> Result<Self> {
        session.authorize = Some(policy::authorize_engine_step);
        // Contents documents added later inherit these limits as well.
        session.prefs.edit(|prefs| {
            prefs.performance.memory_usage_mb = 256;
            prefs.performance.history_states = 100;
            prefs.performance.effect_cache_mb = 64;
            prefs.performance.use_gpu = false;
        });
        photocraft_compose::set_effect_cache_budget(64 << 20);
        let state = session.active_mut().ok_or_else(|| invalid("no document"))?;
        check_document(&state.doc)?;
        state.history.max_states = 100;
        state.history.max_bytes = 256 << 20;
        Ok(Self {
            session,
            revision: 1,
            warnings,
            pending: None,
            mark: None,
        })
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }
    fn check_revision(&self, expected: u64) -> Result<()> {
        if expected != self.revision {
            return Err(Error::Stale {
                expected,
                current: self.revision,
            });
        }
        Ok(())
    }
    fn document(&self) -> Result<&Document> {
        self.session
            .active()
            .map(|s| s.doc.as_ref())
            .ok_or_else(|| invalid("closed document"))
    }

    pub fn inspect(&self) -> Result<Value> {
        let state = self
            .session
            .active()
            .ok_or_else(|| invalid("closed document"))?;
        let mut result = photocraft_engine::inspect::document(state);
        // Supply the command parameter representation, which lets native forms
        // reopen imported adjustment layers without resetting unseen channels.
        let adjustments: std::collections::HashMap<_, _> = state
            .doc
            .walk()
            .into_iter()
            .filter_map(|(_, _, layer)| {
                if let photocraft_engine::doc::LayerContent::Adjustment(adjustment) = &layer.content
                {
                    Some((
                        layer.id.0,
                        (
                            photocraft_engine::commands::adjustment_kind(adjustment),
                            photocraft_engine::adjust_params::to_params(adjustment),
                        ),
                    ))
                } else {
                    None
                }
            })
            .collect();
        let text_colors: std::collections::HashMap<_, _> = state
            .doc
            .walk()
            .into_iter()
            .filter_map(|(_, _, layer)| {
                if let photocraft_engine::doc::LayerContent::Text(text) = &layer.content {
                    Some((layer.id.0, text.color.to_rgba8()))
                } else {
                    None
                }
            })
            .collect();
        let locks: std::collections::HashMap<_, _> = state
            .doc
            .walk()
            .into_iter()
            .map(|(_, _, layer)| {
                let locks = layer.locks;
                (
                    layer.id.0,
                    json!({"all":locks.all,"position":locks.position,"pixels":locks.pixels,
                        "transparency":locks.transparency}),
                )
            })
            .collect();
        struct Annotations<'a> {
            adjustments: std::collections::HashMap<u64, (&'a str, Value)>,
            text_colors: std::collections::HashMap<u64, [u8; 4]>,
            locks: std::collections::HashMap<u64, Value>,
        }
        fn annotate(layers: &mut Value, path: &[usize], with: &Annotations) {
            let (adjustments, text_colors) = (&with.adjustments, &with.text_colors);
            if let Some(layers) = layers.as_array_mut() {
                for (index, layer) in layers.iter_mut().enumerate() {
                    if let Some(color) = layer["id"].as_u64().and_then(|id| text_colors.get(&id)) {
                        layer["text"]["colorRGBA"] = json!(color);
                    }
                    let mut path = path.to_vec();
                    path.push(index);
                    layer["layerPath"] = json!(path);
                    if let Some(locks) = layer["id"].as_u64().and_then(|id| with.locks.get(&id)) {
                        layer["locks"] = locks.clone();
                    }
                    if let Some(id) = layer["id"].as_u64()
                        && let Some((kind, params)) = adjustments.get(&id)
                    {
                        layer["adjustmentKind"] = json!(kind);
                        layer["adjustmentParams"] = params.clone();
                    }
                    if let Some(children) = layer.get_mut("children") {
                        annotate(children, &path, with);
                    }
                }
            }
        }
        let with = Annotations {
            adjustments,
            text_colors,
            locks,
        };
        annotate(&mut result["layers"], &[], &with);
        // History panel position: `history` holds past steps then the current one, and
        // `redoHistory` the undone steps, the next redo first.
        result["historyIndex"] = json!(state.history.past_len());
        result["redoHistory"] = json!(state.history.redo_labels().collect::<Vec<_>>());
        let mut paths = Vec::new();
        let path_json = photocraft_engine::vector_cmds::path_json;
        if let Some(path) = &state.doc.work_path {
            paths.push(
                json!({"name":"work","label":"Work Path","kind":"work","path":path_json(path)}),
            );
        }
        for saved in &state.doc.paths {
            paths.push(json!({"name":saved.name,"label":saved.name,"kind":"saved","path":path_json(&saved.path)}));
        }
        let mut targets = Vec::new();
        let bounds = |rect: photocraft_engine::doc::Rect| {
            if rect.is_empty() {
                json!([0, 0, state.doc.size.width, state.doc.size.height])
            } else {
                json!([rect.x0, rect.y0, rect.x1, rect.y1])
            }
        };
        if let Some(layer) = state.active_layer.and_then(|id| state.doc.layer(id)) {
            use photocraft_engine::doc::LayerContent;
            let path = match &layer.content {
                LayerContent::Shape(shape) => Some(("shape", &shape.path)),
                _ => layer.vector_mask.as_ref().map(|mask| ("mask", &mask.path)),
            };
            if let Some((kind, path)) = path {
                paths.push(json!({"name":"layer","label":format!("{} Path",layer.name),"kind":kind,"layer":layer.id.0,"path":path_json(path)}));
            }
            targets.push(json!({"key":format!("layer:{}",layer.id.0),"label":layer.name,"kind":"pixels","layer":layer.id.0,"bounds":bounds(photocraft_engine::transform_cmds::transform_bounds(&state.doc,layer))}));
            if let Some(mask) = &layer.mask {
                targets.push(json!({"key":format!("mask:{}",layer.id.0),"label":format!("{} Mask",layer.name),"kind":"mask","layer":layer.id.0,"bounds":bounds(mask.surface.content_bounds())}));
            }
        }
        for (index, channel) in state.doc.channels.iter().enumerate() {
            targets.push(json!({"key":format!("alpha:{index}"),"label":channel.name,"kind":"channel","index":index,"bounds":bounds(channel.surface.content_bounds())}));
        }
        if let Some(mask) = &state.doc.quick_mask {
            targets.push(json!({"key":"quickMask","label":"Quick Mask","kind":"quickMask","bounds":bounds(mask.surface.content_bounds())}));
        }
        result["layerBounds"] = json!(layer_bounds(&state.doc));
        if let Some(outline) = selection_outline(&state.doc) {
            result["selectionOutline"] = outline;
        }
        result["vectorPaths"] = json!(paths);
        result["transformTargets"] = json!(targets);
        result["canvasId"] = json!(state.doc.id.0);
        result["contentsParent"] = self
            .session
            .smart_links
            .iter()
            .find(|link| link.child == state.doc.id)
            .and_then(|link| {
                self.session
                    .documents()
                    .iter()
                    .find(|parent| parent.doc.id == link.parent)
            })
            .map_or(Value::Null, |parent| json!(parent.doc.name));
        result["revision"] = json!(self.revision);
        result["warnings"] = json!(self.warnings);
        result["session"] = photocraft_engine::inspect::session(&self.session);
        Ok(result)
    }

    /// Inspect embedded contents in a private session. No live canvas, history,
    /// revision or pending transaction is changed, including on failed decoding.
    pub fn inspect_contents(&self, paths: &[Vec<usize>]) -> Result<Value> {
        if paths.is_empty() || paths.len() > 16 {
            return Err(invalid("contents needs 1..=16 layer paths"));
        }
        guarded(|| {
            let mut staged = Self {
                session: self.clone_session()?,
                revision: self.revision,
                warnings: self.warnings.clone(),
                pending: None,
                mark: None,
            };
            for path in paths {
                let params = Self::resolve_params(&staged.session, json!({"layerPath":path}))?;
                Self::check_command(&staged.session, "layer.smartObjects.editContents", &params)?;
                staged
                    .session
                    .execute("layer.smartObjects.editContents", params)
                    .map_err(upstream)?;
                check_project(&staged.session)?;
            }
            let mut result = staged.inspect()?;
            result["contentsPath"] = json!(paths);
            result["readOnlyContentsInspection"] = json!(true);
            Ok(result)
        })
    }

    fn resolve_params(session: &Session, mut params: Value) -> Result<Value> {
        if let Some(path) = params.get("layerPath") {
            if params.get("layer").is_some() {
                return Err(invalid("choose layer or layerPath, not both"));
            }
            let path: Vec<usize> = serde_json::from_value(path.clone())
                .map_err(|_| invalid("layerPath must be an array of zero-based indices"))?;
            if path.is_empty() || path.len() > 32 {
                return Err(invalid("layerPath needs 1..=32 indices"));
            }
            let state = session.active().ok_or_else(|| invalid("closed document"))?;
            let mut layers = &state.doc.layers;
            let mut selected = None;
            for (offset, index) in path.iter().enumerate() {
                let layer = layers
                    .iter()
                    .rev()
                    .nth(*index)
                    .ok_or_else(|| invalid("layerPath no longer exists; inspect again"))?;
                selected = Some(layer.id.0);
                if offset + 1 < path.len() {
                    let photocraft_engine::doc::LayerContent::Group(group) = &layer.content else {
                        return Err(invalid("layerPath crosses a layer that is not a group"));
                    };
                    layers = &group.children;
                }
            }
            let params = params
                .as_object_mut()
                .ok_or_else(|| invalid("command params must be an object"))?;
            params.remove("layerPath");
            params.insert("layer".into(), json!(selected));
        }
        Ok(params)
    }

    pub fn commands(&self) -> Result<Value> {
        let mut commands = Value::Array(
            command_specs()
                .iter()
                .map(|c| {
                    let native = policy::authorize_engine_command(c.id, &json!({}))
                        .err()
                        .map(|e| e.to_string());
                    let reason = native.or_else(|| self.session.disabled_reason(c.id));
                    let params = if c.id == TRIM { TRIM_PARAMS } else { c.params };
                    json!({"id":c.id,"label":c.label,"menu":c.menu,"shortcut":c.shortcut,
                "params":params,"enabled":reason.is_none(),"disabledReason":reason,
                "batch":!runs_alone(c.id) && !SEPARATE_IMAGE_COMMANDS.contains(&c.id),
                "journal":c.journal})
                })
                .collect(),
        );
        let enabled = self.session.active().is_some_and(|state| {
            self.session
                .smart_links
                .iter()
                .any(|link| link.child == state.doc.id)
        });
        commands.as_array_mut().unwrap().push(json!({"id":"senko.closeContents",
            "label":"Back to image","menu":["Layer","Smart Objects"],"params":"{}",
            "enabled":enabled,"disabledReason":if enabled { Value::Null } else { json!("not editing Smart Object contents") },"batch":true,"journal":false}));
        Ok(commands)
    }

    /// A command refused because the active layer has no pixels (an adjustment on top of a photo)
    /// says which layer does, so an agent can select it and go on.
    fn name_pixel_layer(session: &Session, error: Error) -> Error {
        let text = error.to_string();
        if !text.contains("is not available right now") || !text.contains("pixel") {
            return error;
        }
        let Some(state) = session.active() else {
            return error;
        };
        // Bottom to top: the nearest one below the active layer, else the lowest.
        let rows = state.doc.walk();
        let active = rows
            .iter()
            .position(|(_, _, layer)| Some(layer.id) == state.active_layer)
            .unwrap_or(0);
        let has_pixels = |layer: &&Layer| layer.visible && layer.content.kind_name() == "Pixel";
        let mut layers = rows.iter().map(|(_, _, layer)| *layer);
        let pixels = rows[..active]
            .iter()
            .rev()
            .map(|(_, _, layer)| *layer)
            .find(has_pixels)
            .or_else(|| layers.find(has_pixels));
        match pixels {
            Some(layer) if Some(layer.id) != state.active_layer => invalid(format!(
                "{text}. Layer {} ({}) has pixels: run layer.select with {{\"layer\":{}}} first",
                layer.id.0, layer.name, layer.id.0
            )),
            _ => error,
        }
    }

    fn execute(session: &mut Session, id: &str, params: Value) -> Result<Value> {
        if id == HISTORY_JUMP {
            return Self::history_jump(session, &params);
        }
        if id == TRIM && params.get("basedOn").and_then(Value::as_str) == Some("border") {
            return Self::trim_border(session, &params);
        }
        if id != "senko.closeContents" {
            return session.execute(id, params).map_err(upstream);
        }
        let index = session
            .active_index()
            .ok_or_else(|| invalid("closed document"))?;
        let child = session.documents()[index].doc.id;
        let parent = session
            .smart_links
            .iter()
            .find(|link| link.child == child)
            .map(|link| link.parent)
            .ok_or_else(|| invalid("not editing Smart Object contents"))?;
        if session.documents()[index].is_dirty() {
            photocraft_engine::smart_cmds::commit_child(session, index).map_err(upstream)?;
        }
        session.close(index);
        let parent = session
            .documents()
            .iter()
            .position(|state| state.doc.id == parent)
            .ok_or_else(|| invalid("missing containing image"))?;
        session.set_active(parent);
        Ok(json!({"closedContents":true}))
    }

    /// `image.trim` with `"basedOn": "border"`: crops to the photo inside a scan's paper (see
    /// `border`), as the composite shows it. Refused when no side has a plain border.
    fn trim_border(session: &mut Session, params: &Value) -> Result<Value> {
        let doc = &session
            .active()
            .ok_or_else(|| invalid("closed document"))?
            .doc;
        let raster = photocraft_compose::render(doc, doc.bounds()).to_rgba8();
        let side = |key: &str| params.get(key).and_then(Value::as_bool).unwrap_or(true);
        let sides = border::Sides {
            left: side("left"),
            top: side("top"),
            right: side("right"),
            bottom: side("bottom"),
        };
        let found = border::content(&raster.pixels, doc.size.width, doc.size.height, sides)
            .ok_or_else(|| invalid("no plain light or dark border to trim"))?;
        session
            .execute(
                "image.crop",
                json!({"x":found.x0,"y":found.y0,"width":found.width(),"height":found.height()}),
            )
            .map_err(upstream)
    }

    /// Undo or redo the active document to History entry `index` (see `HISTORY_JUMP`).
    fn history_jump(session: &mut Session, params: &Value) -> Result<Value> {
        let index = params
            .get("index")
            .and_then(Value::as_u64)
            .ok_or_else(|| invalid("history jump needs a non-negative integer index"))?;
        let state = session
            .active_mut()
            .ok_or_else(|| invalid("closed document"))?;
        // Validated before anything changes: a refused index leaves a floating piece floating.
        let current = state.history.past_len() as u64;
        let last = current + state.history.redo_labels().count() as u64;
        if index > last {
            return Err(invalid(format!("history index must be 0..={last}")));
        }
        // A floating piece goes back first, as upstream Undo puts it back: no Move step, so the
        // History indices the host showed still name the same steps.
        state.floating = None;
        let (id, steps) = if index < current {
            ("edit.undo", current - index)
        } else {
            ("edit.redo", index - current)
        };
        for _ in 0..steps {
            session.execute(id, json!({})).map_err(upstream)?;
        }
        Ok(json!({"historyIndex":index}))
    }

    /// See `HISTORY_MARK`. Answers without a new revision unless a floating piece drops first.
    fn history_mark(&mut self, expected: u64, params: &Value) -> Result<Value> {
        Self::no_params(HISTORY_MARK, params)?;
        let floating = self
            .session
            .active()
            .is_some_and(|state| float_cmds::floating(state).is_some());
        if floating {
            self.run(expected, "select.drop", json!({}))?;
        }
        let state = self
            .session
            .active()
            .ok_or_else(|| invalid("closed document"))?;
        let index = state.history.past_len();
        self.mark = Some(state.clone());
        Ok(json!({"historyIndex":index}))
    }

    /// See `HISTORY_SQUASH`. The marked state goes back under the current document, which is
    /// then committed as one step the way `commit_batch` does, keeping the current view state,
    /// selection, masks and active layer. Undo of that step brings back the marked document and
    /// the layers it targeted.
    ///
    /// Any failed squash has used the mark up: the steps since it stay separate History steps,
    /// each undoable on its own, so the host must not offer a single-step Undo for that Ask.
    fn history_squash(&mut self, params: &Value) -> Result<Value> {
        Self::no_params(HISTORY_SQUASH, params)?;
        let mark = self
            .mark
            .take()
            .ok_or_else(|| invalid("no history mark to squash"))?;
        let next = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("revision exhausted"))?;
        let backup = self
            .session
            .active()
            .ok_or_else(|| invalid("closed document"))?
            .clone();
        // Folding while another canvas (Smart Object contents) is active would merge that
        // document's steps into the wrong History: refused, and the mark stays used up.
        if backup.doc.id != mark.doc.id {
            return Err(invalid("the marked image is not the active canvas"));
        }
        let floating = float_cmds::floating(&backup).is_some();
        let session = &mut self.session;
        let result = guarded(|| {
            // Put down where it floats, as any other command would before running.
            if floating {
                float_cmds::drop_floating(session).map_err(upstream)?;
            }
            let current = session
                .active()
                .ok_or_else(|| invalid("closed document"))?
                .clone();
            if std::sync::Arc::ptr_eq(&current.doc, &mark.doc)
                && current.history.past_len() == mark.history.past_len()
            {
                // No net change: the marked History comes back as it was, so a step Ask undid
                // (a fill's place taken back) can't be redone.
                let state = session
                    .active_mut()
                    .ok_or_else(|| invalid("closed document"))?;
                state.history = mark.history.clone();
                state.coalesce = None;
                return Ok(None);
            }
            check_document(&current.doc)?;
            let state = session
                .active_mut()
                .ok_or_else(|| invalid("closed document"))?;
            // Revisions only move forward, so a UI never sees an old one again.
            *state = DocState {
                revision: current.revision,
                saved_revision: current.saved_revision,
                coalesce: None,
                floating: None,
                ..mark
            };
            let doc = (*current.doc).clone();
            let active = current.active_layer;
            session
                .edit("Senko Edit", |target, layer| {
                    *target = doc;
                    *layer = active;
                    Ok(())
                })
                .map_err(upstream)?;
            let state = session
                .active_mut()
                .ok_or_else(|| invalid("closed document"))?;
            let history = std::mem::take(&mut state.history);
            let revision = state.revision;
            let clean = current.saved_revision == current.revision;
            *state = current;
            state.history = history;
            // Redo of "Senko Edit" brings back every layer selected at the end, not only the
            // active one the edit recorded.
            state.history.set_current_layers(LayerTarget {
                active: state.active_layer,
                selected: state.selected_layers.clone(),
            });
            state.revision = revision;
            // The next coalescing step (a brush drag) must not merge into "Senko Edit".
            state.coalesce = None;
            // The pixels are the ones last saved: a clean document stays clean.
            if clean {
                state.saved_revision = revision;
            }
            Ok(Some(state.history.past_len()))
        });
        match result {
            Ok(Some(index)) => {
                self.pending = None;
                self.revision = next;
                Ok(json!({"squashed":true,"historyIndex":index}))
            }
            Ok(None) => {
                // Only a piece put down where it floated: nothing to fold, but the canvas changed.
                if floating {
                    self.pending = None;
                    self.revision = next;
                }
                let index = self
                    .session
                    .active()
                    .map_or(0, |state| state.history.past_len());
                Ok(json!({"squashed":false,"historyIndex":index}))
            }
            Err(error) => {
                if let Some(state) = self.session.active_mut() {
                    *state = backup;
                }
                Err(error)
            }
        }
    }

    fn no_params(id: &str, params: &Value) -> Result<()> {
        if params.as_object().is_none_or(|params| !params.is_empty()) {
            return Err(invalid(format!("{id} takes no parameters")));
        }
        Ok(())
    }

    /// Use the mark up once its document is closed or History went back below it: an Undo
    /// (which leaves redo steps), or `rewound` (a History panel delete or a purge, which drop
    /// states for good). A step's budget trim also shortens the past, but `record` cleared the
    /// redo steps first, and squash puts the whole marked history back, so that keeps the mark.
    fn settle_mark(&mut self, rewound: bool) {
        let keep = self.mark.as_ref().is_some_and(|mark| {
            self.session.documents().iter().any(|state| {
                state.doc.id == mark.doc.id
                    && (state.history.past_len() >= mark.history.past_len()
                        || !(rewound || state.history.can_redo()))
            })
        });
        if !keep {
            self.mark = None;
        }
    }

    fn check_command(session: &Session, id: &str, params: &Value) -> Result<()> {
        if !params.is_object() {
            return Err(invalid("command params must be an object"));
        }
        if serde_json::to_vec(params).map_err(upstream)?.len() > MAX_COMMAND_BYTES {
            return Err(invalid("command parameters exceed 1 MiB"));
        }
        // Lifecycle is owned by the app. Embedded Smart Object contents retain
        // their real multi-document engine behavior and are not flattened.
        if matches!(
            id,
            "file.new"
                | "file.close"
                | "file.closeAll"
                | "file.closeOthers"
                | "file.newFromClipboard"
        ) {
            return Err(invalid("use the project create/open/close actions"));
        }
        policy::authorize_engine_command(id, params)?;
        if matches!(
            id,
            "layer.smartObjects.editContents" | "layer.smartObjects.convertToLayers"
        ) {
            bounds::contents(session, params)?;
        }
        if matches!(id, "image.imageSize" | "image.canvasSize") {
            let doc = &session
                .active()
                .ok_or_else(|| invalid("closed document"))?
                .doc;
            let width = params
                .get("width")
                .map_or(Some(u64::from(doc.size.width)), Value::as_u64);
            let height = params
                .get("height")
                .map_or(Some(u64::from(doc.size.height)), Value::as_u64);
            check_size(
                width.ok_or_else(|| invalid("width must be an integer"))?,
                height.ok_or_else(|| invalid("height must be an integer"))?,
            )?;
        }
        Ok(())
    }

    pub fn run(&mut self, expected: u64, id: &str, params: Value) -> Result<Value> {
        // Unmark only frees the mark: it runs at any revision, so a host's way out never fails on it.
        if id == HISTORY_UNMARK {
            Self::no_params(HISTORY_UNMARK, &params)?;
            self.mark = None;
            return Ok(json!({}));
        }
        self.check_revision(expected)?;
        if id == HISTORY_MARK {
            return self.history_mark(expected, &params);
        }
        if id == HISTORY_SQUASH {
            return self.history_squash(&params);
        }
        // A floating piece drops (a Move history step upstream) before any other command, so a
        // read with one floating is an edit and takes the revisioned path below.
        let floating = self
            .session
            .active()
            .is_some_and(|state| photocraft_engine::float_cmds::floating(state).is_some());
        if reads_only(id, &params) && !floating {
            return self.read(id, params);
        }
        let targeted = params.get("layerPath").is_some();
        let params = Self::resolve_params(&self.session, params)?;
        Self::check_command(&self.session, id, &params)?;
        let next = self
            .revision
            .checked_add(1)
            .ok_or_else(|| invalid("revision exhausted"))?;
        let backup = self.session.documents().to_vec();
        let active = self
            .session
            .active_index()
            .ok_or_else(|| invalid("closed document"))?;
        let links = self.session.smart_links.clone();
        let tools = self.session.tools.clone();
        self.pending = None;
        let result = guarded(|| {
            if targeted {
                self.session
                    .execute("layer.select", json!({"layer":params["layer"]}))
                    .map_err(upstream)?;
            }
            let output = Self::execute(&mut self.session, id, params)?;
            check_project(&self.session)?;
            Ok(output)
        });
        match result {
            Ok(output) => {
                self.revision = next;
                if id == HISTORY_JUMP {
                    self.mark = None;
                }
                self.settle_mark(id.starts_with("history.") || id.starts_with("edit.purge."));
                Ok(output)
            }
            Err(error) => {
                // A failed Smart Object command can change the active document.
                // Restore all documents and their original history/selection.
                while !self.session.documents().is_empty() {
                    self.session.close(0);
                }
                for state in backup {
                    self.session
                        .add_document((*state.doc).clone(), state.path.clone());
                    if let Some(target) = self.session.active_mut() {
                        *target = state;
                    }
                }
                self.session.set_active(active);
                self.session.smart_links = links;
                self.session.tools = tools;
                Err(error)
            }
        }
    }

    /// A read-only command (the eyedropper's sample): it answers from the active document and
    /// leaves the revision, history, selection, active layer and any prepared edit as they were.
    /// It takes no `layerPath`, since targeting a layer selects it.
    fn read(&mut self, id: &str, params: Value) -> Result<Value> {
        if params.get("layerPath").is_some() {
            return Err(invalid("read-only commands take no layerPath"));
        }
        Self::check_command(&self.session, id, &params)?;
        guarded(|| Self::execute(&mut self.session, id, params))
    }

    /// Docs-style agent edit: stage in a separate real Session, then commit
    /// the complete changed document as one ordinary undo step. Failed steps
    /// never reach the user's session, document, selection or undo history.
    fn clone_session(&self) -> Result<Session> {
        let mut staged = Session::new();
        staged.authorize = Some(policy::authorize_engine_step);
        staged.tools = self.session.tools.clone();
        staged.clipboard = self.session.clipboard.clone();
        staged.type_defaults = self.session.type_defaults.clone();
        staged.prefs = self.session.prefs.clone();
        staged.style_clipboard = self.session.style_clipboard.clone();
        staged.path_fill_clipboard = self.session.path_fill_clipboard.clone();
        staged.path_stroke_clipboard = self.session.path_stroke_clipboard.clone();
        staged.quick_mask_options = self.session.quick_mask_options;
        staged.edit_state = self.session.edit_state.clone();
        staged.patterns = self.session.patterns.clone();
        staged.analysis = self.session.analysis.clone();
        staged.presets = self.session.presets.clone();
        staged.file_menu = self.session.file_menu.clone();
        staged.actions = self.session.actions.clone();
        staged.color.settings = self.session.color.settings.clone();
        staged.color.displays = self.session.color.displays.clone();
        staged.color.main_display = self.session.color.main_display;
        staged.color.hdr = self.session.color.hdr.clone();
        for state in self.session.documents() {
            staged.add_document((*state.doc).clone(), state.path.clone());
            if let Some(target) = staged.active_mut() {
                *target = state.clone();
            }
        }
        staged.set_active(
            self.session
                .active_index()
                .ok_or_else(|| invalid("no active document"))?,
        );
        staged.smart_links = self.session.smart_links.clone();
        Ok(staged)
    }

    pub fn prepare_place(&mut self, expected: u64, name: &str, bytes: &[u8]) -> Result<Vec<u8>> {
        self.check_revision(expected)?;
        self.pending = None;
        let mut staged = Self::from_session(self.clone_session()?, self.warnings.clone())?;
        staged.revision = expected;
        let output = staged.place(expected, name, bytes)?;
        let native = staged.save_native()?;
        check_input(&native)?;
        self.pending = Some(PreparedEdit {
            revision: expected,
            staged: staged.session,
            outputs: vec![output],
        });
        Ok(native)
    }

    fn staged(
        &self,
        expected: u64,
        steps: &[Command],
        validate: bool,
    ) -> Result<(Session, Vec<Value>)> {
        self.check_revision(expected)?;
        if steps.is_empty() || steps.len() > 100 {
            return Err(invalid("edit needs 1..=100 commands"));
        }
        let mut staged = self.clone_session()?;
        let initial_ids: Vec<_> = staged
            .documents()
            .iter()
            .map(|state| state.doc.id)
            .collect();
        let original_active = staged
            .active()
            .ok_or_else(|| invalid("no active document"))?
            .doc
            .id;
        let mut outputs = Vec::with_capacity(steps.len());
        for step in steps {
            let targeted = step.params.get("layerPath").is_some();
            let params = Self::resolve_params(&staged, step.params.clone())?;
            Self::check_command(&staged, &step.id, &params)?;
            if runs_alone(&step.id) {
                return Err(invalid("session-state commands run individually"));
            }
            outputs.push(
                guarded(|| {
                    if targeted {
                        staged
                            .execute("layer.select", json!({"layer":params["layer"]}))
                            .map_err(upstream)?;
                    }
                    Self::execute(&mut staged, &step.id, params)
                })
                .map_err(|error| Self::name_pixel_layer(&staged, error))?,
            );
            check_project(&staged)?;
        }
        // Save nested Edit Contents children from the deepest one outward.
        // Only children opened by this batch are temporary; keep the user's
        // already-open contents documents and return to their original canvas.
        for link in staged.smart_links.clone().iter().rev() {
            let index = staged
                .documents()
                .iter()
                .position(|state| state.doc.id == link.child)
                .ok_or_else(|| invalid("missing Smart Object contents"))?;
            if staged.documents()[index].is_dirty() {
                photocraft_engine::smart_cmds::commit_child(&mut staged, index)
                    .map_err(upstream)?;
            }
            if !initial_ids.contains(&link.child) {
                staged.close(index);
            }
        }
        if staged.documents().len() != initial_ids.len()
            || staged
                .documents()
                .iter()
                .any(|state| !initial_ids.contains(&state.doc.id))
        {
            return Err(invalid("use project actions to create a separate image"));
        }
        let index = staged
            .documents()
            .iter()
            .position(|state| state.doc.id == original_active)
            .ok_or_else(|| invalid("edit closed the original document"))?;
        staged.set_active(index);
        let changed = staged
            .active()
            .ok_or_else(|| invalid("edit closed its document"))?;
        check_document(&changed.doc)?;
        // Run the native format's complete finite-state validator before commit.
        // Live previews skip it: they are never committed or saved.
        if validate {
            photocraft_format::save_to_bytes(&changed.doc, &Default::default())
                .map_err(upstream)?;
        }
        Ok((staged, outputs))
    }

    /// Prepare without changing the live session or history. The actor commits
    /// these exact native bytes to Files before accepting the in-memory edit.
    pub fn prepare_batch(&mut self, expected: u64, steps: &[Command]) -> Result<Vec<u8>> {
        self.check_revision(expected)?;
        self.pending = None;
        let (staged, outputs) = self.staged(expected, steps, true)?;
        let mut prepared = Self {
            session: staged,
            revision: expected,
            warnings: self.warnings.clone(),
            pending: None,
            mark: None,
        };
        let bytes = prepared.save_native()?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(invalid("edited project exceeds 128 MiB"));
        }
        self.pending = Some(PreparedEdit {
            revision: expected,
            staged: prepared.session,
            outputs,
        });
        Ok(bytes)
    }
    pub fn cancel_batch(&mut self) {
        self.pending = None;
    }
    pub fn commit_batch(&mut self, expected: u64) -> Result<Value> {
        self.check_revision(expected)?;
        let prepared = self
            .pending
            .take()
            .ok_or_else(|| invalid("no prepared edit"))?;
        if prepared.revision != expected {
            return Err(invalid("prepared edit is stale"));
        }
        if prepared.staged.documents().len() != self.session.documents().len()
            || prepared.staged.documents().iter().any(|state| {
                !self
                    .session
                    .documents()
                    .iter()
                    .any(|target| target.doc.id == state.doc.id)
            })
        {
            return Err(invalid("prepared document set changed"));
        }
        self.commit_staged(expected, prepared.staged, prepared.outputs, "Senko Edit")
    }

    /// Commit a staged session's active document as one live undo step named `label`, carrying
    /// its view state, selection and masks, and the other documents and Smart Object links.
    fn commit_staged(
        &mut self,
        expected: u64,
        staged: Session,
        outputs: Vec<Value>,
        label: &str,
    ) -> Result<Value> {
        let changed = staged
            .active()
            .ok_or_else(|| invalid("no prepared document"))?
            .clone();
        let next = expected
            .checked_add(1)
            .ok_or_else(|| invalid("revision exhausted"))?;
        let doc = (*changed.doc).clone();
        let active = changed.active_layer;
        guarded(|| {
            self.session
                .edit(label, |target, layer| {
                    *target = doc;
                    *layer = active;
                    Ok(())
                })
                .map_err(upstream)
        })?;
        // Retain the real one-step live history while carrying all view state,
        // selection and masks from the prepared document, including Quick Mask.
        if let Some(state) = self.session.active_mut() {
            let history = state.history.clone();
            let revision = state.revision;
            *state = changed;
            state.history = history;
            state.revision = revision;
        }
        let active_index = self.session.active_index();
        for state in staged.documents() {
            let index = self
                .session
                .documents()
                .iter()
                .position(|target| target.doc.id == state.doc.id)
                .ok_or_else(|| invalid("prepared document set changed"))?;
            if Some(index) != active_index {
                self.session.set_active(index);
                if let Some(target) = self.session.active_mut() {
                    *target = state.clone();
                }
            }
        }
        self.session.smart_links = staged.smart_links.clone();
        if let Some(index) = active_index {
            self.session.set_active(index);
        }
        self.revision = next;
        self.settle_mark(false);
        Ok(json!({"revision":next,"results":outputs,"undoLabel":label}))
    }
    pub fn batch(&mut self, expected: u64, steps: &[Command]) -> Result<Value> {
        self.prepare_batch(expected, steps)?;
        self.commit_batch(expected)
    }
    /// Run `steps` (1..=100) at `expected` and commit them as one undo step named `label` (the
    /// Adjust tool's "Adjust"), all or nothing: a failed step leaves the live session, revision
    /// and any prepared edit as they were. `label` is 1..=64 bytes without control characters,
    /// and never "Senko Edit", which names agent edits. Unlike `batch`, no native-save validation
    /// runs first: like `run`, the edit is in memory and the host's autosave persists it.
    /// Returns `{"revision": next, "results": [...], "undoLabel": label}`.
    pub fn commit_steps(&mut self, expected: u64, label: &str, steps: &[Command]) -> Result<Value> {
        if label.is_empty()
            || label.len() > 64
            || label.chars().any(char::is_control)
            || label == "Senko Edit"
        {
            return Err(invalid(
                "label must be 1..=64 bytes without control characters and not \"Senko Edit\"",
            ));
        }
        let (staged, outputs) = self.staged(expected, steps, false)?;
        // The live document is about to change, so a prepared autosave of it is stale.
        self.pending = None;
        self.commit_staged(expected, staged, outputs, label)
    }

    pub fn apply_json(&mut self, expected: u64, text: &str) -> Result<u64> {
        let operation = serde_json::from_str(text).map_err(|error| invalid(error.to_string()))?;
        let (id, params) = crate::command(operation)?;
        self.run(expected, id, params)?;
        Ok(self.revision)
    }

    fn composite(doc: &Document, revision: u64) -> Preview {
        let raster = photocraft_compose::render(doc, doc.bounds()).to_rgba8();
        Preview {
            width: doc.size.width,
            height: doc.size.height,
            rgba: raster.pixels,
            revision,
        }
    }
    pub fn preview(&self) -> Result<Preview> {
        guarded(|| {
            let state = self
                .session
                .active()
                .ok_or_else(|| invalid("closed document"))?;
            let in_color = self.session.prefs.get().interface.show_channels_in_color;
            let rgba = view::render(state, in_color);
            Ok(Preview {
                width: state.doc.size.width,
                height: state.doc.size.height,
                rgba,
                revision: self.revision,
            })
        })
    }
    /// Render `steps` staged on a private session copy, for live previews of
    /// pending edits. The live session, history, revision and any prepared
    /// autosave transaction are untouched; nothing here can be committed.
    pub fn stage_preview(&self, expected: u64, steps: &[Command]) -> Result<Preview> {
        guarded(|| {
            let (staged, _) = self.staged(expected, steps, false)?;
            let state = staged
                .active()
                .ok_or_else(|| invalid("edit closed its document"))?;
            let in_color = self.session.prefs.get().interface.show_channels_in_color;
            Ok(Preview {
                width: state.doc.size.width,
                height: state.doc.size.height,
                rgba: view::render(state, in_color),
                revision: expected,
            })
        })
    }
    /// RGBA thumbnail of one layer, at most `size` (1..=`MAX_THUMBNAIL_SIDE`) pixels on its
    /// longer side, aspect kept: the layer (with its mask) alone in a document of the active
    /// one's size, mode and depth. Shown even when hidden, at full opacity and unclipped; a
    /// group shows its own subtree; an adjustment layer, which has no pixels of its own, is a
    /// 1x1 transparent buffer. Read-only: the revision, history and session are unchanged.
    pub fn layer_thumbnail(&self, layer: u64, size: u32) -> Result<Preview> {
        if !(1..=MAX_THUMBNAIL_SIDE).contains(&size) {
            return Err(invalid("thumbnail size must be 1..=256"));
        }
        guarded(|| {
            use photocraft_engine::doc::{LayerContent, LayerId};
            let doc = self.document()?;
            let source = doc
                .layer(LayerId(layer))
                .ok_or_else(|| invalid("layer no longer exists; inspect again"))?;
            if matches!(source.content, LayerContent::Adjustment(_)) {
                return Ok(Preview {
                    width: 1,
                    height: 1,
                    rgba: vec![0; 4],
                    revision: self.revision,
                });
            }
            let mut tmp = Document::new("thumbnail", doc.size, doc.mode, doc.depth);
            tmp.icc_profile = doc.icc_profile.clone();
            tmp.global_light = doc.global_light;
            tmp.patterns = doc.patterns.clone();
            tmp.color_table = doc.color_table.clone();
            tmp.duotone = doc.duotone.clone();
            let mut layer = source.clone();
            layer.visible = true;
            layer.clipped = false;
            layer.opacity = 1.0;
            tmp.layers = vec![layer];
            let image = photocraft_compose::thumbnail(&tmp, size);
            Ok(Preview {
                width: image.width,
                height: image.height,
                rgba: image.pixels,
                revision: self.revision,
            })
        })
    }
    /// `layer_thumbnail(layer, size)` with `steps` (0..=`MAX_PREVIEW_STEPS`, each an
    /// `image.adjustments.` or `filter.` command) applied, for the Adjust tool's looks tiles.
    /// The thumbnail's pixels become the one unlocked pixel layer (keeping the layer's id) of a
    /// throwaway document of the thumbnail's size, in the live mode and depth, with no
    /// selection, in a throwaway session; the steps run there and the result is its composite.
    /// No steps: exactly `layer_thumbnail`. An adjustment layer stays 1x1 transparent.
    /// Read-only: the live revision, history, session and any prepared edit are unchanged.
    pub fn layer_preview(&self, layer: u64, size: u32, steps: &[Command]) -> Result<Preview> {
        if steps.len() > Self::MAX_PREVIEW_STEPS {
            return Err(invalid(format!(
                "layer preview takes at most {} steps",
                Self::MAX_PREVIEW_STEPS
            )));
        }
        if let Some(step) = steps.iter().find(|step| {
            !(step.id.starts_with("image.adjustments.") || step.id.starts_with("filter."))
        }) {
            return Err(invalid(format!(
                "layer preview runs only adjustments and filters, not {}",
                step.id
            )));
        }
        let thumbnail = self.layer_thumbnail(layer, size)?;
        if steps.is_empty() {
            return Ok(thumbnail);
        }
        guarded(|| {
            use photocraft_engine::doc::{Layer, LayerContent, LayerId, Rect, Size};
            let live = self.document()?;
            if live
                .layer(LayerId(layer))
                .is_some_and(|source| matches!(source.content, LayerContent::Adjustment(_)))
            {
                return Ok(thumbnail);
            }
            let (width, height) = (thumbnail.width, thumbnail.height);
            let mut doc = Document::new("preview", Size { width, height }, live.mode, live.depth);
            doc.icc_profile = live.icc_profile.clone();
            doc.color_table = live.color_table.clone();
            doc.duotone = live.duotone.clone();
            let mut pixels = Layer::raster("Layer", doc.pixel_format());
            pixels.id = LayerId(layer);
            let surface = pixels
                .surface_mut()
                .ok_or_else(|| invalid("preview layer has no pixels"))?;
            let format = surface.format();
            let channels = surface.channels();
            let mut data = vec![0.0; thumbnail.rgba.len() / 4 * channels];
            for (px, out) in thumbnail
                .rgba
                .as_chunks::<4>()
                .0
                .iter()
                .zip(data.chunks_exact_mut(channels))
            {
                let rgba = px.map(|v| f32::from(v) / 255.0);
                photocraft_raster::from_rgba_into(&format, rgba, out);
            }
            surface.write_region(Rect::from_size(doc.size), &data);
            doc.layers = vec![pixels];
            let mut session = Session::new();
            session.authorize = Some(policy::authorize_engine_step);
            session.add_document(doc, None);
            for step in steps {
                let params = Self::resolve_params(&session, step.params.clone())?;
                Self::check_command(&session, &step.id, &params)?;
                Self::execute(&mut session, &step.id, params)?;
            }
            let state = session
                .active()
                .ok_or_else(|| invalid("preview closed its document"))?;
            let image = photocraft_compose::render(&state.doc, state.doc.bounds()).to_rgba8();
            if (image.width, image.height) != (width, height) {
                return Err(invalid("layer preview steps must keep the image size"));
            }
            Ok(Preview {
                width,
                height,
                rgba: image.pixels,
                revision: self.revision,
            })
        })
    }
    fn flush_contents(session: &mut Session) -> Result<()> {
        let active = session.active_index();
        let result = (|| {
            for link in session.smart_links.clone().iter().rev() {
                if let Some(index) = session
                    .documents()
                    .iter()
                    .position(|state| state.doc.id == link.child)
                    && session.documents()[index].is_dirty()
                {
                    photocraft_engine::smart_cmds::commit_child(session, index)
                        .map_err(upstream)?;
                }
            }
            Ok(())
        })();
        if let Some(index) = active {
            session.set_active(index);
        }
        result
    }
    fn root(session: &Session) -> Result<&Document> {
        session
            .documents()
            .iter()
            .find(|state| {
                !session
                    .smart_links
                    .iter()
                    .any(|link| link.child == state.doc.id)
            })
            .map(|state| state.doc.as_ref())
            .ok_or_else(|| invalid("closed project"))
    }
    /// Containing image composite, independent of mask view or active contents.
    /// Dirty contents are flushed privately; live history and selection stay unchanged.
    pub fn project_preview(&self) -> Result<Preview> {
        guarded(|| {
            if self.session.smart_links.is_empty() {
                return Ok(Self::composite(Self::root(&self.session)?, self.revision));
            }
            let mut staged = self.clone_session()?;
            Self::flush_contents(&mut staged)?;
            Ok(Self::composite(Self::root(&staged)?, self.revision))
        })
    }
    pub fn save_native(&mut self) -> Result<Vec<u8>> {
        guarded(|| {
            Self::flush_contents(&mut self.session)?;
            photocraft_format::save_to_bytes(Self::root(&self.session)?, &Default::default())
                .map_err(upstream)
        })
    }
    pub fn export(&self, format: &str) -> Result<photocraft_io::ExportResult> {
        if format.len() > 12 || !format.bytes().all(|c| c.is_ascii_alphanumeric()) {
            return Err(invalid("export format must be an extension"));
        }
        guarded(|| {
            photocraft_io::export(
                self.document()?,
                format,
                &photocraft_io::ExportOptions {
                    xmp: photocraft_io::XmpEmbed::None,
                    tiff_layers: true,
                    ..Default::default()
                },
            )
            .map_err(upstream)
        })
    }
    pub fn export_png(&self) -> Result<Vec<u8>> {
        Ok(self.export("png")?.bytes)
    }
}
