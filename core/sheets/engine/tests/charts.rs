//! Charts (R5): each sheet's chart list in `SS_LAYOUT` and `SS_CHART_RENDER`'s display list, for
//! `reader/r06-charts.xlsx` (one chart of every kind GridCraft models, and two it skips) and for
//! charts made by commands.
mod support;
use senko_sheets_engine::charts::{self, MAX_POINTS, MAX_SIDE, RenderRequest};
use senko_sheets_engine::layout::LayoutRequest;
use senko_sheets_engine::{ErrorCode, SheetsWorkbook};
use serde_json::{Value, json};

/// Every kind GridCraft models, in the fixture's order (its chart ids are 1 to 25).
const KINDS: [&str; 25] = [
    "columnClustered",
    "columnStacked",
    "columnStacked100",
    "barClustered",
    "barStacked",
    "barStacked100",
    "line",
    "lineMarkers",
    "lineStacked",
    "pie",
    "doughnut",
    "area",
    "areaStacked",
    "scatter",
    "scatterLines",
    "bubble",
    "radar",
    "stock",
    "combo",
    "histogram",
    "boxWhisker",
    "waterfall",
    "funnel",
    "treemap",
    "sunburst",
];

fn charts() -> SheetsWorkbook {
    SheetsWorkbook::open("r06-charts.xlsx", &support::read("reader/r06-charts.xlsx")).expect("opens")
}

fn render(wb: &SheetsWorkbook, chart: u32, width: f64, height: f64) -> Value {
    let request = RenderRequest { sheet: Some(0), chart, width, height, scale: None, appearance: None };
    wb.chart_render(&request).unwrap_or_else(|e| panic!("chart {chart}: {e:?}"))
}

fn items<'a>(list: &'a Value, kind: &str) -> Vec<&'a Value> {
    list["items"].as_array().expect("items").iter().filter(|i| i["type"] == kind).collect()
}

#[test]
fn the_layout_lists_every_chart_with_its_anchor() {
    let wb = charts();
    let layout = wb.layout(&LayoutRequest { sheet: Some(0) }).expect("layout");
    let list = layout["charts"].as_array().expect("charts");
    assert_eq!(list.len(), 27, "{list:#?}");
    for (i, kind) in KINDS.iter().enumerate() {
        let chart = &list[i];
        assert_eq!((chart["id"].as_u64(), chart["kind"].as_str()), (Some(i as u64 + 1), Some(*kind)), "{chart}");
        // Five charts a row, each 5 columns by 10 rows of the default 48 x 15 points.
        let (col, row) = (i % 5 * 6, i / 5 * 12);
        assert_eq!(chart["anchor"]["col"], col);
        assert_eq!(chart["anchor"]["row"], row);
        assert_eq!((&chart["anchor"]["width"], &chart["anchor"]["height"]), (&json!(240.0), &json!(150.0)));
        assert_eq!(chart["anchor"]["mode"], "moveAndSize");
        assert!(chart["title"].is_string(), "{chart}");
    }
    // The cells the chart covers: its corner sits on F11's top-left edge, so E10 is the last.
    assert_eq!(list[0]["anchor"]["range"], "A1:E10");
    assert_eq!(list[18]["series"], 2, "the combo's column and line");
    // A surface chart has no kind in GridCraft, which reads it as clustered columns (and keeps
    // the file's own chart part for a save while the chart isn't edited).
    assert_eq!((list[25]["id"].as_u64(), list[25]["kind"].as_str()), (Some(26), Some("columnClustered")), "{}", list[25]);
    assert_eq!((&list[25]["anchor"]["col"], &list[25]["anchor"]["row"]), (&json!(0), &json!(60)));
    // The chart GridCraft skips, where the file put it, with the plot type and why.
    assert_eq!((&list[26]["kind"], &list[26]["type"]), (&json!("unsupported"), &json!("regionMap")));
    assert_eq!((&list[26]["anchor"]["col"], &list[26]["anchor"]["row"]), (&json!(6), &json!(60)));
    assert!(list[26].get("id").is_none());
    assert!(list[26]["reason"].as_str().is_some_and(|r| r.contains("map charts")));
    assert_eq!(list[26]["part"], "xl/charts/chartEx27.xml");
    // The data sheet has none.
    assert_eq!(wb.layout(&LayoutRequest { sheet: Some(1) }).expect("layout")["charts"], json!([]));
}

