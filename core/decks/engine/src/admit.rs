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
