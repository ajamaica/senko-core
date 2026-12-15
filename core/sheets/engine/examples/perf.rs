//! R5a item 7: how long the grid's reads take on large sheets. Two workbooks:
//!
//! - **large:** 100,000 rows by 10 columns (1,000,000 cells, just under the engine's
//!   1,048,576-cell open limit), opened from CSV text as iOS's timing test opens it (an `.xlsx`
//!   that size is over GridCraft's 2,097,152-element XML cap, so it would not open; the example
//!   checks both), then styled as that test styles it: number formats on C and G, a font colour
//!   on E, a bold filled header.
//! - **styled:** 10,000 rows by 20 columns, built through commands, with banded fills, borders on
//!   every cell, bold and coloured fonts, wrapped text and number formats.
//!
//! For each, in en-US and with German separators: `SS_LAYOUT` cold and warm, a 50 × 15 viewport
//! tile at the top, middle and bottom, and a scroll of 200 tiles down the sheet (each 50 rows on),
//! as the grid asks while scrolling.
//!
//!     cargo run --profile fast -p senko-sheets-engine --example perf
//!
//! `PERF_LIMITS=1` first shows the limits: a 100,000 x 30 CSV, and the large sheet as `.xlsx`.
use std::time::Instant;

use senko_sheets_engine::layout::LayoutRequest;
use senko_sheets_engine::viewport::ViewportRequest;
use senko_sheets_engine::{Command, SheetsWorkbook};
use serde_json::json;

fn run(wb: &mut SheetsWorkbook, id: &str, params: serde_json::Value) {
    let revision = wb.revision();
    wb.run(revision, id, params).unwrap_or_else(|e| panic!("{id}: {e:?}"));
}

fn ms(f: impl FnOnce()) -> f64 {
    let start = Instant::now();
    f();
    start.elapsed().as_secs_f64() * 1000.0
}

/// A tile as the bridge answers it: the viewport and its JSON text.
fn tile(wb: &SheetsWorkbook, row: u32) -> usize {
    wb.viewport_bytes(&ViewportRequest { sheet: Some(0), row, col: 0, rows: 50, cols: 15 }).expect("viewport").len()
}

fn measure(name: &str, wb: &SheetsWorkbook, rows: u32) {
    let cold = ms(|| {
        wb.layout(&LayoutRequest { sheet: Some(0) }).expect("layout");
    });
    let warm = ms(|| {
        wb.layout(&LayoutRequest { sheet: Some(0) }).expect("layout");
    });
    let tiles: Vec<f64> = [0, rows / 2, rows - 50]
        .iter()
        .map(|&r| {
            ms(|| {
                let _ = tile(wb, r);
            })
        })
        .collect();
    let mut steps = Vec::new();
    for i in 0..200u32 {
        let row = (i * 50).min(rows - 50);
        steps.push(ms(|| {
            let _ = tile(wb, row);
        }));
    }
    steps.sort_by(f64::total_cmp);
    let total: f64 = steps.iter().sum();
    println!(
        "{name}: layout cold {cold:.2} ms, warm {warm:.2} ms; tile top {:.2}, middle {:.2}, bottom {:.2} ms; scroll of 200 tiles {total:.1} ms (median {:.2}, p95 {:.2}, max {:.2})",
        tiles[0], tiles[1], tiles[2], steps[100], steps[190], steps[199]
    );
}

/// The large sheet's CSV text: iOS's `testScrollingAHundredThousandRowSheetTiming` rows.
fn large_csv(rows: u32) -> String {
    let mut text = String::with_capacity(rows as usize * 80);
    for row in 0..rows {
        let r = f64::from(row);
        text += &format!(
            "Item {row},{row},{},{},{},Note {},{},{},R{},{}\n",
            r * 1.25,
            if row % 7 == 0 { "Seven" } else { "" },
            u64::from(row) * 3,
            row % 13,
            -r / 3.0,
            if row % 2 == 0 { "TRUE" } else { "FALSE" },
            row % 101,
            f64::from(row % 997) / 7.0
        );
    }
    text
}

fn large() -> SheetsWorkbook {
    let text = large_csv(100_000);
    let start = Instant::now();
    let mut wb = SheetsWorkbook::open("Huge.csv", text.as_bytes()).expect("open the CSV");
    println!("large: the 100,000 x 10 CSV opened in {:.0} ms", start.elapsed().as_secs_f64() * 1000.0);
    run(&mut wb, "home.numberFormat", json!({"range": "C1:C100000", "code": "#,##0.00;[Red]-#,##0.00"}));
    run(&mut wb, "home.fillColor", json!({"range": "A1:J1", "color": "#DDEBF7"}));
    run(&mut wb, "home.bold", json!({"range": "A1:J1", "on": true}));
    run(&mut wb, "home.fontColor", json!({"range": "E1:E100000", "color": "#1F3864"}));
    run(&mut wb, "home.numberFormat", json!({"range": "G1:G100000", "code": "0.00;[Color 9]-0.00"}));
    wb
}

