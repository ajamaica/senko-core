//! Worker-owned FilmCraft project with managed streaming media and atomic saves.
use filmcraft_engine::{Services, Session, command_specs, project::ItemKind};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
};

pub type Result<T> = std::result::Result<T, String>;

/// An exported file's name without its extension: the project's name, made safe for a file name
/// (no path separators, control characters or characters some file systems refuse; at most 80
/// characters), or `video` when nothing is left.
pub fn export_stem(project: &str) -> String {
    let cleaned: String = project
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let stem: String = cleaned
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .trim_matches('.')
        .trim()
        .chars()
        .take(80)
        .collect();
    let stem = stem.trim_end().to_string();
    if stem.is_empty() {
        "video".into()
    } else {
        stem
    }
}

/// The range (ticks) an export with no range of its own takes when the sequence ends inside a
/// frame: from the In mark (or the start) to the end of the last whole frame, which is what the
/// editor counts and shows. `None` leaves the exporter's own range: the sequence ends on a frame,
/// an Out mark sets the end, or no whole frame would be left.
pub fn whole_frame_range(
    duration: i64,
    frame: i64,
    mark_in: Option<i64>,
    mark_out: Option<i64>,
) -> Option<(i64, i64)> {
    if mark_out.is_some() || frame <= 0 || duration % frame == 0 {
        return None;
    }
    let (start, end) = (mark_in.unwrap_or(0), duration / frame * frame);
    (end > start).then_some((start, end))
}
pub const MAX_JSON: usize = 16 << 20;
/// Senko's ember: the color of a new color matte when none is chosen (the apps' default too).
pub const EMBER: &str = "#AF451F";

pub(crate) fn plain_param(value: &filmcraft_engine::project::ParamValue) -> Value {
    use filmcraft_engine::project::ParamValue as P;
    match value {
        P::Float(v) => json!(v),
        P::Vec2(v) => json!([v.x, v.y]),
        P::Color(v) => json!(v),
        P::Bool(v) => json!(v),
        P::Choice(v) => json!(v),
        P::Text(v) => json!(v),
        P::Curve(v) => json!(v),
        P::Path(v) => filmcraft_engine::masks::path_to_json(v),
    }
}

pub struct Workspace {
    pub(crate) session: Session,
    pub(crate) root: PathBuf,
    revision: u64,
    version: String,
    pub(crate) gpu: std::sync::Mutex<Option<filmcraft_gpu::ExportRenderer>>,
    /// Rendered playback frames, reused across players and revisions (cleared on close).
    pub(crate) playback_cache: crate::playback_cache::PlaybackCache,
    /// Players started here, cancelled when another starts or the workspace closes.
    pub(crate) players: Vec<std::sync::Weak<crate::playback_cache::Owner>>,
    /// The current native export run's media (`raw_frame`): decoded in software, apart from
    /// playback's (`crate::export_media`). Made on the run's first frame, dropped when a run
    /// starts or ends (`renderInfo`, `renderEnd`), emptied on memory warnings.
    pub(crate) export_media: std::sync::Mutex<Option<Arc<filmcraft_engine::MediaPool>>>,
    /// Ask Senko's history mark (`historyMark`): the project then and `past.len()` then. See
    /// `crate::history::squash`.
    pub(crate) history_mark: Option<(Arc<filmcraft_engine::project::Project>, usize)>,
    /// The snapshot's `history.serial`: History pushes, never fewer (see `history::Serial`).
    pub(crate) serial: crate::history::Serial,
    /// The timeline's filmstrip tiles (host op `clipFrames`), kept across edits.
    pub(crate) filmstrip: crate::filmstrip::FilmstripCache,
    #[cfg(feature = "test-hooks")]
    pub(crate) test_render_delay: std::time::Duration,
}

