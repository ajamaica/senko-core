//! What Ask Senko's batches need on top of the editor's own: times in frames or seconds, refused
//! parameter names the command doesn't have, the request's own selection, and a read of one
//! clip's settings or one effect's parameters.
use crate::workspace::{Result, Workspace, plain_param};
use filmcraft_engine::{
    EditorState, commands,
    project::{ClipId, EffectDef, ParamKind, Sequence, effect_defs},
    time::{FrameRate, Tick},
};
use serde_json::{Map, Value, json};

/// Parameters whose keys belong to the project or an effect, not to the command.
const FREE_KEYS: [&str; 3] = ["params", "values", "style"];

/// `params` as the engine takes them: `{"frame":n}` and `{"seconds":s}` become ticks wherever a
/// value goes. Refuses a parameter the command doesn't document, and a time that is a plain
/// number shorter than one frame (frames or seconds sent as ticks).
pub(crate) fn params(id: &str, params: Value, rate: FrameRate) -> Result<Value> {
    let Value::Object(mut params) = params else {
        return Ok(params);
    };
    let Some(spec) = commands::find(id) else {
        return Ok(Value::Object(params));
    };
    let fields = crate::fields::parse(spec.params);
    check(&params, &fields, spec.params, rate)?;
    for (key, value) in &mut params {
        if !FREE_KEYS.contains(&key.as_str()) {
            convert(value, rate)?;
        }
    }
    Ok(Value::Object(params))
}

/// Whether `doc` holds `name` as a whole word.
fn documents(doc: &str, name: &str) -> bool {
    doc.split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .any(|word| word == name)
}

fn check(params: &Map<String, Value>, fields: &Value, doc: &str, rate: FrameRate) -> Result<()> {
    let fields = fields.as_array().map(Vec::as_slice).unwrap_or_default();
    for (key, value) in params {
        if !documents(doc, key) {
            let names: Vec<_> = fields.iter().filter_map(|f| f["name"].as_str()).collect();
            return Err(if names.is_empty() {
                format!("it has no parameter \"{key}\"; it takes none")
            } else {
                format!(
                    "it has no parameter \"{key}\"; it takes {}",
                    names.join(", ")
                )
            });
        }
        let Some(field) = fields.iter().find(|f| f["name"] == key.as_str()) else {
            continue;
        };
        if field["kind"] == "time" {
            check_time(key, value, rate)?;
        }
        // An array of objects, such as timeline.move's moves.
        let entry = &field["children"][0];
        if field["kind"] == "array" && entry["kind"] == "object" {
            for item in value.as_array().into_iter().flatten() {
                if let Value::Object(item) = item {
                    check(item, &entry["children"], doc, rate)?;
                }
            }
        }
    }
    Ok(())
}

fn check_time(key: &str, value: &Value, rate: FrameRate) -> Result<()> {
    let Some(number) = value.as_f64() else {
        return Ok(());
    };
    if number != 0.0 && number.abs() < rate.frame_duration().0 as f64 {
        return Err(format!(
            "\"{key}\" is a time: send {{\"frame\":n}} or {{\"seconds\":n}}, not {value}"
        ));
    }
    Ok(())
}