/// The limits: 100,000 x 30 is over the cell limit as CSV, and 100,000 x 10 as `.xlsx` is over
/// the XML cap (Senko's save refuses to write a file it couldn't open again).
fn limits() {
    let wide: String = (0..100_000).map(|r| format!("{r}{}\n", ",1".repeat(29))).collect();
    let refused = SheetsWorkbook::open("Wide.csv", wide.as_bytes()).err().map(|e| format!("{:?} {:?}", e.code, e.reason));
    println!("limits: a 100,000 x 30 CSV: {}", refused.as_deref().unwrap_or("opened"));
    let mut wb = SheetsWorkbook::open("Huge.csv", large_csv(100_000).as_bytes()).expect("csv");
    // Senko's save opens what it wrote again, so the cap shows at the save.
    let saved = wb.save_as("xlsx").err().map(|e| format!("{:?} {:?}: {}", e.code, e.reason, e.message));
    println!("limits: the 100,000 x 10 sheet saved as .xlsx: {}", saved.as_deref().unwrap_or("saved"));
}

fn styled() -> SheetsWorkbook {
    let mut wb = SheetsWorkbook::create().expect("create");
    let first: Vec<serde_json::Value> =
        (0..20).map(|c| if c % 4 == 0 { json!(format!("Label {c} with longer text")) } else { json!(c as f64 + 0.25) }).collect();
    run(&mut wb, "range.setValues", json!({"range": "A1", "values": [first]}));
    let revision = wb.revision();
    wb.edit(revision, &[Command { id: "edit.fillDown".into(), params: json!({"range": "A1:T10000"}) }]).expect("fill");
    run(&mut wb, "home.borders", json!({"range": "A1:T10000", "preset": "all"}));
    for band in 0..250u32 {
        let top = band * 40 + 1;
        let color = ["#FFF2CC", "#DDEBF7", "#E2EFDA", "#FCE4D6"][(band % 4) as usize];
        run(&mut wb, "home.fillColor", json!({"range": format!("A{top}:T{}", top + 19), "color": color}));
        run(&mut wb, "home.bold", json!({"range": format!("A{top}:T{top}"), "on": true}));
        run(&mut wb, "home.fontColor", json!({"range": format!("B{}:E{}", top + 20, top + 39), "color": "#C00000"}));
    }
    run(&mut wb, "home.wrapText", json!({"range": "A:A", "on": true}));
    run(&mut wb, "home.numberFormat", json!({"range": "B:D", "code": "#,##0.00;[Red](#,##0.00)"}));
    wb
}

/// German separators and names: numbers go through the locale rewrite (numfmt step 2).
fn german(wb: &mut SheetsWorkbook) {
    let locale = senko_sheets_engine::SheetLocale::from_json(&json!({"decimalSeparator": ",", "groupingSeparator": "."})).expect("locale");
    wb.set_locale(locale).expect("set locale");
}

/// Everything runs on one Senko worker, as the bridge runs it: no thread per call.
fn main() {
    senko_sheets_engine::worker::spawn(run_all).expect("worker").join().expect("join");
}

fn run_all() {
    // `PERF_LOOP=1`: only the styled workbook's tiles, in a loop, for a profiler to sample.
    if std::env::var_os("PERF_LOOP").is_some() {
        let mut fancy = styled();
        german(&mut fancy);
        let start = Instant::now();
        let mut n = 0u32;
        while start.elapsed().as_secs() < 20 {
            let _ = tile(&fancy, (n * 50) % 9_950);
            n += 1;
        }
        println!("{n} tiles in 20 s: {:.3} ms each", 20_000.0 / f64::from(n));
        return;
    }
    if std::env::var_os("PERF_LIMITS").is_some() {
        limits();
    }
    let built = Instant::now();
    let mut big = large();
    println!("large built in {:.1} s", built.elapsed().as_secs_f64());
    measure("large 100,000 x 10, en-US", &big, 100_000);
    german(&mut big);
    measure("large 100,000 x 10, de", &big, 100_000);
    drop(big);
    let built = Instant::now();
    let mut fancy = styled();
    println!("styled built in {:.1} s", built.elapsed().as_secs_f64());
    measure("styled 10,000 x 20, en-US", &fancy, 10_000);
    german(&mut fancy);
    measure("styled 10,000 x 20, de", &fancy, 10_000);
}
