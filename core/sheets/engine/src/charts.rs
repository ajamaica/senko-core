//! Charts for the native grid: each sheet's chart list (the `charts` of `SS_LAYOUT`) and
//! `SS_CHART_RENDER`, a chart laid out by `gridcraft-chart` into a display list the hosts draw
//! with their own 2-D APIs. The contract the hosts implement is in `senko_sheets.h` and
//! `src/shared/sheets/editing-commands.md` ("Charts"); this module is its reference.
//!
//! # Bounds
//!
//! Every bound applies before GridCraft does the work it bounds:
//!
//! - Before the series are read ([`MAX_SERIES`], [`MAX_SOURCE_CELLS`]): at most 255 series, and
//!   each series reference is cut to the sheet's used range, then to its share of 100,000 cells
//!   (a whole-column reference reads only the rows that hold data). A series formula that isn't
//!   a reference, a union of references, a defined name for one, or a literal is not evaluated
//!   (the series is empty, `source`). A literal is checked by parsing it: a number, a string, a
//!   boolean or an error, or an array of those (`{1,2;3,4}`, as GridCraft turns a file's
//!   `numLit` and `strLit` point lists into one). A formula that only starts like one
//!   (`{1}*SEQUENCE(10000000)`, or a point value in a `numLit` list that holds a formula) is not
//!   a literal.
//! - Before the layout ([`MAX_POINTS`]): when the series hold more than 10,000 points together,
//!   every series and the categories keep every k-th point, k the same for all.
//! - After the layout, as backstops: at most [`MAX_ITEMS`] items and [`MAX_OUTPUT_BYTES`] of
//!   items. With the bounds above GridCraft draws about one item per point, so they don't trip
//!   on charts the first two let through.
//!
//! Whatever was cut, the answer says `truncated: true` and lists the bounds in `capped`
//! (`series`, `cells`, `source`, `points`, `items`, `bytes`).
//!
//! # Text
//!
//! Both hosts draw chart text in the platform's system sans (SF on iOS, Roboto on Android), by
//! role and weight, never in the workbook's fonts, so the two platforms agree. The layout (title,
//! legend, axes, labels) is GridCraft's, measured with Senko's per-face character widths (the
//! same approximation as the row heights) for [`TEXT_FACE`], a sans close to both system fonts.
//! Each text run carries that measure: `left` and `width` (the run's box, unrotated), `baseline`
//! (with an ascent of 0.8 and a descent of 0.2 of the size) and `textAnchor` (`start`, `middle`
//! or `end`: where the drawn run sits in its box), so both hosts place it the same whatever their
//! fonts measure. The font's `family` is always `system`. See `senko_sheets.h` for the host's
//! rules.
//!
//! # Colours
//!
//! A series colour the file sets is kept; the rest are GridCraft's defaults: the theme's accent
//! colours for series, and its greys for the chart's background, gridlines, axes and text. With
//! `appearance: dark` those greys become dark-mode ones (a dark background, light text); series
//! colours, text drawn on a series' colour and white marks drawn on a box (a box plot's median and
//! mean) are the same in both. A series colour equal to one of those greys is moved by one unit
//! of blue, so a default is never mistaken for a file's colour.
use std::collections::HashMap;

use gridcraft_chart::{ChartData, HAlign, LegendPos, Measure, Prim, Rgba, Swatch, VAlign};
use gridcraft_core::{CellRef, RangeRef, Value};
use gridcraft_formula::{Expr, RefKind, SheetSel};
use gridcraft_model::{Anchor, AnchorMode, Chart, ChartKind, DefinedName, Sheet, Workbook};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::layout::{points, sheet_at};
use crate::policy::{EditAs, Placement, SkippedChart};
use crate::{Error, Result, autorows};

/// Largest chart side, in points.
pub const MAX_SIDE: f64 = 4096.0;
/// Largest `scale`: device pixels per point, the device's scale times the sheet's zoom.
pub const MAX_SCALE: f64 = 16.0;
/// Most series read (Excel's own limit).
pub const MAX_SERIES: usize = 255;
/// Most cells all of a chart's series references read together.
pub const MAX_SOURCE_CELLS: u64 = 100_000;
/// Most points drawn, all series together.
pub const MAX_POINTS: usize = 10_000;
/// Most items in one display list.
pub const MAX_ITEMS: usize = 50_000;
/// Most bytes of items in one display list.
pub const MAX_OUTPUT_BYTES: usize = 4 << 20;
/// Cells a series name reads at most (GridCraft joins the first eight texts).
const MAX_NAME_CELLS: u64 = 64;
/// GridCraft's model unit (1/96 inch) per EMU.
const EMU_PER_PX: f64 = 9525.0;
/// The prefix of the hidden defined names that keep the place of the charts GridCraft skipped
/// (see [`Tracked`]). Saves leave them out.
pub const TRACKING_PREFIX: &str = "_SenkoSkippedChart";

/// `SS_CHART_RENDER`'s request. `sheet` defaults to the active sheet; `chart` is an id from the
/// sheet's chart list; `width` and `height` are points; `scale` is device pixels per point
/// (1 to 16, default 1), which sets the thinnest stroke: one device pixel.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderRequest {
    pub sheet: Option<usize>,
    pub chart: u32,
    pub width: f64,
    pub height: f64,
    pub scale: Option<f64>,
    pub appearance: Option<String>,
}

