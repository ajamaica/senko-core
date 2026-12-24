//! A sheet's geometry for a virtualized native grid: default sizes, the used range, frozen panes,
//! view settings, and the rows and columns that differ from the default, as runs. It reads the
//! sheet's row and column records, the cell store's first and last keys per row for the used
//! range, and the automatic heights of rows without a stored size, which
//! [`autorows`](crate::autorows) measures from the cells once per sheet version.
//!
//! # Units
//!
//! Sizes are in points (1/72 inch), as Excel shows them. GridCraft's model keeps them in 1/96
//! inch (it calls them points; its commands take that unit too), so a model size is multiplied
//! by 3/4. Row heights are stored in the file in points and come back exactly.
//!
//! Column widths are stored in the file in characters `w` of the workbook's Normal font,
//! padding included. GridCraft's reader converts them with Excel's own formula (ECMA-376
//! §18.3.1.13) at the Normal font's maximum digit width `d` in pixels (Senko patch 0012):
//!
//! ```text
//! pixels = trunc(((256 × w + trunc(128 / d)) / 256) × d)
//! points = pixels × 3/4
//! ```
//!
//! `d` is 7 for Calibri 11, Aptos Narrow 11 and Arial 10, Excel's value; for other faces and
//! sizes it is the face's digit advance at the font's pixel size, rounded (an estimate of what
//! Excel measures with the installed font). A sheet's default width is `defaultColWidth` through
//! the same formula (9.140625 characters are 64 pixels, 48 points, at `d` = 7), or else
//! `baseColWidth` `b` (8 by default) as `ceil((b × d + 2 × ceil(d / 4) + 1) / 8) × 8` pixels:
//! 64 pixels, 48 points, at `d` = 7.
use gridcraft_core::RangeRef;
use gridcraft_model::{LineInfo, Sheet, Workbook};
use serde::Deserialize;
use serde_json::{Value as Json, json};
use std::collections::BTreeMap;

use crate::{Error, Result};

/// Most runs a layout lists per axis. Past it the layout says `truncated` and the grid uses
/// the default size for the lines it doesn't list.
pub const MAX_RUNS: usize = 65_536;

/// `sheet` defaults to the active sheet.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LayoutRequest {
    pub sheet: Option<usize>,
}

/// A size in GridCraft's model unit (1/96 inch) as points, to 0.01 point.
pub fn points(model: f32) -> f64 {
    (f64::from(model) * 75.0).round() / 100.0
}

/// One run: `[start, count, size]`, with `true` appended for hidden lines. `size` is the size
/// in points the lines have when shown.
fn run(start: u32, count: u32, size: f64, hidden: bool) -> Json {
    if hidden { json!([start, count, size, true]) } else { json!([start, count, size]) }
}

/// The lines of one axis from `first` to `last` (inclusive) that differ from `default` (points),
/// as runs of equal size and visibility, at most `cap` of them. A line's size is its stored
/// size, else its automatic height in `auto` (rows; see [`autorows`](crate::autorows)), else the
/// default. Returns the runs and whether more were left out.
pub fn runs(
    lines: &BTreeMap<u32, LineInfo>,
    default: f32,
    first: u32,
    last: u32,
    cap: usize,
    auto: &BTreeMap<u32, f32>,
) -> (Vec<Json>, bool) {
    let default_pt = points(default);
    let mut out = Vec::new();
    // The open run: start, count, size in points, hidden.
    let mut open: Option<(u32, u32, f64, bool)> = None;
    let mut stored = lines.range(first..=last).peekable();
    let mut measured = auto.range(first..=last).peekable();
    loop {
        // The next line either map lists, with its stored record and its automatic height.
        let next_stored = stored.peek().map(|(i, _)| **i);
        let next_measured = measured.peek().map(|(i, _)| **i);
        let i = match (next_stored, next_measured) {
            (None, None) => break,
            (Some(s), Some(a)) => s.min(a),
            (Some(s), None) => s,
            (None, Some(a)) => a,
        };
        let info = if next_stored == Some(i) { stored.next().map(|(_, info)| info) } else { None };
        let auto_size = if next_measured == Some(i) { measured.next().map(|(_, h)| *h) } else { None };
        let hidden = info.is_some_and(|l| l.hidden);
        let size = points(info.and_then(|l| l.size).or(auto_size).unwrap_or(default));
        if !hidden && size == default_pt {
            continue;
        }
        if let Some((start, count, s, h)) = open.as_mut()
            && *start + *count == i
            && *s == size
            && *h == hidden
        {
            *count += 1;
            continue;
        }
        if let Some((start, count, s, h)) = open.take() {
            out.push(run(start, count, s, h));
            if out.len() == cap {
                return (out, true);
            }
        }
        open = Some((i, 1, size, hidden));
    }
    if let Some((start, count, s, h)) = open {
        out.push(run(start, count, s, h));
    }
    (out, false)
}

