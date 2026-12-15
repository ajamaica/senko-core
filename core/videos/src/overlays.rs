//! Host op `overlays` (action 17): where every visible item sits on the preview, so the hosts
//! can draw on-preview handles (layer boxes, clip boxes, rotate knobs, motion paths) and map
//! source-pixel geometry (masks, effect points) onto the picture.
//!
//! Read-only and cheap: it evaluates parameters and layer layouts only (no rendering), never
//! saves, never bumps the revision and never moves the playhead: the time is passed down to the
//! evaluation instead of being set on the session.
//!
//! Coordinate spaces (all output points are sequence pixels):
//! - a clip's own space is its full-resolution source (a graphic's canvas, a matte's frame);
//!   `matrix` is FilmCraft's Motion transform (`render::motion_matrix`, the same call the
//!   renderer makes, with Scale to Frame Size and pixel aspect), evaluated at the clip's effect
//!   time (`TrackItem::effect_time_at`, as the renderer does);
//! - a graphic layer's own space is layer pixels; `layer_matrix` maps them to the graphic canvas
//!   and the clip's Motion maps the canvas to the sequence, so a layer's `matrix` is
//!   `parent · layer_matrix` with `parent` the clip's Motion;
//! - `position` is in the `parent` space (canvas px for a layer, sequence px for a clip) and
//!   `pivot = parent · position`.
//!
//! Layer `locked`: true when Responsive Design – Position (a pin) or a roll / crawl moves the
//! layer as shown. Its `position`, `quad` and `pivot` are then the displayed ones, offset from the
//! stored param, so writing `position` back would add the offset in: hosts show the handles but
//! offer no move, scale or rotate on a locked layer.
//!
//! Clip `adjustment`: true for an adjustment layer, whose box covers what is under it; hosts leave
//! it out of hit testing.
//!
//! Matrices are `[a, b, c, d, tx, ty]` with `x' = a·x + c·y + tx`, `y' = b·x + d·y + ty`.
use crate::workspace::Workspace;
use filmcraft_engine::project::{
    EffectInstance, ItemKind, RollMode, Sequence, TrackItem,
    graphic::{layer_display_name, layer_indices},
};
use filmcraft_engine::render::{
    graphic_clip::{item_layer_specs, layer_matrix, layer_quad},
    motion_matrix, source_par, source_size,
};
use filmcraft_engine::time::Tick;
use filmcraft_geom::{Affine, Vec2};
use serde_json::{Value, json};

fn matrix(m: &Affine) -> Value {
    json!([m.a, m.b, m.c, m.d, m.e, m.f])
}

fn point(p: Vec2) -> Value {
    json!([p.x, p.y])
}

fn quad(points: [Vec2; 4]) -> Value {
    json!(points.map(|p| [p.x, p.y]))
}

/// Whether `param` of `effect` has keyframes.
fn animated(effect: Option<&EffectInstance>, param: &str) -> bool {
    effect
        .and_then(|e| e.param(param))
        .is_some_and(|p| p.is_animated())
}

/// The `animated` flags of an effect's position, scale and rotation.
fn animated_flags(effect: Option<&EffectInstance>) -> Value {
    json!({
        "position": animated(effect, "position"),
        "scale": animated(effect, "scale"),
        "rotation": animated(effect, "rotation"),
    })
}

/// The position keyframes of `effect` through `to_sequence`, NaN (auto) values at `auto`;
/// empty when the position is static.
fn path(effect: Option<&EffectInstance>, auto: Vec2, to_sequence: &Affine) -> Value {
    let Some(param) = effect.and_then(|e| e.param("position")) else {
        return json!([]);
    };
    json!(
        param
            .keyframes
            .iter()
            .map(|k| {
                let p = k
                    .value
                    .as_vec2()
                    .filter(|p| !p.x.is_nan() && !p.y.is_nan())
                    .unwrap_or(auto);
                point(to_sequence.apply(p))
            })
            .collect::<Vec<_>>()
    )
}

/// One video clip's Motion, evaluated as `motion_matrix` does: `(position, anchor, scale,
/// scale width, rotation)` with NaN position / anchor resolved to the frame / source centre.
/// (FilmCraft has no public accessor for these evaluated values, only the composed matrix.) The
/// NaN checks look at `x` only, exactly as `motion_matrix` does, so the values agree with it.
fn motion_values(
    seq: &Sequence,
    item: &TrackItem,
    src: (u32, u32),
    mt: Tick,
) -> (Vec2, Vec2, f64, f64, f64) {
    let mut position = Vec2::new(
        seq.settings.width as f64 / 2.0,
        seq.settings.height as f64 / 2.0,
    );
    let mut anchor = Vec2::new(src.0 as f64 / 2.0, src.1 as f64 / 2.0);
    let (mut scale, mut width, mut rotation) = (100.0, 100.0, 0.0);
    if let Some(m) = item.effect("motion").filter(|m| m.enabled) {
        let p = m.vec2_at("position", mt);
        if !p.x.is_nan() && m.param("position").is_some() {
            position = p;
        }
        let a = m.vec2_at("anchor", mt);
        if !a.x.is_nan() && m.param("anchor").is_some() {
            anchor = a;
        }
        scale = m.f64_at("scale", mt);
        let uniform = m
            .param("uniform_scale")
            .and_then(|p| p.value.as_bool())
            .unwrap_or(true);
        width = if uniform {
            scale
        } else {
            m.f64_at("scale_width", mt)
        };
        rotation = m.f64_at("rotation", mt);
    }
    (position, anchor, scale, width, rotation)
}