/// A chart kind's name in the chart list and display list: GridCraft's kind, lower camel case.
pub fn kind_name(kind: ChartKind) -> &'static str {
    use ChartKind::*;
    match kind {
        ColumnClustered => "columnClustered",
        ColumnStacked => "columnStacked",
        ColumnStacked100 => "columnStacked100",
        BarClustered => "barClustered",
        BarStacked => "barStacked",
        BarStacked100 => "barStacked100",
        Line => "line",
        LineMarkers => "lineMarkers",
        LineStacked => "lineStacked",
        LineStacked100 => "lineStacked100",
        LineStacked100Markers => "lineStacked100Markers",
        Pie => "pie",
        Doughnut => "doughnut",
        Area => "area",
        AreaStacked => "areaStacked",
        AreaStacked100 => "areaStacked100",
        Scatter => "scatter",
        ScatterLines => "scatterLines",
        Bubble => "bubble",
        Radar => "radar",
        Histogram => "histogram",
        Waterfall => "waterfall",
        Funnel => "funnel",
        Treemap => "treemap",
        Sunburst => "sunburst",
        BoxWhisker => "boxWhisker",
        Stock => "stock",
        Combo => "combo",
    }
}

fn mode_name(mode: AnchorMode) -> &'static str {
    match mode {
        AnchorMode::MoveAndSize => "moveAndSize",
        AnchorMode::MoveOnly => "moveOnly",
        AnchorMode::Absolute => "absolute",
    }
}

/// An anchor in points: the top-left cell, the offsets into it, the size, how it follows its
/// cells, and the cells it covers (`range`, from the sheet's stored sizes: the last cell is the
/// one holding the chart's bottom-right corner, not one it only touches).
fn anchor_json(sheet: &Sheet, a: &Anchor) -> Json {
    let (w, h) = (f64::from(a.width.max(0.0)), f64::from(a.height.max(0.0)));
    let inside = |size: f64| if size > 0.01 { size - 0.01 } else { 0.0 };
    let x2 = sheet.col_left(a.cell.col) + f64::from(a.dx) + inside(w);
    let y2 = sheet.row_top(a.cell.row) + f64::from(a.dy) + inside(h);
    let to = CellRef::new(sheet.row_at(y2).max(a.cell.row), sheet.col_at(x2).max(a.cell.col));
    json!({
        "row": a.cell.row,
        "col": a.cell.col,
        "dx": points(a.dx),
        "dy": points(a.dy),
        "width": points(a.width.max(0.0)),
        "height": points(a.height.max(0.0)),
        "mode": mode_name(a.mode),
        "range": RangeRef::new(a.cell, to).a1(),
    })
}

// ---------------------------------------------------------------- charts GridCraft skipped

/// A chart GridCraft's reader skipped, kept in its place by a hidden defined name for its
/// top-left cell (`_SenkoSkippedChartN`): GridCraft moves the name with row and column inserts and
/// deletes, sheet renames, moves and undo, and a deleted sheet makes it `#REF!` (the entry goes
/// away). Saves leave the names out ([`strip_tracking`]).
#[derive(Clone, Debug)]
pub struct Tracked {
    pub name: String,
    pub plot: String,
    pub part: String,
    pub dx: f32,
    pub dy: f32,
    pub width: f32,
    pub height: f32,
    pub mode: AnchorMode,
}

/// A skipped chart's anchor, read as GridCraft's `read_anchor` reads one.
fn skipped_anchor(sheet: &Sheet, placement: &Placement) -> Anchor {
    let px = |emu: i64| (emu as f64 / EMU_PER_PX).clamp(-1e7, 1e7) as f32;
    let cell = |col: i64, row: i64| {
        CellRef::new(
            row.clamp(0, i64::from(gridcraft_core::MAX_ROWS) - 1) as u32,
            col.clamp(0, i64::from(gridcraft_core::MAX_COLS) - 1) as u32,
        )
    };
    match *placement {
        Placement::TwoCell { from, to, edit_as } => {
            let (start, end) = (cell(from.col, from.row), cell(to.col, to.row));
            let (dx, dy) = (px(from.col_off).max(0.0), px(from.row_off).max(0.0));
            let x1 = sheet.col_left(start.col) + f64::from(dx);
            let y1 = sheet.row_top(start.row) + f64::from(dy);
            let x2 = sheet.col_left(end.col) + f64::from(px(to.col_off).max(0.0));
            let y2 = sheet.row_top(end.row) + f64::from(px(to.row_off).max(0.0));
            let mode = match edit_as {
                EditAs::MoveAndSize => AnchorMode::MoveAndSize,
                EditAs::MoveOnly => AnchorMode::MoveOnly,
                EditAs::Absolute => AnchorMode::Absolute,
            };
            Anchor { cell: start, dx, dy, width: (x2 - x1).max(0.0) as f32, height: (y2 - y1).max(0.0) as f32, mode }
        }
        Placement::OneCell { from, cx, cy } => Anchor {
            cell: cell(from.col, from.row),
            dx: px(from.col_off).max(0.0),
            dy: px(from.row_off).max(0.0),
            width: px(cx).max(0.0),
            height: px(cy).max(0.0),
            mode: AnchorMode::MoveOnly,
        },
        Placement::Absolute { x, y, cx, cy } => {
            let (x, y) = (f64::from(px(x).max(0.0)), f64::from(px(y).max(0.0)));
            let (col, row) = (sheet.col_at(x), sheet.row_at(y));
            Anchor {
                cell: CellRef::new(row, col),
                dx: (x - sheet.col_left(col)).max(0.0) as f32,
                dy: (y - sheet.row_top(row)).max(0.0) as f32,
                width: px(cx).max(0.0),
                height: px(cy).max(0.0),
                mode: AnchorMode::Absolute,
            }
        }
    }
}