/// The workbook's default font, which styles leave out.
pub fn default_font(wb: &Workbook) -> Json {
    let font = &wb.styles.get(gridcraft_model::StyleId::DEFAULT).font;
    json!({"family": font.name, "size": f64::from(font.size)})
}

pub fn sheet_at(wb: &Workbook, sheet: Option<usize>) -> Result<(usize, &Sheet)> {
    let index = sheet.unwrap_or(wb.active_sheet());
    let found = wb.sheets.get(index).ok_or_else(|| Error::invalid(format!("There is no sheet {index}.")))?;
    Ok((index, found))
}

fn used(range: Option<RangeRef>) -> Json {
    match range {
        Some(r) => json!({
            "row": r.start.row,
            "col": r.start.col,
            "rows": r.end.row - r.start.row + 1,
            "cols": r.end.col - r.start.col + 1
        }),
        None => Json::Null,
    }
}

/// A sheet's layout. `auto` holds the automatic heights of the sheet's rows that have no stored
/// size ([`AutoRows::sheet`](crate::autorows::AutoRows::sheet)).
pub fn layout(wb: &Workbook, request: &LayoutRequest, auto: &BTreeMap<u32, f32>) -> Result<Json> {
    let (index, sheet) = sheet_at(wb, request.sheet)?;
    let (rows, rows_cut) = runs(&sheet.rows, sheet.default_row_height, 0, u32::MAX, MAX_RUNS, auto);
    let (cols, cols_cut) = runs(&sheet.cols, sheet.default_col_width, 0, u32::MAX, MAX_RUNS, &BTreeMap::new());
    let frozen = sheet.freeze.map(|(rows, cols)| json!({"rows": rows, "cols": cols}));
    let mut out = json!({
        "sheet": index,
        "name": sheet.name,
        "defaultRowHeight": points(sheet.default_row_height),
        "defaultColWidth": points(sheet.default_col_width),
        "font": default_font(wb),
        "used": used(sheet.used_range()),
        "frozen": frozen,
        "showGridlines": sheet.show_gridlines,
        "zoom": sheet.zoom,
        "rightToLeft": sheet.right_to_left,
        "rowHeights": rows,
        "colWidths": cols,
        "truncated": rows_cut || cols_cut,
    });
    if let Some(outline) = outline(sheet) {
        out["outline"] = outline;
    }
    Ok(out)
}

/// Deepest group level GridCraft keeps (its `outline::MAX_LEVEL`).
const MAX_OUTLINE_LEVEL: u8 = 7;