struct ManagedFiles(PathBuf);
impl ManagedFiles {
    fn path(&self, path: &str) -> io::Result<PathBuf> {
        let path = Path::new(path).canonicalize()?;
        if !path.starts_with(self.0.join("assets")) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        Ok(path)
    }
}
impl Services for ManagedFiles {
    fn read_file(&self, path: &str) -> io::Result<Vec<u8>> {
        let path = self.path(path)?;
        if path.metadata()?.len() > 64 << 20 {
            return Err(io::Error::other(
                "Use a streaming container for media larger than 64 MiB.",
            ));
        }
        std::fs::read(path)
    }
    fn write_file(&self, path: &str, bytes: &[u8]) -> io::Result<()> {
        let path = Path::new(path);
        if path.parent() != Some(self.0.join("exports").as_path())
            || path.symlink_metadata().is_ok()
        {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        file.write_all(bytes)?;
        file.sync_all()
    }
    fn file_size(&self, path: &str) -> io::Result<u64> {
        self.path(path)?.metadata().map(|m| m.len())
    }
    fn read_range(&self, path: &str, offset: u64, len: usize) -> io::Result<Vec<u8>> {
        use std::io::{Read, Seek};
        if len > MAX_JSON {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut file = std::fs::File::open(self.path(path)?)?;
        file.seek(io::SeekFrom::Start(offset))?;
        let mut bytes = Vec::with_capacity(len);
        file.take(len as u64).read_to_end(&mut bytes)?;
        Ok(bytes)
    }
    fn reader(&self, path: &str) -> Option<io::Result<filmcraft_media::SharedReader>> {
        Some(
            self.path(path)
                .and_then(|p| filmcraft_media::reader::FileReader::open(&p))
                .map(|r| Arc::new(r) as filmcraft_media::SharedReader),
        )
    }
}

/// Commands with external side effects use explicit host operations, not execute.
/// Desktop filesystem, preference-writing and background rendering commands
/// remain unavailable. Managed media import and export have dedicated operations.
pub fn supported(id: &str) -> bool {
    let lower = id.to_ascii_lowercase();
    if [
        "export",
        "import",
        "render",
        "preview",
        "template",
        "detect",
        "transcrib",
        "voice",
        "savepreset",
        "deletepreset",
    ]
    .iter()
    .any(|p| lower.contains(p))
        || matches!(
            id,
            "graphics.newFromFile" | "lumetri.presetThumbnails" | "lumetri.setInputLut"
        )
    {
        return false;
    }
    let prefix = id.split('.').next().unwrap_or("");
    matches!(
        id,
        "file.newSequence"
            | "file.newBin"
            | "file.newBlackVideo"
            | "file.newColorMatte"
            | "file.newBarsAndTone"
            | "file.newTransparentVideo"
            | "file.newAdjustmentLayer"
            | "file.newCountingLeader"
            | "project.inspect"
            | "sequence.inspect"
            | "state.inspect"
            | "history.list"
            | "effects.list"
            | "export.formats"
    ) || (matches!(
        prefix,
        "edit"
            | "masks"
            | "timeline"
            | "trim"
            | "playhead"
            | "source"
            | "clip"
            | "effects"
            | "lumetri"
            | "graphics"
            | "captions"
            | "markers"
            | "mixer"
            | "clipMixer"
            | "audio"
            | "essentialSound"
            | "multicam"
            | "sequence"
            | "scopes"
            | "transcript"
    ) && !id.contains("export")
        && !id.contains("import")
        && !id.contains("render")
        && !id.contains("Preview")
        && (!id.to_ascii_lowercase().contains("record")
            || matches!(prefix, "multicam" | "mixer" | "clipMixer"))
        && !id.contains("template")
        && !id.contains("Template")
        && !id.contains("detect")
        && !id.contains("Detect")
        && !id.contains("transcrib")
        && !id.contains("voice")
        && !id.contains("Voice"))
        || (prefix == "project"
            && matches!(
                id,
                "project.select"
                    | "project.rename"
                    | "project.delete"
                    | "project.moveToBin"
                    | "project.setMarks"
                    | "project.matteColor"
            ))
}

fn checked_name(name: &str) -> Result<()> {
    if name.is_empty()
        || name.len() > 180
        || name.contains(['/', '\\', '\0'])
        || name == "."
        || name == ".."
    {
        return Err("Choose a simple file name shorter than 180 bytes.".into());
    }
    Ok(())
}

fn check_project(session: &Session) -> Result<()> {
    if session.project.items.len() > 10_000 {
        return Err("Project exceeds 10,000 items.".into());
    }
    for item in session.project.sequences() {
        let ItemKind::Sequence(seq) = &item.kind else {
            continue;
        };
        if u64::from(seq.settings.width) * u64::from(seq.settings.height) > 8_294_400
            || seq.settings.width > 4096
            || seq.settings.height > 4096
        {
            return Err("Sequences are limited to 4K on this device.".into());
        }
        seq.settings.validate().map_err(|e| e.to_string())?;
    }
    Ok(())
}

fn paths(value: &mut Value, root: &Path, saving: bool) -> Result<()> {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                if key == "path"
                    && let Some(path) = value.as_str()
                {
                    let relative = if saving {
                        Path::new(path)
                            .strip_prefix(root)
                            .map_err(|_| "Media is outside this project.")?
                            .to_path_buf()
                    } else {
                        PathBuf::from(path)
                    };
                    let components: Vec<_> = relative.components().collect();
                    if components.len() != 2
                        || components[0].as_os_str() != "assets"
                        || !matches!(components[1], std::path::Component::Normal(_))
                    {
                        return Err("Project contains an ungranted media path. Import or relink its media first.".into());
                    }
                    let candidate = root.join(&relative);
                    if candidate
                        .symlink_metadata()
                        .is_ok_and(|m| m.file_type().is_symlink())
                    {
                        return Err("Project media cannot be a symbolic link.".into());
                    }
                    let resolved = match candidate.canonicalize() {
                        Ok(path) => path,
                        Err(error) if error.kind() == io::ErrorKind::NotFound => candidate,
                        Err(error) => return Err(error.to_string()),
                    };
                    if !resolved.starts_with(root.join("assets")) {
                        return Err("Media cannot leave the project's assets folder.".into());
                    }
                    *value = json!(if saving { relative } else { resolved });
                } else {
                    paths(value, root, saving)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                paths(item, root, saving)?;
            }
        }
        _ => {}
    }
    Ok(())
}

