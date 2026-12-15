//! A rectangle of a sheet for a native grid: each cell's display text in the session locale,
//! its drawn style (see [`style`](crate::style)), the sizes of its rows and columns (see
//! [`layout`](crate::layout) for the units), merges and frozen panes.
use std::collections::{BTreeMap, HashSet};

use gridcraft_core::{CellRef, MAX_COLS, MAX_ROWS, RangeRef, Value};
use gridcraft_model::{Sheet, Workbook};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};

use crate::layout::{runs, sheet_at};
use crate::style::{StyleTable, visible_when_empty};
use crate::{Error, Result, locale::SheetLocale, numfmt};

/// Most cells one viewport call may cover (rows × columns).
pub const MAX_VIEWPORT_CELLS: u64 = 10_000;

/// Rows and columns are 0-based. `sheet` defaults to the active sheet.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ViewportRequest {
    pub sheet: Option<usize>,
    pub row: u32,
    pub col: u32,
    pub rows: u32,
    pub cols: u32,
}

/// The cells, styles, sizes, merges and frozen panes in the request's rectangle. Cells are the
/// ones with a value or a formula, and empty ones whose style draws a fill or a border, plus the
/// top-left cell of each merge that starts outside the rectangle and reaches into it; all of
/// them in row-major order (by row, then column), each once. Each merge is listed once, even when
/// a file lists it twice. Once the request is checked, `auto(sheet, first_row, last_row)` gives
/// the automatic heights of the rectangle's rows that have no stored size
/// ([`AutoRows::rows`](crate::autorows::AutoRows::rows)). It formats numbers with GridCraft's
/// number-format crate, so call it on a [`worker`](crate::worker) (as
/// [`SheetsWorkbook::viewport`](crate::SheetsWorkbook::viewport) does).
pub fn viewport(
    wb: &Workbook,
    request: &ViewportRequest,
    locale: &SheetLocale,
    auto: impl FnOnce(usize, u32, u32) -> BTreeMap<u32, f32>,
) -> Result<Json> {
    serde_json::to_value(view(wb, request, locale, auto)?).map_err(Error::engine)
}

/// [`viewport`] as JSON text, serialized straight from the cells (the bridge's path: no map per
/// cell).
pub fn viewport_bytes(
    wb: &Workbook,
    request: &ViewportRequest,
    locale: &SheetLocale,
    auto: impl FnOnce(usize, u32, u32) -> BTreeMap<u32, f32>,
) -> Result<Vec<u8>> {
    serde_json::to_vec(&view(wb, request, locale, auto)?).map_err(Error::engine)
}

/// One cell of a viewport (see `senko_sheets.h`).
#[derive(Serialize)]
struct ViewCell {
    r: u32,
    c: u32,
    text: String,
    kind: &'static str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    formula: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fill: Option<numfmt::Fill>,
    #[serde(skip_serializing_if = "Option::is_none")]
    style: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct View<'a> {
    sheet: usize,
    name: &'a str,
    cells: Vec<ViewCell>,
    styles: Json,
    row_heights: Vec<Json>,
    col_widths: Vec<Json>,
    merges: Vec<String>,
    frozen: Option<Json>,
}

fn view<'a>(
    wb: &'a Workbook,
    request: &ViewportRequest,
    locale: &SheetLocale,
    auto: impl FnOnce(usize, u32, u32) -> BTreeMap<u32, f32>,
) -> Result<View<'a>> {
    let (index, sheet) = sheet_at(wb, request.sheet)?;
    let area = area(request)?;
    let auto = auto(index, area.start.row, area.end.row);
    let mut styles = StyleTable::new(wb);
    let mut formats = numfmt::Formats::default();
    let mut cells: Vec<ViewCell> = area.iter().filter_map(|at| cell(wb, sheet, at, locale, &mut styles, &mut formats)).collect();
    // A file can list the same merge more than once (GridCraft's reader keeps every entry).
    let mut seen = HashSet::new();
    let merges: Vec<RangeRef> = sheet.merges.iter().filter(|m| m.intersects(&area) && seen.insert(**m)).copied().collect();
    // A merge cut by the rectangle draws its top-left cell across the part inside, so that cell
    // comes back too, even though it lies outside: once, however many merges start there.
    let mut anchors = HashSet::new();
    let mut outside = false;
    for m in &merges {
        if !area.contains(m.start)
            && anchors.insert(m.start)
            && let Some(anchor) = cell(wb, sheet, m.start, locale, &mut styles, &mut formats)
        {
            cells.push(anchor);
            outside = true;
        }
    }
    if outside {
        cells.sort_by_key(|c| (c.r, c.c));
    }
    let merges: Vec<String> = merges.iter().map(|m| m.a1()).collect();
    let frozen = sheet.freeze.map(|(rows, cols)| json!({"rows": rows, "cols": cols}));
    // At most 10,000 lines each, so never past the cap.
    let (rows, _) = runs(&sheet.rows, sheet.default_row_height, area.start.row, area.end.row, usize::MAX, &auto);
    let (cols, _) = runs(&sheet.cols, sheet.default_col_width, area.start.col, area.end.col, usize::MAX, &BTreeMap::new());
    Ok(View { sheet: index, name: &sheet.name, cells, styles: styles.into_json(), row_heights: rows, col_widths: cols, merges, frozen })
}

