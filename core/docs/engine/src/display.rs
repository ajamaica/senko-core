//! A page's display list as JSON, for a host that draws WordCraft's layout itself (D2).
//!
//! Each item is one of WordCraft's `Draw`s, tagged by `t`, in page points (origin at the top
//! left, y down). Colors are `RRGGBB`. A glyph run names its font by `font` (WordCraft's face id,
//! its family and style): glyph ids are only meaningful against the same font bytes, so a host
//! draws them with the font files it fed through `WD_ADD_FONT`, or the bundled ones.
use serde_json::{Value, json};
use wordcraft_doc::props::Rgb;
use wordcraft_layout::display::{Draw, Paint, Stroke};

fn color(c: &Rgb) -> String {
    c.hex()
}

fn rect(r: &wordcraft_geom::Rect) -> Value {
    json!([r.x, r.y, r.w, r.h])
}

fn stroke(s: Stroke) -> &'static str {
    match s {
        Stroke::Solid => "solid",
        Stroke::Dotted => "dotted",
        Stroke::Dashed => "dashed",
        Stroke::Double => "double",
        Stroke::Triple => "triple",
        Stroke::Wave => "wave",
        Stroke::BorderDotted => "borderDotted",
        Stroke::BorderDashed => "borderDashed",
        Stroke::BorderDotDash => "borderDotDash",
    }
}

/// The plain color of a fill: a gradient's first stop, for a host that draws flat fills.
fn paint_color(p: &Paint) -> Option<String> {
    match p {
        Paint::Solid(c, _) => Some(color(c)),
        Paint::Linear { stops, .. } | Paint::Radial { stops, .. } => stops.first().map(|(_, c, _)| color(c)),
    }
}

fn stops(stops: &[(f32, Rgb, f32)]) -> Vec<Value> {
    stops.iter().map(|(at, c, alpha)| json!({"at": at, "color": color(c), "alpha": alpha})).collect()
}

/// The whole fill, gradients included.
fn paint(p: &Paint) -> Value {
    match p {
        Paint::Solid(c, alpha) => json!({"kind": "solid", "color": color(c), "alpha": alpha}),
        Paint::Linear { p0, p1, stops: s } => json!({"kind": "linear", "from": [p0.0, p0.1], "to": [p1.0, p1.1], "stops": stops(s)}),
        Paint::Radial { c, r, stops: s } => json!({"kind": "radial", "center": [c.0, c.1], "radius": r, "stops": stops(s)}),
    }
}

fn items(draws: &[Draw]) -> Vec<Value> {
    draws.iter().map(item).collect()
}

/// One display-list item.
pub fn item(draw: &Draw) -> Value {
    match draw {
        Draw::Glyphs { face, size, glyphs, color: c, alpha, synth_bold, synth_italic, text, link, ranges: _, text_bg, x_scale } => {
            let f = face.get();
            json!({
                "t": "glyphs",
                "font": {"id": f.id(), "family": f.family, "style": f.style, "index": f.index()},
                "size": size,
                "glyphs": glyphs.iter().map(|(g, x, y)| json!([g, x, y])).collect::<Vec<_>>(),
                "color": color(c),
                "alpha": alpha,
                "syntheticBold": synth_bold,
                "syntheticItalic": synth_italic,
                "text": text,
                "link": link,
                "textBackground": text_bg.as_ref().map(color),
                "xScale": x_scale,
            })
        }
        Draw::Fill { rect: r, color: c, alpha, text_bg } => {
            json!({"t": "fill", "rect": rect(r), "color": color(c), "alpha": alpha, "textBackground": text_bg})
        }
        Draw::Line { x0, y0, x1, y1, width, color: c, stroke: s, alpha, text_bg } => json!({
            "t": "line", "from": [x0, y0], "to": [x1, y1], "width": width, "color": color(c), "stroke": stroke(*s), "alpha": alpha,
            "textBackground": text_bg.as_ref().map(color),
        }),
        Draw::Image { rect: r, media, link, crop, alpha, alt, fx, decorative } => json!({
            "t": "image", "rect": rect(r), "media": media, "crop": crop, "alpha": alpha, "link": link, "alt": alt, "effects": fx,
            "decorative": decorative,
        }),
        Draw::Shape { rect: r, kind, fill, stroke: s, stroke_width, dash, cap, effects, corner } => json!({
            "t": "shape", "rect": rect(r), "kind": kind, "fill": fill.as_ref().and_then(paint_color), "paint": fill.as_ref().map(paint),
            "stroke": s.as_ref().map(color), "strokeWidth": stroke_width, "dash": dash, "cap": cap, "effects": effects, "corner": corner,
        }),
        Draw::Ink { pts, color: c, width, alpha } => {
            json!({"t": "ink", "points": pts.iter().map(|(x, y)| json!([x, y])).collect::<Vec<_>>(), "color": color(c), "width": width, "alpha": alpha})
        }
        Draw::Path { segs, fill, stroke: s, stroke_width, dash, cap } => {
            use wordcraft_doc::graphic::PathSeg;
            let segs: Vec<Value> = segs
                .iter()
                .map(|seg| match seg {
                    PathSeg::Move(x, y) => json!(["M", x, y]),
                    PathSeg::Line(x, y) => json!(["L", x, y]),
                    PathSeg::Cubic(a, b, c, d, e, f) => json!(["C", a, b, c, d, e, f]),
                    PathSeg::Close => json!(["Z"]),
                })
                .collect();
            json!({
                "t": "path", "segments": segs, "fill": fill.as_ref().and_then(paint_color), "paint": fill.as_ref().map(paint),
                "stroke": s.as_ref().map(color), "strokeWidth": stroke_width, "dash": dash, "cap": cap,
            })
        }
        Draw::Figure { alt, kind, draws } => json!({"t": "figure", "alt": alt, "kind": kind, "items": items(draws)}),
        Draw::Mark { x, baseline, size, ch, color: c, font } => {
            let font = font.as_ref().map(|m| {
                let f = m.face.get();
                json!({
                    "id": f.id(), "family": f.family, "style": f.style, "index": f.index(),
                    "syntheticBold": m.synth_bold, "syntheticItalic": m.synth_italic,
                })
            });
            json!({
                "t": "mark", "x": x, "baseline": baseline, "size": size, "char": ch.to_string(), "color": c.as_ref().map(color),
                "font": font,
            })
        }
        Draw::Turned { x, y, turn, items: inner } => {
            json!({"t": "group", "matrix": Draw::turn_matrix(*turn, *x, *y), "turn": turn, "items": items(inner)})
        }
        Draw::Rotated { cx, cy, spin, items: inner } => json!({"t": "group", "matrix": spin.matrix(*cx, *cy), "items": items(inner)}),
        Draw::Clip { rect: r, items: inner } => json!({"t": "clip", "rect": rect(r), "items": items(inner)}),
        // Text drawn as an outline (WordArt): the path as SVG path data, in page points.
        Draw::Art { path, fx, color: c, alpha, text_bg } => json!({
            "t": "art", "path": path.to_svg(), "effects": fx, "color": color(c), "alpha": alpha,
            "textBackground": text_bg.as_ref().map(color),
        }),
        Draw::MarkText { x, baseline, size, text } => json!({"t": "markText", "x": x, "baseline": baseline, "size": size, "text": text}),
    }
}

/// The items of a page.
pub fn page(draws: &[Draw]) -> Vec<Value> {
    items(draws)
}