fn quote_sheet(name: &str) -> String {
    format!("'{}'", name.replace('\'', "''"))
}

/// Adds a hidden name for each skipped chart on a sheet of `wb` (opened from the file) and
/// returns what tracks them. Charts on sheets GridCraft didn't read are left out.
pub fn track_skipped(wb: &mut Workbook, skipped: &[SkippedChart]) -> Vec<Tracked> {
    let mut out = Vec::new();
    for (i, chart) in skipped.iter().enumerate() {
        let Some(sheet) = wb.sheets.iter().find(|s| s.name == chart.sheet) else { continue };
        let anchor = skipped_anchor(sheet, &chart.placement);
        let mut n = i + 1;
        let name = loop {
            let candidate = format!("{TRACKING_PREFIX}{n}");
            if !wb.names.iter().any(|d| d.name.eq_ignore_ascii_case(&candidate)) {
                break candidate;
            }
            n += 1000;
        };
        let a1 = anchor.cell.a1();
        let digits = a1.find(|c: char| c.is_ascii_digit()).unwrap_or(a1.len());
        let formula = format!("{}!${}${}", quote_sheet(&sheet.name), &a1[..digits], &a1[digits..]);
        wb.names.push(DefinedName { name: name.clone(), scope: None, formula, comment: String::new(), hidden: true });
        out.push(Tracked {
            name,
            plot: chart.plot.clone(),
            part: chart.part.clone(),
            dx: anchor.dx,
            dy: anchor.dy,
            width: anchor.width,
            height: anchor.height,
            mode: anchor.mode,
        });
    }
    out
}

/// Whether a defined name is one of Senko's skipped-chart trackers.
pub fn is_tracking(name: &DefinedName) -> bool {
    name.hidden && name.name.starts_with(TRACKING_PREFIX)
}

/// A workbook as it is saved: without the skipped-chart trackers.
pub fn strip_tracking(wb: &mut Workbook) {
    wb.names.retain(|n| !is_tracking(n));
}

/// Where a tracker's name points now: the sheet's name and the cell, or `None` once its sheet is
/// gone.
fn tracked_place(wb: &Workbook, name: &str) -> Option<(String, CellRef)> {
    let defined = wb.names.iter().find(|n| n.name == name && is_tracking(n))?;
    match &gridcraft_formula::parse(&defined.formula).ok()? {
        Expr::Ref(r) => match (&r.sheet, &r.kind) {
            (SheetSel::Named(sheet), RefKind::Cell(a)) => Some((sheet.clone(), CellRef::new(a.row, a.col))),
            _ => None,
        },
        _ => None,
    }
}

/// Why Senko can't draw a skipped chart, in English, from its plot type. Hosts localize from
/// `type`; this is the fallback.
fn unsupported_reason(plot: &str) -> String {
    let what = match plot {
        "surface" | "surface3D" => "surface charts".to_string(),
        "regionMap" => "map charts".to_string(),
        "" => "this kind of chart".to_string(),
        other => format!("{other} charts"),
    };
    format!("GridCraft doesn't model {what}, so this chart can't be shown, and saving the workbook removes it.")
}

// ---------------------------------------------------------------- the chart list

/// The title GridCraft draws: the chart's own, else the only series' name (`auto`).
fn shown_title(wb: &Workbook, index: usize, chart: &Chart) -> Option<(String, bool)> {
    if let Some(t) = chart.title.as_deref() {
        let t = t.trim();
        return (!t.is_empty()).then(|| (t.to_string(), false));
    }
    if chart.series.len() != 1 {
        return None;
    }
    let name = match chart.series[0].name.as_deref().map(str::trim) {
        Some(t) if t.starts_with('"') && t.ends_with('"') && t.len() >= 2 => t[1..t.len() - 1].replace("\"\"", "\""),
        Some(t) if t.starts_with('=') || (t.contains('!') && reference(wb, index, t).is_some()) => {
            let clipped = clip(wb, index, t, MAX_NAME_CELLS, &mut Vec::new());
            let values = evaluate_list(wb, index, &clipped);
            values.iter().map(value_text).filter(|s| !s.is_empty()).take(8).collect::<Vec<_>>().join(" ")
        }
        Some(t) => t.to_string(),
        None => String::new(),
    };
    let name = if name.is_empty() { "Series1".to_string() } else { name };
    Some((name, true))
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Empty => String::new(),
        Value::Number(n) => gridcraft_core::number_to_text(*n),
        Value::Text(t) => t.to_string(),
        Value::Bool(b) => if *b { "TRUE" } else { "FALSE" }.into(),
        Value::Error(e) => e.as_str().into(),
        Value::Array(a) => a.get(0, 0).map(value_text).unwrap_or_default(),
    }
}

fn evaluate_list(wb: &Workbook, index: usize, formula: &str) -> Vec<Value> {
    if formula.trim().is_empty() {
        return Vec::new();
    }
    match gridcraft_calc::evaluate(wb, index, CellRef::default(), formula.trim()) {
        Value::Array(a) => a.iter().take(MAX_NAME_CELLS as usize).cloned().collect(),
        v => vec![v],
    }
}

/// The modelled charts of a sheet, in drawing order: `{id, kind, title?, autoTitle?, series,
/// pivot?, anchor}`.
pub fn modelled(wb: &Workbook, index: usize) -> Vec<Json> {
    let Some(sheet) = wb.sheets.get(index) else { return Vec::new() };
    sheet
        .charts
        .iter()
        .map(|chart| {
            let mut item = json!({
                "id": chart.id,
                "kind": kind_name(chart.kind),
                "series": chart.series.len(),
                "anchor": anchor_json(sheet, &chart.anchor),
            });
            if let Some((title, auto)) = shown_title(wb, index, chart) {
                item["title"] = json!(title);
                if auto {
                    item["autoTitle"] = json!(true);
                }
            }
            if let Some(pivot) = &chart.pivot {
                item["pivot"] = json!(pivot);
            }
            item
        })
        .collect()
}

