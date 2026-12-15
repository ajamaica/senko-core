//! What the native viewer (R2) reads: the styles and sizes in a viewport, a sheet's layout for
//! virtualization, and the sheet list in `inspect`. The workbooks are `files/f09-styles.xlsx`,
//! `f10-sizes.xlsx` and `f11-row-heights.xlsx` (tools/make_test_files.py).
mod support;
use senko_sheets_engine::layout::{LayoutRequest, MAX_RUNS};
use senko_sheets_engine::viewport::ViewportRequest;
use senko_sheets_engine::{ErrorCode, SheetsWorkbook};
use serde_json::{Value, json};

fn open(file: &str) -> SheetsWorkbook {
    SheetsWorkbook::open(file, &support::read(&format!("files/{file}"))).unwrap_or_else(|e| panic!("{file}: {e:?}"))
}

fn view(wb: &SheetsWorkbook, row: u32, col: u32, rows: u32, cols: u32) -> Value {
    wb.viewport(&ViewportRequest { sheet: Some(0), row, col, rows, cols }).expect("viewport")
}

/// The cell at `a1` and its style from the table (`{}` when it has none).
fn styled(view: &Value, a1: &str) -> (Value, Value) {
    let at = gridcraft_core::CellRef::parse(a1).expect("cell");
    let cell = view["cells"]
        .as_array()
        .expect("cells")
        .iter()
        .find(|c| c["r"] == at.row && c["c"] == at.col)
        .unwrap_or_else(|| panic!("{a1} is not in the view"))
        .clone();
    let style = match cell.get("style") {
        Some(i) => view["styles"][i.as_u64().expect("index") as usize].clone(),
        None => json!({}),
    };
    (cell, style)
}

