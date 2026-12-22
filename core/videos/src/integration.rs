//! Native-host operations with managed paths. Project-only command callers
//! never gain filesystem access by choosing an arbitrary upstream command.
use crate::workspace::{Result, Workspace};
use filmcraft_engine::{project::ItemId, time::Tick};
use serde_json::{Value, json};
use std::path::Path;

/// The longest project name a rename keeps, in characters (the editors' title limit).
pub(crate) const PROJECT_NAME_LIMIT: usize = 80;

/// The most commands one `batch` host op runs.
pub(crate) const BATCH_LIMIT: usize = 100;

/// Commands a `batch` refuses: History moves and Senko's own ops would break its one-step
/// all-or-nothing contract (and the Ask mark).
fn batch_refuses(id: &str) -> bool {
    id.starts_with("senko.")
        || id.starts_with("history.")
        || matches!(id, "edit.undo" | "edit.redo")
}

/// A project name as a rename keeps it: trimmed, cut to [`PROJECT_NAME_LIMIT`] characters
/// (never inside one) and trimmed again; nothing left is refused.
pub(crate) fn project_name(raw: &str) -> Result<String> {
    let cut: String = raw.trim().chars().take(PROJECT_NAME_LIMIT).collect();
    let name = cut.trim_end();
    if name.is_empty() {
        return Err("Enter a project name.".into());
    }
    Ok(name.to_string())
}