/// The charts GridCraft skipped on a sheet, where their trackers point now:
/// `{kind: "unsupported", type, reason, part, anchor}` (no id: they can't be rendered).
pub fn unsupported(wb: &Workbook, index: usize, tracked: &[Tracked]) -> Vec<Json> {
    let Some(sheet) = wb.sheets.get(index) else { return Vec::new() };
    tracked
        .iter()
        .filter_map(|t| {
            let (on, cell) = tracked_place(wb, &t.name)?;
            (on == sheet.name).then(|| {
                let anchor = Anchor { cell, dx: t.dx, dy: t.dy, width: t.width, height: t.height, mode: t.mode };
                json!({
                    "kind": "unsupported",
                    "type": t.plot,
                    "reason": unsupported_reason(&t.plot),
                    "part": t.part,
                    "anchor": anchor_json(sheet, &anchor),
                })
            })
        })
        .collect()
}

/// The chart lists of the current workbook, kept per sheet until the workbook changes.
#[derive(Default)]
pub struct ListCache {
    of: Option<std::sync::Arc<Workbook>>,
    sheets: HashMap<usize, Vec<Json>>,
}

impl ListCache {
    /// A sheet's modelled charts, measured once per workbook version.
    pub fn modelled(&mut self, wb: &std::sync::Arc<Workbook>, index: usize) -> Vec<Json> {
        if !self.of.as_ref().is_some_and(|of| std::sync::Arc::ptr_eq(of, wb)) {
            self.of = Some(wb.clone());
            self.sheets.clear();
        }
        self.sheets.entry(index).or_insert_with(|| modelled(wb, index)).clone()
    }
}

// ---------------------------------------------------------------- bounding the work

/// GridCraft's `resolve::parse_ref`: a sheet (the chart's when unnamed) and a range.
fn reference(wb: &Workbook, index: usize, formula: &str) -> Option<(usize, RangeRef)> {
    let f = formula.trim().trim_start_matches('=').trim();
    let (sheet, addr) = match f.rfind('!') {
        Some(i) => {
            let name = f.get(..i)?.trim();
            let name = name
                .strip_prefix('\'')
                .and_then(|n| n.strip_suffix('\''))
                .map(|n| n.replace("''", "'"))
                .unwrap_or_else(|| name.to_string());
            (wb.sheet_index(&name)?, f.get(i + 1..)?)
        }
        None => (index, f),
    };
    Some((sheet, RangeRef::parse(addr.trim())?))
}

/// GridCraft's `resolve::union_parts`: the parts of `(A1:A3,A5)`.
fn union_parts(f: &str) -> Option<Vec<&str>> {
    let inner = f.strip_prefix('(')?.strip_suffix(')')?;
    let mut parts = Vec::new();
    let (mut depth, mut quoted, mut start) = (0i32, false, 0usize);
    for (i, c) in inner.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                parts.push(inner.get(start..i)?);
                start = i + 1;
            }
            _ => {}
        }
        if depth < 0 {
            return None;
        }
    }
    parts.push(inner.get(start..)?);
    (parts.len() > 1).then_some(parts)
}

fn note(capped: &mut Vec<&'static str>, what: &'static str) {
    if !capped.contains(&what) {
        capped.push(what);
    }
}

/// A range cut to the sheet's used range (its end only, so series that start together stay
/// aligned) and then to `budget` cells.
fn clip_range(sheet: &Sheet, r: RangeRef, budget: u64, capped: &mut Vec<&'static str>) -> RangeRef {
    let end = match sheet.used_range() {
        Some(used) => CellRef::new(r.end.row.min(used.end.row).max(r.start.row), r.end.col.min(used.end.col).max(r.start.col)),
        None => r.start,
    };
    let (rows, cols) = (u64::from(end.row - r.start.row) + 1, u64::from(end.col - r.start.col) + 1);
    if rows * cols <= budget.max(1) {
        return RangeRef::new(r.start, end);
    }
    note(capped, "cells");
    let budget = budget.max(1);
    let (rows, cols) =
        if cols == 1 || rows >= cols { ((budget / cols).max(1), cols.min(budget)) } else { (rows.min(budget), (budget / rows).max(1)) };
    let end = CellRef::new(r.start.row + (rows - 1) as u32, r.start.col + (cols - 1) as u32);
    RangeRef::new(r.start, end)
}

/// Whether a series formula is a literal GridCraft evaluates without computing anything: a
/// number, a string, a boolean or an error (a sign before a number allowed), or an array of
/// those. Parsed, never judged by its first character.
fn literal(f: &str) -> bool {
    fn plain(e: &Expr) -> bool {
        match e {
            Expr::Number(_) | Expr::Text(_) | Expr::Bool(_) | Expr::Error(_) => true,
            Expr::Unary(_, inner) => matches!(**inner, Expr::Number(_)),
            _ => false,
        }
    }
    match gridcraft_formula::parse(f) {
        Ok(Expr::Array(ref rows)) => rows.iter().flatten().all(plain),
        Ok(e) => plain(&e),
        Err(_) => false,
    }
}