#[test]
fn viewports_carry_each_cells_drawn_style() {
    let wb = open("f09-styles.xlsx");
    let v = view(&wb, 0, 0, 6, 10);
    let style = |a1: &str| styled(&v, a1).1;
    // Fonts: only what differs from the workbook default (Calibri 11, automatic colour).
    assert_eq!(style("A1"), json!({"font": {"family": "Arial", "size": 14.0, "bold": true, "italic": true, "color": "#1F4E79"}}));
    // Theme colours with tints resolve against the file's theme; indexed ones against the palette.
    assert_eq!(style("B1"), json!({"font": {"underline": "single", "strike": true, "color": "#8FAADC"}}));
    assert_eq!(style("C1"), json!({"font": {"family": "Times New Roman", "size": 12.0, "underline": "double", "color": "#C55A11"}}));
    assert_eq!(style("D1"), json!({"font": {"color": "#FF0000"}}));
    assert_eq!(style("E1"), json!({}), "Text 1 is the automatic colour");
    assert!(styled(&v, "E1").0.get("style").is_none());
    // Fills: solid, theme with tint, a pattern (its foreground), a gradient (its first stop), indexed.
    assert_eq!(style("A2"), json!({"fill": "#FFFF00"}));
    assert_eq!(style("B2"), json!({"fill": "#DAE3F3"}));
    assert_eq!(style("C2"), json!({"fill": "#00B050"}));
    assert_eq!(style("D2"), json!({"fill": "#5B9BD5"}));
    assert_eq!(style("E2"), json!({"fill": "#99CCFF", "align": {"h": "right"}}));
    // Empty cells come back only when they draw something: a fill or a border.
    assert_eq!(styled(&v, "A2").0, json!({"r": 1, "c": 0, "text": "", "kind": "empty", "style": styled(&v, "A2").0["style"]}));
    // Borders: the four sides, every style; an automatic colour is left out.
    let thin = json!({"style": "thin"});
    assert_eq!(style("A3"), json!({"borders": {"left": thin, "right": thin, "top": thin, "bottom": thin}}));
    assert_eq!(
        style("B3"),
        json!({"borders": {
            "left": {"style": "medium", "color": "#FF0000"},
            "right": {"style": "thick", "color": "#70AD47"},
            "top": {"style": "dashed", "color": "#0000FF"},
            "bottom": {"style": "dotted"}
        }})
    );
    let rest = ["double", "hair", "mediumDashed", "dashDot", "mediumDashDot", "dashDotDot", "mediumDashDotDot", "slantDashDot"];
    for (i, name) in rest.iter().enumerate() {
        let a1 = format!("{}3", (b'C' + i as u8) as char);
        assert_eq!(style(&a1), json!({"borders": {"bottom": {"style": name, "color": "#7030A0"}}}), "{a1}");
    }
    // Alignment. General is resolved by kind (numbers right, booleans and errors centred), and
    // left, the default, is left out.
    assert_eq!(style("A4"), json!({"align": {"h": "center", "v": "center"}}));
    assert_eq!(style("B4"), json!({"align": {"h": "right", "v": "top", "wrap": true}}));
    assert_eq!(style("C4"), json!({"align": {"indent": 2}}));
    assert_eq!(style("D4"), json!({"align": {"rotation": 45}}));
    assert_eq!(style("E4"), json!({"align": {"rotation": -30}}));
    assert_eq!(style("F4"), json!({"align": {"stacked": true}}));
    assert_eq!(style("G4"), json!({"align": {"shrink": true}}));
    assert_eq!(style("I4"), json!({"align": {"h": "justify", "v": "distributed"}}));
    assert_eq!(style("A5"), json!({"align": {"h": "right"}}));
    assert_eq!(style("B5"), json!({}));
    assert_eq!(style("C5"), json!({"align": {"h": "center"}}));
    assert_eq!(styled(&v, "C5").0["style"], styled(&v, "D5").0["style"], "one table entry for the same drawn style");
    // The number-format colour stays on the cell and wins over the font colour.
    let (h4, h4_style) = styled(&v, "H4");
    assert_eq!((h4["text"].clone(), h4["color"].clone()), (json!("-5.00"), json!("Red")));
    assert_eq!(h4_style["font"]["color"], "#1F4E79");
    // A cell with only a font style draws nothing when empty, so it isn't returned.
    assert!(v["cells"].as_array().expect("cells").iter().all(|c| !(c["r"] == 4 && c["c"] == 5)), "F5");
    // The table holds each drawn style once.
    let styles = v["styles"].as_array().expect("styles");
    for (i, s) in styles.iter().enumerate() {
        assert!(!styles[..i].contains(s), "style {s} is in the table twice");
    }
    // No row or column is sized in the file; rows 1 and 4 are as tall as their content
    // (autorows): Arial 14 bold, and the stacked "Stacked" (7 lines of Calibri 11).
    assert_eq!((v["rowHeights"].clone(), v["colWidths"].clone()), (json!([[0, 1, 17.25], [3, 1, 105.0]]), json!([])));
}

#[test]
fn viewports_carry_the_sizes_in_their_rectangle() {
    let wb = open("f10-sizes.xlsx");
    let v = view(&wb, 0, 0, 20, 10);
    assert_eq!(v["rowHeights"], json!([[0, 2, 30.0], [2, 1, 15.0, true], [4, 1, 7.5], [5, 3, 15.0, true], [9, 1, 409.5]]));
    assert_eq!(v["colWidths"], json!([[0, 1, 108.75], [1, 2, 30.0], [3, 1, 45.75, true], [4, 1, 48.0, true], [5, 3, 161.25]]));
    // Runs are clipped to the rectangle.
    let part = view(&wb, 1, 2, 5, 4);
    assert_eq!(part["rowHeights"], json!([[1, 1, 30.0], [2, 1, 15.0, true], [4, 1, 7.5], [5, 1, 15.0, true]]));
    assert_eq!(part["colWidths"], json!([[2, 1, 30.0], [3, 1, 45.75, true], [4, 1, 48.0, true], [5, 1, 161.25]]));
}

