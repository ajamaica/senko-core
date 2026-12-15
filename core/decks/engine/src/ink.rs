//! A whole ink stroke in one edit, with optional pressure. The pointer path stores a constant width and can't carry
//! pressure; `InkStroke` has one width, so a Pen stroke with pressure becomes consecutive runs of equal width.
use crate::{Deck, Result};
use deckcraft_engine::{HistoryEntry, ToolKind, model, shapes_mut};
use model::{InkStroke, Shape, ShapeId, ShapeKind, Xfrm};
use serde_json::Value;
use std::sync::Arc;

const MAX_POINTS: usize = 8000;
/// What the pointer path stores for every point.
const DEFAULT_PRESSURE: f32 = 0.5;
/// Pressure steps, and the width they span as a share of the tool's.
const LEVELS: u32 = 8;
const THINNEST: f64 = 0.5;
const THICKEST: f64 = 1.75;
/// A shorter run joins the one before it, so jitter around a step doesn't cut the stroke into dots.
const MIN_RUN: usize = 3;

type InkPoint = (f64, f64, f32);

fn level(pressure: f32) -> u32 {
    (pressure.clamp(0.0, 1.0) * (LEVELS - 1) as f32).round() as u32
}

fn run_width(base: f64, level: u32) -> f64 {
    base * (THINNEST + (THICKEST - THINNEST) * f64::from(level) / f64::from(LEVELS - 1))
}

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
        out.push((x, y, pressure.map_or(DEFAULT_PRESSURE, |p| p.clamp(0.0, 1.0) as f32)));
    }
    Ok((out, pressed))
}

/// The point ranges of the runs (`start..end`, with the level), every point in exactly one.
fn runs(points: &[InkPoint]) -> Vec<(usize, usize, u32)> {
    let mut plain: Vec<(usize, usize, u32)> = Vec::new();
    for (i, point) in points.iter().enumerate() {
        let step = level(point.2);
        match plain.last_mut() {
            Some(run) if run.2 == step => run.1 = i + 1,
            _ => plain.push((i, i + 1, step)),
        }
    }
    let mut merged: Vec<(usize, usize, u32)> = Vec::new();
    for run in plain {
        match merged.last_mut() {
            Some(last) if run.1 - run.0 < MIN_RUN => last.1 = run.1,
            _ => merged.push(run),
        }
    }
    if merged.len() > 1 && merged[0].1 - merged[0].0 < MIN_RUN {
        merged[1].0 = 0;
        merged.remove(0);
    }
    merged
}

/// A Pen stroke with pressure: each run also holds the next run's first point, so their round caps meet.
fn pressed_strokes(stroke: &InkStroke) -> Vec<InkStroke> {
    runs(&stroke.points)
        .into_iter()
        .map(|(start, end, step)| InkStroke {
            points: stroke.points[start..(end + 1).min(stroke.points.len())].to_vec(),
            width: run_width(stroke.width, step),
            color: stroke.color,
            highlighter: stroke.highlighter,
        })
        .collect()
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
        // Overlapping translucent runs would darken at each joint, so the Highlighter stays one stroke.
        let stroke = InkStroke { points, color, width, highlighter };
        let strokes = if pressed && !highlighter { pressed_strokes(&stroke) } else { vec![stroke] };
        let mut draft = self.fork()?;
        let state = draft.session.doc().map_err(|e| e.to_string())?;
        let (before, selection) = (Arc::clone(&state.doc), state.selection.clone());
        // Strokes join the slide's ink layer (one ink shape per slide), as the pointer's do.
        let existing = state.shapes().iter().rev().find(|s| matches!(s.kind, ShapeKind::Ink { .. })).map(|s| s.id);
        let added = draft
            .session
            .edit(|doc, sel| {
                let id = match existing {
                    Some(id) => id,
                    None => {
                        let id = ShapeId(doc.alloc_id());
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
                list.extend(strokes);
                Ok(true)
            })
            .map_err(|e| e.to_string())?;
        if !added {
            return Err("Add a slide first.".into());
        }
        let state = draft.session.doc_mut().map_err(|e| e.to_string())?;
        state.history.undo.push(HistoryEntry { label: "Ink".into(), doc: before, selection });
        state.history.redo.clear();
        if state.history.undo.len() > state.history.limit.max(1) {
            state.history.undo.remove(0);
        }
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

    #[test]
    fn pressure_splits_a_pen_stroke_into_runs_sharing_their_joints() {
        let mut deck = deck("pen");
        deck.ink(&stepped(), deck.revision()).unwrap();
        let strokes = strokes(&deck);
        assert_eq!(strokes.len(), 3);
        assert!(strokes[0].width < strokes[1].width && strokes[1].width < strokes[2].width);
        assert!((strokes[0].width - 2.0 * 0.75).abs() < 0.2 && strokes[2].width == 2.0 * THICKEST);
        for pair in strokes.windows(2) {
            let (end, start) = (pair[0].points.last().unwrap(), pair[1].points[0]);
            assert_eq!((end.0, end.1), (start.0, start.1));
        }
        assert_eq!(strokes.iter().map(|s| s.points.len()).sum::<usize>(), 24 + 2, "each joint held twice, nothing dropped");
        assert_eq!(strokes[0].points[0].2, 0.1, "real pressure is stored");
        assert_eq!(strokes[2].points.last().unwrap().2, 1.0);
    }

    #[test]
    fn jitter_around_a_step_merges_into_one_run() {
        let jitter: Vec<f64> = (0..40).map(|i| if i % 2 == 0 { 0.49 } else { 0.51 }).collect();
        let points: Vec<InkPoint> = jitter.iter().map(|p| (0.0, 0.0, *p as f32)).collect();
        assert_ne!(level(0.49), level(0.51), "the two sit either side of a step");
        assert_eq!(runs(&points), vec![(0, 40, level(0.49))]);
        let short_first = [(0.0, 0.0, 0.0), (0.0, 0.0, 1.0), (0.0, 0.0, 1.0), (0.0, 0.0, 1.0)];
        assert_eq!(runs(&short_first), vec![(0, 4, level(1.0))]);
        assert_eq!(runs(&[(0.0, 0.0, 0.0), (1.0, 0.0, 1.0)]).len(), 1);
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
        assert_eq!(strokes[0].points[1], (10.0, 0.0, DEFAULT_PRESSURE));
        assert_eq!(strokes[1].width, 2.0, "a stroke only partly pressed stays constant");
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
    }

    #[test]
    fn undo_removes_every_run_and_redo_restores_them() {
        let mut deck = deck("pen");
        let revision = deck.revision();
        deck.ink(&stepped(), revision).unwrap();
        assert_eq!(deck.revision(), revision + 1, "one revision");
        deck.ink(&stepped(), deck.revision()).unwrap();
        assert_eq!(strokes(&deck).len(), 6, "a second stroke joins the same ink shape");
        deck.execute("edit.undo", &json!({}), deck.revision()).unwrap();
        assert_eq!(strokes(&deck).len(), 3);
        deck.execute("edit.undo", &json!({}), deck.revision()).unwrap();
        assert!(strokes(&deck).is_empty());
        deck.execute("edit.redo", &json!({}), deck.revision()).unwrap();
        assert_eq!(strokes(&deck).len(), 3);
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
        assert_eq!(strokes(&deck)[0].points, vec![(0.0, 0.0, 0.0), (1.0, 0.0, 1.0)]);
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
        assert!(strokes[0].points.iter().all(|p| p.2 == DEFAULT_PRESSURE));
    }
}