/// A series formula GridCraft can evaluate within `budget` cells: references (and unions and
/// defined names of them) cut by [`clip_range`], literals ([`literal`]) kept, anything else made
/// empty.
fn clip(wb: &Workbook, index: usize, formula: &str, budget: u64, capped: &mut Vec<&'static str>) -> String {
    let f = formula.trim().trim_start_matches('=').trim();
    if f.is_empty() || literal(f) {
        return formula.to_string();
    }
    if let Some(parts) = union_parts(f) {
        let each = (budget / parts.len() as u64).max(1);
        let clipped: Vec<String> = parts.iter().map(|p| clip(wb, index, p, each, capped)).collect();
        return format!("({})", clipped.join(","));
    }
    if let Some((si, r)) = reference(wb, index, f)
        && let Some(sheet) = wb.sheet(si)
    {
        let r = clip_range(sheet, r, budget, capped);
        return format!("{}!{}", quote_sheet(&sheet.name), r.a1());
    }
    let defined = wb.names.iter().find(|n| n.name.eq_ignore_ascii_case(f) && n.scope.is_none_or(|s| s == index));
    if let Some((si, r)) = defined.and_then(|n| reference(wb, index, &n.formula).filter(|_| n.formula.contains('!')))
        && let Some(sheet) = wb.sheet(si)
    {
        let r = clip_range(sheet, r, budget, capped);
        return format!("{}!{}", quote_sheet(&sheet.name), r.a1());
    }
    note(capped, "source");
    String::new()
}

/// The chart GridCraft resolves: at most [`MAX_SERIES`] series, each reference within its share
/// of [`MAX_SOURCE_CELLS`].
fn bounded(wb: &Workbook, index: usize, chart: &Chart, capped: &mut Vec<&'static str>) -> Chart {
    let mut c = chart.clone();
    if c.series.len() > MAX_SERIES {
        c.series.truncate(MAX_SERIES);
        note(capped, "series");
    }
    let formulas: u64 = c.series.iter().map(|s| 1 + u64::from(s.categories.is_some()) + u64::from(s.bubble_sizes.is_some())).sum();
    let budget = (MAX_SOURCE_CELLS / formulas.max(1)).max(1);
    for s in &mut c.series {
        s.values = clip(wb, index, &s.values, budget, capped);
        if let Some(f) = &s.categories {
            s.categories = Some(clip(wb, index, f, budget, capped));
        }
        if let Some(f) = &s.bubble_sizes {
            s.bubble_sizes = Some(clip(wb, index, f, budget, capped));
        }
        if let Some(n) = &s.name
            && (n.trim().starts_with('=') || n.contains('!'))
        {
            s.name = Some(clip(wb, index, n, MAX_NAME_CELLS, &mut Vec::new()));
        }
    }
    c
}

/// Every series and the categories keep every k-th point when they hold more than
/// [`MAX_POINTS`] together (the same k for all, so they stay aligned).
fn downsample(data: &mut ChartData, capped: &mut Vec<&'static str>) {
    let total: usize = data.series.iter().map(|s| s.values.len()).sum();
    if total <= MAX_POINTS {
        return;
    }
    let k = total.div_ceil(MAX_POINTS);
    let every = |v: &[Option<f64>]| v.iter().step_by(k).copied().collect::<Vec<_>>();
    for s in &mut data.series {
        s.values = every(&s.values);
        s.x = s.x.as_deref().map(every);
        s.sizes = s.sizes.as_deref().map(every);
    }
    data.categories = data.categories.iter().step_by(k).cloned().collect();
    note(capped, "points");
}

// ---------------------------------------------------------------- colours

/// GridCraft's chart greys (`gridcraft-chart` render.rs at the pin).
const WHITE: Rgba = [0xFF, 0xFF, 0xFF, 0xFF];
const TEXT: Rgba = [0x59, 0x59, 0x59, 0xFF];
const DARK_TEXT: Rgba = [0x26, 0x26, 0x26, 0xFF];
const GRID: Rgba = [0xD9, 0xD9, 0xD9, 0xFF];
const AXIS: Rgba = [0xBF, 0xBF, 0xBF, 0xFF];
const STOCK: Rgba = [0x40, 0x40, 0x40, 0xFF];
const CHROME: [Rgba; 6] = [WHITE, TEXT, DARK_TEXT, GRID, AXIS, STOCK];

/// The dark-mode greys: background (and the white separators GridCraft draws between shapes),
/// text, gridlines, axes and stock bars.
const DARK_BACKGROUND: Rgba = [0x1F, 0x1F, 0x1F, 0xFF];
const DARK_LABEL: Rgba = [0xC8, 0xC8, 0xC8, 0xFF];
const DARK_GRID: Rgba = [0x3D, 0x3D, 0x3D, 0xFF];
const DARK_AXIS: Rgba = [0x5C, 0x5C, 0x5C, 0xFF];
const DARK_STOCK: Rgba = [0xD0, 0xD0, 0xD0, 0xFF];

fn is_chrome(c: Rgba) -> bool {
    CHROME.iter().any(|g| g[..3] == c[..3])
}

/// A colour the file (or GridCraft's palette) gave a series, moved off GridCraft's greys.
fn off_chrome(mut c: Rgba) -> Rgba {
    if is_chrome(c) {
        c[2] = if c[2] == 0xFF { 0xFE } else { c[2] + 1 };
    }
    c
}

/// A non-text colour as drawn: in dark mode GridCraft's greys become the dark ones.
fn paint(c: Rgba, dark: bool) -> Rgba {
    if !dark {
        return c;
    }
    match [c[0], c[1], c[2]] {
        [0xFF, 0xFF, 0xFF] => DARK_BACKGROUND,
        [0xD9, 0xD9, 0xD9] => DARK_GRID,
        [0xBF, 0xBF, 0xBF] => DARK_AXIS,
        [0x40, 0x40, 0x40] => DARK_STOCK,
        [0x59, 0x59, 0x59] => DARK_LABEL,
        _ => c,
    }
}