#[test]
fn layouts_describe_a_sheet_without_its_cells() {
    let mut wb = open("f10-sizes.xlsx");
    let layout = wb.layout(&LayoutRequest { sheet: None }).expect("layout");
    assert_eq!(
        layout,
        json!({
            "sheet": 0, "name": "Sizes",
            "defaultRowHeight": 15.0, "defaultColWidth": 48.0,
            "font": {"family": "Calibri", "size": 11.0},
            "used": {"row": 0, "col": 0, "rows": 4, "cols": 6},
            "frozen": {"rows": 3, "cols": 2},
            "showGridlines": false, "zoom": 125, "rightToLeft": true,
            "rowHeights": [[0, 2, 30.0], [2, 1, 15.0, true], [4, 1, 7.5], [5, 3, 15.0, true], [9, 1, 409.5]],
            "colWidths": [[0, 1, 108.75], [1, 2, 30.0], [3, 1, 45.75, true], [4, 1, 48.0, true], [5, 3, 161.25]],
            "truncated": false,
            "charts": []
        })
    );
    let hidden = wb.layout(&LayoutRequest { sheet: Some(1) }).expect("hidden sheet");
    assert_eq!((hidden["name"].clone(), hidden["used"].clone()), (json!("Archive"), Value::Null));
    assert_eq!(wb.layout(&LayoutRequest { sheet: Some(3) }).unwrap_err().code, ErrorCode::Invalid);
    // Inspect lists the sheets for the tab strip, keeping its other fields.
    let inspected = wb.inspect().expect("inspect");
    assert_eq!(
        inspected["sheets"],
        json!([
            {"name": "Sizes", "visibility": "visible", "tabColor": "#2F5597", "kind": "worksheet"},
            {"name": "Archive", "visibility": "hidden", "tabColor": "#00B050", "kind": "worksheet"},
            {"name": "Vault", "visibility": "veryHidden", "tabColor": "#FF0000", "kind": "worksheet"}
        ])
    );
    assert_eq!(inspected["active"], 0);
    for kept in ["name", "revision", "pending", "warnings", "locale", "document"] {
        assert!(inspected.get(kept).is_some(), "inspect lost `{kept}`");
    }
}

#[test]
fn a_blank_sheet_has_the_default_layout() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let layout = wb.layout(&LayoutRequest { sheet: None }).expect("layout");
    assert_eq!(
        layout,
        json!({
            "sheet": 0, "name": "Sheet1",
            "defaultRowHeight": 15.0, "defaultColWidth": 48.0,
            "font": {"family": "Calibri", "size": 11.0},
            "used": null, "frozen": null,
            "showGridlines": true, "zoom": 100, "rightToLeft": false,
            "rowHeights": [], "colWidths": [], "truncated": false, "charts": []
        })
    );
    let inspected = wb.inspect().expect("inspect");
    assert_eq!(inspected["sheets"], json!([{"name": "Sheet1", "visibility": "visible", "kind": "worksheet"}]));
    // Sizes set by commands show up too. GridCraft's commands take its model's unit, 1/96 inch
    // (it calls them points), so a height of 24 is 18 points.
    wb.edit(
        1,
        &[
            senko_sheets_engine::Command { id: "home.rowHeight".into(), params: json!({"rows": "2:3", "height": 24}) },
            senko_sheets_engine::Command { id: "home.hideColumns".into(), params: json!({"cols": "C:C"}) },
        ],
    )
    .expect("edit");
    let layout = wb.layout(&LayoutRequest { sheet: Some(0) }).expect("layout");
    assert_eq!((layout["rowHeights"].clone(), layout["colWidths"].clone()), (json!([[1, 2, 18.0]]), json!([[2, 1, 48.0, true]])));
}

#[test]
fn layouts_stop_at_the_run_cap() {
    let wb = open("f11-row-heights.xlsx");
    let layout = wb.layout(&LayoutRequest { sheet: None }).expect("layout");
    let rows = layout["rowHeights"].as_array().expect("runs");
    assert_eq!((rows.len(), layout["truncated"].clone()), (MAX_RUNS, json!(true)));
    assert_eq!(rows[..3], [json!([0, 2, 21.0]), json!([2, 1, 18.0]), json!([3, 1, 21.0])]);
    assert_eq!(rows[MAX_RUNS - 1], json!([65536, 1, 18.0]), "the last run listed; row 65,538 is past the cap");
    // A viewport still has its own rows' sizes.
    let v = wb.viewport(&ViewportRequest { sheet: None, row: 65_536, col: 0, rows: 3, cols: 1 }).expect("view");
    assert_eq!(v["rowHeights"], json!([[65536, 1, 18.0], [65537, 1, 21.0]]));
}