impl Workspace {
    /// The native coordinator creates and owns the project directory.
    pub fn open(root: &Path, create: Option<&Value>) -> Result<Self> {
        crate::gpu::register();
        crate::hwdec::register();
        std::fs::create_dir_all(root.join("assets")).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(root.join("exports")).map_err(|e| e.to_string())?;
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        for folder in ["assets", "exports"] {
            if root
                .join(folder)
                .canonicalize()
                .map_err(|e| e.to_string())?
                != root.join(folder)
            {
                return Err("Project folders cannot be symbolic links.".into());
            }
        }
        let mut session = Session::new(Arc::new(ManagedFiles(root.clone())));
        session.history.limit = 50;
        if let Some(params) = create {
            if root.join("project.fcproj").exists() {
                return Err("This project already exists.".into());
            }
            let mut params = params.clone();
            if let Some(preset) = params.get("preset") {
                let (width, height) = match preset.as_str() {
                    Some("landscape") => (1920, 1080),
                    Some("portrait") => (1080, 1920),
                    Some("square") => (1080, 1080),
                    _ => return Err("Choose landscape, portrait or square.".into()),
                };
                params["width"] = json!(width);
                params["height"] = json!(height);
                if params.get("fps").is_none() {
                    params["fps"] = json!(30);
                }
                params
                    .as_object_mut()
                    .ok_or("Project settings must be an object.")?
                    .remove("preset");
            }
            session
                .execute(
                    "file.newProject",
                    json!({"name":params["name"].as_str().unwrap_or("Untitled Video")}),
                )
                .map_err(|e| e.to_string())?;
            session
                .execute("file.newSequence", params)
                .map_err(|e| e.to_string())?;
            // A new project has nothing to undo: making it and its sequence are not edits, and
            // undoing them would leave an editor with no sequence to show.
            session.history.undo.clear();
            session.history.redo.clear();
            session.history.merge_key = None;
        } else {
            let file = root.join("project.fcproj");
            if file.metadata().map_err(|e| e.to_string())?.len() > MAX_JSON as u64 {
                return Err("Project file is too large.".into());
            }
            let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
            let mut value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
            paths(&mut value, &root, false)?;
            let loaded =
                filmcraft_format::decode(&serde_json::to_vec(&value).map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
            session.project = Arc::new(loaded.project);
            if let Some(view) = loaded.view {
                session.restore_project_view(view);
            }
        }
        check_project(&session)?;
        filmcraft_engine::relink::refresh(&mut session);
        let serial = crate::history::Serial::new(&session);
        let mut workspace = Self {
            session,
            root,
            revision: 1,
            version: String::new(),
            gpu: std::sync::Mutex::new(None),
            playback_cache: Default::default(),
            players: Vec::new(),
            export_media: std::sync::Mutex::new(None),
            history_mark: None,
            serial,
            filmstrip: Default::default(),
            #[cfg(feature = "test-hooks")]
            test_render_delay: std::time::Duration::ZERO,
        };
        workspace.save()?;
        Ok(workspace)
    }
    pub fn revision(&self) -> u64 {
        self.revision
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn version(&self) -> Result<String> {
        Ok(self.version.clone())
    }
    pub fn inspect(&mut self) -> Result<Value> {
        let mut sequence = if self.session.active_sequence().is_some() {
            self.session
                .execute("sequence.inspect", json!({}))
                .map_err(|e| e.to_string())?
        } else {
            Value::Null
        };
        if let Some(seq) = self.session.active_sequence() {
            for (name, tracks) in [("video", &seq.video_tracks), ("audio", &seq.audio_tracks)] {
                for (ti, track) in tracks.iter().enumerate() {
                    for (ci, clip) in track.items.iter().enumerate() {
                        sequence[name][ti]["items"][ci]["scaleToFrame"] =
                            json!(clip.scale_to_frame);
                        let size = self
                            .session
                            .project
                            .item(clip.item)
                            .and_then(|i| i.as_media())
                            .and_then(|m| m.info.video.as_ref())
                            .map(|v| [v.width, v.height])
                            .unwrap_or([seq.settings.width, seq.settings.height]);
                        sequence[name][ti]["items"][ci]["sourceSize"] = json!(size);
                        // The media a trim may reach (ticks; null = unlimited handles: stills, mattes,
                        // titles), so the timeline's live trim stops where `timeline.trim` will.
                        let project = &self.session.project;
                        sequence[name][ti]["items"][ci]["mediaStart"] =
                            json!(filmcraft_engine::media_start(project, clip.item).0);
                        sequence[name][ti]["items"][ci]["mediaDuration"] = json!(
                            filmcraft_engine::media_duration(
                                project,
                                &self.session.media,
                                clip.item
                            )
                            .map(|t| t.0)
                        );
                        for (ei, effect) in clip.effects.iter().enumerate() {
                            for (key, param) in &effect.params {
                                sequence[name][ti]["items"][ci]["effects"][ei]["params"][key]["value"] =
                                    plain_param(&param.value);
                                sequence[name][ti]["items"][ci]["effects"][ei]["params"][key]["points"] =
                                    json!(param.keyframes.iter().map(|k| json!({"time":k.time.0,"value":plain_param(&k.value),"interpolation":k.interp})).collect::<Vec<_>>());
                            }
                        }
                    }
                }
            }
        }
        let mut effects = self
            .session
            .execute("effects.list", json!({"detail":true}))
            .map_err(|e| e.to_string())?;
        for (definition, value) in filmcraft_engine::project::effect_defs().iter().zip(
            effects
                .as_array_mut()
                .ok_or("Invalid effect definitions.")?,
        ) {
            for (param, info) in definition.params.iter().zip(
                value["paramInfo"]
                    .as_array_mut()
                    .ok_or("Invalid effect controls.")?,
            ) {
                info["default"] = plain_param(&param.default);
                // The slider's range and precision (FilmCraft's soft range: hard min/max only clamp typed values).
                if let filmcraft_engine::project::ParamKind::Float {
                    soft_min,
                    soft_max,
                    decimals,
                    ..
                } = param.kind
                {
                    info["softMin"] = json!(soft_min);
                    info["softMax"] = json!(soft_max);
                    info["decimals"] = json!(decimals);
                }
            }
        }
        let (masks, mixer) = if self.session.active_sequence().is_some() {
            (
                self.session
                    .execute("masks.list", json!({}))
                    .map_err(|e| e.to_string())?,
                self.session
                    .execute("mixer.inspect", json!({}))
                    .map_err(|e| e.to_string())?,
            )
        } else {
            (json!({"masks":[]}), json!({"strips":[]}))
        };
        let in_out = self.in_out_points();
        Ok(
            json!({"revision":self.revision,"version":self.version()?,"masks":masks,"mixer":mixer,"project":self.session.execute("project.inspect",json!({})).map_err(|e|e.to_string())?,
            "sequence":sequence,"canUndo":self.session.history.can_undo(),"history":crate::history::snapshot_history(&self.session, &self.serial),"inPoint":in_out.0,"outPoint":in_out.1,"canRedo":self.session.history.can_redo(),
            "effects":effects}),
        )
    }
    /// The program's In and Out marks in ticks (what `sequence.inspect` reports as
    /// `markIn`/`markOut`); `None` with no sequence or no mark.
    fn in_out_points(&self) -> (Option<i64>, Option<i64>) {
        self.session.active_sequence().map_or((None, None), |q| {
            (q.mark_in.map(|t| t.0), q.mark_out.map(|t| t.0))
        })
    }
    pub fn commands(&self) -> Value {
        json!(command_specs().iter().map(|c| {
            let why = if supported(c.id) { (c.enabled)(&self.session).err() }
                else { Some("This command needs a native host integration and is unavailable here.".into()) };
            let mut fields = crate::fields::parse(c.params);
            if c.id == "file.newColorMatte" {
                for field in fields.as_array_mut().into_iter().flatten() {
                    field["default"] = if field["name"] == "color" { json!(EMBER) } else { json!(5.0) };
                }
            }
            if c.id == "effects.apply" {
                for field in fields.as_array_mut().into_iter().flatten().filter(|f|f["name"] == "effect") {
                    field["choices"] = json!(filmcraft_engine::project::effect_defs().iter().filter(|d| !d.intrinsic && matches!(d.kind, filmcraft_engine::project::EffectKind::Video | filmcraft_engine::project::EffectKind::Audio)).map(|d|d.id).collect::<Vec<_>>());
                }
            }
            json!({"id":c.id,"label":c.label,"params":c.params,"fields":fields,"supported":supported(c.id),"enabled":why.is_none(),"reason":why})
        }).collect::<Vec<_>>())
    }
    fn expected(&self, revision: u64) -> Result<()> {
        if revision != self.revision {
            return Err("This project changed. Refresh it before editing.".into());
        }
        Ok(())
    }
    pub(crate) fn finish_edit(&mut self, output: Value, revision: u64) -> Result<Value> {
        check_project(&self.session)?;
        // Count the change's push before the snapshot shows it; a failure takes the count back
        // with the change.
        let serial = self.serial.clone();
        self.serial.observe(&self.session);
        let result = self.finish_saved(output, revision);
        if result.is_err() {
            self.serial = serial;
        }
        result
    }
    fn finish_saved(&mut self, output: Value, revision: u64) -> Result<Value> {
        let mut value = self.inspect()?;
        value["output"] = output;
        value["revision"] = json!(revision);
        if serde_json::to_vec(&value).map_err(|e| e.to_string())?.len() > MAX_JSON {
            return Err("This edit exceeds the mobile project's inspection budget.".into());
        }
        self.save()?;
        value["version"] = json!(self.version()?);
        self.revision = revision;
        value["project"]["dirty"] = json!(false);
        crate::history::settle_mark(self);
        Ok(value)
    }
    /// A command's parameters as `execute` runs them: refuses commands the adapter does not
    /// offer, non-object parameters and file references, and fills the color matte's default.
    pub(crate) fn command_params(id: &str, params: Value) -> Result<Value> {
        if !supported(id) {
            return Err("Use the native import or export controls for this operation.".into());
        }
        let Value::Object(mut params) = params else {
            return Err("Command parameters must be an object.".into());
        };
        if id == "file.newColorMatte" && params.get("color").is_none_or(Value::is_null) {
            params.insert("color".into(), json!(EMBER));
        }
        let params = Value::Object(params);
        // No project-only operation may introduce an ambient file reference.
        fn no_paths(v: &Value) -> bool {
            match v {
                Value::Object(m) => m.iter().all(|(k, v)| {
                    !(matches!(
                        k.as_str(),
                        "path" | "paths" | "dir" | "directory" | "dest" | "dataDir" | "model"
                    ) && v.is_string())
                        && no_paths(v)
                }),
                Value::Array(a) => a.iter().all(no_paths),
                _ => true,
            }
        }
        if !no_paths(&params) {
            return Err("File references must come from Add Media.".into());
        }
        Ok(params)
    }
    pub fn execute(&mut self, revision: u64, id: &str, params: Value) -> Result<Value> {
        self.expected(revision)?;
        let next_revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        // FilmCraft has no project rename; the adapter's is the host op's.
        if id == "project.rename" && params.is_object() {
            return self.rename_project(&params);
        }
        let params = Self::command_params(id, params)?;
        let backup = (
            self.session.project.clone(),
            self.session.state.clone(),
            self.session.history.clone(),
            self.session.revision,
            self.session.saved_revision,
        );
        let result = self
            .session
            .execute(id, params)
            .map_err(|e| e.to_string())
            .and_then(|v| self.finish_edit(v, next_revision));
        match result {
            Ok(value) => {
                // Lumetri reads imported LUTs by id; their contents aren't in segment hashes.
                if self.session.project.luts != backup.0.luts {
                    self.playback_cache.bump_epoch();
                }
                Ok(value)
            }
            Err(error) => {
                (
                    self.session.project,
                    self.session.state,
                    self.session.history,
                    self.session.revision,
                    self.session.saved_revision,
                ) = backup;
                Err(error)
            }
        }
    }
    pub fn import(&mut self, revision: u64, name: &str) -> Result<Value> {
        self.expected(revision)?;
        checked_name(name)?;
        if !filmcraft_media::is_importable(Path::new(name)) {
            return Err("Choose a supported video, audio or image file. Convert HEIC photos to JPEG before importing.".into());
        }
        let next_revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        let path = ManagedFiles(self.root.clone())
            .path(
                self.root
                    .join("assets")
                    .join(name)
                    .to_str()
                    .ok_or("Invalid media name.")?,
            )
            .map_err(|e| e.to_string())?;
        let referenced = self
            .session
            .project
            .items
            .values()
            .filter_map(|item| item.as_media())
            .any(|media| match &media.media {
                filmcraft_engine::project::MediaRef::File { path: referenced } => {
                    Path::new(referenced) == path
                }
                _ => false,
            });
        let photo = if referenced {
            None
        } else {
            crate::photo::prepare(&path)?
        };
        let backup = (
            self.session.project.clone(),
            self.session.state.clone(),
            self.session.history.clone(),
            self.session.revision,
            self.session.saved_revision,
        );
        let result = self
            .session
            .execute("file.import", json!({"paths":[path]}))
            .map_err(|e| e.to_string())
            .and_then(|v| self.finish_edit(v, next_revision));
        match result {
            Ok(value) => {
                if let Some(photo) = photo {
                    photo.commit();
                };
                // The file may have replaced one already in use under the same name.
                self.playback_cache.bump_epoch();
                Ok(value)
            }
            Err(error) => {
                (
                    self.session.project,
                    self.session.state,
                    self.session.history,
                    self.session.revision,
                    self.session.saved_revision,
                ) = backup;
                Err(error)
            }
        }
    }
    pub fn save(&mut self) -> Result<()> {
        let bytes = filmcraft_format::encode_with_view(
            &self.session.project,
            Some(&self.session.project_view()),
            false,
        );
        if bytes.len() > MAX_JSON {
            return Err("Project file exceeds 16 MiB.".into());
        }
        let mut value: Value = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        paths(&mut value, &self.root, true)?;
        let bytes = serde_json::to_vec(&value).map_err(|e| e.to_string())?;
        filmcraft_format::atomic_write(&self.root.join("project.fcproj"), &bytes)
            .map_err(|e| format!("Could not save the project: {e}"))?;
        self.version = crate::agent::digest(&bytes);
        self.session.saved_revision = self.session.revision;
        Ok(())
    }
    /// Save a portable bundle for the native share sheet.
    pub fn package(&mut self) -> Result<String> {
        crate::bundle::package(self)
    }
    pub fn preview(&self, frame: i64) -> Result<Vec<u8>> {
        self.preview_size(frame, 640)
    }
    pub fn preview_size(&self, frame: i64, size: u32) -> Result<Vec<u8>> {
        self.preview_with_gpu(frame, size, false)
    }
    pub fn preview_with_gpu(&self, frame: i64, size: u32, gpu: bool) -> Result<Vec<u8>> {
        let seq = self
            .session
            .active_sequence()
            .ok_or("Create or open a sequence first.")?;
        let frame = frame
            .max(0)
            .min(seq.settings.frame_rate.frame_at(seq.duration()));
        let scale = (size.clamp(32, 640) as f32
            / seq.settings.width.max(seq.settings.height) as f32)
            .min(1.0);
        let accelerated = if gpu {
            let mut renderer = self.gpu.lock().map_err(|_| "GPU preview unavailable.")?;
            if renderer.is_none() {
                *renderer = filmcraft_gpu::ExportRenderer::new();
            }
            let provider = self
                .session
                .media
                .provider(self.session.project.clone(), self.session.services.clone());
            renderer.as_mut().and_then(|renderer| {
                self.session.state.active_sequence.and_then(|id| {
                    renderer.render(
                        &self.session.project,
                        id,
                        self.session.sequence_rate().tick_of(frame),
                        filmcraft_engine::render::RenderOptions {
                            scale,
                            captions: true,
                            ..Default::default()
                        },
                        &provider,
                    )
                })
            })
        } else {
            None
        };
        let image = match accelerated {
            Some(image) => image,
            None => self
                .session
                .try_render_program_at(scale, self.session.sequence_rate().tick_of(frame.max(0)))
                .map_err(|e| e.to_string())?,
        };
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, image.w as u32, image.h as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder
                .write_header()
                .map_err(|e| e.to_string())?
                .write_image_data(&image.to_rgba8())
                .map_err(|e| e.to_string())?;
        }
        Ok(bytes)
    }
    pub fn export(&mut self, params: &Value) -> Result<Value> {
        self.poll_jobs()?;
        if !params.is_object() {
            return Err("Export settings must be an object.".into());
        }
        if self
            .session
            .jobs
            .iter()
            .any(|j| !j.progress.finished.load(Ordering::Relaxed))
        {
            return Err("Wait for the current export or cancel it.".into());
        }
        let format = params["format"].as_str().unwrap_or("h264");
        let ext = match format {
            "h264" => "mp4",
            "prores" | "mjpeg" | "dnxhr" => "mov",
            "gif" => "gif",
            "wav" => "wav",
            _ => return Err("Choose H.264, ProRes, DNxHR, Motion JPEG, GIF or WAV.".into()),
        };
        let name = format!("{}.{ext}", export_stem(&self.session.project.name));
        let path = self.root.join("exports").join(&name);
        if path.symlink_metadata().is_ok() {
            std::fs::remove_file(&path).map_err(|e| e.to_string())?;
        }
        self.session.jobs.clear();
        let mut options = params.clone();
        options["path"] = json!(path);
        options["wait"] = json!(false);
        options["hardwareEncoding"] = json!("off");
        options["gpuRendering"] = json!(if params["gpu"].as_bool().unwrap_or(false) {
            "auto"
        } else {
            "off"
        });
        // The editor counts whole frames (`durationFrames`); a clip whose speed was changed can
        // end inside one. With no range asked for and no Out mark, export what the editor shows.
        if options.get("range").is_none_or(Value::is_null)
            && let Some(q) = self.session.active_sequence()
            && let Some((start, end)) = whole_frame_range(
                q.duration().0,
                q.settings.frame_rate.frame_duration().0,
                q.mark_in.map(|t| t.0),
                q.mark_out.map(|t| t.0),
            )
        {
            options["range"] = json!({"mode":"custom","startTime":start,"endTime":end});
        }
        // Do not pass nested host settings or sidecar paths through to exporters.
        options
            .as_object_mut()
            .ok_or("Export settings must be an object.")?
            .retain(|k, _| {
                matches!(
                    k.as_str(),
                    "path"
                        | "format"
                        | "wait"
                        | "hardwareEncoding"
                        | "gpuRendering"
                        | "audio"
                        | "quality"
                        | "bitrateKbps"
                        | "burnCaptions"
                        | "range"
                        | "scale"
                )
            });
        let mut result = self.spawn_export(&options, &name)?;
        result["file"] = json!(name);
        Ok(result)
    }
    /// FilmCraft's `file.exportMedia` without waiting (its settings, range and job tracking), but
    /// rendering from media of its own decoded in software (`crate::export_media`): hardware
    /// decoding is for playback only.
    fn spawn_export(&mut self, options: &Value, name: &str) -> Result<Value> {
        use filmcraft_engine::export_tools as tools;
        let cmd = "file.exportMedia";
        let s = &mut self.session;
        let seq = tools::sequence_param(s, options, cmd).map_err(|e| e.to_string())?;
        let (preset, mut settings) =
            tools::settings_from_params(s, options, cmd).map_err(|e| e.to_string())?;
        let project = s.project.clone();
        settings.range = tools::range_param(s, &project, seq, options.get("range"), options, cmd)
            .map_err(|e| e.to_string())?;
        let path = options["path"]
            .as_str()
            .ok_or("Export settings need a path.")?
            .to_string();
        if !path.ends_with(&format!(".{}", settings.extension())) {
            return Err("This export format writes another file type.".into());
        }
        settings.path = path.clone();
        if !filmcraft_engine::export::available(settings.format) {
            return Err(format!(
                "{} export is not available (no encoder registered)",
                settings.format.label()
            ));
        }
        let id = s.jobs.iter().map(|j| j.id).max().unwrap_or(0) + 1;
        let job = filmcraft_engine::Job {
            id,
            label: format!("Export {name}"),
            progress: Default::default(),
            result: Default::default(),
        };
        let provider = crate::export_media::SoftwareProvider(
            crate::export_media::pool(&s.media)
                .full_res_provider(project.clone(), s.services.clone()),
        );
        let (progress, result) = (job.progress.clone(), job.result.clone());
        let run = move || {
            let r =
                filmcraft_engine::export::export(&project, seq, &settings, &provider, &progress)
                    .map_err(|e| e.to_string());
            if let Err(e) = &r {
                *progress
                    .error
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(e.clone());
                progress.finished.store(true, Ordering::Relaxed);
            }
            *result
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(r);
        };
        // As FilmCraft's job guard: a panic fails the job instead of leaving it running.
        let (progress, result) = (job.progress.clone(), job.result.clone());
        let guarded = move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(run)).is_err() {
                let msg = "internal error (see the crash log); the job was stopped".to_string();
                *progress
                    .error
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(msg.clone());
                progress.finished.store(true, Ordering::Relaxed);
                *result
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Err(msg));
            }
        };
        s.jobs.push(job);
        if let Err(e) = std::thread::Builder::new()
            .name("senko-export".into())
            .spawn(guarded)
        {
            s.jobs.pop();
            return Err(e.to_string());
        }
        let mut out = json!({"job": id, "path": path});
        if let Some(preset) = preset {
            out["preset"] = json!(preset.name);
        }
        Ok(out)
    }
    pub fn poll_jobs(&mut self) -> Result<()> {
        // Background tracking writes keyframes on this serial owner, then saves
        // atomically before native callers can observe a completed job.
        // Tracking and scene detection push History here, outside `finish_edit`: count the push
        // and settle Ask's mark as `finish_edit` would.
        self.session.poll_persistence();
        if self.session.revision != self.session.saved_revision {
            self.save()?;
            self.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
            self.serial.observe(&self.session);
            crate::history::settle_mark(self);
        }
        Ok(())
    }
    pub fn jobs(&self) -> Value {
        json!(
            self.session
                .jobs
                .iter()
                .map(|j| j.to_json())
                .collect::<Vec<_>>()
        )
    }
    pub fn cancel(&self) {
        for job in &self.session.jobs {
            job.progress.cancel.store(true, Ordering::Relaxed);
        }
    }
}
impl Workspace {
    /// The current native export run's media, made on its first frame.
    pub(crate) fn export_media(&self) -> Arc<filmcraft_engine::MediaPool> {
        self.export_media
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get_or_insert_with(|| crate::export_media::native_pool(&self.session.media))
            .clone()
    }
    /// Ends the native export run: its media goes.
    pub(crate) fn end_export_run(&self) {
        self.export_media
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
    }
    /// Test hook: attach `path` as `item`'s proxy and turn proxies on (FilmCraft's media commands,
    /// which the mobile hosts do not offer: projects only bring proxies from elsewhere).
    #[cfg(feature = "test-hooks")]
    pub fn test_use_proxy(&mut self, item: u64, path: &str) -> Result<()> {
        self.session
            .execute("media.attachProxies", json!({"item":item,"path":path}))
            .and_then(|_| {
                self.session
                    .execute("media.toggleProxies", json!({"enabled":true}))
            })
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    /// Test hook: import the LUT file at `path` (FilmCraft's `lut.import`, which the managed
    /// `execute` refuses because it names a file).
    #[cfg(feature = "test-hooks")]
    pub fn test_import_lut(&mut self, path: &str) -> Result<()> {
        self.session
            .execute("lut.import", json!({"path":path}))
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    /// Test hook: the undo history's step limit (50 in the apps).
    #[cfg(feature = "test-hooks")]
    pub fn test_set_history_limit(&mut self, limit: usize) {
        self.session.history.limit = limit;
    }
    /// Test probe: the playback cache's media epoch.
    #[cfg(feature = "test-hooks")]
    pub fn test_cache_epoch(&self) -> u64 {
        self.playback_cache.epoch()
    }
    /// Test probe: sources the current native export run has open (None: no run media).
    #[cfg(feature = "test-hooks")]
    pub fn export_media_sources(&self) -> Option<usize> {
        self.export_media
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .map(|p| p.open_sources())
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        self.cancel();
        self.stop_players();
        self.playback_cache.clear();
        self.session.shutdown();
    }
}