/// A text colour as drawn: only text on the background changes in dark mode. White and near
/// black text sits on a series' colour (GridCraft picks it for contrast with that fill).
fn ink(c: Rgba, dark: bool) -> Rgba {
    if dark && c[..3] == TEXT[..3] { DARK_LABEL } else { c }
}

fn hex(c: Rgba) -> String {
    if c[3] == 0xFF {
        format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
    } else {
        format!("#{:02X}{:02X}{:02X}{:02X}", c[0], c[1], c[2], c[3])
    }
}

// ---------------------------------------------------------------- display list

/// A coordinate for the display list: to 0.01 point, and never `-0`.
fn n(v: f32) -> f64 {
    let r = (f64::from(v) * 100.0).round() / 100.0;
    if r == 0.0 { 0.0 } else { r }
}

/// An angle for the display list: to 0.0001 radian, so an arc meets its edges within 0.4 point
/// at the largest radius.
fn angle(v: f32) -> f64 {
    let r = (f64::from(v) * 10_000.0).round() / 10_000.0;
    if r == 0.0 { 0.0 } else { r }
}

/// The face chart text is measured in: the system sans the hosts draw with is close to it.
pub const TEXT_FACE: &str = "Arial";

/// The ascent and descent of a text run, in ems, for its baseline.
const ASCENT: f64 = 0.8;
const DESCENT: f64 = 0.2;

/// Text widths from Senko's per-face character widths, in the chart's font.
struct FontMeasure<'a> {
    family: &'a str,
}

impl Measure for FontMeasure<'_> {
    /// Rounded up to 1/16 point: GridCraft adds padding to a width and takes it off again before
    /// it compares, which must give the width back exactly, or a label that fits is cut.
    fn text_width(&self, text: &str, size: f32, bold: bool) -> f32 {
        (autorows::text_points(text, self.family, size, bold) * 16.0).ceil() / 16.0
    }
}

/// Each text item's role: `title`, `legend`, `axis` (axis labels and titles, drawn before the
/// marks) or `chart` (data labels and text drawn on the marks). Follows `gridcraft-chart`'s
/// drawing order: background, title, legend (a swatch then its label, entry by entry), axes,
/// then the marks.
fn roles(chart: &Chart, data: &ChartData, prims: &[Prim], height: f32) -> Vec<&'static str> {
    let mut out = vec!["chart"; prims.len()];
    let mut i = 1;
    let titled = match chart.title.as_deref() {
        Some(t) => !t.trim().is_empty(),
        None => data.series.len() == 1 && data.series.first().is_some_and(|s| !s.name.is_empty()),
    };
    let title_size = 14.0f32.min(height * 0.12).max(4.0);
    if titled
        && let Some(Prim::Text { size, align: HAlign::Center, valign: VAlign::Top, .. }) = prims.get(i)
        && (*size - title_size).abs() < 0.01
    {
        out[i] = "title";
        i += 1;
    }
    if chart.legend != LegendPos::None {
        for (_, _, swatch) in gridcraft_chart::legend_entries(chart, data) {
            let shape = match swatch {
                Swatch::Box => matches!(prims.get(i), Some(Prim::Rect { .. })),
                Swatch::Line => matches!(prims.get(i), Some(Prim::Line { .. })),
                Swatch::LineMarker => {
                    matches!(prims.get(i), Some(Prim::Line { .. })) && matches!(prims.get(i + 1), Some(Prim::Circle { .. }))
                }
                Swatch::Marker => matches!(prims.get(i), Some(Prim::Circle { .. })),
            };
            if !shape {
                break;
            }
            i += if swatch == Swatch::LineMarker { 2 } else { 1 };
            if let Some(Prim::Text { align: HAlign::Left, valign: VAlign::Middle, .. }) = prims.get(i) {
                out[i] = "legend";
                i += 1;
            }
        }
    }
    let mut marks = false;
    for (k, prim) in prims.iter().enumerate().skip(i) {
        match prim {
            Prim::Text { .. } => out[k] = if marks { "chart" } else { "axis" },
            Prim::Rect { fill: Some(c), .. } | Prim::Circle { fill: Some(c), .. } => marks |= !is_chrome(*c),
            Prim::Line { color, .. } => marks |= !is_chrome(*color),
            Prim::Polygon { .. } | Prim::Wedge { .. } => marks = true,
            _ => {}
        }
    }
    out
}

struct Painter<'a> {
    dark: bool,
    /// The thinnest stroke, in points (one device pixel).
    hairline: f32,
    family: &'a str,
}

