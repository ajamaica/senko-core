//! Checks an edit before the pinned engine runs it. The engine reads parameters leniently: a value it cannot use is
//! dropped and the command carries on with a default, or with whatever is selected. Nobody is told, so an assistant
//! that named the wrong thing believes its edit landed. Here such a value is an error that says what to send instead.

use crate::{Deck, Result};
use deckcraft_engine::model;
use serde_json::{Value, json};
use std::io::Cursor;

impl Deck {
    /// Runs on the draft, before the engine. Returns the parameters to hand the engine.
    pub(crate) fn admit(&mut self, id: &str, params: &Value) -> Result<Value> {
        let mut params = params.clone();
        // The theme fonts form sends both names; a blank one keeps the font the theme has.
        if id == "design.fonts"
            && let Some(map) = params.as_object_mut()
        {
            map.retain(|key, value| {
                !["major", "minor"].contains(&key.as_str()) || value.as_str().is_none_or(|name| !name.trim().is_empty())
            });
        }
        // The diagram's text form indents a sub-point with two spaces; the engine reads a tab a level.
        if id == "smartArt.setNodes"
            && let Some(lines) = params.get_mut("lines").and_then(Value::as_array_mut)
        {
            for line in lines.iter_mut() {
                if let Some(text) = line.as_str() {
                    let rest = text.trim_start_matches(' ');
                    let level = (text.len() - rest.len()) / 2;
                    *line = json!(format!("{}{rest}", "\t".repeat(level)));
                }
            }
        }
        whole_numbers(id, &mut params)?;
        choices(id, &mut params)?;
        self.name_targets(id, &mut params)?;
        colors(&params)?;
        self.transition_option(id, &mut params)?;
        self.in_range(id, &params)?;
        self.pictures(id, &params)?;
        // One cell of a table: formatting a selected table formats every cell, so the cell's text is selected instead.
        if formats_named_objects(id)
            && let Some(cell) = params.get("cell").filter(|cell| !cell.is_null())
        {
            let table = params.get("id").filter(|table| !table.is_null()).ok_or("`cell` goes with the `id` of one table.")?;
            self.session.execute("text.edit", &json!({"id": table, "cell": cell})).map_err(|e| e.to_string())?;
            self.session.execute("text.selectAll", &json!({})).map_err(|e| e.to_string())?;
        }
        if id == "show.setup" {
            self.show_range(&mut params)?;
        }
        Ok(params)
    }

