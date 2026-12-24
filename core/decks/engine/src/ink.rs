//! A whole ink stroke in one edit, with optional pressure. The engine stores a pressure with every point and draws
//! the stroke at its width times that pressure; a stroke whose every pressure is 0.5 was saved before the engine knew
//! pressure, and is drawn at its width.
use crate::{Deck, Result};
use deckcraft_engine::{HistoryEntry, ToolKind, model, shapes_mut};
use model::{InkStroke, Shape, ShapeId, ShapeKind, Xfrm};
use serde_json::Value;
use std::sync::Arc;

const MAX_POINTS: usize = 8000;
/// What the pointer path stores for a point with no reading: the tool's full width.
const NO_PRESSURE: f32 = 1.0;
/// The width a Pen stroke spans, as a share of the tool's: no pressure at all to full pressure.
const THINNEST: f64 = 0.5;
const THICKEST: f64 = 1.75;

type InkPoint = (f64, f64, f32);

/// `[[x, y, pressure?], …]`, with whether every point has a pressure.
fn parse(points: &[Value]) -> Result<(Vec<InkPoint>, bool)> {
    if points.len() > MAX_POINTS {
        return Err(format!("Use at most {MAX_POINTS} ink points."));
    }
    let mut pressed = true;
    let mut out = Vec::with_capacity(points.len());
    for point in points {
        let invalid = || String::from("Invalid ink points.");
        let values = point.as_array().filter(|a| (2..=3).contains(&a.len())).ok_or_else(invalid)?;
        let (x, y) = (values[0].as_f64().ok_or_else(invalid)?, values[1].as_f64().ok_or_else(invalid)?);
        if !x.is_finite() || !y.is_finite() || x.abs() > 100_000.0 || y.abs() > 100_000.0 {
            return Err(invalid());
        }
        let pressure = values.get(2).map(|p| p.as_f64().filter(|p| p.is_finite()).ok_or_else(invalid)).transpose()?;
        pressed &= pressure.is_some();
        out.push((x, y, pressure.map_or(NO_PRESSURE, |p| p.clamp(0.0, 1.0) as f32)));
    }
    Ok((out, pressed))
}

/// A Pen stroke with pressure, as the engine stores one: its width is the widest the stroke gets, and a point's
/// pressure is its share of that. The Pen draws from half the tool's width to 1.75 times it.
fn pressed_stroke(stroke: InkStroke) -> InkStroke {
    let share = |pressure: f32| ((THINNEST + (THICKEST - THINNEST) * f64::from(pressure)) / THICKEST) as f32;
    let points: Vec<InkPoint> = stroke.points.iter().map(|p| (p.0, p.1, share(p.2))).collect();
    let width = stroke.width * THICKEST;
    // Shares that are all 0.5 would be read as a stroke saved without pressure and drawn at the full width.
    if model::ink_pressure_is_legacy(&points) {
        return constant(InkStroke { points, width: width * 0.5, ..stroke });
    }
    InkStroke { points, width, ..stroke }
}

/// The stroke drawn at its own width from end to end.
fn constant(mut stroke: InkStroke) -> InkStroke {
    stroke.points.iter_mut().for_each(|point| point.2 = NO_PRESSURE);
    stroke
}

/// Before the engine drew pressure, the Pen cut a stroke with pressure into runs of one width each: every run held
/// the next run's first point, and its points kept the pressures they were drawn with. The engine now draws those
/// pressures on top of the run's width, so a presentation saved then would show its ink thinner than it was drawn.
/// Such runs are given back the one width they were saved with. They are told by the point two strokes of an ink
/// layer share exactly, which neither the pointer nor one stroke after another leaves.
pub(crate) fn flatten_stepped_runs(doc: &mut model::Presentation) {
    let stepped = |strokes: &[InkStroke]| -> Vec<usize> {
        let joined = |a: &InkStroke, b: &InkStroke| {
            !a.highlighter && !b.highlighter && a.color == b.color && a.points.last().is_some_and(|end| b.points.first() == Some(end))
        };
        let mut found = Vec::new();
        for (index, pair) in strokes.windows(2).enumerate() {
            if joined(&pair[0], &pair[1]) {
                found.extend([index, index + 1]);
            }
        }
        found.dedup();
        found.retain(|index| !model::ink_pressure_is_legacy(&strokes[*index].points));
        found
    };
    for slide in &mut doc.slides {
        let any = slide.shapes.iter().any(|shape| matches!(&shape.kind, ShapeKind::Ink { strokes } if !stepped(strokes).is_empty()));
        if !any {
            continue;
        }
        for shape in &mut Arc::make_mut(slide).shapes {
            if let ShapeKind::Ink { strokes } = &mut shape.kind {
                for index in stepped(strokes) {
                    strokes[index].points.iter_mut().for_each(|point| point.2 = 0.5);
                }
            }
        }
    }
}

