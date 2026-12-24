//! Checks an edit before the pinned engine runs it. The engine reads parameters leniently: a value it cannot use is
//! dropped and the command carries on with a default, or with whatever is selected. Nobody is told, so an assistant
//! that named the wrong thing believes its edit landed. Here such a value is an error that says what to send instead.

use crate::{Deck, Result};
use deckcraft_engine::model;
use serde_json::{Value, json};

impl Deck {
    /// Runs on the draft, before the engine. Returns the parameters to hand the engine.
    pub(crate) fn admit(&mut self, id: &str, params: &Value) -> Result<Value> {
        let mut params = params.clone();
        whole_numbers(&mut params)?;
        self.name_targets(id, &mut params)?;
        Ok(params)
    }

    /// `id` and `ids` name objects on the slide being edited. The engine skips ids it cannot find, and its text
    /// formatting commands never read them: they format the selection. So every named object must exist, and a
    /// command that only knows the selection gets the named objects selected first.
    fn name_targets(&mut self, id: &str, params: &mut Value) -> Result<()> {
        // In `slide.*` an `id` is a slide's.
        if id.starts_with("slide.") {
            return Ok(());
        }
        let object = |value: &Value| value.as_u64().and_then(|n| u32::try_from(n).ok());
        let mut ids = Vec::new();
        match params.get("ids") {
            None | Some(Value::Null) => {}
            Some(Value::Array(items)) => {
                for item in items {
                    ids.push(object(item).ok_or("`ids` is a list of object ids, the whole numbers the slide's inspection gives.")?);
                }
            }
            Some(_) => return Err("`ids` is a list of object ids, such as [12, 15].".into()),
        }
        let one = match params.get("id") {
            None | Some(Value::Null) => None,
            Some(value) => Some(object(value).ok_or("`id` is an object id, the whole number the slide's inspection gives.")?),
        };
        // The engine prefers `ids`; `id` alone is the same as a list of one.
        let named: Vec<u32> = if ids.is_empty() { one.into_iter().collect() } else { ids };
        if named.is_empty() {
            return Ok(());
        }
        let state = self.session.doc().map_err(|e| e.to_string())?;
        if let Some(missing) = named.iter().chain(one.iter()).find(|n| state.shape(model::ShapeId(**n)).is_none()) {
            return Err(format!("There is no object {missing} on this slide. Inspect the slide for the ids of its objects."));
        }
        if id.starts_with("format.") && id != "format.painterApply" || id == "insert.hyperlink" || id == "shape.setDefault" {
            self.session.execute("edit.select", &json!({"ids": named})).map_err(|e| e.to_string())?;
        } else if one.is_none() {
            if named.len() == 1 {
                params["id"] = json!(named[0]);
            } else if ["text.set", "text.edit", "arrange.reorder", "comment.add", "animation.painter"].contains(&id) || id.starts_with("table.") {
                return Err(format!("`{id}` changes one object at a time. Give `id`, not a list of `ids`."));
            }
        }
        Ok(())
    }
}

/// Parameters the engine reads as whole numbers. It drops a negative or fractional one, and a number written as text,
/// and then uses its default or the current slide. Times are in milliseconds.
const WHOLE: &[&str] = &[
    "index", "at", "rows", "cols", "row", "col", "count", "master", "slide", "duration", "delay", "trigger", "layout", "style", "start",
    "repeat", "from", "to", "trimStart", "trimEnd", "fadeIn", "fadeOut", "after",
];
/// The ones that are a number in every command that takes them.
const ALWAYS_NUMBERS: &[&str] = &["index", "at", "rows", "cols", "row", "col", "count", "master", "slide", "duration", "delay"];
const MILLISECONDS: &[&str] = &["duration", "delay", "trimStart", "trimEnd", "fadeIn", "fadeOut", "after"];

/// A host may write 3 as 3.0; the engine would not read that either, so it is rewritten.
fn whole_numbers(params: &mut Value) -> Result<()> {
    let Some(map) = params.as_object_mut() else { return Ok(()) };
    for (key, value) in map.iter_mut() {
        let key = key.as_str();
        match value {
            Value::Null => {}
            Value::Number(_) if WHOLE.contains(&key) => whole(key, value)?,
            // A table cell or a range of cells: `[row, column]`.
            Value::Array(_) if ["cell", "from", "to"].contains(&key) => cell(key, value)?,
            Value::Array(cells) if key == "cells" => cells.iter_mut().try_for_each(|pair| cell(key, pair))?,
            Value::Array(items) if key == "slides" => items.iter_mut().try_for_each(|item| whole(key, item))?,
            _ if key == "cell" => cell(key, value)?,
            _ if ALWAYS_NUMBERS.contains(&key) => return Err(format!("`{key}` must be a number.")),
            _ => {}
        }
    }
    Ok(())
}

fn whole(key: &str, value: &mut Value) -> Result<()> {
    if value.is_u64() {
        return Ok(());
    }
    match value.as_f64() {
        Some(n) if value.is_number() && n >= 0.0 && n.fract() == 0.0 && n <= 4_294_967_295.0 => {
            *value = json!(n as u64);
            Ok(())
        }
        _ if MILLISECONDS.contains(&key) => Err(format!("`{key}` must be a whole number of milliseconds, 0 or more.")),
        _ => Err(format!("`{key}` must be a whole number, 0 or more.")),
    }
}

fn cell(key: &str, value: &mut Value) -> Result<()> {
    match value.as_array_mut() {
        Some(pair) if pair.len() == 2 => pair.iter_mut().try_for_each(|n| whole(key, n)).ok(),
        _ => None,
    }
    .ok_or_else(|| format!("`{key}` must be a table cell written `[row, column]`, both counted from 0."))
}