/// The worst case for one viewport: 10,000 cells, each with a value and a style (the iOS and
/// Android timing tests build the same sheet). Prints how long the viewport took.
#[test]
fn a_full_styled_viewport_lists_every_cell_once() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let values: Vec<Vec<Value>> = (0..100)
        .map(|r| (0..100).map(|c| if (r + c) % 2 == 0 { json!(r * 100 + c) } else { json!(format!("R{r}C{c}")) }).collect())
        .collect();
    let cmd = |id: &str, params: Value| senko_sheets_engine::Command { id: id.into(), params };
    wb.edit(
        1,
        &[
            cmd("range.setValues", json!({"range": "A1", "values": values})),
            cmd("home.borders", json!({"range": "A1:CV100", "preset": "all", "style": "thin", "color": "#808080"})),
            cmd("home.fillColor", json!({"range": "A1:CV50", "color": {"theme": 4, "tint": 0.6}})),
            cmd("home.bold", json!({"range": "A1:CV1", "on": true})),
            cmd("home.fontColor", json!({"range": "A51:CV100", "color": "#C00000"})),
            cmd("home.wrapText", json!({"range": "A1:A100", "on": true})),
            cmd("home.numberFormat", json!({"range": "A1:CV100", "code": "#,##0.00;[Red]-#,##0.00"})),
        ],
    )
    .expect("edit");
    let start = std::time::Instant::now();
    let v = view(&wb, 0, 0, 100, 100);
    let took = start.elapsed();
    let cells = v["cells"].as_array().expect("cells");
    assert_eq!(cells.len(), 10_000);
    assert!(cells.iter().all(|c| c["style"].is_u64()));
    let styles = v["styles"].as_array().expect("styles");
    assert!(styles.len() <= 16, "{} styles for a handful of formats", styles.len());
    assert_eq!(styles[cells[0]["style"].as_u64().expect("A1") as usize]["borders"]["left"], json!({"style": "thin", "color": "#808080"}));
    println!("SENKO-TIMING rust viewport 10000 styled cells: {} ms, {} bytes", took.as_millis(), v.to_string().len());
}

/// A merge cut by the viewport draws its top-left cell across the part inside, so that cell
/// comes back with the viewport even when it lies outside the rectangle (once, with its style).
#[test]
fn merges_cut_by_the_viewport_bring_their_top_left_cell() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let cmd = |id: &str, params: Value| senko_sheets_engine::Command { id: id.into(), params };
    wb.edit(
        1,
        &[
            cmd("cell.set", json!({"cell": "B2", "input": "Title"})),
            cmd("home.fillColor", json!({"range": "B2", "color": "#FFFF00"})),
            cmd("home.mergeCells", json!({"range": "B2:D5"})),
            cmd("home.mergeCells", json!({"range": "F2:G3"})), // empty, default style: nothing to draw
            cmd("cell.set", json!({"cell": "E4", "input": "7"})),
        ],
    )
    .expect("edit");
    let v = view(&wb, 2, 2, 3, 6);
    assert_eq!(v["merges"], json!(["B2:D5", "F2:G3"]));
    let cells = v["cells"].as_array().expect("cells");
    assert_eq!(cells.len(), 2, "{cells:?}");
    let (anchor, style) = styled(&v, "B2");
    assert_eq!((anchor["text"].clone(), style), (json!("Title"), json!({"fill": "#FFFF00"})));
    assert_eq!(styled(&v, "E4").0["text"], "7");
    // A view that holds the anchor lists it once.
    let inside = view(&wb, 0, 0, 6, 6);
    assert_eq!(inside["cells"].as_array().expect("cells").iter().filter(|c| c["r"] == 1 && c["c"] == 1).count(), 1);
}