#[test]
fn every_kind_renders_a_display_list() {
    let wb = charts();
    for (i, kind) in KINDS.iter().enumerate() {
        let list = render(&wb, i as u32 + 1, 240.0, 150.0);
        assert_eq!((list["kind"].as_str(), &list["truncated"]), (Some(*kind), &json!(false)));
        let all = list["items"].as_array().expect("items");
        assert_eq!(all[0], json!({"type": "clip", "x": 0.0, "y": 0.0, "w": 240.0, "h": 150.0}), "{kind}");
        assert_eq!(all[1]["type"], "rect", "{kind}: the background");
        assert_eq!(all[1]["fill"], "#FFFFFF", "{kind}");
        // Every kind draws marks and its title, in the system font (Minor 1 ruling), each run
        // anchored in its box: start, middle or end as GridCraft aligned it.
        assert!(all.len() > 4, "{kind}: {all:#?}");
        let texts = items(&list, "text");
        assert!(texts.iter().any(|t| t["font"]["size"] == 14.0), "{kind}: a title");
        assert!(texts.iter().all(|t| t["font"]["family"] == "system"), "{kind}");
        for t in &texts {
            let anchor = match t["align"].as_str() {
                Some("left") => "start",
                Some("center") => "middle",
                _ => "end",
            };
            assert_eq!(t["textAnchor"], anchor, "{kind}: {t}");
        }
        for item in all {
            for key in ["x", "y", "w", "h"] {
                if let Some(v) = item.get(key).and_then(Value::as_f64) {
                    assert!((-0.01..=240.01).contains(&v), "{kind}: {item}");
                }
            }
        }
    }
    // Pies and doughnuts are paths with arcs; a doughnut's has a hole.
    let pie = render(&wb, 10, 240.0, 150.0);
    let wedges = items(&pie, "path");
    assert_eq!(wedges.len(), 4, "one wedge per month");
    assert!(wedges.iter().all(|w| w["d"].as_array().is_some_and(|d| d.iter().filter(|c| c[0] == "A").count() == 1)));
    let doughnut = render(&wb, 11, 240.0, 150.0);
    assert!(items(&doughnut, "path").iter().all(|w| w["d"].as_array().is_some_and(|d| d.iter().filter(|c| c[0] == "A").count() == 2)));
    // A colour the file sets is kept; one equal to a GridCraft grey moves by one unit of blue.
    let stacked = render(&wb, 2, 240.0, 150.0);
    assert!(items(&stacked, "rect").iter().any(|r| r["fill"] == "#C00000"));
    let grey = render(&wb, 6, 240.0, 150.0);
    assert!(items(&grey, "rect").iter().any(|r| r["fill"] == "#D9D9DA"));
    // The y-axis title reads upward.
    let titled = render(&wb, 1, 240.0, 150.0);
    assert!(items(&titled, "text").iter().any(|t| t["text"] == "Amount" && t["rotation"] == -90.0));
}

#[test]
fn dark_appearance_changes_only_the_defaults() {
    let wb = charts();
    let request = |appearance: &str| RenderRequest {
        sheet: Some(0),
        chart: 2,
        width: 240.0,
        height: 150.0,
        scale: Some(2.0),
        appearance: Some(appearance.into()),
    };
    let light = wb.chart_render(&request("light")).expect("light");
    let dark = wb.chart_render(&request("dark")).expect("dark");
    assert_eq!(dark["appearance"], "dark");
    let (l, d) = (light["items"].as_array().expect("items"), dark["items"].as_array().expect("items"));
    assert_eq!(l.len(), d.len(), "the same layout");
    assert_eq!(d[1]["fill"], "#1F1F1F");
    let fills = |list: &[Value]| -> Vec<Value> { list.iter().filter(|i| i["type"] == "rect").skip(1).map(|i| i["fill"].clone()).collect() };
    assert_eq!(fills(l), fills(d), "series colours are the same in both");
    assert!(d.iter().filter(|i| i["type"] == "text").all(|t| t["font"]["color"] != "#595959"));
    // At scale 2 no stroke is thinner than one device pixel.
    assert!(d.iter().filter_map(|i| i["width"].as_f64().or_else(|| i["stroke"]["width"].as_f64())).all(|w| w >= 0.5));
}