    /// `id` and `ids` name objects on the slide being edited. The engine skips ids it cannot find, and its text
    /// formatting commands never read them: they format the selection. So every named object must exist, and a
    /// command that only knows the selection gets the named objects selected first.
    fn name_targets(&mut self, id: &str, params: &mut Value) -> Result<()> {
        // In `slide.*` an `id` is a slide's, and a design idea has a name for one.
        if id.starts_with("slide.") || id == "design.applyIdea" {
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
        if formats_named_objects(id) || ["format.painter", "insert.hyperlink", "shape.setDefault"].contains(&id) {
            self.session.execute("edit.select", &json!({"ids": named})).map_err(|e| e.to_string())?;
        } else if one.is_none() {
            if named.len() == 1 {
                params["id"] = json!(named[0]);
            } else if ["text.set", "text.edit", "arrange.reorder", "comment.add", "animation.painter"].contains(&id)
                || id.starts_with("table.")
            {
                return Err(format!("`{id}` changes one object at a time. Give `id`, not a list of `ids`."));
            }
        }
        Ok(())
    }

    /// The engine stores any bytes it is handed as a picture, and its picture and media commands quietly do nothing
    /// to an object of another kind. A caller that names such an object is told; for the selection the commands stay
    /// quiet, because the editor sends them from a form or a key for whatever is selected.
    fn pictures(&self, id: &str, params: &Value) -> Result<()> {
        let key = match id {
            "insert.picture" | "picture.change" | "smartArt.picture" => "data",
            "shape.fill" | "design.background" => "picture",
            _ => "",
        };
        let picture = |key: &str, name: Option<&Value>, data: &Value| -> Result<()> {
            let bytes =
                data.as_str().and_then(deckcraft_engine::cmd::base64_decode).ok_or(format!("`{key}` is the picture's bytes in base64."))?;
            let kind = deckcraft_engine::cmd::insert::content_type(name.and_then(Value::as_str).unwrap_or("media"), &bytes);
            let decoded = ["image/png", "image/jpeg", "image/gif", "image/webp", "image/bmp", "image/tiff"].contains(&kind);
            let readable =
                || image::ImageReader::new(Cursor::new(&bytes)).with_guessed_format().is_ok_and(|reader| reader.into_dimensions().is_ok());
            if !kind.starts_with("image/") || decoded && !readable() {
                return Err(format!(
                    "`{key}` is not a picture this presentation can show. Send a PNG, JPEG, GIF, WebP, BMP or TIFF file in base64."
                ));
            }
            Ok(())
        };
        if let Some(data) = params.get(key).filter(|data| !data.is_null()) {
            picture(key, params.get("name"), data)?;
        }
        // A photo album's pictures, each with its own bytes.
        if ["insert.photoAlbum", "insert.photoAlbumEdit"].contains(&id) {
            for item in params.get("pictures").and_then(Value::as_array).into_iter().flatten() {
                if let Some(data) = item.get("data").filter(|data| !data.is_null()) {
                    picture("pictures.data", item.get("name"), data)?;
                }
            }
        }
        let wanted = if id.starts_with("picture.") {
            "picture"
        } else if id == "media.options" || id == "media.posterFrame" {
            "media"
        } else {
            return Ok(());
        };
        let state = self.session.doc().map_err(|e| e.to_string())?;
        let named: Vec<u64> = match params.get("ids").and_then(Value::as_array).filter(|ids| !ids.is_empty()) {
            Some(ids) => ids.iter().filter_map(Value::as_u64).collect(),
            None => params.get("id").and_then(Value::as_u64).into_iter().collect(),
        };
        for shape in named.into_iter().filter_map(|shape| state.shape(model::ShapeId(shape as u32))) {
            let is = if wanted == "media" { matches!(shape.kind, model::ShapeKind::Media(_)) } else { shape.kind_name() == wanted };
            if !is {
                return Err(match wanted {
                    "media" => format!("Object {} is not a video or a sound.", shape.id.0),
                    _ => format!("Object {} is not a picture.", shape.id.0),
                });
            }
        }
        Ok(())
    }

    /// A transition's option is one of its own. The engine stores any word, which then goes into the file. A blank
    /// option is the engine's way back to the transition's own. Choosing another transition in the editor's form
    /// leaves the last one's option in the field, so `transition.set` gives the new transition its own in place of
    /// one that belongs to another; a word no transition has is refused.
    fn transition_option(&self, id: &str, params: &mut Value) -> Result<()> {
        if !["transition.set", "transition.options"].contains(&id) {
            return Ok(());
        }
        let Some(option) = params.get("option").filter(|option| !option.is_null()).cloned() else { return Ok(()) };
        let state = self.session.doc().map_err(|e| e.to_string())?;
        let index = params.get("index").and_then(Value::as_u64).map_or(state.selection.slide, |index| index as usize);
        let current = state.doc.slides.get(index).and_then(|slide| slide.transition.as_ref()).map(|transition| transition.kind.as_str());
        let kind = params.get("kind").and_then(Value::as_str).or(current);
        let known = kind.and_then(|kind| model::anim::TRANSITIONS.iter().find(|info| info.0.eq_ignore_ascii_case(kind)));
        let word = option.as_str();
        if known.zip(word).is_some_and(|(info, word)| info.4.contains(&word)) {
            return Ok(());
        }
        if word.is_some_and(|word| word.trim().is_empty()) {
            return Ok(());
        }
        if id == "transition.set" && word.is_some_and(|word| model::anim::TRANSITIONS.iter().any(|info| info.4.contains(&word))) {
            if let Some(params) = params.as_object_mut() {
                params.remove("option");
            }
            return Ok(());
        }
        match known {
            Some(info) if info.4.is_empty() => Err(format!("The {} transition has no options.", info.0)),
            Some(info) => Err(format!("The {} transition has no option {option}. Use one of: {}.", info.0, info.4.join(", "))),
            None if id == "transition.options" => Err("This slide has no transition yet. Set one with `transition.set`.".into()),
            None => Ok(()),
        }
    }

    /// `from` and `to` are the first and last slide of the show, counted from 1. The engine stores any pair, including
    /// one that holds no slide, so the show starts and ends at once; it ignores one given without the other; and only
    /// `all`, which its help does not list, goes back to every slide. The editor's form sends only the end a person
    /// changed, so one end alone keeps the other where it is: the range already set, else the first or last slide.
    fn show_range(&self, params: &mut Value) -> Result<()> {
        let doc = &self.session.doc().map_err(|e| e.to_string())?.doc;
        let slides = doc.slides.len() as u64;
        let (from, to) = (params.get("from").cloned(), params.get("to").cloned());
        let whole = |value: &Option<Value>| value.as_ref().and_then(Value::as_u64);
        match (&from, &to) {
            (None, None) => return Ok(()),
            (Some(Value::Null), Some(Value::Null) | None) | (None, Some(Value::Null)) => {
                params["all"] = json!(true);
                return Ok(());
            }
            (Some(_), None) if whole(&from).is_some() => params["to"] = json!(doc.show.range.map_or(slides, |range| u64::from(range.1))),
            (None, Some(_)) if whole(&to).is_some() => params["from"] = json!(doc.show.range.map_or(1, |range| u64::from(range.0))),
            _ => {}
        }
        let range = params["from"].as_u64().zip(params["to"].as_u64());
        if !range.is_some_and(|(from, to)| 1 <= from && from <= to && to <= slides) {
            return Err(format!(
                "`from` and `to` are the first and last slide to show, counted from 1, with `from` no later than `to`. This \
                 presentation has slides 1 to {slides}. `all: true` shows every slide."
            ));
        }
        Ok(())
    }

    /// The engine clamps an index that is past the end, or skips the edit and reports success. Either way the caller
    /// is told its edit landed when it did not, or it landed on another slide, row or column.
    fn in_range(&self, id: &str, params: &Value) -> Result<()> {
        let state = self.session.doc().map_err(|e| e.to_string())?;
        let doc = &state.doc;
        let count = |key: &str| params.get(key).and_then(Value::as_u64).and_then(|n| usize::try_from(n).ok());
        let slide = |index: usize| match doc.slides.len() {
            _ if index < doc.slides.len() => Ok(()),
            0 => Err("This presentation has no slides yet.".to_owned()),
            slides => Err(format!("There is no slide {index}. The slides are numbered 0 to {}.", slides - 1)),
        };
        if id.starts_with("slide.") || id.starts_with("transition.") || id == "animation.clear" || id == "design.background" {
            count("index").map_or(Ok(()), slide)?;
        }
        if id == "slide.move" {
            count("to").map_or(Ok(()), slide)?;
        }
        let listed =
            if id == "show.customShow" { params.get("slides") } else { params.get("indices").filter(|_| id == "slide.selectSlides") };
        for index in listed.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_u64) {
            slide(index as usize)?;
        }
        if id == "show.customShow"
            && params["delete"] == true
            && let Some(name) = params["name"].as_str()
            && !doc.custom_shows.iter().any(|show| show.name == name)
        {
            return Err(format!("There is no custom show named `{name}`."));
        }
        if id == "view.slideMaster" {
            let master = count("master");
            let layouts = match master {
                Some(index) => doc.masters.get(index).ok_or_else(|| format!("There is no slide master {index}."))?.layouts.len(),
                None => usize::MAX,
            };
            if let Some(layout) = count("layout").filter(|layout| *layout >= layouts) {
                return Err(format!(
                    "That slide master has no layout {layout}. Its layouts are numbered 0 to {}.",
                    layouts.saturating_sub(1)
                ));
            }
        }
        if id == "design.background" && count("style").is_some_and(|style| !(1..=12).contains(&style)) {
            return Err("`style` is one of the theme's backgrounds, 1 to 12.".into());
        }
        if id == "shape.quickStyle" && count("index").is_some_and(|index| index > 41) {
            return Err("`index` is one of the theme's quick styles, 0 to 41.".into());
        }
        if id == "insert.table" && (count("rows") == Some(0) || count("cols") == Some(0)) {
            return Err("A table needs at least one row and one column.".into());
        }
        if let Some(rect) = params.get("rect").filter(|rect| !rect.is_null())
            && !rect.as_array().is_some_and(|sides| sides.len() == 4 && sides.iter().all(|side| side.as_f64().is_some_and(f64::is_finite)))
        {
            return Err("`rect` is `[x, y, width, height]` in points.".into());
        }
        if ["comment.add", "comment.reply"].contains(&id)
            && params.get("text").and_then(Value::as_str).is_none_or(|text| text.trim().is_empty())
        {
            return Err("Write the comment in `text`.".into());
        }
        if let Some(trigger) = params.get("trigger").and_then(Value::as_u64).filter(|_| id.starts_with("animation."))
            && u32::try_from(trigger).ok().and_then(|trigger| state.shape(model::ShapeId(trigger))).is_none()
        {
            return Err(format!("There is no object {trigger} on this slide to start the animation from."));
        }
        // What the command will act on: the objects it names, else the selection.
        let named = |key: &str| params.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).map(model::ShapeId);
        let mut targets: Vec<model::ShapeId> = params
            .get("ids")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .map(|n| model::ShapeId(n as u32))
            .collect();
        if targets.is_empty() {
            targets = named("id").map_or_else(|| state.selection.shapes.clone(), |one| vec![one]);
        }
        let targets: Vec<&model::Shape> = targets.into_iter().filter_map(|target| state.shape(target)).collect();
        let names_objects = ["id", "ids"].iter().any(|key| params.get(*key).is_some_and(|named| !named.is_null()));
        if id == "arrange.ungroup" && names_objects && !targets.iter().any(|shape| matches!(shape.kind, model::ShapeKind::Group { .. })) {
            return Err("None of these objects is a group.".into());
        }
        if id == "shape.adjust"
            && let Some(index) = count("index")
        {
            for shape in &targets {
                let handles = match &shape.geom {
                    model::Geom::Preset { name, .. } => deckcraft_engine::geom::preset::info(name).map_or(0, |info| info.defaults.len()),
                    _ => 0,
                };
                if index >= handles {
                    return Err(match handles {
                        0 => format!("Object {} has no shape adjustments.", shape.id.0),
                        _ => format!("Object {} has no adjustment {index}. Its adjustments are numbered 0 to {}.", shape.id.0, handles - 1),
                    });
                }
            }
        }
        // A table edit names the table, or it is the one being edited.
        let table = named("id")
            .or_else(|| state.selection.text.as_ref().filter(|text| text.cell.is_some()).map(|text| text.shape))
            .or(state.selection.cells.map(|cells| cells.0))
            .or(state.selection.shapes.first().copied())
            .and_then(|table| state.shape(table))
            .and_then(|shape| if let model::ShapeKind::Table(table) = &shape.kind { Some(table) } else { None });
        if let Some(table) = table.filter(|_| ["table.", "text.", "format."].iter().any(|prefix| id.starts_with(prefix))) {
            let (rows, cols) = (table.rows.len(), table.cols.len());
            let size = format!("The table has {rows} rows and {cols} columns, both counted from 0");
            if let Some(row) = count("row").filter(|row| *row >= rows) {
                return Err(format!("{size}; there is no row {row}."));
            }
            if let Some(col) = count("col").filter(|col| *col >= cols) {
                return Err(format!("{size}; there is no column {col}."));
            }
            let pair = |cell: &Value| Some((cell.get(0)?.as_u64()? as usize, cell.get(1)?.as_u64()? as usize));
            // `table.drawLine` goes from one point of the slide to another.
            let single =
                ["cell", "from", "to"].iter().filter_map(|key| params.get(*key)).filter(|cell| cell.is_array() && id != "table.drawLine");
            let many = params.get("cells").and_then(Value::as_array).into_iter().flatten();
            if let Some((row, col)) = single.chain(many).filter_map(pair).find(|(row, col)| *row >= rows || *col >= cols) {
                return Err(format!("{size}; there is no cell [{row}, {col}]."));
            }
        }
        Ok(())
    }
}

