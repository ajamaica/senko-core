//! A page's display list as JSON, for a host that draws WordCraft's layout itself (D2).
//!
//! Each item is one of WordCraft's `Draw`s, tagged by `t`, in page points (origin at the top
//! left, y down). Colors are `RRGGBB`. A glyph run names its font by `font` (WordCraft's face id,
//! its family and style): glyph ids are only meaningful against the same font bytes, so a host
//! draws them with the font files it fed through `WD_ADD_FONT`, or the bundled ones.
use serde_json::{Value, json};
use wordcraft_doc::props::Rgb;
use wordcraft_layout::display::{Draw, Stroke};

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
        Stroke::Wave => "wave",
    }
}

fn items(draws: &[Draw]) -> Vec<Value> {
    draws.iter().map(item).collect()
}

/// One display-list item.
pub fn item(draw: &Draw) -> Value {
    match draw {
        Draw::Glyphs { face, size, glyphs, color: c, alpha, synth_bold, synth_italic, text, link, ranges: _ } => {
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
            })
        }
        Draw::Fill { rect: r, color: c, alpha } => json!({"t": "fill", "rect": rect(r), "color": color(c), "alpha": alpha}),
        Draw::Line { x0, y0, x1, y1, width, color: c, stroke: s, alpha } => json!({
            "t": "line", "from": [x0, y0], "to": [x1, y1], "width": width, "color": color(c), "stroke": stroke(*s), "alpha": alpha,
        }),
        Draw::Image { rect: r, media, crop, alpha } => json!({"t": "image", "rect": rect(r), "media": media, "crop": crop, "alpha": alpha}),
        Draw::Shape { rect: r, kind, fill, stroke: s, stroke_width, effects } => json!({
            "t": "shape", "rect": rect(r), "kind": kind, "fill": fill.as_ref().map(color), "stroke": s.as_ref().map(color),
            "strokeWidth": stroke_width, "effects": effects,
        }),
        Draw::Ink { pts, color: c, width, alpha } => {
            json!({"t": "ink", "points": pts.iter().map(|(x, y)| json!([x, y])).collect::<Vec<_>>(), "color": color(c), "width": width, "alpha": alpha})
        }
        Draw::Path { segs, fill, stroke: s, stroke_width } => {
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
            json!({"t": "path", "segments": segs, "fill": fill.as_ref().map(color), "stroke": s.as_ref().map(color), "strokeWidth": stroke_width})
        }
        Draw::Figure { alt, kind, draws } => json!({"t": "figure", "alt": alt, "kind": kind, "items": items(draws)}),
        Draw::Mark { x, baseline, size, ch, color: c } => {
            json!({"t": "mark", "x": x, "baseline": baseline, "size": size, "char": ch.to_string(), "color": c.as_ref().map(color)})
        }
        Draw::Turned { x, y, turn, items: inner } => {
            json!({"t": "group", "matrix": Draw::turn_matrix(*turn, *x, *y), "turn": turn, "items": items(inner)})
        }
        Draw::Rotated { cx, cy, spin, items: inner } => json!({"t": "group", "matrix": spin.matrix(*cx, *cy), "items": items(inner)}),
        Draw::Clip { rect: r, items: inner } => json!({"t": "clip", "rect": rect(r), "items": items(inner)}),
        Draw::MarkText { x, baseline, size, text } => json!({"t": "markText", "x": x, "baseline": baseline, "size": size, "text": text}),
    }
}

/// The items of a page.
pub fn page(draws: &[Draw]) -> Vec<Value> {
    items(draws)
}