#[test]
fn bad_requests_are_invalid() {
    let wb = charts();
    let bad = |chart: u32, width: f64, scale: Option<f64>, appearance: Option<&str>| {
        let request = RenderRequest { sheet: Some(0), chart, width, height: 100.0, scale, appearance: appearance.map(str::to_string) };
        wb.chart_render(&request).expect_err("refused").code
    };
    assert_eq!(bad(99, 100.0, None, None), ErrorCode::Invalid);
    assert_eq!(bad(1, 0.5, None, None), ErrorCode::Invalid);
    assert_eq!(bad(1, MAX_SIDE + 1.0, None, None), ErrorCode::Invalid);
    assert_eq!(bad(1, f64::NAN, None, None), ErrorCode::Invalid);
    assert_eq!(bad(1, 100.0, Some(17.0), None), ErrorCode::Invalid);
    assert_eq!(bad(1, 100.0, Some(0.5), None), ErrorCode::Invalid);
    assert_eq!(bad(1, 100.0, None, Some("sepia")), ErrorCode::Invalid);
    let other_sheet = RenderRequest { sheet: Some(1), chart: 1, width: 100.0, height: 100.0, scale: None, appearance: None };
    assert_eq!(wb.chart_render(&other_sheet).expect_err("no chart there").code, ErrorCode::Invalid);
}

/// Charts made by commands are listed and drawn too, and follow edits: a type change, a move,
/// and a delete.
#[test]
fn charts_made_by_commands_follow_edits() {
    let mut wb = SheetsWorkbook::create().expect("create");
    wb.run(1, "range.setValues", json!({"range": "A1", "values": [["Item", "Qty"], ["Tea", 3], ["Rice", 5]]})).expect("values");
    let made = wb.run(2, "insert.chart", json!({"range": "A1:B3", "type": "pie", "title": "Stock", "at": "D2"})).expect("chart");
    let id = made["result"]["chart"].as_u64().or_else(|| made["result"]["id"].as_u64()).expect("an id");
    let list = |wb: &SheetsWorkbook| wb.layout(&LayoutRequest::default()).expect("layout")["charts"].clone();
    let listed = list(&wb);
    assert_eq!((&listed[0]["id"], &listed[0]["kind"], &listed[0]["title"]), (&json!(id), &json!("pie"), &json!("Stock")));
    assert_eq!((&listed[0]["anchor"]["row"], &listed[0]["anchor"]["col"]), (&json!(1), &json!(3)));
    let request = RenderRequest { sheet: None, chart: id as u32, width: 300.0, height: 200.0, scale: None, appearance: None };
    assert_eq!(items(&wb.chart_render(&request).expect("render"), "path").len(), 2);
    wb.run(3, "chart.set", json!({"chart": id, "type": "bar"})).expect("type");
    assert_eq!(list(&wb)[0]["kind"], "barClustered");
    wb.run(4, "chart.delete", json!({"chart": id})).expect("delete");
    assert_eq!(list(&wb), json!([]));
    assert_eq!(wb.chart_render(&request).expect_err("gone").code, ErrorCode::Invalid);
}