/// The request's rectangle, once its size and position are checked.
fn area(request: &ViewportRequest) -> Result<RangeRef> {
    if request.rows == 0 || request.cols == 0 || u64::from(request.rows) * u64::from(request.cols) > MAX_VIEWPORT_CELLS {
        return Err(Error::limit(format!("Ask for 1 to {MAX_VIEWPORT_CELLS} cells at a time.")));
    }
    let last_row = request.row.checked_add(request.rows - 1).filter(|r| *r < MAX_ROWS);
    let last_col = request.col.checked_add(request.cols - 1).filter(|c| *c < MAX_COLS);
    let (Some(last_row), Some(last_col)) = (last_row, last_col) else {
        return Err(Error::invalid("The viewport is outside the sheet."));
    };
    Ok(RangeRef::new(CellRef::new(request.row, request.col), CellRef::new(last_row, last_col)))
}

/// One cell's entry: its display text, kind and style, or `None` when it is empty and draws
/// nothing.
fn cell(
    wb: &Workbook,
    sheet: &Sheet,
    at: CellRef,
    locale: &SheetLocale,
    styles: &mut StyleTable,
    formats: &mut numfmt::Formats,
) -> Option<ViewCell> {
    let value = sheet.value(at);
    let formula = sheet.cell(at).is_some_and(|c| c.formula.is_some());
    let id = sheet.style_id(at);
    let style = wb.styles.get(id);
    if matches!(value, Value::Empty) && !formula {
        if !visible_when_empty(style, &wb.theme) {
            return None;
        }
        return Some(ViewCell {
            r: at.row,
            c: at.col,
            text: String::new(),
            kind: "empty",
            formula: false,
            color: None,
            fill: None,
            style: styles.index(id, &value),
        });
    }
    let shown = formats.format(&value, &style.num_fmt.0, wb.date_system, locale);
    let kind = match value {
        Value::Empty => "empty",
        Value::Number(_) => "number",
        Value::Text(_) => "text",
        Value::Bool(_) => "bool",
        Value::Error(_) => "error",
        Value::Array(_) => "array",
    };
    Some(ViewCell {
        r: at.row,
        c: at.col,
        text: shown.text,
        kind,
        formula,
        color: shown.color,
        fill: shown.fill,
        style: styles.index(id, &value),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    /// Review N2: a file that lists one merge several times gets one merge and one anchor back,
    /// and the cells stay row-major with the anchor first (N3).
    #[test]
    fn a_merge_listed_twice_comes_back_once() {
        let mut wb = Workbook::new();
        let sheet = Arc::make_mut(&mut wb.sheets[0]);
        sheet.set_cell(CellRef::new(0, 0), gridcraft_model::Cell::value(Value::text("Title")));
        sheet.set_cell(CellRef::new(4, 3), gridcraft_model::Cell::value(Value::Number(7.0)));
        let merge = RangeRef::parse("A1:B6").expect("range");
        sheet.merges = vec![merge, merge, merge];
        let request = ViewportRequest { sheet: Some(0), row: 4, col: 1, rows: 3, cols: 3 };
        let view = crate::worker::run(|| viewport(&wb, &request, &SheetLocale::en_us(), |_, _, _| BTreeMap::new())).expect("view");
        assert_eq!(view["merges"], json!(["A1:B6"]));
        let at: Vec<(u64, u64)> =
            view["cells"].as_array().expect("cells").iter().map(|c| (c["r"].as_u64().unwrap_or(0), c["c"].as_u64().unwrap_or(0))).collect();
        assert_eq!(at, [(0, 0), (4, 3)]);
    }
}