impl Deck {
    /// One stroke with the current ink tool, one undo step. Fewer than two points draw nothing, as a tap with the Pen.
    pub fn ink(&mut self, points: &[Value], expected: u64) -> Result<()> {
        self.check_revision(expected)?;
        let (points, pressed) = parse(points)?;
        let ToolKind::Ink { mode, color, width } = self.session.tool.kind.clone() else {
            return Err("Choose the Pen or the Highlighter.".into());
        };
        if mode == "eraser" {
            return Err("Choose the Pen or the Highlighter.".into());
        }
        if points.len() < 2 {
            return Ok(());
        }
        let highlighter = mode == "highlighter";
        // The Highlighter has one width, and so does a stroke only part of which has a pressure.
        let stroke = InkStroke { points, color, width, highlighter };
        let stroke = if pressed && !highlighter { pressed_stroke(stroke) } else { constant(stroke) };
        let mut draft = self.fork()?;
        let state = draft.session.doc().map_err(|e| e.to_string())?;
        let (before, selection) = (Arc::clone(&state.doc), state.selection.clone());
        let vertex_kind = draft.session.tool.vertex_kind.clone();
        // Strokes join the slide's ink layer (one ink shape per slide), as the pointer's do.
        let existing = state.shapes().iter().rev().find(|s| matches!(s.kind, ShapeKind::Ink { .. })).map(|s| s.id);
        let added = draft
            .session
            .edit(|doc, sel| {
                let id = match existing {
                    Some(id) => id,
                    None => {
                        let Some(id) = doc.alloc_id().map(ShapeId) else {
                            return Err(deckcraft_engine::EngineError::Other("This presentation cannot hold more objects.".into()));
                        };
                        let size = doc.slide_size;
                        let Some(list) = shapes_mut(doc, sel) else { return Ok(false) };
                        list.push(Shape {
                            id,
                            name: "Ink".into(),
                            xfrm: Some(Xfrm::new(0.0, 0.0, size.width, size.height)),
                            kind: ShapeKind::Ink { strokes: vec![] },
                            ..Default::default()
                        });
                        id
                    }
                };
                let Some(shape) = shapes_mut(doc, sel).and_then(|list| model::find_shape_mut(list, id)) else { return Ok(false) };
                let ShapeKind::Ink { strokes: list } = &mut shape.kind else { return Ok(false) };
                list.push(stroke);
                Ok(true)
            })
            .map_err(|e| e.to_string())?;
        if !added {
            return Err("Add a slide first.".into());
        }
        let state = draft.session.doc_mut().map_err(|e| e.to_string())?;
        crate::push_history(state, HistoryEntry { label: "Ink".into(), doc: before, selection, vertex_kind });
        draft.validate_document()?;
        draft.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        *self = draft;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use deckcraft_engine::PointerEvent;
    use serde_json::json;

    fn deck(mode: &str) -> Deck {
        let mut deck = Deck::create(&json!({"blank":true})).unwrap();
        deck.execute("slide.new", &json!({"layout":"blank"}), deck.revision()).unwrap();
        tool(&mut deck, mode);
        deck
    }

    fn tool(deck: &mut Deck, mode: &str) {
        let tool = serde_json::from_value(json!({"kind":"ink","mode":mode,"color":{"r":194,"g":103,"b":66,"a":255},"width":2.0})).unwrap();
        deck.set_tool(tool, deck.revision()).unwrap();
    }

    fn strokes(deck: &Deck) -> Vec<InkStroke> {
        let state = deck.session.doc().unwrap();
        state
            .shapes()
            .iter()
            .rev()
            .find_map(|s| if let ShapeKind::Ink { strokes } = &s.kind { Some(strokes.clone()) } else { None })
            .unwrap_or_default()
    }

    fn line(pressures: &[f64]) -> Vec<Value> {
        pressures.iter().enumerate().map(|(i, p)| json!([i as f64 * 4.0, 10.0, p])).collect()
    }

    /// Eight steady points at each of three pressures.
    fn stepped() -> Vec<Value> {
        line(&[[0.1; 8], [0.5; 8], [1.0; 8]].concat())
    }

    /// The width the engine draws a stored point at.
    fn drawn(stroke: &InkStroke, index: usize) -> f64 {
        model::ink_sample_width(stroke.width, stroke.points[index].2, model::ink_pressure_is_legacy(&stroke.points))
    }

    #[test]
    fn a_pen_stroke_with_pressure_is_one_stroke_drawn_from_half_to_one_and_three_quarters_of_the_tool() {
        let mut deck = deck("pen");
        deck.ink(&stepped(), deck.revision()).unwrap();
        let strokes = strokes(&deck);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].points.len(), 24, "nothing dropped");
        assert_eq!(strokes[0].width, 2.0 * THICKEST);
        for (index, pressure) in [(0, 0.1), (8, 0.5), (23, 1.0)] {
            let width = 2.0 * (THINNEST + (THICKEST - THINNEST) * pressure);
            assert!((drawn(&strokes[0], index) - width).abs() < 1e-6, "pressure {pressure}: {} not {width}", drawn(&strokes[0], index));
        }
        deck.ink(&line(&[0.0, 0.0, 1.0]), deck.revision()).unwrap();
        let light = &self::strokes(&deck)[1];
        assert!((drawn(light, 0) - 2.0 * THINNEST).abs() < 1e-6 && (drawn(light, 2) - 2.0 * THICKEST).abs() < 1e-6);
    }

    #[test]
    fn a_steady_pressure_is_not_taken_for_a_stroke_saved_without_one() {
        // At this pressure every point is half the widest: what the engine reads as a stroke saved without pressure.
        let steady = (THICKEST * 0.5 - THINNEST) / (THICKEST - THINNEST);
        let mut deck = deck("pen");
        deck.ink(&line(&[steady; 6]), deck.revision()).unwrap();
        let stroke = &strokes(&deck)[0];
        assert!((0..6).all(|index| (drawn(stroke, index) - 2.0 * THICKEST * 0.5).abs() < 1e-6), "{stroke:?}");
    }

    #[test]
    fn a_stroke_without_pressure_is_one_stroke_at_the_tool_width() {
        let mut deck = deck("pen");
        let mixed = vec![json!([0, 0, 0.1]), json!([10, 0]), json!([20, 0, 1.0])];
        deck.ink(&[json!([0, 0]), json!([10, 0]), json!([20, 0])], deck.revision()).unwrap();
        deck.ink(&mixed, deck.revision()).unwrap();
        let strokes = strokes(&deck);
        assert_eq!(strokes.len(), 2);
        assert_eq!(strokes[0].width, 2.0);
        assert_eq!(strokes[0].points[1], (10.0, 0.0, NO_PRESSURE));
        assert_eq!(strokes[1].width, 2.0);
        assert!((0..3).all(|index| drawn(&strokes[1], index) == 2.0), "a stroke only partly pressed stays constant");
    }

    #[test]
    fn the_highlighter_ignores_pressure() {
        let mut deck = deck("highlighter");
        deck.ink(&stepped(), deck.revision()).unwrap();
        let strokes = strokes(&deck);
        assert_eq!(strokes.len(), 1);
        assert!(strokes[0].highlighter);
        assert_eq!(strokes[0].width, 2.0);
        assert_eq!(strokes[0].points.len(), 24);
        assert!((0..24).all(|index| drawn(&strokes[0], index) == 2.0));
    }

    #[test]
    fn undo_removes_the_stroke_and_redo_restores_it() {
        let mut deck = deck("pen");
        let revision = deck.revision();
        deck.ink(&stepped(), revision).unwrap();
        assert_eq!(deck.revision(), revision + 1, "one revision");
        deck.ink(&stepped(), deck.revision()).unwrap();
        assert_eq!(strokes(&deck).len(), 2, "a second stroke joins the same ink shape");
        deck.execute("edit.undo", &json!({}), deck.revision()).unwrap();
        assert_eq!(strokes(&deck).len(), 1);
        deck.execute("edit.undo", &json!({}), deck.revision()).unwrap();
        assert!(strokes(&deck).is_empty());
        deck.execute("edit.redo", &json!({}), deck.revision()).unwrap();
        assert_eq!(strokes(&deck).len(), 1);
    }

    /// A presentation saved while the Pen cut a stroke into runs of one width opens with every run at that width.
    #[test]
    fn runs_saved_before_the_engine_drew_pressure_keep_their_widths() {
        let mut deck = deck("pen");
        deck.ink(&stepped(), deck.revision()).unwrap();
        let color = strokes(&deck)[0].color;
        let run = |from: usize, to: usize, pressure: f32, width: f64| InkStroke {
            points: (from..=to).map(|i| (i as f64 * 4.0, 10.0, if i == to && to < 23 { pressure + 0.4 } else { pressure })).collect(),
            color,
            width,
            highlighter: false,
        };
        // Three joined runs as they were saved, a stroke of its own after them, and a highlighter stroke.
        let own = InkStroke { points: vec![(0.0, 50.0, 0.2), (40.0, 50.0, 0.9)], color, width: 3.0, highlighter: false };
        let marker = InkStroke { points: vec![(40.0, 50.0, 0.9), (80.0, 50.0, 0.3)], color, width: 12.0, highlighter: true };
        let saved = vec![run(0, 8, 0.1, 1.36), run(8, 16, 0.5, 2.43), run(16, 23, 0.9, 3.5), own.clone(), marker.clone()];
        assert_eq!(saved[0].points.last(), saved[1].points.first());
        deck.session
            .edit(|doc, sel| {
                let shapes = shapes_mut(doc, sel).unwrap();
                let ShapeKind::Ink { strokes } = &mut shapes.last_mut().unwrap().kind else { unreachable!() };
                *strokes = saved.clone();
                Ok(())
            })
            .unwrap();
        let reopened = Deck::open("ink.deckcraft", &deck.native_bytes().unwrap()).unwrap();
        let strokes = strokes(&reopened);
        assert_eq!(strokes.len(), 5);
        for (stroke, was) in strokes.iter().zip(&saved).take(3) {
            assert_eq!(stroke.width, was.width);
            assert!((0..stroke.points.len()).all(|index| drawn(stroke, index) == was.width), "{stroke:?}");
        }
        assert_eq!(strokes[3], own, "a stroke that shares no point keeps its pressures");
        assert_eq!(strokes[4], marker);
        // What is drawn now has nothing to give back.
        let mut deck = self::deck("pen");
        deck.ink(&stepped(), deck.revision()).unwrap();
        deck.ink(&stepped(), deck.revision()).unwrap();
        let drawn_now = self::strokes(&deck);
        assert_eq!(self::strokes(&Deck::open("ink.deckcraft", &deck.native_bytes().unwrap()).unwrap()), drawn_now);
    }

    #[test]
    fn refusals_leave_the_deck_alone() {
        let mut deck = deck("pen");
        let revision = deck.revision();
        for bad in
            [vec![json!([1])], vec![json!([0, 0, 0.5, 1])], vec![json!(["a", 0])], vec![json!([100_001.0, 0])], vec![json!([0, 0, "hard"])]]
        {
            assert_eq!(deck.ink(&bad, revision).unwrap_err(), "Invalid ink points.");
        }
        assert!(deck.ink(&vec![json!([0, 0]); MAX_POINTS + 1], revision).unwrap_err().contains("at most"));
        assert!(deck.ink(&stepped(), revision + 1).is_err(), "a stale revision");
        deck.ink(&[json!([1, 1])], revision).unwrap();
        deck.ink(&[], revision).unwrap();
        assert_eq!(deck.revision(), revision, "under two points draw nothing");
        assert!(strokes(&deck).is_empty());
        tool(&mut deck, "eraser");
        assert!(deck.ink(&stepped(), deck.revision()).is_err());
        let select = serde_json::from_value(json!({"kind":"select"})).unwrap();
        deck.set_tool(select, deck.revision()).unwrap();
        assert!(deck.ink(&stepped(), deck.revision()).is_err());
        assert!(strokes(&deck).is_empty());
    }

    #[test]
    fn pressure_is_clamped_and_a_full_stroke_fits() {
        let mut deck = deck("pen");
        deck.ink(&[json!([0, 0, -1.0]), json!([1, 0, 9.0])], deck.revision()).unwrap();
        let stroke = &strokes(&deck)[0];
        let off = (drawn(stroke, 0) - 2.0 * THINNEST).abs().max((drawn(stroke, 1) - 2.0 * THICKEST).abs());
        assert!(off < 1e-6, "below 0 is no pressure, above 1 is full: {stroke:?}");
        let long: Vec<Value> = (0..MAX_POINTS).map(|i| json!([(i % 900) as f64, 10.0, (i % 100) as f64 / 100.0])).collect();
        deck.ink(&long, deck.revision()).unwrap();
    }

    #[test]
    fn pointer_ink_is_unchanged() {
        let mut deck = deck("pen");
        for (kind, x) in [("down", 10.0), ("drag", 20.0), ("up", 30.0)] {
            let event: PointerEvent = serde_json::from_value(json!({"kind":kind,"x":x,"y":10.0,"tol":4.0,"mods":{}})).unwrap();
            deck.pointer(event, deck.revision()).unwrap();
        }
        let strokes = strokes(&deck);
        assert_eq!(strokes.len(), 1);
        assert_eq!(strokes[0].width, 2.0);
        assert!(strokes[0].points.iter().all(|p| p.2 == NO_PRESSURE));
    }
}