/// Review I1: a chart of 255 series over 20,000 cells each (5.1 million points) is bounded
/// before GridCraft reads it: each series reads its share of 100,000 cells, at most 10,000
/// points are drawn, and the answer says what was cut. Built in memory, no generator.
#[test]
fn a_huge_chart_is_bounded_before_gridcraft_runs() {
    use gridcraft_model::{Anchor, Cell, Chart, ChartKind, LegendPos, Series, Sheet, Workbook};
    let mut wb = Workbook::new();
    let mut sheet = Sheet::new("Data");
    for r in 1..=20_000u32 {
        sheet.cells.set(gridcraft_core::CellRef::new(r, 1), Cell { value: gridcraft_core::Value::Number(f64::from(r)), ..Cell::default() });
    }
    let series =
        (0..255).map(|i| Series { name: Some(format!("\"S{i}\"")), values: "Data!$B$2:$B$20001".into(), ..Series::default() }).collect();
    sheet.charts.push(Chart {
        id: 1,
        kind: ChartKind::ColumnClustered,
        anchor: Anchor {
            cell: gridcraft_core::CellRef::new(0, 3),
            dx: 0.0,
            dy: 0.0,
            width: 480.0,
            height: 320.0,
            mode: Default::default(),
        },
        title: None,
        series,
        legend: LegendPos::Bottom,
        data_labels: true,
        data_table: None,
        hole_size: 75,
        first_slice_angle: 0,
        gridlines: true,
        style: 2,
        x_title: None,
        y_title: None,
        source: None,
        by_rows: false,
        pivot: None,
    });
    wb.sheets = vec![std::sync::Arc::new(sheet)];
    let started = std::time::Instant::now();
    let request = RenderRequest { sheet: Some(0), chart: 1, width: 480.0, height: 320.0, scale: None, appearance: None };
    let list = charts::render(&wb, &request).expect("renders");
    // Debug builds are about ten times slower than the apps' (the report has release timings).
    assert!(started.elapsed().as_secs_f64() < 30.0, "{:?}", started.elapsed());
    eprintln!("255 series x 20,000 cells: {:?}", started.elapsed());
    assert_eq!(list["truncated"], true);
    // Each series reads 392 of its 20,000 cells (99,960 in all), and every tenth point is drawn.
    assert_eq!(list["capped"], json!(["cells", "points"]));
    let marks = items(&list, "rect").len();
    assert!(marks <= MAX_POINTS + 300, "{marks} rects");
    assert!(list["items"].as_array().expect("items").len() <= charts::MAX_ITEMS);
    assert!(list.to_string().len() < charts::MAX_OUTPUT_BYTES, "{} bytes", list.to_string().len());
    // One series of 20,000 points per column, in a line chart: 80,000 points, downsampled to
    // at most 10,000.
    let mut wide = wb.clone();
    let sheet = std::sync::Arc::make_mut(&mut wide.sheets[0]);
    for c in 2..=4u32 {
        for r in 1..=20_000u32 {
            sheet.cells.set(gridcraft_core::CellRef::new(r, c), Cell { value: gridcraft_core::Value::Number(1.0), ..Cell::default() });
        }
    }
    let chart = &mut sheet.charts[0];
    chart.kind = ChartKind::Line;
    chart.data_labels = false;
    chart.series = ["B", "C", "D", "E"].iter().map(|c| Series { values: format!("Data!${c}:${c}"), ..Series::default() }).collect();
    let line = charts::render(&wide, &request).expect("renders");
    assert_eq!(line["capped"], json!(["points"]), "whole columns read only the used rows, then 80,000 points keep every eighth");
}

/// The skipped charts follow edits through their hidden names, and leave the list once a save
/// wrote the workbook without them.
#[test]
fn skipped_charts_follow_edits_and_go_after_a_save() {
    let mut wb = charts();
    let unsupported = |wb: &SheetsWorkbook, sheet: usize| -> Vec<Value> {
        wb.layout(&LayoutRequest { sheet: Some(sheet) }).expect("layout")["charts"]
            .as_array()
            .expect("charts")
            .iter()
            .filter(|c| c["kind"] == "unsupported")
            .cloned()
            .collect()
    };
    assert_eq!(unsupported(&wb, 0)[0]["anchor"]["row"], 60);
    wb.run(1, "home.insertRows", json!({"sheet": "Charts", "rows": "1:2"})).expect("insert");
    assert_eq!(unsupported(&wb, 0)[0]["anchor"]["row"], 62, "two rows above it");
    wb.run(2, "sheet.rename", json!({"sheet": "Charts", "name": "Pictures"})).expect("rename");
    assert_eq!(unsupported(&wb, 0).len(), 1, "renamed with its sheet");
    wb.run(3, "edit.undo", json!({})).expect("undo");
    assert_eq!(unsupported(&wb, 0).len(), 1);
    // The names stay out of every save and of the agent's outline.
    let saved = wb.save_as("xlsx").expect("save");
    let (reopened, _) = senko_sheets_engine::policy::open("saved.xlsx", &saved.bytes).expect("opens");
    assert!(reopened.names.iter().all(|n| !n.name.starts_with(charts::TRACKING_PREFIX)));
    assert!(unsupported(&wb, 0).is_empty(), "the save wrote the workbook without them");
}