/// The workbook default is the file's Normal style (GridCraft patch 0010): in an Arial 10 or
/// Aptos Narrow 11 workbook, unformatted cells carry no font, a bold header carries only `bold`,
/// and the layout names the Normal font. Widths are measured in its digits (7 px for both).
#[test]
fn the_default_font_is_the_workbooks_normal_font() {
    for (file, family, size, default_width) in
        [("f12-arial-default.xlsx", "Arial", 10.0, 66.75), ("f13-aptos-default.xlsx", "Aptos Narrow", 11.0, 48.0)]
    {
        let wb = open(file);
        let v = view(&wb, 0, 0, 2, 2);
        assert_eq!(styled(&v, "A1").1, json!({"font": {"bold": true}}), "{file}");
        assert_eq!(styled(&v, "A2").1, json!({}), "{file}");
        assert_eq!(styled(&v, "B2").1, json!({"align": {"h": "right"}}), "{file}");
        let layout = wb.layout(&LayoutRequest { sheet: None }).expect("layout");
        assert_eq!(layout["font"], json!({"family": family, "size": size}), "{file}");
        // `defaultColWidth`: 12.7109375 characters are 89 px (66.75 pt); 9.140625 are 64 px (48 pt).
        assert_eq!(layout["defaultColWidth"], json!(default_width), "{file}");
        assert_eq!(layout["colWidths"], json!([[0, 1, 108.75]]), "{file}");
    }
    assert_eq!(open("f12-arial-default.xlsx").layout(&LayoutRequest { sheet: None }).expect("layout")["defaultRowHeight"], json!(12.75));
}

fn open_viewer(file: &str) -> SheetsWorkbook {
    SheetsWorkbook::open(file, &support::read(&format!("viewer/{file}"))).unwrap_or_else(|e| panic!("{file}: {e:?}"))
}

/// R3: rows the file doesn't size are as tall as their content (`autorows`), in viewports and
/// layouts alike; stored heights, custom or saved by Excel, stay exactly as they are.
#[test]
fn rows_without_a_stored_height_fit_their_content() {
    let wb = open_viewer("v02-auto-rows.xlsx");
    let expected = json!([
        [0, 1, 45.0],        // wrapped text: 3 lines of Calibri 11
        [1, 1, 26.25],       // Calibri 20
        [2, 1, 12.0],        // a custom height, kept below its content
        [3, 1, 26.25, true], // hidden, measured for when it is shown
        [4, 1, 32.25],       // turned 90 degrees: as tall as the text is wide
        [6, 1, 21.0]         // the height Excel saved (ht without customHeight), kept
    ]);
    // Rows 6 (a wrapped merge), 8 (a wrapped number), 9 (a line break without wrap), 10 (wrapped
    // in a wide column), 11 (a large font on an empty cell) and 12 (in a hidden column) keep the
    // default.
    assert_eq!(view(&wb, 0, 0, 12, 4)["rowHeights"], expected);
    assert_eq!(wb.layout(&LayoutRequest::default()).expect("layout")["rowHeights"], expected);
    // A viewport lists only its own rows.
    assert_eq!(view(&wb, 3, 0, 2, 1)["rowHeights"], json!([[3, 1, 26.25, true], [4, 1, 32.25]]));
}

/// The measured heights are kept per sheet and follow edits: a column width measures the sheet
/// again, a changed cell its row, an undo goes back.
#[test]
fn measured_heights_follow_edits() {
    let mut wb = open_viewer("v02-auto-rows.xlsx");
    let rows = |wb: &SheetsWorkbook| view(wb, 0, 0, 12, 4)["rowHeights"].clone();
    let first = rows(&wb);
    assert_eq!(first[0], json!([0, 1, 45.0]));
    // A wider column A: its wrapped text fits on one line.
    wb.run(1, "home.columnWidth", json!({"cols": "A:A", "width": 400})).expect("width");
    assert_eq!(rows(&wb)[0], json!([1, 1, 26.25]));
    assert_eq!(wb.layout(&LayoutRequest::default()).expect("layout")["rowHeights"][0], json!([1, 1, 26.25]));
    wb.run(2, "edit.undo", json!({})).expect("undo");
    assert_eq!(rows(&wb), first);
    // Clearing the turned text: GridCraft's fit leaves the row unsized, and it is measured again.
    wb.run(3, "edit.clearContents", json!({"range": "A5"})).expect("clear");
    let cleared = rows(&wb);
    assert!(cleared.as_array().expect("runs").iter().all(|r| r[0] != 4), "{cleared}");
    assert_eq!(wb.layout(&LayoutRequest::default()).expect("layout")["rowHeights"], cleared);
    // An edit in a row with a large font runs GridCraft's own fit, which stores its height
    // (a little taller than Senko's measure); a stored height is what the grid shows.
    wb.run(4, "cell.set", json!({"cell": "A2", "input": "Bigger"})).expect("set");
    let edited = rows(&wb)[1].clone();
    assert_eq!((edited[0].clone(), edited[1].clone()), (json!(1), json!(1)));
    assert!(edited[2].as_f64().is_some_and(|pt| (26.25..=28.0).contains(&pt)), "{edited}");
}