/// A sheet's outline (grouped rows and columns), or `None` when it has none: the deepest group
/// level on each axis (0 to 7; the level buttons go one further, to show everything) and where
/// the summary lines sit. The grids draw no outline symbols; the editors offer the levels.
fn outline(sheet: &Sheet) -> Option<Json> {
    let deepest = |lines: &BTreeMap<u32, LineInfo>| lines.values().map(|l| l.outline.min(MAX_OUTLINE_LEVEL)).max().unwrap_or(0);
    let (rows, cols) = (deepest(&sheet.rows), deepest(&sheet.cols));
    (rows > 0 || cols > 0)
        .then(|| json!({"rows": rows, "cols": cols, "summaryBelow": sheet.summary_below, "summaryRight": sheet.summary_right}))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(size: Option<f32>, hidden: bool) -> LineInfo {
        LineInfo { size, hidden, ..LineInfo::default() }
    }

    #[test]
    fn runs_join_equal_neighbours_and_skip_default_lines() {
        let lines: BTreeMap<u32, LineInfo> = [
            (0, line(Some(40.0), false)),
            (1, line(Some(40.0), false)),
            (2, line(None, true)),
            (3, line(Some(20.0), false)), // the default size: not a run
            (4, line(Some(40.0), false)), // not next to row 1's run
            (6, line(None, false)),       // outline or style only
        ]
        .into();
        let none = BTreeMap::new();
        let (all, cut) = runs(&lines, 20.0, 0, u32::MAX, 10, &none);
        assert_eq!((all, cut), (vec![json!([0, 2, 30.0]), json!([2, 1, 15.0, true]), json!([4, 1, 30.0])], false));
        assert_eq!(runs(&lines, 20.0, 1, 2, 10, &none).0, vec![json!([1, 1, 30.0]), json!([2, 1, 15.0, true])]);
        assert_eq!(runs(&lines, 20.0, 0, u32::MAX, 2, &none), (vec![json!([0, 2, 30.0]), json!([2, 1, 15.0, true])], true));
        assert!(!runs(&lines, 20.0, 0, u32::MAX, 3, &none).1, "exactly at the cap is not truncated");
    }

    /// Automatic heights fill rows without a stored size: a stored size wins, a hidden row keeps
    /// its measured size for when it is shown, and runs join across both kinds.
    #[test]
    fn automatic_heights_fill_rows_without_a_stored_size() {
        let lines: BTreeMap<u32, LineInfo> = [(1, line(Some(40.0), false)), (3, line(None, true)), (5, line(Some(20.0), false))].into();
        let auto: BTreeMap<u32, f32> = [(0, 40.0), (1, 60.0), (3, 60.0), (5, 60.0), (6, 30.0)].into();
        let (all, _) = runs(&lines, 20.0, 0, u32::MAX, 10, &auto);
        assert_eq!(all, vec![json!([0, 2, 30.0]), json!([3, 1, 45.0, true]), json!([6, 1, 22.5])]);
        assert_eq!(runs(&lines, 20.0, 6, 9, 10, &auto).0, vec![json!([6, 1, 22.5])]);
    }

    #[test]
    fn a_layout_names_the_outline_only_when_lines_are_grouped() {
        let mut wb = Workbook::new();
        let none = BTreeMap::new();
        let plain = layout(&wb, &LayoutRequest::default(), &none).expect("layout");
        assert!(plain.get("outline").is_none());
        let sheet = std::sync::Arc::make_mut(&mut wb.sheets[0]);
        sheet.rows.insert(1, LineInfo { outline: 2, ..LineInfo::default() });
        sheet.rows.insert(2, LineInfo { outline: 9, ..LineInfo::default() });
        sheet.summary_right = false;
        let grouped = layout(&wb, &LayoutRequest::default(), &none).expect("layout");
        assert_eq!(grouped["outline"], json!({"rows": 7, "cols": 0, "summaryBelow": true, "summaryRight": false}));
    }

    #[test]
    fn model_sizes_become_points() {
        assert_eq!((points(20.0), points(64.0), points(145.0), points(546.0)), (15.0, 48.0, 108.75, 409.5));
        // A row height read from the file comes back as it was written.
        assert_eq!(points((7.5f64 * 4.0 / 3.0) as f32), 7.5);
    }
}