impl Painter<'_> {
    fn stroke(&self, stroke: Option<(Rgba, f32)>) -> Option<Json> {
        stroke.map(|(c, w)| json!({"color": hex(paint(c, self.dark)), "width": n(w.max(self.hairline))}))
    }

    fn path(&self, d: Vec<Json>, fill: Option<Rgba>, stroke: Option<(Rgba, f32)>) -> Json {
        let mut item = json!({"type": "path", "d": d});
        if let Some(f) = fill {
            item["fill"] = json!(hex(paint(f, self.dark)));
        }
        if let Some(s) = self.stroke(stroke) {
            item["stroke"] = s;
        }
        item
    }

    fn item(&self, prim: &Prim, role: &str) -> Json {
        match prim {
            Prim::Rect { x, y, w, h, fill, stroke, radius } => {
                let mut item = json!({"type": "rect", "x": n(*x), "y": n(*y), "w": n(*w), "h": n(*h)});
                if let Some(f) = fill {
                    item["fill"] = json!(hex(paint(*f, self.dark)));
                }
                if let Some(s) = self.stroke(*stroke) {
                    item["stroke"] = s;
                }
                if *radius > 0.0 {
                    item["radius"] = json!(n(*radius));
                }
                item
            }
            Prim::Line { pts, color, width, dash } => {
                let points: Vec<Json> = pts.iter().map(|p| json!([n(p[0]), n(p[1])])).collect();
                // White lines are marks drawn on a box (a box plot's median and mean), not
                // separators: they stay white.
                let color = if *color == WHITE { WHITE } else { paint(*color, self.dark) };
                let mut item = json!({"type": "line", "points": points, "color": hex(color), "width": n(width.max(self.hairline))});
                if *dash {
                    item["dash"] = json!(true);
                }
                item
            }
            Prim::Polygon { pts, fill, stroke } => {
                let mut d: Vec<Json> =
                    pts.iter().enumerate().map(|(i, p)| json!([if i == 0 { "M" } else { "L" }, n(p[0]), n(p[1])])).collect();
                d.push(json!(["Z"]));
                self.path(d, Some(*fill), *stroke)
            }
            Prim::Wedge { cx, cy, r_outer, r_inner, a0, a1, fill, stroke } => {
                // The points come from the rounded centre, radii and angles, so an arc starts and
                // ends exactly where the edges next to it do.
                let (cx, cy, ro, ri, a0, a1) = (n(*cx), n(*cy), n(*r_outer), n(*r_inner), angle(*a0), angle(*a1));
                let at = |a: f64, r: f64| [((cx + r * a.sin()) * 100.0).round() / 100.0, ((cy - r * a.cos()) * 100.0).round() / 100.0];
                let mut d = Vec::new();
                if ri > 0.0 {
                    let [x, y] = at(a0, ro);
                    d.push(json!(["M", x, y]));
                    d.push(json!(["A", cx, cy, ro, a0, a1]));
                    let [x, y] = at(a1, ri);
                    d.push(json!(["L", x, y]));
                    d.push(json!(["A", cx, cy, ri, a1, a0]));
                } else {
                    d.push(json!(["M", cx, cy]));
                    let [x, y] = at(a0, ro);
                    d.push(json!(["L", x, y]));
                    d.push(json!(["A", cx, cy, ro, a0, a1]));
                }
                d.push(json!(["Z"]));
                self.path(d, Some(*fill), *stroke)
            }
            Prim::Circle { cx, cy, r, fill, stroke } => {
                let d = vec![
                    json!(["M", n(*cx), n(cy - r)]),
                    json!(["A", n(*cx), n(*cy), n(*r), 0.0, angle(std::f32::consts::TAU)]),
                    json!(["Z"]),
                ];
                self.path(d, *fill, *stroke)
            }
            Prim::Text { x, y, text, size, color, bold, align, valign, rotation } => {
                let width = FontMeasure { family: self.family }.text_width(text, *size, *bold);
                let (alignment, anchor, ax) = match align {
                    HAlign::Left => ("left", "start", 0.0),
                    HAlign::Center => ("center", "middle", 0.5),
                    HAlign::Right => ("right", "end", 1.0),
                };
                let (vertical, ay) = match valign {
                    VAlign::Top => ("top", 0.0),
                    VAlign::Middle => ("middle", 0.5),
                    VAlign::Bottom => ("bottom", 1.0),
                };
                let size64 = f64::from(*size);
                let font = json!({
                    "family": "system",
                    "size": n(*size),
                    "weight": if *bold { 700 } else { 400 },
                    "color": hex(ink(*color, self.dark)),
                });
                let left = f64::from(*x) - f64::from(width) * ax;
                let baseline = f64::from(*y) + size64 * (ASCENT - ay * (ASCENT + DESCENT));
                let mut item = json!({
                    "type": "text",
                    "role": role,
                    "x": n(*x),
                    "y": n(*y),
                    "text": text,
                    "font": font,
                    "align": alignment,
                    "valign": vertical,
                    "textAnchor": anchor,
                    "left": n(left as f32),
                    "width": n(width),
                    "baseline": n(baseline as f32),
                });
                let degrees = n(rotation.to_degrees());
                if degrees != 0.0 {
                    item["rotation"] = json!(degrees);
                }
                item
            }
        }
    }
}

/// The display list: the clip, then each primitive as an item, until [`MAX_ITEMS`] items or
/// [`MAX_OUTPUT_BYTES`] of them.
fn paint_all(
    painter: &Painter<'_>,
    prims: &[Prim],
    roles: &[&'static str],
    width: f32,
    height: f32,
    capped: &mut Vec<&'static str>,
) -> Vec<Json> {
    let clip = json!({"type": "clip", "x": 0.0, "y": 0.0, "w": n(width), "h": n(height)});
    let mut bytes = clip.to_string().len();
    let mut items = vec![clip];
    for (prim, role) in prims.iter().zip(roles) {
        if items.len() == MAX_ITEMS {
            note(capped, "items");
            break;
        }
        // GridCraft splits a slice that ends past 12 o'clock in two, and the last slice of a
        // pie can end past it by a rounding error: the part after is a wedge with no sweep.
        if matches!(prim, Prim::Wedge { a0, a1, .. } if angle(*a0) == angle(*a1)) {
            continue;
        }
        let item = painter.item(prim, role);
        bytes += item.to_string().len() + 1;
        if bytes > MAX_OUTPUT_BYTES {
            note(capped, "bytes");
            break;
        }
        items.push(item);
    }
    items
}

/// The chart a request names.
fn find<'a>(wb: &'a Workbook, request: &RenderRequest) -> Result<(usize, &'a Chart)> {
    let (index, sheet) = sheet_at(wb, request.sheet)?;
    let chart = sheet
        .charts
        .iter()
        .find(|c| c.id == request.chart)
        .ok_or_else(|| Error::invalid(format!("Sheet {index} has no chart {}. Read the sheet's chart list again.", request.chart)))?;
    Ok((index, chart))
}