/// Prints how long a 10,000-row sheet (the iOS and Android scroll tests' workbook, saved and
/// opened again) takes to lay out and to view, measured cold and warm.
#[test]
fn a_ten_thousand_row_sheet_lays_out_and_views_quickly() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let cmd = |id: &str, params: Value| senko_sheets_engine::Command { id: id.into(), params };
    for chunk in 0..10u32 {
        let values: Vec<Value> = (0..1000u32)
            .map(|r| {
                let row = chunk * 1000 + r;
                let seven = if row % 7 == 0 { "Seven" } else { "" };
                json!([
                    format!("Item {row}"),
                    row,
                    f64::from(row) * 1.25,
                    seven,
                    row * 3,
                    format!("Note {}", row % 13),
                    -f64::from(row) / 3.0,
                    row % 2 == 0
                ])
            })
            .collect();
        let rev = wb.revision();
        wb.edit(rev, &[cmd("range.setValues", json!({"range": format!("A{}", chunk * 1000 + 1), "values": values}))]).expect("values");
    }
    let rev = wb.revision();
    wb.edit(
        rev,
        &[
            cmd("home.numberFormat", json!({"range": "C1:C10000", "code": "#,##0.00;[Red]-#,##0.00"})),
            cmd("home.fillColor", json!({"range": "A1:H1", "color": "#DDEBF7"})),
            cmd("home.bold", json!({"range": "A1:H1", "on": true})),
            cmd("home.fontColor", json!({"range": "E1:E10000", "color": "#1F3864"})),
            cmd("home.numberFormat", json!({"range": "G1:G10000", "code": "0.00;[Color 9]-0.00"})),
        ],
    )
    .expect("styles");
    let saved = wb.save_as("xlsx").expect("save");
    let wb = SheetsWorkbook::open("Big.xlsx", &saved.bytes).expect("open");
    let ms = |f: &dyn Fn()| {
        let start = std::time::Instant::now();
        f();
        start.elapsed().as_secs_f64() * 1000.0
    };
    let layout = || {
        wb.layout(&LayoutRequest::default()).expect("layout");
    };
    let tile = |row: u32| {
        view(&wb, row, 0, 40, 8);
    };
    let (layout_cold, layout_warm) = (ms(&layout), ms(&layout));
    let tiles: Vec<f64> = [0, 2_000, 5_000, 9_960].iter().map(|r| ms(&|| tile(*r))).collect();
    let tall = ms(&|| {
        view(&wb, 0, 0, 1250, 8);
    });
    println!(
        "SENKO-TIMING rust 10000-row sheet: layout cold {layout_cold:.2} ms warm {layout_warm:.2} ms; 40x8 tiles {tiles:.2?} ms; 1250x8 viewport {tall:.2} ms"
    );
}