/// The text formatting commands, which in the engine know only the selection. (`format.painterApply` reads `ids`,
/// `format.ruler` only reads, and `format.languageAll` is for every text of the presentation.)
pub(crate) fn formats_named_objects(id: &str) -> bool {
    id.starts_with("format.")
        && !["format.painterApply", "format.painter", "format.state", "format.ruler", "format.languageAll"].contains(&id)
}

/// Parameters the engine reads as whole numbers. It drops a negative or fractional one, and a number written as text,
/// and then uses its default or the current slide. Times are in milliseconds.
const WHOLE: &[&str] = &[
    "index",
    "at",
    "rows",
    "cols",
    "row",
    "col",
    "count",
    "master",
    "slide",
    "duration",
    "delay",
    "trigger",
    "layout",
    "style",
    "start",
    "repeat",
    "from",
    "to",
    "trimStart",
    "trimEnd",
    "fadeIn",
    "fadeOut",
    "after",
];
/// The ones that are a number in every command that takes them.
const ALWAYS_NUMBERS: &[&str] = &["index", "rows", "cols", "row", "col", "count", "master", "slide", "duration", "delay"];
const MILLISECONDS: &[&str] = &["duration", "delay", "trimStart", "trimEnd", "fadeIn", "fadeOut", "after"];

