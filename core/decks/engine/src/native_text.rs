//! Translate native UTF-16 selections and IME-completed text into DeckCraft scalar selections.
use crate::{Deck, Result, validate_params};
use deckcraft_engine::model::{ShapeId, ShapeKind};
use serde_json::{Value, json};
impl Deck {
    pub fn text_draft(&self, params: &Value) -> Result<Value> {
        let state = self.session.doc().map_err(|e| e.to_string())?;
        let id = params["id"]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(ShapeId)
            .or_else(|| state.selection.shapes.first().copied())
            .ok_or("Select a text object.")?;
        let shape = state.shape(id).ok_or("Text object no longer exists.")?;
        let body = if let Some(cell) = params["cell"].as_array() {
            let r = cell.first().and_then(Value::as_u64).ok_or("Select a row.")? as usize;
            let c = cell.get(1).and_then(Value::as_u64).ok_or("Select a column.")? as usize;
            match &shape.kind {
                ShapeKind::Table(table) => table.cell(r, c).ok_or("Cell no longer exists.")?.text.clone(),
                _ => return Err("Select a table.".into()),
            }
        } else {
            shape.text.clone().unwrap_or_default()
        };
        use deckcraft_engine::{
            Target,
            model::resolve::{self, Ctx},
        };
        let ctx = match state.selection.target {
            Target::Slides => state.doc.slides.get(state.selection.slide).and_then(|s| Ctx::for_slide(&state.doc, s)),
            Target::Master { master } => state.doc.masters.get(master).map(|m| Ctx::for_master(&state.doc, m)),
            Target::Layout { master, layout } => {
                state.doc.masters.get(master).and_then(|m| m.layouts.get(layout).map(|l| Ctx::for_layout(&state.doc, m, l)))
            }
        };
        let mut runs = Vec::new();
        for (index, p) in body.paragraphs.iter().enumerate() {
            if index > 0 {
                runs.push(json!({"text":"\n"}));
            }
            for r in &p.runs {
                let props = ctx.as_ref().map(|c| resolve::run(c, shape, p, &r.props)).unwrap_or(r.props.clone());
                let family = ctx.as_ref().map(|c| resolve::font_family(c, &props)).unwrap_or_default();
                let color = ctx.as_ref().map(|c| format!("#{}", resolve::text_color(c, &props).hex())).unwrap_or("#222222".into());
                runs.push(json!({"text":r.content(),"family":family,"size":props.size.unwrap_or(18.0),"bold":props.bold.unwrap_or(false),"italic":props.italic.unwrap_or(false),"underline":props.underline,"strike":props.strike,"color":color}));
            }
        }
        let chars: Vec<_> = body.text().chars().collect();
        let native_selection = state
            .selection
            .text
            .as_ref()
            .filter(|t| t.shape == id)
            .map(|t| {
                let a = scalar_index(&chars, t.anchor);
                let b = scalar_index(&chars, t.caret);
                let start: usize = chars.iter().take(a.min(b)).map(|c| c.len_utf16()).sum();
                let length: usize = chars.iter().skip(a.min(b)).take(a.abs_diff(b)).map(|c| c.len_utf16()).sum();
                [start, length]
            })
            .unwrap_or([0, 0]);
        Ok(json!({"shape":id,"text":body.text(),"body":body,"runs":runs,"nativeSelection":native_selection,"revision":self.revision()}))
    }
    pub fn native_text(&mut self, params: &Value, expected: u64) -> Result<()> {
        self.check_revision(expected)?;
        validate_params(params, 0)?;
        let id = params["shape"].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("Select a text object.")?;
        let old = params["oldText"].as_str().ok_or("Missing original text.")?;
        let new = params["newText"].as_str().ok_or("Missing edited text.")?;
        let body = {
            let state = self.session.doc().map_err(|e| e.to_string())?;
            let shape = state.shape(ShapeId(id)).ok_or("Text object no longer exists.")?;
            if let Some(cell) = params["cell"].as_array() {
                let r = cell.first().and_then(Value::as_u64).ok_or("Select a table row.")? as usize;
                let c = cell.get(1).and_then(Value::as_u64).ok_or("Select a table column.")? as usize;
                match &shape.kind {
                    ShapeKind::Table(table) => table.cell(r, c).ok_or("Cell no longer exists.")?.text.clone(),
                    _ => return Err("Select a table.".into()),
                }
            } else {
                shape.text.clone().unwrap_or_default()
            }
        };
        if body.text() != old {
            return Err("stale_revision: This text changed. Reopen the text editor.".into());
        }
        let mut draft = self.fork()?;
        let mut edit = json!({"id":id});
        if params.get("cell").is_some() {
            edit["cell"] = params["cell"].clone();
        }
        draft.session.execute("text.edit", &edit).map_err(|e| e.to_string())?;
        if old != new {
            let a: Vec<char> = old.chars().collect();
            let b: Vec<char> = new.chars().collect();
            let prefix = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
            let suffix = a[prefix..].iter().rev().zip(b[prefix..].iter().rev()).take_while(|(a, b)| a == b).count();
            let anchor = position(&a, prefix);
            let caret = position(&a, a.len() - suffix);
            draft.session.execute("text.select", &json!({"anchor":anchor,"caret":caret})).map_err(|e| e.to_string())?;
            let replacement: String = b[prefix..b.len() - suffix].iter().collect();
            draft.session.execute("text.insert", &json!({"text":replacement})).map_err(|e| e.to_string())?;
        }
        let selection = params["selection"].as_array().ok_or("Missing native text selection.")?;
        let start = selection.first().and_then(Value::as_u64).ok_or("Invalid text selection.")?;
        let length = selection.get(1).and_then(Value::as_u64).ok_or("Invalid text selection.")?;
        let chars: Vec<_> = new.chars().collect();
        let from = utf16_to_scalar(&chars, start);
        let to = utf16_to_scalar(&chars, start.saturating_add(length));
        draft
            .session
            .execute("text.select", &json!({"anchor":position(&chars,from),"caret":position(&chars,to)}))
            .map_err(|e| e.to_string())?;
        if let Some(format) = params.get("format") {
            let id = format["id"].as_str().ok_or("Choose text formatting.")?;
            let spec = deckcraft_engine::find_command(id).ok_or("Unknown text formatting.")?;
            if !id.starts_with("format.") || !spec.undoable {
                return Err("Choose a text formatting control.".into());
            }
            draft.session.execute(id, format.get("params").unwrap_or(&json!({}))).map_err(|e| e.to_string())?;
        }
        draft.validate_document()?;
        draft.coalesce_history(self)?;
        draft.revision = self.revision.checked_add(1).ok_or("Revision exhausted.")?;
        *self = draft;
        Ok(())
    }
}
fn position(chars: &[char], index: usize) -> [usize; 2] {
    let mut paragraph = 0;
    let mut offset = 0;
    for c in chars.iter().take(index) {
        if *c == '\n' {
            paragraph += 1;
            offset = 0
        } else {
            offset += 1
        }
    }
    [paragraph, offset]
}
fn utf16_to_scalar(chars: &[char], units: u64) -> usize {
    let mut consumed = 0;
    let mut count = 0;
    for c in chars {
        let next = consumed + c.len_utf16() as u64;
        if next > units {
            break;
        }
        consumed = next;
        count += 1;
    }
    count
}

fn scalar_index(chars: &[char], point: (usize, usize)) -> usize {
    let mut p = 0;
    let mut offset = 0;
    for (index, c) in chars.iter().enumerate() {
        if p == point.0 && offset == point.1 {
            return index;
        }
        if *c == '\n' {
            p += 1;
            offset = 0
        } else {
            offset += 1
        }
    }
    chars.len()
}