/// Prints how long a 10,000-row sheet takes to lay out when every row holds text Senko measures
/// (turned 45 degrees; GridCraft leaves such rows unsized) beside 10,000 merges, the case where
/// merge lookups matter.
#[test]
fn a_merged_sheet_of_measured_rows_lays_out_quickly() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let cmd = |id: &str, params: Value| senko_sheets_engine::Command { id: id.into(), params };
    let values: Vec<Value> = (0..10_000).map(|r| json!([format!("Turned text {r}"), "merged", ""])).collect();
    wb.edit(
        1,
        &[
            cmd("range.setValues", json!({"range": "A1", "values": values})),
            cmd("home.orientation", json!({"range": "A1:A10000", "angle": 45})),
            cmd("home.wrapText", json!({"range": "B1:B10000", "on": true})),
            cmd("home.mergeAcross", json!({"range": "B1:C10000"})),
        ],
    )
    .expect("edit");
    let saved = wb.save_as("xlsx").expect("save");
    let wb = SheetsWorkbook::open("Merged.xlsx", &saved.bytes).expect("open");
    assert_eq!(wb.workbook().expect("wb").sheets[0].merges.len(), 10_000);
    let start = std::time::Instant::now();
    let layout = wb.layout(&LayoutRequest::default()).expect("layout");
    let cold = start.elapsed().as_secs_f64() * 1000.0;
    let fresh = SheetsWorkbook::open("Merged.xlsx", &saved.bytes).expect("open");
    let start = std::time::Instant::now();
    view(&fresh, 5_000, 0, 40, 8);
    let tile = start.elapsed().as_secs_f64() * 1000.0;
    println!("SENKO-TIMING rust 10000 measured rows beside 10000 merges: layout cold {cold:.2} ms; 40x8 tile cold {tile:.2} ms");
    // Every row is measured (turned text, taller as its number gets longer); a wrapped merge never
    // counts.
    let runs = layout["rowHeights"].as_array().expect("runs");
    assert_eq!(runs.iter().map(|r| r[1].as_u64().unwrap_or(0)).sum::<u64>(), 10_000, "{runs:?}");
    assert!(runs.iter().all(|r| r[2].as_f64().is_some_and(|pt| pt > 50.0 && pt < 70.0)), "{runs:?}");
}

/// Review I1: a stored height that goes away without any cell changing (auto-fit, an undone row
/// height) gives the row back its measured height, also once the whole sheet was measured.
#[test]
fn a_row_whose_stored_height_goes_away_is_measured_again() {
    let mut wb = SheetsWorkbook::create().expect("create");
    let run = |wb: &mut SheetsWorkbook, id: &str, params: Value| {
        let rev = wb.revision();
        wb.run(rev, id, params).unwrap_or_else(|e| panic!("{id}: {e:?}"));
    };
    let rows = |wb: &SheetsWorkbook| wb.layout(&LayoutRequest::default()).expect("layout")["rowHeights"].clone();
    // Turned text of the default size: GridCraft leaves the row unsized and Senko measures it.
    run(&mut wb, "cell.set", json!({"cell": "A1", "input": "Turned text"}));
    run(&mut wb, "home.orientation", json!({"range": "A1", "angle": 90}));
    assert_eq!(rows(&wb), json!([[0, 1, 53.25]]));
    // A custom height, then a layout, which measures the sheet with the row stored.
    run(&mut wb, "home.rowHeight", json!({"rows": "1:1", "height": 30}));
    assert_eq!(rows(&wb), json!([[0, 1, 22.5]]));
    // Auto-fit clears the custom height and changes no cell.
    run(&mut wb, "home.autofitRowHeight", json!({"rows": "1:1"}));
    assert_eq!(rows(&wb), json!([[0, 1, 53.25]]));
    assert_eq!(view(&wb, 0, 0, 1, 1)["rowHeights"], json!([[0, 1, 53.25]]));
    // Undo flow: a width change measures the sheet again while the row is stored; undoing the
    // width and then the row height gives the measured height back.
    run(&mut wb, "edit.undo", json!({}));
    assert_eq!(rows(&wb), json!([[0, 1, 22.5]]));
    run(&mut wb, "home.columnWidth", json!({"cols": "B:B", "width": 100}));
    assert_eq!(rows(&wb), json!([[0, 1, 22.5]]));
    run(&mut wb, "edit.undo", json!({}));
    assert_eq!(rows(&wb), json!([[0, 1, 22.5]]));
    run(&mut wb, "edit.undo", json!({}));
    assert_eq!(rows(&wb), json!([[0, 1, 53.25]]));
    assert_eq!(view(&wb, 0, 0, 1, 1)["rowHeights"], json!([[0, 1, 53.25]]));
}