impl Workspace {
    /// The `overlays` reply at timeline time `time` (default: the playhead). See the module
    /// documentation for the spaces; items are top-most first (higher video track first; in a
    /// graphic clip its layers, top layer first, then the clip box).
    pub fn overlays(&self, time: Option<i64>) -> crate::workspace::Result<Value> {
        let s = &self.session;
        let seq = s.active_sequence().ok_or("Open a sequence first.")?;
        let t = match time {
            Some(t) if t < 0 => return Err("Choose a nonnegative time.".into()),
            Some(t) => Tick(t),
            None => s.playhead(),
        };
        let mut items = Vec::new();
        for (ti, track) in seq.video_tracks.iter().enumerate().rev() {
            if !track.enabled {
                continue;
            }
            let Some(it) = track.item_at(t).filter(|it| it.enabled) else {
                continue;
            };
            let Some(src) = source_size(&s.project, it.item) else {
                continue;
            };
            let track_name = format!("V{}", ti + 1);
            let mt = it.effect_time_at(t);
            let motion = motion_matrix(seq, it, src, source_par(&s.project, it.item), mt);
            let kind = s.project.item(it.item).map(|p| &p.kind);
            let graphic = matches!(kind, Some(ItemKind::Graphic { .. }));
            let adjustment = matches!(kind, Some(ItemKind::AdjustmentLayer { .. }));
            if graphic {
                // Layers as shown (pins, rolls and Responsive Design – Time applied), the same
                // evaluation `graphics.list` and the renderer use, at this time instead of the
                // playhead.
                let shown = item_layer_specs(it, mt, src);
                let rolling = it
                    .graphic
                    .as_deref()
                    .is_some_and(|m| m.roll.mode != RollMode::Off);
                let canvas_centre = Vec2::new(src.0 as f64 / 2.0, src.1 as f64 / 2.0);
                for (li, &ei) in layer_indices(&it.effects).iter().enumerate().rev() {
                    let Some((_, spec)) = shown.iter().find(|(x, _)| *x == ei) else {
                        continue;
                    };
                    if !spec.enabled {
                        continue;
                    }
                    let effect = &it.effects[ei];
                    let tr = &spec.transform;
                    let text = match &spec.content {
                        filmcraft_engine::project::graphic::LayerContent::Text(text) => {
                            json!(text.text)
                        }
                        _ => Value::Null,
                    };
                    items.push(json!({
                        "kind": "layer",
                        "clip": it.id.0,
                        "track": track_name,
                        "layer": li,
                        "effectIndex": ei,
                        "name": layer_display_name(effect, li),
                        "text": text,
                        "quad": quad(layer_quad(spec).map(|p| motion.apply(p))),
                        "matrix": matrix(&motion.then_apply(&layer_matrix(spec))),
                        "parent": matrix(&motion),
                        "pivot": point(motion.apply(tr.position)),
                        "position": point(tr.position),
                        // the anchor `layer_matrix` used, as evaluated
                        "anchor": point(tr.anchor),
                        "locked": rolling || spec.pin.is_some(),
                        "scale": tr.scale.y * 100.0,
                        "scaleWidth": tr.scale.x * 100.0,
                        "rotation": tr.rotation,
                        "animated": animated_flags(Some(effect)),
                        "path": path(Some(effect), canvas_centre, &motion),
                    }));
                }
            }
            let (position, anchor, scale, width, rotation) = motion_values(seq, it, src, mt);
            let (w, h) = (src.0 as f64, src.1 as f64);
            let corners = [
                Vec2::new(0.0, 0.0),
                Vec2::new(w, 0.0),
                Vec2::new(w, h),
                Vec2::new(0.0, h),
            ];
            let frame_centre = Vec2::new(
                seq.settings.width as f64 / 2.0,
                seq.settings.height as f64 / 2.0,
            );
            let m = it.effect("motion").filter(|m| m.enabled);
            items.push(json!({
                "kind": "clip",
                "clip": it.id.0,
                "track": track_name,
                "quad": quad(corners.map(|p| motion.apply(p))),
                "matrix": matrix(&motion),
                "parent": matrix(&Affine::IDENTITY),
                // where Motion puts the anchor (= `position`): from the matrix, so it can't disagree
                "pivot": point(motion.apply(anchor)),
                "position": point(position),
                "anchor": point(anchor),
                "sourceSize": [src.0, src.1],
                "adjustment": adjustment,
                "scale": scale,
                "scaleWidth": width,
                "rotation": rotation,
                "animated": animated_flags(m),
                "path": path(m, frame_centre, &Affine::IDENTITY),
            }));
        }
        Ok(json!({
            "revision": self.revision(),
            "time": t.0,
            "frame": [seq.settings.width, seq.settings.height],
            "items": items,
        }))
    }
}