/// A host may write 3 as 3.0; the engine would not read that either, so it is rewritten.
fn whole_numbers(id: &str, params: &mut Value) -> Result<()> {
    let Some(map) = params.as_object_mut() else { return Ok(()) };
    for (key, value) in map.iter_mut() {
        let key = key.as_str();
        match value {
            Value::Null => {}
            Value::Number(_) if WHOLE.contains(&key) => whole(key, value)?,
            // A table cell or a range of cells: `[row, column]`.
            // `table.drawLine` goes from one point of the slide to another.
            Value::Array(_) if ["from", "to"].contains(&key) && id == "table.drawLine" => {}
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

const ALIGN: &[&str] =
    &["left", "center", "centre", "ctr", "right", "r", "justify", "just", "justifyLow", "justLow", "distributed", "dist"];
const CHART: &[&str] = &[
    "column",
    "bar",
    "clusteredBar",
    "line",
    "pie",
    "doughnut",
    "donut",
    "area",
    "scatter",
    "xy",
    "stackedColumn",
    "stackedBar",
    "stackedArea",
    "percentColumn",
    "percentBar",
    "lineMarkers",
    "lineWithMarkers",
    "stackedLine",
    "bubble",
    "radar",
    "filledRadar",
    "surface",
    "stock",
    "waterfall",
    "funnel",
    "histogram",
    "pareto",
    "treemap",
    "sunburst",
    "boxWhisker",
    "box",
    "combo",
];
const ANIMATION_CLASS: &[&str] = &["entrance", "emphasis", "emph", "exit", "motionPath", "motion", "path", "media"];
const ANIMATION_START: &[&str] = &["onClick", "withPrevious", "with", "afterPrevious", "after"];
const LINE_END: &[&str] = &["none", "triangle", "stealth", "diamond", "oval", "arrow"];
const GRADIENT: &[&str] = &["linear", "radial", "circle", "rectangular", "rect", "path", "shape"];
/// Every pattern a presentation file can name; the engine writes the name into the file as it is.
const PATTERN: &[&str] = &[
    "pct5",
    "pct10",
    "pct20",
    "pct25",
    "pct30",
    "pct40",
    "pct50",
    "pct60",
    "pct70",
    "pct75",
    "pct80",
    "pct90",
    "horz",
    "vert",
    "ltHorz",
    "ltVert",
    "dkHorz",
    "dkVert",
    "narHorz",
    "narVert",
    "dashHorz",
    "dashVert",
    "cross",
    "dnDiag",
    "upDiag",
    "ltDnDiag",
    "ltUpDiag",
    "dkDnDiag",
    "dkUpDiag",
    "wdDnDiag",
    "wdUpDiag",
    "dashDnDiag",
    "dashUpDiag",
    "diagCross",
    "smCheck",
    "lgCheck",
    "smGrid",
    "lgGrid",
    "dotGrid",
    "smConfetti",
    "lgConfetti",
    "horzBrick",
    "diagBrick",
    "solidDmnd",
    "openDmnd",
    "dotDmnd",
    "plaid",
    "sphere",
    "weave",
    "divot",
    "shingle",
    "wave",
    "trellis",
    "zigZag",
];

/// Every diagram layout; the engine draws a process for a word it does not know.
const SMART_ART: &[&str] = &[
    "list",
    "blockList",
    "hBulletList",
    "process",
    "chevron",
    "verticalProcess",
    "stepUp",
    "cycle",
    "blockCycle",
    "radial",
    "hierarchy",
    "pyramid",
    "invertedPyramid",
    "matrix",
    "titledMatrix",
    "pictureList",
    "pictureCaption",
    "pictureProcess",
    "pictureHList",
    "timeline",
    "venn",
    "target",
    "textCycle",
    "continuousCycle",
    "horizontalHierarchy",
    "gridMatrix",
    "gear",
    "funnel",
    "segmentedCycle",
    "multidirectionalCycle",
    "orgChart",
    "halfCircleOrgChart",
    "cycleMatrix",
    "segmentedPyramid",
    "pie",
    "nameTitleOrgChart",
    "verticalBoxList",
    "trapezoidList",
    "tableList",
    "accentProcess",
    "continuousBlockProcess",
    "bendingProcess",
    "linearVenn",
    "stackedVenn",
    "nestedTarget",
];

/// The words each command takes for a parameter: what the forms offer, plus the other spellings the engine reads.
/// Anything else the engine either turns into its default (left, top, column, entrance, on click) or writes into the
/// saved file as it is, where another presentation program rejects it.
const CHOICES: &[(&[&str], &str, &[&str])] = &[
    (&["format.align"], "align", ALIGN),
    (&["format.paragraph"], "align", &["left", "center", "right", "justify", "distributed"]),
    (&["format.anchor"], "anchor", &["top", "middle", "center", "ctr", "bottom", "b"]),
    (&["format.direction"], "dir", &["horizontal", "rotate90", "vert", "rotate270", "vert270", "stacked"]),
    (&["format.autofit"], "mode", &["none", "shrink", "resize", "shape"]),
    (&["format.case"], "mode", &["sentence", "lower", "upper", "title", "toggle"]),
    (&["format.caps"], "caps", &["none", "small", "all"]),
    (
        &["format.underline"],
        "style",
        &[
            "none",
            "words",
            "sng",
            "dbl",
            "heavy",
            "dotted",
            "dottedHeavy",
            "dash",
            "dashHeavy",
            "dashLong",
            "dashLongHeavy",
            "dotDash",
            "dotDashHeavy",
            "dotDotDash",
            "dotDotDashHeavy",
            "wavy",
            "wavyHeavy",
            "wavyDbl",
        ],
    ),
    (
        &["format.numbering"],
        "scheme",
        &[
            "arabicPeriod",
            "arabicParenR",
            "arabicParenBoth",
            "arabicPlain",
            "romanUcPeriod",
            "romanLcPeriod",
            "romanUcParenR",
            "romanLcParenR",
            "romanUcParenBoth",
            "romanLcParenBoth",
            "alphaUcPeriod",
            "alphaLcPeriod",
            "alphaUcParenR",
            "alphaLcParenR",
            "alphaUcParenBoth",
            "alphaLcParenBoth",
            "circleNumDbPlain",
            "circleNumWdBlackPlain",
            "circleNumWdWhitePlain",
        ],
    ),
    (&["shape.flip"], "axis", &["horizontal", "vertical"]),
    (
        &["shape.line"],
        "dash",
        &["solid", "dot", "dash", "lgDash", "dashDot", "lgDashDot", "lgDashDotDot", "sysDash", "sysDot", "sysDashDot", "sysDashDotDot"],
    ),
    (&["shape.line"], "head", LINE_END),
    (&["shape.line"], "tail", LINE_END),
    (&["shape.line"], "cap", &["flat", "round", "square"]),
    (&["shape.line"], "join", &["round", "bevel", "miter"]),
    (&["shape.fill", "design.background"], "pattern.preset", PATTERN),
    (&["shape.fill", "design.background"], "gradient.kind", GRADIENT),
    (&["shape.effects"], "shadow", &["none", "outer", "inner", "perspective", "bottom", "center"]),
    (&["shape.effects"], "reflection", &["none", "tight", "half", "full"]),
    (
        &["shape.effects"],
        "bevel",
        &[
            "none",
            "circle",
            "relaxedInset",
            "cross",
            "coolSlant",
            "angle",
            "softRound",
            "convex",
            "slope",
            "divot",
            "riblet",
            "hardEdge",
            "artDeco",
        ],
    ),
    (
        &["insert.actionButton"],
        "kind",
        &[
            "back",
            "previous",
            "forward",
            "next",
            "beginning",
            "end",
            "home",
            "information",
            "return",
            "movie",
            "document",
            "sound",
            "help",
            "custom",
        ],
    ),
    (&["insert.smartArt"], "kind", SMART_ART),
    (&["master.insertPlaceholder"], "kind", &["content", "text", "picture", "chart", "table", "media"]),
    (&["insert.chart", "chart.type"], "type", CHART),
    (&["chart.options"], "legend", &["b", "t", "l", "r", "tr"]),
    (&["animation.add", "animation.set"], "class", ANIMATION_CLASS),
    (&["animation.add", "animation.set", "animation.timing"], "start", ANIMATION_START),
    (&["animation.options"], "textBuild", &["asOne", "byParagraph", "byWord", "byLetter"]),
    (&["show.setup"], "type", &["speaker", "browsed", "kiosk"]),
    (&["design.slideSize"], "scale", &["ensureFit", "maximize", "none"]),
    (&["text.delete"], "dir", &["backward", "forward", "wordBackward", "wordForward"]),
];

/// Where a chart's legend goes, in the words people use for the engine's one-letter codes.
const LEGEND_WORDS: &[(&str, &str)] = &[("bottom", "b"), ("top", "t"), ("left", "l"), ("right", "r"), ("topRight", "tr")];

fn choices(id: &str, params: &mut Value) -> Result<()> {
    if id == "chart.options"
        && let Some(word) = params.get("legend").and_then(Value::as_str)
    {
        if word == "none" {
            params["legend"] = Value::Null;
        } else if let Some((_, code)) = LEGEND_WORDS.iter().find(|(name, _)| *name == word) {
            params["legend"] = json!(code);
        }
    }
    // `animation.list` names the classes its own way; the engine would read these two as an entrance.
    if let Some(class) = params.get("class").and_then(Value::as_str).filter(|_| id.starts_with("animation."))
        && let Some((_, known)) = [("entr", "entrance"), ("mediacall", "media")].iter().find(|(listed, _)| *listed == class)
    {
        params["class"] = json!(known);
    }
    for (commands, key, allowed) in CHOICES {
        if !commands.contains(&id) {
            continue;
        }
        let value = key.split('.').try_fold(&*params, |value, part| value.get(part));
        let Some(value) = value.filter(|value| !value.is_null()) else { continue };
        // The engine compares chart types without case, spaces, hyphens or underscores.
        let plain = |word: &str| word.to_ascii_lowercase().replace(['-', '_', ' '], "");
        let known = value.as_str().is_some_and(|word| {
            if *key == "type" && id != "show.setup" { allowed.iter().any(|a| plain(a) == plain(word)) } else { allowed.contains(&word) }
        });
        // A shadow may also be spelled out as an object, and that is not a choice.
        let spelled_out = *key == "shadow" && value.is_object();
        if !known && !spelled_out {
            let given = value.as_str().map_or_else(|| value.to_string(), |word| format!("`{word}`"));
            return Err(format!("`{id}` has no {key} {given}. Use one of: {}.", allowed.join(", ")));
        }
    }
    Ok(())
}

/// The engine treats a color it cannot read as no color given: the fill is cleared, or a default is used.
fn colors(params: &Value) -> Result<()> {
    let check = |name: &str, value: Option<&Value>| match value {
        None | Some(Value::Null) => Ok(()),
        Some(value) if is_color(value) => Ok(()),
        Some(value) => Err(format!(
            "`{name}` is not a color: {value}. Use #RRGGBB, a theme color such as accent1 or tx1, or a color name such as red."
        )),
    };
    check("color", params.get("color"))?;
    for (group, keys) in [("pattern", &["fg", "bg"][..]), ("shadow", &["color"]), ("glow", &["color"])] {
        for key in keys {
            check(&format!("{group}.{key}"), params.get(group).and_then(|group| group.get(key)))?;
        }
    }
    if let Some(gradient) = params.get("gradient").filter(|gradient| !gradient.is_null()) {
        let stops = gradient.get("stops").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
        let good = |stop: &Value| stop.get(0).and_then(Value::as_f64).is_some_and(f64::is_finite) && stop.get(1).is_some_and(is_color);
        if stops.len() < 2 || !stops.iter().all(good) {
            return Err(
                "`gradient.stops` is two or more `[position from 0 to 1, color]` pairs, such as [[0, \"#C26742\"], [1, \"accent2\"]]."
                    .into(),
            );
        }
    }
    Ok(())
}

fn is_color(value: &Value) -> bool {
    let hex = |text: &str| model::Rgba::from_hex(text).is_some();
    let theme = |text: &str| model::SchemeSlot::from_xml(text).is_some();
    match value {
        Value::String(text) => theme(text) || hex(text) || deckcraft_color::preset(text).is_some(),
        Value::Object(parts) => match parts.get("scheme") {
            Some(scheme) => scheme.as_str().is_some_and(theme),
            None => parts.get("rgb").and_then(Value::as_str).is_some_and(hex),
        },
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every value a form offers for a checked parameter is one the check lets through.
    #[test]
    fn every_choice_the_forms_offer_is_admitted() {
        let catalog: Value = serde_json::from_str(include_str!("../controls.json")).unwrap();
        let mut offered = 0;
        for control in catalog["controls"].as_array().unwrap() {
            let id = control["id"].as_str().unwrap();
            for field in control["fields"].as_array().unwrap() {
                let (Some(key), Some(options)) = (field["key"].as_str(), field["options"].as_array()) else { continue };
                for option in options {
                    let mut params = json!({});
                    let mut slot = &mut params;
                    for part in key.split('.') {
                        slot = &mut slot[part];
                    }
                    *slot = option.clone();
                    choices(id, &mut params).unwrap_or_else(|error| panic!("{id} {key} {option}: {error}"));
                    offered += 1;
                }
            }
        }
        assert!(offered > 200, "{offered}");
    }

    #[test]
    fn every_diagram_layout_the_engine_draws_is_admitted() {
        let layouts: Vec<&str> = deckcraft_engine::cmd::smartart::LAYOUTS.iter().map(|layout| layout.0).collect();
        assert_eq!(layouts, SMART_ART);
    }

    #[test]
    fn every_checked_choice_belongs_to_a_command() {
        for (commands, _, _) in CHOICES {
            for id in *commands {
                assert!(deckcraft_engine::find_command(id).is_some(), "{id}");
            }
        }
    }
}