/// `SS_CHART_RENDER`: one chart laid out at `width` × `height` points (see the module docs).
pub fn render(wb: &Workbook, request: &RenderRequest) -> Result<Json> {
    for (what, v) in [("width", request.width), ("height", request.height)] {
        if !(v.is_finite() && (1.0..=MAX_SIDE).contains(&v)) {
            return Err(Error::invalid(format!("`{what}` must be 1 to {MAX_SIDE} points.")));
        }
    }
    let scale = request.scale.unwrap_or(1.0);
    if !(scale.is_finite() && (1.0..=MAX_SCALE).contains(&scale)) {
        return Err(Error::invalid(format!("`scale` must be 1 to {MAX_SCALE}.")));
    }
    let dark = match request.appearance.as_deref() {
        None | Some("light") => false,
        Some("dark") => true,
        Some(_) => return Err(Error::invalid("`appearance` must be light or dark.")),
    };
    let (index, chart) = find(wb, request)?;
    let mut capped = Vec::new();
    let chart = bounded(wb, index, chart, &mut capped);
    let mut data: ChartData = gridcraft_chart::resolve(wb, index, &chart);
    downsample(&mut data, &mut capped);
    for series in &mut data.series {
        series.color = off_chrome(series.color);
    }
    let family = TEXT_FACE;
    let (width, height) = (request.width as f32, request.height as f32);
    let prims = gridcraft_chart::render(&chart, &data, width, height, &FontMeasure { family });
    let roles = roles(&chart, &data, &prims, height);
    let painter = Painter { dark, hairline: (1.0 / scale) as f32, family };
    let items = paint_all(&painter, &prims, &roles, width, height, &mut capped);
    Ok(json!({
        "sheet": index,
        "chart": chart.id,
        "kind": kind_name(chart.kind),
        "width": n(width),
        "height": n(height),
        "appearance": if dark { "dark" } else { "light" },
        "items": items,
        "truncated": !capped.is_empty(),
        "capped": capped,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn series_colours_never_read_as_greys() {
        assert_eq!(off_chrome(WHITE), [0xFF, 0xFF, 0xFE, 0xFF]);
        assert_eq!(off_chrome(TEXT), [0x59, 0x59, 0x5A, 0xFF]);
        assert_eq!(off_chrome([0x15, 0x60, 0x82, 0xFF]), [0x15, 0x60, 0x82, 0xFF]);
        assert_eq!(paint(off_chrome(GRID), true), [0xD9, 0xD9, 0xDA, 0xFF]);
    }

    #[test]
    fn dark_mode_changes_only_the_greys() {
        assert_eq!(paint(WHITE, true), DARK_BACKGROUND);
        assert_eq!(paint(GRID, true), DARK_GRID);
        assert_eq!(paint(WHITE, false), WHITE);
        // Text on a series' fill keeps GridCraft's contrast colour.
        assert_eq!((ink(WHITE, true), ink(DARK_TEXT, true), ink(TEXT, true)), (WHITE, DARK_TEXT, DARK_LABEL));
    }

    #[test]
    fn colours_and_numbers_are_short() {
        assert_eq!((hex([1, 2, 3, 0xFF]), hex([1, 2, 3, 4])), ("#010203".to_string(), "#01020304".to_string()));
        assert_eq!((n(1.234_567), n(-0.001), n(-2.5)), (1.23, 0.0, -2.5));
        assert_eq!(angle(1.234_567_8), 1.2346);
    }

    #[test]
    fn unsupported_reasons_name_the_kind() {
        assert!(unsupported_reason("surface3D").contains("surface charts"));
        assert!(unsupported_reason("regionMap").contains("map charts"));
        assert!(unsupported_reason("").contains("this kind of chart"));
    }

    /// The backstops: the items and bytes caps stop the list, with what was cut named.
    #[test]
    fn the_item_and_byte_backstops_cut_the_list() {
        let painter = Painter { dark: false, hairline: 1.0, family: TEXT_FACE };
        let rect = Prim::Rect { x: 0.0, y: 0.0, w: 1.0, h: 1.0, fill: Some(TEXT), stroke: None, radius: 0.0 };
        let many = vec![rect; MAX_ITEMS + 10];
        let mut capped = Vec::new();
        let items = paint_all(&painter, &many, &vec!["chart"; many.len()], 10.0, 10.0, &mut capped);
        assert_eq!((items.len(), capped), (MAX_ITEMS, vec!["items"]));
        let text = Prim::Text {
            x: 0.0,
            y: 0.0,
            text: "x".repeat(2000),
            size: 9.0,
            color: TEXT,
            bold: false,
            align: HAlign::Left,
            valign: VAlign::Top,
            rotation: 0.0,
        };
        let long = vec![text; 3000];
        let mut capped = Vec::new();
        let items = paint_all(&painter, &long, &vec!["chart"; long.len()], 10.0, 10.0, &mut capped);
        assert_eq!(capped, vec!["bytes"]);
        assert!(serde_json::to_string(&items).expect("json").len() <= MAX_OUTPUT_BYTES);
    }
}