fn convert(value: &mut Value, rate: FrameRate) -> Result<()> {
    match value {
        Value::Object(map) if map.len() == 1 && map.contains_key("frame") => {
            let frame = map["frame"]
                .as_i64()
                .ok_or("a frame is a whole number, such as {\"frame\":48}")?;
            *value = json!(rate.tick_of(frame).0);
        }
        Value::Object(map) if map.len() == 1 && map.contains_key("seconds") => {
            let seconds = map["seconds"]
                .as_f64()
                .ok_or("seconds is a number, such as {\"seconds\":2.5}")?;
            *value = json!(Tick::from_seconds_f64(seconds).0);
        }
        Value::Object(map) => {
            for (key, value) in map {
                if !FREE_KEYS.contains(&key.as_str()) {
                    convert(value, rate)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                convert(item, rate)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// The person's selection, put aside while a request's batch runs with its own.
pub(crate) struct Parked {
    before: EditorState,
    started: Vec<ClipId>,
}

fn present(sequence: Option<&Sequence>, clips: &[ClipId]) -> Vec<ClipId> {
    clips
        .iter()
        .copied()
        .filter(|clip| sequence.is_some_and(|q| q.find_item(*clip).is_some()))
        .collect()
}

fn clear(state: &mut EditorState) {
    state.selection.clear();
    state.project_selection.clear();
    state.edit_points.clear();
    state.caption_selection.clear();
    state.transition_selection.clear();
    state.gap_selection = None;
    state.graphic_layers.clear();
    state.selected_mask = None;
}

impl Workspace {
    /// Starts an Ask batch with only the clips in `selection` selected. When they are what the
    /// person has selected, their graphic layers and mask stay selected too.
    pub(crate) fn park_selection(&mut self, selection: &Value) -> Parked {
        let before = self.session.state.clone();
        let asked: Vec<ClipId> = selection
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_u64().map(ClipId))
            .collect();
        let started = present(self.session.active_sequence(), &asked);
        let state = &mut self.session.state;
        let (layers, mask) = (state.graphic_layers.clone(), state.selected_mask);
        clear(state);
        if started == before.selection {
            state.graphic_layers = layers;
            state.selected_mask = mask;
        }
        state.selection.clone_from(&started);
        Parked { before, started }
    }

    /// Puts the person's selection back, less the clips that are gone. A selection the batch
    /// itself made stays instead.
    pub(crate) fn unpark_selection(&mut self, parked: Parked) {
        let Parked { before, started } = parked;
        let started = present(self.session.active_sequence(), &started);
        let state = &self.session.state;
        if state.active_sequence != before.active_sequence
            || state.selection != started
            || !state.caption_selection.is_empty()
            || !state.transition_selection.is_empty()
            || state.gap_selection.is_some()
            || !state.edit_points.is_empty()
        {
            return;
        }
        let kept = present(self.session.active_sequence(), &before.selection);
        let whole = kept.len() == before.selection.len();
        let state = &mut self.session.state;
        clear(state);
        state.selection = kept;
        state.project_selection = before.project_selection;
        state
            .project_selection
            .retain(|item| self.session.project.item(*item).is_some());
        if whole {
            // These name layers, edges and gaps of clips and tracks the batch may have changed;
            // with a clip gone they are dropped, as the engine drops them.
            state.edit_points = before.edit_points;
            state.caption_selection = before.caption_selection;
            state.transition_selection = before.transition_selection;
            state.gap_selection = before.gap_selection;
            state.graphic_layers = before.graphic_layers;
            state.selected_mask = before.selected_mask;
        }
    }

    /// `askInspect`: `{"clip":id}` for a clip's own settings and its effects' current values, or
    /// `{"effect":id}` for an effect's parameters. Clip times are sequence frames; keyframes keep
    /// the media ticks (`mediaTime`) the keyframe commands take.
    pub(crate) fn ask_inspect(&self, input: &Value) -> Result<Value> {
        if let Some(id) = input["effect"].as_str() {
            let id = id.trim().to_lowercase();
            let def = effect_defs()
                .iter()
                .find(|d| d.id == id || d.name.to_lowercase() == id)
                .ok_or("There is no such effect.")?;
            return Ok(
                json!({"effect":def.id,"name":def.name,"params":def.params.iter().map(|p| {
                    let mut row = kind(&p.kind);
                    row["param"] = json!(p.id);
                    row["label"] = json!(p.label);
                    row["default"] = plain_param(&p.default);
                    row["animatable"] = json!(p.animatable);
                    row
                }).collect::<Vec<_>>()}),
            );
        }
        let id = input["clip"]
            .as_u64()
            .ok_or("Choose a clip or an effect.")?;
        let sequence = self
            .session
            .active_sequence()
            .ok_or("No sequence is open.")?;
        let (track, clip) = sequence
            .find_item(ClipId(id))
            .ok_or("There is no such clip.")?;
        let rate = sequence.settings.frame_rate;
        let effects: Vec<_> = clip
            .effects
            .iter()
            .enumerate()
            .map(|(index, effect)| {
                let def = effect_defs().iter().find(|d| d.id == effect.effect);
                let params: Map<_, _> = effect
                    .params
                    .iter()
                    .map(|(key, param)| (key.to_string(), current(def, key, param)))
                    .collect();
                json!({"index":index,"effect":effect.effect,"enabled":effect.enabled,"masks":effect.masks.len(),"params":params})
            })
            .collect();
        Ok(json!({
            "clip":id,"item":clip.item.0,"name":clip.name,"track":track.0,"enabled":clip.enabled,
            "startFrame":rate.frame_at(clip.start),"endFrame":rate.frame_at(clip.end()),
            "speed":clip.speed,"reverse":clip.reverse,"gainDb":clip.gain_db,"effects":effects,
        }))
    }
}

/// A parameter's value (a choice by its name), or its keyframes when it is animated.
fn current(def: Option<&EffectDef>, key: &str, param: &filmcraft_engine::project::Param) -> Value {
    use filmcraft_engine::project::ParamValue;
    let named = |value: &ParamValue| {
        let kind = def
            .and_then(|d| d.params.iter().find(|p| p.id == key))
            .map(|p| &p.kind);
        match (value, kind) {
            (ParamValue::Choice(index), Some(ParamKind::Choice(names))) => names
                .get(*index as usize)
                .map_or_else(|| plain_param(value), |name| json!(name)),
            _ => plain_param(value),
        }
    };
    if param.keyframes.is_empty() {
        return named(&param.value);
    }
    json!({"value":named(&param.value),"keyframes":param.keyframes.iter()
        .map(|k| json!({"mediaTime":k.time.0,"value":named(&k.value)})).collect::<Vec<_>>()})
}

fn kind(kind: &ParamKind) -> Value {
    match kind {
        ParamKind::Float {
            min,
            max,
            soft_min,
            soft_max,
            unit,
            ..
        } => {
            json!({"kind":"number","min":min,"max":max,"usualMin":soft_min,"usualMax":soft_max,"unit":unit})
        }
        ParamKind::Choice(names) => json!({"kind":"choice","choices":names}),
        ParamKind::Point => json!({"kind":"point"}),
        ParamKind::Color => json!({"kind":"color"}),
        ParamKind::Bool => json!({"kind":"bool"}),
        ParamKind::Angle => json!({"kind":"angle"}),
        ParamKind::Text => json!({"kind":"text"}),
        ParamKind::Curve { .. } => json!({"kind":"curve"}),
        ParamKind::Wheel => json!({"kind":"wheel"}),
        ParamKind::Path => json!({"kind":"path"}),
    }
}