impl Workspace {
    /// Host op `op` (action 17). `rename` (`{"name":str}`) renames the project; `fonts` lists
    /// the title font families (`[{family, styles}]`); `overlays` (`{"time":ticks?}`) the
    /// on-preview handle geometry (see `overlays.rs`); `historyJump`, `historyMark`,
    /// `historySquash`, `historyUnmark` (see `history.rs`) and `batch`. Ops for device
    /// tests only, never used by a UI: `hwDecodingTest`, `historyLimitTest`.
    pub fn host(&mut self, revision: u64, input: &Value) -> Result<Value> {
        let op = input["op"].as_str().ok_or("Choose a native operation.")?;
        // A native export run ends, or a new one starts, whatever the host's revision: a run
        // that failed because the project changed must still drop its media.
        if matches!(op, "renderEnd" | "renderInfo") {
            self.end_export_run();
            if op == "renderEnd" {
                return Ok(json!({}));
            }
        }
        // Unmark only frees the mark: it runs at any revision, so a host's way out never fails.
        if op == "historyUnmark" {
            self.history_mark = None;
            return Ok(json!({}));
        }
        if revision != self.revision() {
            return Err("This project changed. Refresh it before editing.".into());
        }
        if matches!(op, "relink" | "interchangeImport") {
            // Media may change file or arrive: frames rendered before may be stale.
            self.playback_cache.bump_epoch();
        }
        match op {
            "offline" => {
                let before = self.session.offline.missing.clone();
                let missing = filmcraft_engine::relink::refresh(&mut self.session);
                if self.session.offline.missing != before {
                    // Media went offline or came back: frames showed the other picture.
                    self.playback_cache.bump_epoch();
                }
                Ok(json!(missing))
            }
            "scopes" => self
                .session
                .execute("scopes.read", json!({"columns":64,"scale":0.125}))
                .map_err(|e| e.to_string()),
            "multicam" => self
                .session
                .execute("multicam.inspect", json!({}))
                .map_err(|e| e.to_string()),
            "keyframeCurve" => {
                use filmcraft_engine::project::{ClipId, ParamValue};
                let clip = ClipId(input["clip"].as_u64().ok_or("Choose a clip.")?);
                let (_, clip) = self
                    .session
                    .active_sequence()
                    .and_then(|s| s.find_item(clip))
                    .ok_or("This clip is no longer present.")?;
                let effect = input["effect"].as_u64().unwrap_or(0) as usize;
                let parameter = input["param"].as_str().ok_or("Choose a parameter.")?;
                let parameter = clip
                    .effects
                    .get(effect)
                    .and_then(|e| e.params.get(parameter))
                    .ok_or("This parameter is no longer present.")?;
                let from = parameter.keyframes.first().map(|k| k.time.0).unwrap_or(0);
                let to = parameter
                    .keyframes
                    .last()
                    .map(|k| k.time.0)
                    .unwrap_or(clip.duration.0)
                    .max(from.saturating_add(1));
                let mut labels = Vec::new();
                let mut series = Vec::new();
                let components = |value: ParamValue| -> (Vec<&'static str>, Vec<f64>) {
                    match value {
                        ParamValue::Float(v) => (vec!["Value"], vec![v]),
                        ParamValue::Vec2(v) => (vec!["X", "Y"], vec![v.x, v.y]),
                        ParamValue::Color(v) => (
                            vec!["Red", "Green", "Blue", "Alpha"],
                            v.iter().map(|v| f64::from(*v)).collect(),
                        ),
                        ParamValue::Bool(v) => (vec!["Value"], vec![u8::from(v) as f64]),
                        ParamValue::Choice(v) => (vec!["Value"], vec![v as f64]),
                        _ => (Vec::new(), Vec::new()),
                    }
                };
                for sample in 0..=128 {
                    let time =
                        from.saturating_add(((to as i128 - from as i128) * sample / 128) as i64);
                    let (names, values) = components(parameter.value_at(Tick(time)));
                    if sample == 0 {
                        labels = names;
                        series = values.iter().map(|_| Vec::new()).collect::<Vec<_>>();
                    }
                    for (values, value) in series.iter_mut().zip(values) {
                        values.push(value);
                    }
                }
                Ok(json!({"from":from,"to":to,"labels":labels,"series":series}))
            }
            "keyframeEdit" => {
                if !matches!(
                    input["interpolation"].as_str(),
                    Some(
                        "linear"
                            | "bezier"
                            | "autoBezier"
                            | "continuousBezier"
                            | "hold"
                            | "easeIn"
                            | "easeOut"
                    )
                ) {
                    return Err("Choose a supported interpolation.".into());
                }
                if input["to"].as_i64().is_none_or(|time| time < 0)
                    || input["mediaTime"].as_i64().is_none_or(|time| time < 0)
                {
                    return Err("Choose nonnegative source times.".into());
                }
                let backup = (
                    self.session.project.clone(),
                    self.session.state.clone(),
                    self.session.history.clone(),
                    self.session.revision,
                    self.session.saved_revision,
                );
                let result = (|| -> Result<Value> {
                    let mut base = input.clone();
                    base.as_object_mut()
                        .ok_or("Invalid keyframe edit.")?
                        .remove("op");
                    self.session
                        .execute("effects.setKeyframe", base.clone())
                        .map_err(|e| e.to_string())?;
                    self.session
                        .execute("effects.setInterpolation", base.clone())
                        .map_err(|e| e.to_string())?;
                    if base["to"] != base["mediaTime"] {
                        self.session
                            .execute("effects.moveKeyframe", base)
                            .map_err(|e| e.to_string())?;
                    }
                    Ok(Value::Null)
                })();
                let edited = self.session.project.clone();
                (
                    self.session.project,
                    self.session.state,
                    self.session.history,
                    self.session.revision,
                    self.session.saved_revision,
                ) = backup;
                result?;
                let before = (
                    self.session.project.clone(),
                    self.session.state.clone(),
                    self.session.history.clone(),
                    self.session.revision,
                    self.session.saved_revision,
                );
                let next = self
                    .revision()
                    .checked_add(1)
                    .ok_or("Revision exhausted.")?;
                let result = self
                    .session
                    .edit("Edit Keyframe", move |project, _| {
                        *project = (*edited).clone();
                        Ok(())
                    })
                    .map_err(|e| e.to_string())
                    .and_then(|_| self.finish_edit(json!({"edited":true}), next));
                if result.is_err() {
                    (
                        self.session.project,
                        self.session.state,
                        self.session.history,
                        self.session.revision,
                        self.session.saved_revision,
                    ) = before;
                }
                result
            }
            // The History list: jump to row `index` as one revision and one save.
            "historyJump" => crate::history::jump(
                self,
                usize::try_from(
                    input["index"]
                        .as_u64()
                        .ok_or("Choose a step in the history.")?,
                )
                .map_err(|_| "Choose a step in the history.")?,
            ),
            // Ask Senko: mark the history, fold everything since into one step, run commands
            // as one all-or-nothing step (see `history.rs` and `batch`).
            "historyMark" => Ok(crate::history::mark(self)),
            "historySquash" => crate::history::squash(
                self,
                input["label"]
                    .as_str()
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .unwrap_or("Senko Edit"),
            ),
            "batch" => self.batch(input),
            "askInspect" => self.ask_inspect(input),
            // Device tests only, never used by a UI: lowers the undo history's step limit
            // (1-50; the apps use 50) and trims History to it now, so a test reaches the
            // limit's trim in a few steps. No revision, no save, no `serial` change.
            "historyLimitTest" => {
                let limit = input["limit"]
                    .as_u64()
                    .filter(|limit| (1..=50).contains(limit))
                    .ok_or("limit is 1 to 50.")? as usize;
                let history = &mut self.session.history;
                history.limit = limit;
                let extra = history.undo.len().saturating_sub(limit);
                history.undo.drain(..extra);
                Ok(json!({"limit":limit}))
            }
            // On-preview handle geometry at `time` (default: the playhead); read-only.
            "overlays" => self.overlays(match &input["time"] {
                Value::Null => None,
                time => Some(time.as_i64().ok_or("Choose a time in ticks.")?),
            }),
            "rename" => self.rename_project(input),
            // The title font families the renderer has (FilmCraft's bundled fonts; scanning the
            // device's font folders is a filesystem read the adapter doesn't grant).
            "fonts" => self
                .session
                .execute("fonts.list", json!({"system":false}))
                .map_err(|e| e.to_string()),
            "waveform" => self.waveform(input),
            "readyRanges" => {
                // Frames exist only at the scale steps: snap to the step at or below the request.
                let asked = input["maxEdge"].as_u64().unwrap_or(640);
                let steps = crate::player::SCALE_STEPS;
                let edge = steps
                    .into_iter()
                    .find(|&s| u64::from(s) <= asked)
                    .unwrap_or(steps[steps.len() - 1]);
                let ranges: Vec<Value> = self
                    .ready_ranges(edge)
                    .into_iter()
                    .map(|(from, to)| json!([from, to]))
                    .collect();
                Ok(json!({ "ranges": ranges }))
            }
            "gpu" => Ok(
                json!({"available":filmcraft_gpu::ExportRenderer::new().is_some(),"frames":filmcraft_gpu::export_renderer::timing::get().frames,"hw":crate::hwdec::stats_json()}),
            ),
            "hwDecoding" => {
                if let Some(on) = input.get("on") {
                    let on = on.as_bool().ok_or("Choose on or off.")?;
                    if on != crate::hwdec::enabled() {
                        crate::hwdec::set_enabled(on);
                        // Sources keep the decoder they were opened with: reopen them.
                        self.session.media.clear();
                    }
                }
                Ok(json!({"on":crate::hwdec::enabled()}))
            }
            // Device tests only (VideoHwDecodeTest.kt): not part of any UI, host or agent
            // contract. It ships because app builds have no `test-hooks` feature; it only flips
            // process-wide decoder choices. `missingCodec` asks the platform for a codec type no
            // device has (the factory's decline path), `softwareCodecs` overrides whether software
            // platform decoders are used (null: the default). Sources reopen so the next decode
            // uses them.
            "hwDecodingTest" => {
                use crate::hwdec::test_hooks;
                if let Some(v) = input.get("missingCodec") {
                    test_hooks::missing_codec(v.as_bool().ok_or("missingCodec is true or false.")?);
                }
                if let Some(v) = input.get("softwareCodecs") {
                    if !v.is_null() && !v.is_boolean() {
                        return Err("softwareCodecs is true, false or null.".into());
                    }
                    test_hooks::allow_software_platform_decoder(v.as_bool());
                }
                self.session.media.clear();
                let (missing, software) = test_hooks::overrides();
                Ok(json!({"missingCodec":missing,"softwareCodecs":software}))
            }
            // A native export run starts (its earlier media went above): media of its own, made
            // on its first frame.
            "renderInfo" => {
                let seq = self
                    .session
                    .active_sequence()
                    .ok_or("Open a sequence first.")?;
                let name = format!(
                    "native-{}-{}.mp4",
                    self.revision(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map_err(|e| e.to_string())?
                        .as_nanos()
                );
                Ok(
                    json!({"path":self.root.join("exports").join(name),"revision":self.revision(),"width":seq.settings.width,"height":seq.settings.height,"rateNum":seq.settings.frame_rate.num,"rateDen":seq.settings.frame_rate.den,"frames":seq.settings.frame_rate.frame_at(seq.duration()),"sampleRate":seq.settings.sample_rate,"hdr":seq.settings.color.working.is_hdr()}),
                )
            }
            "clipWaveform" => {
                use filmcraft_engine::project::ClipId;
                let clip = ClipId(input["clip"].as_u64().ok_or("Choose a clip.")?);
                let (_, clip) = self
                    .session
                    .active_sequence()
                    .and_then(|seq| seq.find_item(clip))
                    .ok_or("This clip is no longer present.")?;
                let start = Tick(input["start"].as_i64().unwrap_or(clip.start.0))
                    .clamp(clip.start, clip.end());
                let end =
                    Tick(start.0.saturating_add(
                        input["duration"].as_i64().unwrap_or(clip.duration.0).max(0),
                    ))
                    .min(clip.end());
                let a = clip.source_time_at(start);
                let b = clip.source_time_at(end);
                let mut result=self.waveform(&json!({"item":clip.item.0,"start":a.0.min(b.0),"duration":(a.0-b.0).unsigned_abs().min(i64::MAX as u64),"bins":input["bins"]}))?;
                if b < a
                    && let Some(peaks) = result["peaks"].as_array_mut()
                {
                    peaks.reverse();
                }
                Ok(result)
            }
            "clipFrames" => self.clip_frames(input),
            "interchangeImport" => self.import_interchange(input),
            "mediaFile" => {
                let item = ItemId(input["item"].as_u64().ok_or("Choose media.")?);
                let media = self
                    .session
                    .project
                    .item(item)
                    .and_then(|i| i.as_media())
                    .ok_or("Choose media.")?;
                let filmcraft_engine::project::MediaRef::File { path } = &media.media else {
                    return Err("Generated media has no source file.".into());
                };
                let path = Path::new(path).canonicalize().map_err(|e| e.to_string())?;
                if !path.starts_with(self.root.join("assets")) {
                    return Err("Media is outside this project.".into());
                }
                Ok(
                    json!({"path":path,"duration":media.info.duration.0,"audio":media.info.has_audio()}),
                )
            }
            "relink" => {
                let name = input["name"].as_str().ok_or("Choose a replacement file.")?;
                if Path::new(name).components().count() != 1 || name.contains(['/', '\\', '\0']) {
                    return Err("Choose a managed media file.".into());
                }
                let path = self
                    .root
                    .join("assets")
                    .join(name)
                    .canonicalize()
                    .map_err(|e| e.to_string())?;
                if !path.starts_with(self.root.join("assets")) {
                    return Err("Media is outside this project.".into());
                }
                self.host_edit("media.relink",json!({"item":input["item"],"path":path,"force":input["force"].as_bool().unwrap_or(false),"relinkOthers":false,"match":{"fileName":false}}))
            }
            "interchangeExport" => {
                let format = input["format"]
                    .as_str()
                    .ok_or("Choose an interchange format.")?;
                if !matches!(format, "edl" | "xml" | "fcpxml" | "otio" | "aaf" | "omf") {
                    return Err("Choose EDL, XML, FCPXML, OTIO, AAF or OMF.".into());
                }
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_err(|e| e.to_string())?
                    .as_nanos();
                let name = format!("timeline-{stamp}.{format}");
                let mut result = self
                    .session
                    .execute(
                        "file.exportInterchange",
                        json!({"path":self.root.join("exports").join(&name),"format":format}),
                    )
                    .map_err(|e| e.to_string())?;
                result["file"] = json!(name);
                Ok(result)
            }
            _ => Err("Unknown native video operation.".into()),
        }
    }
    /// Host op `rename` and the agent's `project.rename`: names the project and its root bin
    /// (FilmCraft names the root bin after the project) in one undoable edit, saved like any
    /// other. Picture-neutral: segment hashes don't see names, so played frames stay ready. The
    /// unchanged name is a no-op: no undo step, no save, no revision bump.
    pub(crate) fn rename_project(&mut self, input: &Value) -> Result<Value> {
        let name = project_name(input["name"].as_str().unwrap_or_default())?;
        if name == self.session.project.name && name == self.session.project.root.name {
            // Nothing to rename: no undo step, no save, the same revision.
            let mut value = self.inspect()?;
            value["output"] = json!({"name":name,"unchanged":true});
            return Ok(value);
        }
        let next = self
            .revision()
            .checked_add(1)
            .ok_or("Revision exhausted.")?;
        let backup = (
            self.session.project.clone(),
            self.session.state.clone(),
            self.session.history.clone(),
            self.session.revision,
            self.session.saved_revision,
        );
        let result = self
            .rename_step(input)
            .and_then(|output| self.finish_edit(output, next));
        if result.is_err() {
            (
                self.session.project,
                self.session.state,
                self.session.history,
                self.session.revision,
                self.session.saved_revision,
            ) = backup;
        }
        result
    }
    /// The rename's FilmCraft step alone (no revision, no save): `{"name"}`, or
    /// `{"name","unchanged":true}` with no step when the name is already the project's.
    fn rename_step(&mut self, input: &Value) -> Result<Value> {
        let name = project_name(input["name"].as_str().unwrap_or_default())?;
        if name == self.session.project.name && name == self.session.project.root.name {
            return Ok(json!({"name":name,"unchanged":true}));
        }
        let renamed = name.clone();
        self.session
            .edit("Rename Project", move |project, _| {
                project.root.name = renamed.clone();
                project.name = renamed;
                Ok(())
            })
            .map_err(|e| e.to_string())?;
        Ok(json!({"name":name}))
    }
    /// The `batch` host op: see [`BATCH_LIMIT`] and the README's host-op table. Every command
    /// runs against a backup; any failure puts the backup back and names the failing command's
    /// index. On success the commands' net change is one History step named `label`, one
    /// revision and one save.
    fn batch(&mut self, input: &Value) -> Result<Value> {
        let label = input["label"]
            .as_str()
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .ok_or("Name the batch's History step.")?
            .to_string();
        let commands = input["commands"]
            .as_array()
            .filter(|commands| (1..=BATCH_LIMIT).contains(&commands.len()))
            .ok_or("Send 1 to 100 commands.")?;
        let next = self
            .revision()
            .checked_add(1)
            .ok_or("Revision exhausted.")?;
        let backup = (
            self.session.project.clone(),
            self.session.state.clone(),
            self.session.history.clone(),
            self.session.revision,
            self.session.saved_revision,
        );
        // Ask Senko's batches (`ask`) take times in frames or seconds, refuse unknown parameters
        // and run with the request's own selection (see `crate::ask`).
        let ask = input["ask"] == true;
        let parked = ask.then(|| self.park_selection(&input["selection"]));
        let mut outputs = Vec::with_capacity(commands.len());
        let mut failure = None;
        for (index, command) in commands.iter().enumerate() {
            let id = command["id"].as_str().unwrap_or_default();
            let params = command.get("params").cloned().unwrap_or_else(|| json!({}));
            let result = if id.is_empty() {
                Err("Choose an editing command.".to_string())
            } else if batch_refuses(id) {
                Err("History and Senko commands cannot run in a batch.".to_string())
            } else if id == "project.rename" && params.is_object() {
                self.rename_step(&params)
            } else {
                let params = if ask {
                    crate::ask::params(id, params, self.session.sequence_rate())
                } else {
                    Ok(params)
                };
                params
                    .and_then(|params| Self::command_params(id, params))
                    .and_then(|params| self.session.execute(id, params).map_err(|e| e.to_string()))
            };
            match result {
                Ok(output) => outputs.push(output),
                Err(error) => {
                    failure = Some(if id.is_empty() {
                        format!("Command index:{index} failed: {error}")
                    } else {
                        format!("Command index:{index} ({id}) failed: {error}")
                    });
                    break;
                }
            }
        }
        if let (Some(parked), None) = (parked, &failure) {
            self.unpark_selection(parked);
        }
        // The 5-tuple is what `execute` restores too: Session fields outside it (recorders,
        // events, the journal) are not rolled back, which the offered commands do not touch.
        let edited = (self.session.project.clone(), self.session.state.clone());
        (
            self.session.project,
            self.session.state,
            self.session.history,
            self.session.revision,
            self.session.saved_revision,
        ) = backup;
        if let Some(error) = failure {
            return Err(error);
        }
        let before = (
            self.session.project.clone(),
            self.session.state.clone(),
            self.session.history.clone(),
            self.session.revision,
            self.session.saved_revision,
        );
        let luts = before.0.luts.clone();
        // Commands that cancel out (a rename and back) are no change: no empty step.
        let changed = !std::sync::Arc::ptr_eq(&edited.0, &before.0) && *edited.0 != *before.0;
        let result = if changed {
            // The net change as one step: undo puts back the project from before the batch.
            let (project, state) = edited;
            self.session
                .edit(&label, move |p, st| {
                    // `Session::edit` already cloned the project for this closure; the restore
                    // dropped every other holder of `project`, so unwrapping it moves, not copies.
                    *p = std::sync::Arc::unwrap_or_clone(project);
                    *st = state;
                    Ok(())
                })
                .map_err(|e| e.to_string())
        } else {
            // Only the editing state moved (playhead, selection): no History step.
            self.session.state = edited.1;
            Ok(())
        }
        .and_then(|()| self.finish_edit(json!({"outputs":outputs,"changed":changed}), next));
        match result {
            Ok(value) => {
                // As in `Workspace::execute`: Lumetri reads imported LUTs by id.
                if self.session.project.luts != luts {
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
                ) = before;
                Err(error)
            }
        }
    }
    fn host_edit(&mut self, id: &str, params: Value) -> Result<Value> {
        let backup = (
            self.session.project.clone(),
            self.session.state.clone(),
            self.session.history.clone(),
            self.session.revision,
            self.session.saved_revision,
        );
        let next = self
            .revision()
            .checked_add(1)
            .ok_or("Revision exhausted.")?;
        let result = self
            .session
            .execute(id, params)
            .map_err(|e| e.to_string())
            .and_then(|v| self.finish_edit(v, next));
        if result.is_err() {
            (
                self.session.project,
                self.session.state,
                self.session.history,
                self.session.revision,
                self.session.saved_revision,
            ) = backup;
        }
        result
    }
    fn waveform(&self, input: &Value) -> Result<Value> {
        let item = ItemId(input["item"].as_u64().ok_or("Choose audio media.")?);
        let source = self
            .session
            .source(item)
            .ok_or("This media cannot be decoded.")?;
        if !source.info().has_audio() {
            return Ok(json!({"item":item.0,"peaks":[]}));
        }
        let start = input["start"].as_i64().unwrap_or(0).max(0);
        let requested = input["duration"]
            .as_i64()
            .unwrap_or(source.info().duration.0)
            .max(0);
        let duration = requested.min((source.info().duration.0 - start).max(0));
        let bins = input["bins"].as_u64().unwrap_or(128).clamp(8, 512) as usize;
        // Decode the visible range in bounded blocks. Peak data is bounded even
        // for long source files, and range/width form the native cache key.
        let rate = 8000;
        let first = Tick(start).to_units_floor(rate);
        let count = Tick(duration).to_units_floor(rate).max(0);
        if count > 8000 * 600 {
            return Err("Zoom in to show waveforms for a range shorter than ten minutes.".into());
        }
        let mut peaks = vec![0.0f32; bins];
        let mut offset = 0;
        while offset < count {
            let frames = (count - offset).min(4096) as usize;
            let buffer = source
                .audio(first + offset, frames, rate as u32)
                .map_err(|e| e.to_string())?;
            for channel in &buffer.channels {
                for (index, sample) in channel.iter().enumerate().take(frames) {
                    let bin = (((offset + index as i64) as u64 * bins as u64) / count.max(1) as u64)
                        .min(bins as u64 - 1) as usize;
                    if sample.is_finite() {
                        peaks[bin] = peaks[bin].max(sample.abs().min(1.0));
                    }
                }
            }
            offset += frames as i64;
        }
        Ok(json!({"item":item.0,"start":start,"duration":duration,"peaks":peaks}))
    }
    /// Host op `clipFrames`: filmstrip tiles of a timeline clip's source picture (see
    /// `filmstrip.rs`), `count` (1-24) of them evenly over the clip's sequence range, in sequence
    /// order, `height` (24-160) px tall. Media with no picture, or that cannot be read, gives no
    /// tiles.
    fn clip_frames(&mut self, input: &Value) -> Result<Value> {
        use crate::filmstrip::{grid_tick, tile_width};
        use base64::Engine;
        use filmcraft_engine::project::ClipId;
        let clip = ClipId(input["clip"].as_u64().ok_or("Choose a clip.")?);
        let (_, clip) = self
            .session
            .active_sequence()
            .and_then(|seq| seq.find_item(clip))
            .ok_or("This clip is no longer present.")?;
        // Not `clamp`: it panics across the FFI if a clip ever ends before it starts.
        let start = Tick(input["start"].as_i64().unwrap_or(clip.start.0))
            .max(clip.start)
            .min(clip.end());
        let end = Tick(
            start
                .0
                .saturating_add(input["duration"].as_i64().unwrap_or(clip.duration.0).max(0)),
        )
        .min(clip.end());
        let count = input["count"].as_u64().unwrap_or(8).clamp(1, 24) as i64;
        let height = input["height"].as_u64().unwrap_or(64).clamp(24, 160) as u32;
        let item = clip.item;
        // Each tile shows the source picture at the start of its slot of the range.
        let times: Vec<Tick> = (0..count)
            .map(|i| {
                let offset =
                    (i128::from(end.0 - start.0) * i128::from(i) / i128::from(count)) as i64;
                clip.source_time_at(Tick(start.0 + offset))
            })
            .collect();
        let empty = |width: u32| json!({"item":item.0,"width":width,"height":height,"frames":[]});
        let Some((media_item, media, _)) = self.session.project.resolve_media(item) else {
            return Ok(empty(0));
        };
        let offline = media.offline;
        self.filmstrip.sync_epoch(self.playback_cache.epoch());
        // The filmstrip's own pool: the session's sources keep the player's decoders.
        let Some(source) = self.filmstrip.source(
            &self.session.media,
            &self.session.project,
            &*self.session.services,
            item,
        ) else {
            return Ok(empty(0));
        };
        let Some(width) = tile_width(&*source, height) else {
            return Ok(empty(0));
        };
        let unreadable = |w: &Self| {
            offline
                || w.session.media.offline_status(media_item).is_some()
                || w.filmstrip.offline(media_item)
        };
        if unreadable(self) {
            return Ok(empty(width));
        }
        // The media's last tick (none for stills, mattes and titles): a reversed clip's first
        // frame maps to its Out point, one past it.
        let last =
            filmcraft_engine::media_duration(&self.session.project, &self.session.media, item)
                .map_or(Tick::MAX, |duration| Tick((duration.0 - 1).max(0)));
        let mut frames = Vec::with_capacity(times.len());
        for time in times {
            let time = grid_tick(time.min(last));
            // Tiles belong to the media: every clip and subclip of it shares them.
            let Some(jpeg) = self
                .filmstrip
                .get_or_decode(&*source, media_item, time, height)
            else {
                return Ok(empty(width));
            };
            frames.push(json!({"source":time.0,"jpeg":base64::engine::general_purpose::STANDARD.encode(&*jpeg)}));
        }
        // A codec the platform can't decode shows FilmCraft's slate: not a picture of the media.
        if unreadable(self) {
            self.filmstrip.forget(media_item);
            return Ok(empty(width));
        }
        Ok(json!({"item":item.0,"width":width,"height":height,"frames":frames}))
    }
    fn import_interchange(&mut self, input: &Value) -> Result<Value> {
        use filmcraft_engine::project::{ItemKind, MediaRef};
        use filmcraft_interchange::{Format, ImportOptions};
        let name = input["name"].as_str().ok_or("Choose a timeline file.")?;
        if name.contains(['/', '\\', '\0']) || name == "." || name == ".." {
            return Err("Choose a managed timeline file.".into());
        }
        let path = self
            .root
            .join("assets")
            .join(name)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        if !path.starts_with(self.root.join("assets"))
            || path.metadata().map_err(|e| e.to_string())?.len() > crate::workspace::MAX_JSON as u64
        {
            return Err("Timeline documents are limited to 16 MiB.".into());
        }
        let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
        let format = filmcraft_engine::interchange::detect(name, &bytes)
            .ok_or("Choose EDL, XML, FCPXML, OTIO, AAF or OMF.")?;
        let options = ImportOptions {
            name: Some(name.to_string()),
            ..Default::default()
        };
        let (mut fragment, extracted, report) =
            match format {
                Format::Aaf => filmcraft_interchange::aaf::import(&bytes, &options)
                    .map_err(|e| e.to_string())?,
                Format::Omf => filmcraft_interchange::omf::import(&bytes, &options)
                    .map_err(|e| e.to_string())?,
                _ => {
                    let (fragment, report) =
                        filmcraft_interchange::import_with(&bytes, format, &options)
                            .map_err(|e| e.to_string())?;
                    (fragment, Vec::new(), report)
                }
            };
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|e| e.to_string())?
            .as_nanos();
        let mut created = Vec::new();
        let backup = (
            self.session.project.clone(),
            self.session.state.clone(),
            self.session.history.clone(),
            self.session.revision,
            self.session.saved_revision,
        );
        let result = (|| -> Result<Value> {
            for item in fragment.project.items.values_mut() {
                if let ItemKind::Media(media) = &mut item.kind
                    && let MediaRef::File { path: original } = &mut media.media
                {
                    // Imported paths are names to relink, never grants to read
                    // ambient files, even when an interchange uses absolute URLs.
                    let basename = original.rsplit(['/', '\\']).next().unwrap_or("media");
                    let suffix: String =
                        basename.chars().filter(|c| *c != '\0').take(100).collect();
                    let managed = self
                        .root
                        .join("assets")
                        .join(format!("interchange-{stamp}-{}__{suffix}", item.id.0));
                    if let Some(audio) = extracted.iter().find(|audio| audio.item == item.id) {
                        use std::io::Write;
                        if audio.wav.len() > crate::workspace::MAX_JSON {
                            return Err("Embedded audio is too large; relink it from Files.".into());
                        }
                        let mut file = std::fs::OpenOptions::new()
                            .write(true)
                            .create_new(true)
                            .open(&managed)
                            .map_err(|e| e.to_string())?;
                        created.push(managed.clone());
                        file.write_all(&audio.wav)
                            .and_then(|()| file.sync_all())
                            .map_err(|e| e.to_string())?;
                        media.offline = false;
                    } else {
                        media.offline = true;
                    }
                    *original = managed.to_string_lossy().into_owned();
                }
            }
            let sequences = self
                .session
                .edit("Import Timeline", move |project, _| {
                    Ok(filmcraft_interchange::merge_into(project, fragment, None))
                })
                .map_err(|e| e.to_string())?;
            if let Some(first) = sequences.first() {
                self.session.state.active_sequence = Some(*first);
                self.session.state.open_sequences.push(*first);
            }
            filmcraft_engine::relink::refresh(&mut self.session);
            self.finish_edit(json!({"format":format.name(),"sequences":sequences.iter().map(|s|s.0).collect::<Vec<_>>(),"report":report.entries.iter().map(|entry|&entry.message).collect::<Vec<_>>()}),self.revision().checked_add(1).ok_or("Revision exhausted.")?)
        })();
        if result.is_err() {
            (
                self.session.project,
                self.session.state,
                self.session.history,
                self.session.revision,
                self.session.saved_revision,
            ) = backup;
            for path in created {
                let _ = std::fs::remove_file(path);
            }
        }
        result
    }
}