/// A chart without a title shows its only series' name, and the list says so.
#[test]
fn an_auto_title_is_listed() {
    let mut wb = gridcraft_model::Workbook::new();
    let sheet = std::sync::Arc::make_mut(&mut wb.sheets[0]);
    sheet.cells.set(
        gridcraft_core::CellRef::new(0, 1),
        gridcraft_model::Cell { value: gridcraft_core::Value::Text("Qty".into()), ..Default::default() },
    );
    let mut chart = charts().workbook().expect("wb").sheets[0].charts[0].clone();
    chart.title = None;
    chart.series.truncate(1);
    chart.series[0].name = Some(format!("{}!$B$1", wb.sheets[0].name));
    std::sync::Arc::make_mut(&mut wb.sheets[0]).charts.push(chart);
    let listed = charts::modelled(&wb, 0);
    assert_eq!((&listed[0]["title"], &listed[0]["autoTitle"]), (&json!("Qty"), &json!(true)), "{}", listed[0]);
}

/// Review minor 1: at the largest size, every wedge's edges meet its arcs: the points next to an
/// arc are on it, computed from the rounded centre, radius and angles (no seam a host can see).
#[test]
fn arcs_meet_their_edges_at_the_largest_size() {
    let wb = charts();
    for chart in [10, 11, 25] {
        let list = render(&wb, chart, MAX_SIDE, MAX_SIDE);
        for path in items(&list, "path") {
            let d = path["d"].as_array().expect("d");
            for (i, c) in d.iter().enumerate() {
                if c[0] != "A" {
                    continue;
                }
                let f = |k: usize| c[k].as_f64().expect("number");
                let (cx, cy, r, a0) = (f(1), f(2), f(3), f(4));
                let (sx, sy) = (cx + r * a0.sin(), cy - r * a0.cos());
                let before = &d[i - 1];
                let (px, py) = (before[1].as_f64().expect("x"), before[2].as_f64().expect("y"));
                assert!((sx - px).hypot(sy - py) < 0.01, "chart {chart}: the arc starts {:.3} pt from its edge", (sx - px).hypot(sy - py));
            }
        }
    }
}

/// Review I2: a series formula reaches GridCraft only when it parses as a literal. A formula that
/// only starts like one (`{1}*SEQUENCE(…)`, or a `numLit` point value holding a formula, which
/// GridCraft joins into `{…}` unescaped) would make GridCraft build arrays of millions of cells;
/// it is dropped (`source`) before GridCraft evaluates anything. Built in memory, no generator.
#[test]
fn only_literals_and_references_reach_gridcraft() {
    use gridcraft_model::{Anchor, Chart, ChartKind, LegendPos, Series, Sheet, Workbook};
    let chart = |values: &[&str]| {
        let mut wb = Workbook::new();
        let mut sheet = Sheet::new("Data");
        sheet.charts.push(Chart {
            id: 1,
            kind: ChartKind::ColumnClustered,
            anchor: Anchor {
                cell: gridcraft_core::CellRef::new(0, 3),
                dx: 0.0,
                dy: 0.0,
                width: 480.0,
                height: 320.0,
                mode: Default::default(),
            },
            title: None,
            series: values.iter().map(|v| Series { values: (*v).into(), ..Series::default() }).collect(),
            legend: LegendPos::Bottom,
            data_labels: true,
            data_table: None,
            hole_size: 75,
            first_slice_angle: 0,
            gridlines: true,
            style: 2,
            x_title: None,
            y_title: None,
            source: None,
            by_rows: false,
            pivot: None,
        });
        wb.sheets = vec![std::sync::Arc::new(sheet)];
        wb
    };
    let request = RenderRequest { sheet: Some(0), chart: 1, width: 480.0, height: 320.0, scale: None, appearance: None };
    // Literals are drawn: an array of numbers, a negative number, strings, booleans.
    let ok = charts::render(&chart(&["{1,2,3}", "{-1;2.5}", "7", "{\"a\",TRUE,#N/A}"]), &request).expect("renders");
    assert_eq!(ok["truncated"], false, "{}", ok["capped"]);
    assert!(items(&ok, "rect").len() >= 3, "the literal points are drawn");
    // Formulas that only look like literals never reach GridCraft's evaluator.
    for bad in ["{1}*SEQUENCE(10000000)", "\"a\"&REPT(\"b\",30000)", "{1,SEQUENCE(10000000)}", "7+SEQUENCE(10000000)", "-SEQUENCE(9)"] {
        let started = std::time::Instant::now();
        let list = charts::render(&chart(&[bad]), &request).expect("renders");
        assert_eq!(list["capped"], json!(["source"]), "{bad}");
        assert!(started.elapsed().as_secs_f64() < 2.0, "{bad}: {:?}", started.elapsed());
    }
}
