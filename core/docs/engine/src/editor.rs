//! What an editor shows beside the page: the story the caret is in, the view, the content
//! control at the caret and the chart or diagram that is selected. `WD_INSPECT` carries it as
//! `editor`, so a host reads it with the rest of the document's state in one call.
//!
//! The reading view's page is sized here too. WordCraft's own app sets it from its window; a
//! Senko host fits every page to its screen's width, so the page is the reading column over the
//! reading text size: a larger text size is a narrower page, shown wider.
use serde_json::{Value, json};
use wordcraft_doc::{InlineObject, StoryRef};
use wordcraft_engine::Session;

/// The reading column a host's screen shows, in points, at 100% text size.
pub const READ_COLUMN: f32 = 300.0;
/// A reading page's height over its width: pages follow one another as the host scrolls.
pub const READ_ASPECT: f32 = 1.6;
/// Most undo steps listed for the editor's undo history.
pub const MAX_UNDO_STEPS: usize = 20;

/// Runs a query; its requests for WordCraft's own app are dropped.
fn ask(session: &mut Session, id: &str, params: Value) -> Option<Value> {
    let answer = session.run(id, &params).ok();
    session.ui_requests.clear();
    answer
}

/// Sizes the reading view's page from its text size. Nothing outside the reading view.
pub(crate) fn size_reading_page(session: &mut Session) {
    if !session.view.read_mode {
        return;
    }
    let column = session.view.read_column_width.unwrap_or(READ_COLUMN);
    let width = column / session.view.read_zoom.clamp(0.75, 1.5);
    session.view.read_width = width;
    session.view.read_height = width * READ_ASPECT;
}

/// The reading view's paper: `sepia`, `inverse` or `none`.
pub(crate) fn read_page_color(session: &Session) -> String {
    serde_json::to_value(session.view.read_page_color).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_else(|| "none".into())
}

/// `body`, `header`, `footer`, `textBox` or another part's kind, from `document.inspect`'s parts.
fn story(session: &Session, document: &Value) -> Value {
    match session.sel.focus.story {
        StoryRef::Body => json!("body"),
        StoryRef::Part(id) => document["parts"]
            .as_array()
            .and_then(|parts| parts.iter().find(|p| p["id"].as_u64() == Some(u64::from(id))))
            .map(|p| p["kind"].clone())
            .unwrap_or_else(|| json!("part")),
    }
}

/// The picture, chart, diagram or shape the selection is exactly: one inline object.
fn object(session: &Session) -> Value {
    let (a, b) = (&session.sel.anchor, &session.sel.focus);
    if a.story != b.story || a.path != b.path || a.off.abs_diff(b.off) != 3 {
        return Value::Null;
    }
    let start = if a.off < b.off { a } else { b };
    let Some(object) = session.doc.para_at(start).and_then(|p| p.object_at(start.off)) else { return Value::Null };
    match object {
        InlineObject::Image { alt, .. } => json!({"kind": "picture", "alt": alt}),
        InlineObject::Graphic { graphic, alt, .. } => {
            if let Some(chart) = &graphic.chart {
                let chart = serde_json::to_value(&**chart).unwrap_or(Value::Null);
                json!({"kind": "chart", "alt": alt, "chart": {
                    "type": chart["type"], "title": chart["title"], "legend": chart["legend"], "dataLabels": chart["dataLabels"],
                    "categories": chart["categories"],
                    "series": chart["series"].as_array().map(|all| all.iter().map(|s| json!({"name": s["name"], "values": s["values"]})).collect::<Vec<_>>()),
                }})
            } else if let Some(diagram) = &graphic.smart_art {
                json!({"kind": "diagram", "alt": alt, "smartArt": serde_json::to_value(&**diagram).unwrap_or(Value::Null)})
            } else {
                json!({"kind": "graphic", "alt": alt})
            }
        }
        _ => json!({"kind": "shape"}),
    }
}

/// The content control the caret is in, or right beside (a tap at a control's first character
/// lands before its start mark, and choosing an item leaves the caret after its end mark):
/// `developer.control`'s answer, with `at`, a position inside it for the commands that fill it in.
fn control(session: &mut Session) -> Value {
    let focus = session.sel.focus.clone();
    let mut inside = vec![focus.clone()];
    inside.push(wordcraft_doc::Pos { off: focus.off + 3, ..focus.clone() });
    if focus.off >= 3 {
        inside.push(wordcraft_doc::Pos { off: focus.off - 3, ..focus.clone() });
    }
    for (index, at) in inside.into_iter().enumerate() {
        if session.doc.control_at(&at).is_none() {
            continue;
        }
        let Some(mut found) = ask(session, "developer.control", json!({"at": at})).filter(Value::is_object) else { continue };
        // Beside it only when the caret touches its start or end mark.
        let touches = match index {
            0 => true,
            1 => found["start"]["off"].as_u64() == Some(focus.off as u64),
            _ => found["end"]["off"].as_u64().is_some_and(|end| end == focus.off as u64 || end + 3 == focus.off as u64),
        };
        if touches {
            found["at"] = json!(at);
            return found;
        }
    }
    Value::Null
}

/// The `editor` object of `WD_INSPECT`. `document` is `document.inspect`'s answer.
pub(crate) fn context(session: &mut Session, document: &Value) -> Value {
    let view = ask(session, "view.state", json!({})).unwrap_or(Value::Null);
    let outline = if view["mode"] == "outline" { ask(session, "outline.state", json!({})).unwrap_or(Value::Null) } else { Value::Null };
    let control = control(session);
    let history = ask(session, "edit.undoHistory", json!({})).unwrap_or(Value::Null);
    let steps: Vec<Value> = history["undo"].as_array().map(|all| all.iter().take(MAX_UNDO_STEPS).cloned().collect()).unwrap_or_default();
    json!({
        "story": story(session, document),
        "view": {
            "mode": view["mode"],
            "readMode": view["readMode"],
            "outline": outline,
            "read": {
                "textSize": (session.view.read_zoom * 100.0).round(),
                "lineSpacing": session.view.read_line_spacing,
                "pageColor": read_page_color(session),
            },
        },
        "trackChanges": document["trackChanges"],
        "control": control,
        "object": object(session),
        "undoSteps": steps,
    })
}
