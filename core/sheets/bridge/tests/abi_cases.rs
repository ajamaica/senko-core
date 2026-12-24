//! Builds and checks `src/shared/sheets/senko-core-abi-cases.json`: the number-format cases, the
//! hostile files, the structure files and the test workbooks as `ss_call` requests, plus sheet
//! layouts and sheet lists for the native viewer, saves with their warnings, and the editing
//! commands of `src/shared/sheets/editing-commands.md` run step by step, with the answers the
//! Rust core gives through the ABI. The Swift (SenkoTests/Sheets) and Kotlin
//! (androidTest office/sheets) conformance tests replay the same file through their wrappers, so
//! all three levels agree. `SENKO_WRITE_ABI_CASES=1 cargo test --test abi_cases` regenerates it;
//! review the diff.
#![allow(unsafe_code)]
use senko_sheets_bridge::*;
use serde_json::{Value, json};
use std::path::PathBuf;

/// 66 number formats, 32 hostile files, 10 structure files, 13 test workbooks and 5 more
/// workbooks opened, 6 layouts, 3 sheet lists, 2 viewports of their own, 8 saves, 2 saves opened
/// again, 7 PDF exports, 23 editing scripts, 13 agent scripts and 7 chart scripts. The Swift and Kotlin replays
/// assert the same count.
const CASES: usize = 202;

/// Workbooks opened like the folders' files (their viewport and warnings pinned): the viewer's,
/// a reader file with a chart (the `charts` warning), and one with every chart kind and two
/// charts GridCraft skips (`chart_unsupported`).
const OPENS: [&str; 5] = [
    "viewer/v01-date-filter.xlsx",
    "viewer/v02-auto-rows.xlsx",
    "viewer/v03-unkept-parts.xlsx",
    "reader/r01-shared-parts.xlsx",
    "reader/r06-charts.xlsx",
];

/// Viewport cases with a rectangle of their own: a file and the request.
const VIEWS: [(&str, &str); 2] = [
    // The merge A1:C1 starts left of the rectangle: its top-left cell comes back too, first.
    ("files/f04-layout.xlsx", r#"{"sheet":0,"row":0,"col":1,"rows":3,"cols":3}"#),
    // Automatic row heights beside stored ones (autorows): every kind of row in the file.
    ("viewer/v02-auto-rows.xlsx", r#"{"sheet":0,"row":0,"col":0,"rows":12,"cols":4}"#),
];

/// Saves: a file (or a blank workbook), steps run first, the format. The answer pins the
/// metadata's warnings (spec §5.6; src/shared/sheets/warnings.md).
const SAVES: [(&str, Option<&str>, &[&str], &str); 8] = [
    ("macros left out of an .xlsx", Some("files/f05-macro.xlsm"), &[], "xlsx"),
    ("macros kept in an .xlsm", Some("files/f05-macro.xlsm"), &[], "xlsm"),
    ("a CSV keeps one sheet", Some("files/f04-layout.xlsx"), &[], "csv"),
    ("a CSV saves formulas as values", Some("files/f02-formulas.xlsx"), &[], "csv"),
    (
        "a TSV of two sheets with formulas",
        None,
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1,"=A1+1"]]}}"##,
            r##"{"id":"home.insertSheet","params":{"name":"Notes"}}"##,
            r##"{"id":"sheet.activate","params":{"sheet":0}}"##,
        ],
        "tsv",
    ),
    ("a CSV without formulas", Some("files/f01-values.xlsx"), &[], "csv"),
    ("open warnings come back with a save", Some("viewer/v03-unkept-parts.xlsx"), &[], "xlsx"),
    // R5: Senko doesn't write .xls; the host writes a new .xlsx.
    ("an .xls saved as .xlsx", Some("structure/s05-legacy.xls"), &[], "xlsx"),
];

/// PDF exports (R5): a file and the `SS_SAVE_AS` request. The answer pins the metadata (with
/// `pages`), the file's first eight bytes and whether it ends with `%%EOF`, not the whole bytes.
const PDFS: [(&str, &str, &str); 7] = [
    ("every sheet", "files/f04-layout.xlsx", "pdf"),
    ("one sheet in landscape on A4", "files/f04-layout.xlsx", r#"{"format":"pdf","sheet":0,"orientation":"landscape","paper":"A4"}"#),
    ("a range on one page", "files/f02-formulas.xlsx", r#"{"format":"pdf","sheets":"active","range":"A1:B3","fit":"page"}"#),
    ("one page wide", "files/f10-sizes.xlsx", r#"{"format":"pdf","sheet":0,"fit":"width"}"#),
    ("charts", "reader/r06-charts.xlsx", r#"{"format":"pdf","sheet":0}"#),
    ("an unknown paper", "files/f04-layout.xlsx", r#"{"format":"pdf","paper":"Napkin"}"#),
    ("options for another format", "files/f04-layout.xlsx", r#"{"format":"xlsx","sheet":0}"#),
];

/// Saves opened again: a file, the format, and the `Application` the saved package's
/// `docProps/app.xml` is rewritten to (`None`: as GridCraft wrote it). The answer pins the warnings
/// of the second open. A file GridCraft saved doesn't warn about chart formatting again; one that
/// names another program does.
const RESAVES: [(&str, &str, &str, Option<&str>); 2] = [
    ("a chart file saved by GridCraft", "reader/r01-shared-parts.xlsx", "xlsx", None),
    ("a chart file saved by Excel", "reader/r01-shared-parts.xlsx", "xlsx", Some("Microsoft Excel")),
];

/// The `docProps/app.xml` a rewritten package gets. The Swift and Kotlin replays write the same
/// text.
fn app_xml(application: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Properties xmlns="http://schemas.openxmlformats.org/officeDocument/2006/extended-properties"><Application>{application}</Application></Properties>"#
    )
}

/// The package with `docProps/app.xml` replaced; every other part is copied as it is.
fn with_application(package: &[u8], application: &str) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut source = zip::ZipArchive::new(Cursor::new(package)).expect("a saved package");
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let mut replaced = false;
    for i in 0..source.len() {
        let entry = source.by_index_raw(i).expect("entry");
        if entry.name() == "docProps/app.xml" {
            out.start_file("docProps/app.xml", zip::write::SimpleFileOptions::default()).expect("start");
            out.write_all(app_xml(application).as_bytes()).expect("write");
            replaced = true;
        } else {
            out.raw_copy_file(entry).expect("copy");
        }
    }
    assert!(replaced, "the saved package has a docProps/app.xml");
    out.finish().expect("finish").into_inner()
}

/// An editing script: steps run in order at the current revision (`SS_RUN`, or `SS_EDIT` for a
/// step that is a JSON array, or `SS_LAYOUT` of the active sheet for the step `layout`, as a grid
/// reads one between edits; `charts` and `outline` read its chart list and its outline), then the probes. Each is a row of editing-commands.md. Agent
/// scripts (agent.md) add four kinds of step: `agent {…}` (`SS_AGENT`), `prepare […]`
/// (`SS_PREPARE_EDIT`), `commit` (`SS_COMMIT_EDIT`) and `locale {…}` (`SS_SET_LOCALE`).
struct Script {
    name: &'static str,
    file: Option<&'static str>,
    steps: &'static [&'static str],
    /// A viewport request read after the steps.
    view: Option<&'static str>,
    /// Whether the sheet list and active sheet are read after the steps.
    inspect: bool,
    /// Whether `SS_COMMANDS` is read after the steps, for each command editing-commands.md names.
    commands: bool,
}

const fn script(name: &'static str, steps: &'static [&'static str], view: &'static str) -> Script {
    Script { name, file: None, steps, view: Some(view), inspect: false, commands: false }
}

const SCRIPTS: [Script; 28] = [
    script(
        "selection",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1,2],[3,4]]}}"##,
            r##"{"id":"selection.set","params":{"range":"A1:B2","active":"B2"}}"##,
            r##"{"id":"home.bold","params":{}}"##,
            r##"{"id":"cell.get","params":{}}"##,
        ],
        r##"{"row":0,"col":0,"rows":2,"cols":2}"##,
    ),
    script(
        "clipboard",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Tea",3],["Rice",1.5]]}}"##,
            r##"{"id":"home.bold","params":{"range":"A1:B1","on":true}}"##,
            r##"{"id":"edit.copy","params":{"range":"A1:B2"}}"##,
            r##"{"id":"edit.copy","params":{"range":"A1:B2","html":true}}"##,
            r##"{"id":"edit.paste","params":{"at":"D1","text":"Tea\t3\nRice\t1.5\n"}}"##,
            r##"{"id":"edit.paste","params":{"at":"D4","text":"x\t1.5\ny\t=1+1"}}"##,
            r##"{"id":"edit.cut","params":{"range":"A2:B2"}}"##,
            r##"{"id":"edit.paste","params":{"at":"A7"}}"##,
            r##"{"id":"edit.paste","params":{"at":"A9"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":9,"cols":5}"##,
    ),
    script(
        "fill",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1,"=A1*2","Mon",5]]}}"##,
            r##"{"id":"edit.fillDown","params":{"range":"A1:B3"}}"##,
            r##"{"id":"edit.fillRight","params":{"range":"D1:F1"}}"##,
            r##"{"id":"edit.autoFill","params":{"source":"C1","target":"C1:C4"}}"##,
            r##"{"id":"range.setValues","params":{"range":"H1","values":[[2],[4]]}}"##,
            r##"{"id":"edit.autoFill","params":{"source":"H1:H2","target":"H1:H5"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":5,"cols":8}"##,
    ),
    script(
        "structure",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1,2,3],[4,5,6],[7,8,9]]}}"##,
            r##"{"id":"home.insertRows","params":{"rows":"2:2"}}"##,
            r##"{"id":"home.insertColumns","params":{"cols":"B:B"}}"##,
            r##"{"id":"home.deleteRows","params":{"rows":"1:1"}}"##,
            r##"{"id":"home.deleteColumns","params":{"cols":"D:D"}}"##,
            r##"{"id":"home.fillColor","params":{"range":"A1:C1","color":"#FFFF00"}}"##,
            r##"{"id":"edit.clearContents","params":{"range":"A1"}}"##,
            r##"{"id":"edit.clearFormats","params":{"range":"C1"}}"##,
            r##"{"id":"edit.clearAll","params":{"range":"A3"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":4,"cols":4}"##,
    ),
    Script {
        name: "sheets",
        file: None,
        steps: &[
            r##"{"id":"home.insertSheet","params":{"name":"Data"}}"##,
            r##"{"id":"home.insertSheet","params":{}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":"Data","name":"Facts"}}"##,
            r##"{"id":"sheet.move","params":{"sheet":"Facts","to":0}}"##,
            r##"{"id":"sheet.move","params":{"sheet":"Facts","to":3,"copy":true}}"##,
            r##"{"id":"sheet.hide","params":{"sheet":"Sheet2"}}"##,
            r##"{"id":"sheet.unhide","params":{"sheet":"Sheet2"}}"##,
            r##"{"id":"home.deleteSheet","params":{"sheet":"Facts (2)"}}"##,
            r##"{"id":"sheet.activate","params":{"sheet":1}}"##,
        ],
        view: None,
        inspect: true,
        commands: false,
    },
    Script {
        name: "sheet names",
        file: None,
        steps: &[
            r##"{"id":"home.insertSheet","params":{"name":"ÄBC"}}"##,
            r##"{"id":"home.insertSheet","params":{"name":"äbc"}}"##,
            r##"{"id":"home.insertSheet","params":{"name":"sheet1"}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":0,"name":"History"}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":0,"name":"Q1/Q2"}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":0,"name":"'Quoted"}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":0,"name":"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx"}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":0,"name":""}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":"ÄBC","name":"äbc"}}"##,
            r##"{"id":"sheet.move","params":{"sheet":0,"to":2,"copy":true}}"##,
            r##"[{"id":"sheet.rename","params":{"sheet":0,"name":"Fine"}},{"id":"home.insertSheet","params":{"name":"a:b"}}]"##,
        ],
        view: None,
        inspect: true,
        commands: false,
    },
    script(
        "number formats",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1234.5,1234.5,1234.5,1234.5,45000.75,0.25,45000.75,1234.5,1234.5,1234.5,1234.5]]}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","format":"General"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"B1","format":"Number"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"C1","format":"Currency"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"D1","format":"Accounting"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"E1","format":"Short Date"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"F1","format":"Percentage"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"G1","format":"Time"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"H1","format":"Text"}}"##,
            r##"{"id":"cell.set","params":{"cell":"H1","input":"007"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"I1","code":"0.000"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"J1","code":"\"€\"#,##0.00"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"K1","code":"_(\"€\"* #,##0.00_);_(\"€\"* \\(#,##0.00\\);_(\"€\"* \"-\"??_);_(@_)"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":1,"cols":11}"##,
    ),
    script(
        "font",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Bold","Italic","Underline","Strike","Size","Family","Colour"]]}}"##,
            r##"{"id":"home.bold","params":{"range":"A1","on":true}}"##,
            r##"{"id":"home.italic","params":{"range":"B1"}}"##,
            r##"{"id":"home.underline","params":{"range":"C1","on":true,"style":"double"}}"##,
            r##"{"id":"home.strikethrough","params":{"range":"D1","on":true}}"##,
            r##"{"id":"home.fontSize","params":{"range":"E1","size":14}}"##,
            r##"{"id":"home.fontName","params":{"range":"F1","name":"Arial"}}"##,
            r##"{"id":"home.fontColor","params":{"range":"G1","color":"#C00000"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":1,"cols":7}"##,
    ),
    script(
        "fill and borders",
        &[
            r##"{"id":"home.fillColor","params":{"range":"A1","color":"#FFFF00"}}"##,
            r##"{"id":"home.fillColor","params":{"range":"B1","color":{"theme":4,"tint":0.6}}}"##,
            r##"{"id":"home.fillColor","params":{"range":"C1","color":"#FF0000"}}"##,
            r##"{"id":"home.fillColor","params":{"range":"C1","color":"none"}}"##,
            r##"{"id":"home.borders","params":{"range":"A3:B4","preset":"all"}}"##,
            r##"{"id":"home.borders","params":{"range":"D3:E4","preset":"outside","style":"thick","color":"#FF0000"}}"##,
            r##"{"id":"home.borders","params":{"range":"G3","preset":"bottom","style":"double"}}"##,
            r##"{"id":"home.borders","params":{"range":"A3","preset":"none"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":4,"cols":7}"##,
    ),
    script(
        "alignment",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Left","Center","Right","Top","Middle","Bottom","Wrap this long text"]]}}"##,
            r##"{"id":"home.alignLeft","params":{"range":"A1"}}"##,
            r##"{"id":"home.alignCenter","params":{"range":"B1"}}"##,
            r##"{"id":"home.alignRight","params":{"range":"C1"}}"##,
            r##"{"id":"home.alignTop","params":{"range":"D1"}}"##,
            r##"{"id":"home.alignMiddle","params":{"range":"E1"}}"##,
            r##"{"id":"home.alignBottom","params":{"range":"F1"}}"##,
            r##"{"id":"home.wrapText","params":{"range":"G1","on":true}}"##,
            r##"{"id":"range.setValues","params":{"range":"A3","values":[["Merged","lost"]]}}"##,
            r##"{"id":"home.mergeCenter","params":{"range":"A3:B4"}}"##,
            r##"{"id":"home.mergeCells","params":{"range":"D3:E4"}}"##,
            r##"{"id":"home.mergeAcross","params":{"range":"G3:H4"}}"##,
            r##"{"id":"home.unmergeCells","params":{"range":"D3:E4"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":4,"cols":8}"##,
    ),
    script(
        "sort and filter",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Item","Qty"],["Tea",3],["Rice",1],["Milk",2]]}}"##,
            r##"{"id":"data.sortAscending","params":{"range":"A1:B4","column":"B"}}"##,
            r##"{"id":"data.sortDescending","params":{"range":"A1:B4","column":"A"}}"##,
            r##"{"id":"data.filter","params":{"range":"A1:B4"}}"##,
            r##"{"id":"data.filter","params":{"range":"A1:B4"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":4,"cols":2}"##,
    ),
    script(
        "row heights and column widths",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Width","A long piece of text"]]}}"##,
            r##"{"id":"home.rowHeight","params":{"rows":"1:1","height":40}}"##,
            r##"{"id":"home.rowHeight","params":{"rows":"2:3","height":24}}"##,
            r##"{"id":"home.columnWidth","params":{"cols":"A:A","width":100}}"##,
            r##"{"id":"home.columnWidth","params":{"cols":"C:C","chars":12}}"##,
            r##"{"id":"home.autofitColumnWidth","params":{"cols":"B:B"}}"##,
            r##"{"id":"home.autofitRowHeight","params":{"rows":"1:1"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":3,"cols":3}"##,
    ),
    Script {
        name: "history",
        file: None,
        steps: &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"1"}}"##,
            r##"{"id":"cell.set","params":{"cell":"A2","input":"2"}}"##,
            r##"{"id":"edit.undo","params":{}}"##,
            r##"{"id":"history.list","params":{}}"##,
            r##"{"id":"edit.redo","params":{}}"##,
            r##"[{"id":"cell.set","params":{"cell":"A3","input":"3"}},{"id":"home.bold","params":{"range":"A1:A3","on":true}}]"##,
            r##"{"id":"history.list","params":{}}"##,
            r##"{"id":"edit.undo","params":{"steps":2}}"##,
            r##"{"id":"edit.undo","params":{}}"##,
            r##"{"id":"edit.undo","params":{}}"##,
            r##"{"id":"history.list","params":{}}"##,
        ],
        view: Some(r##"{"row":0,"col":0,"rows":3,"cols":1}"##),
        inspect: false,
        commands: false,
    },
    script(
        "automatic row heights",
        &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"Turned text"}}"##,
            r##"{"id":"home.orientation","params":{"range":"A1","angle":90}}"##,
            r##"{"id":"cell.set","params":{"cell":"A2","input":"Big"}}"##,
            r##"{"id":"home.fontSize","params":{"range":"A2","size":20}}"##,
        ],
        r##"{"row":0,"col":0,"rows":3,"cols":1}"##,
    ),
    // Review I1: a stored height that goes away with no cell changed, after a layout measured
    // the whole sheet, gives the row back its measured height (53.25 pt), not the default.
    script(
        "auto-fit a custom row of turned text",
        &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"Turned text"}}"##,
            r##"{"id":"home.orientation","params":{"range":"A1","angle":90}}"##,
            r##"{"id":"home.rowHeight","params":{"rows":"1:1","height":30}}"##,
            "layout",
            r##"{"id":"home.autofitRowHeight","params":{"rows":"1:1"}}"##,
            "layout",
        ],
        r##"{"row":0,"col":0,"rows":1,"cols":1}"##,
    ),
    script(
        "undo a row height after the sheet was measured again",
        &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"Turned text"}}"##,
            r##"{"id":"home.orientation","params":{"range":"A1","angle":90}}"##,
            r##"{"id":"home.rowHeight","params":{"rows":"1:1","height":30}}"##,
            r##"{"id":"home.columnWidth","params":{"cols":"B:B","width":100}}"##,
            "layout",
            r##"{"id":"edit.undo","params":{}}"##,
            "layout",
            r##"{"id":"edit.undo","params":{}}"##,
            "layout",
        ],
        r##"{"row":0,"col":0,"rows":1,"cols":1}"##,
    ),
    // The table's commands the other scripts only find enabled. `home.accounting` puts its
    // `symbol` in the accounting code: the € request shows a euro.
    script(
        "the table's other commands",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1],[null],[null],[null]]}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"A1:A4","direction":"columns","type":"linear","step":2}}"##,
            r##"{"id":"edit.copy","params":{"range":"A1:A4"}}"##,
            r##"{"id":"edit.pasteSpecial","params":{"what":"values","at":"B1"}}"##,
            r##"{"id":"edit.clearClipboard","params":{}}"##,
            r##"{"id":"range.setValues","params":{"range":"D1","values":[["Item","Qty"],["Tea",3],["Rice",1]]}}"##,
            r##"{"id":"data.sort","params":{"range":"D1:E3","header":true,"keys":[{"column":"E","order":"asc"}]}}"##,
            r##"{"id":"data.filter","params":{"range":"D1:E3"}}"##,
            r##"{"id":"data.clearFilter","params":{}}"##,
            r##"{"id":"range.setValues","params":{"range":"G1","values":[[0.25,1234.5]]}}"##,
            r##"{"id":"home.percent","params":{"range":"G1"}}"##,
            r##"{"id":"home.accounting","params":{"range":"H1","symbol":"€"}}"##,
        ],
        r##"{"row":0,"col":0,"rows":4,"cols":8}"##,
    ),
    // R5: the PivotTable commands of editing-commands.md, "Pivot tables".
    Script {
        name: "pivot tables",
        file: None,
        steps: &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Region","Product","Sales","Date"],["North","Tea",10,45292],["South","Tea",20,45323],["North","Rice",5,45352],["South","Rice",15,45383],["North","Tea",7,45413],["East","Milk",12,45444]]}}"##,
            r##"{"id":"insert.pivotTable","params":{"source":"A1:D7","destination":"Sheet1!F2","name":"Sales","rows":["Region"],"values":["Sales"]}}"##,
            r##"{"id":"pivot.fields","params":{"pivot":"Sales"}}"##,
            r##"{"id":"pivot.addField","params":{"pivot":"Sales","field":"Product","area":"columns"}}"##,
            r##"{"id":"pivot.valueSettings","params":{"pivot":"Sales","field":"Sum of Sales","func":"average","numberFormat":"0.0"}}"##,
            r##"{"id":"pivot.moveField","params":{"pivot":"Sales","field":"Product","from":"columns","to":"rows"}}"##,
            r##"{"id":"pivot.moveField","params":{"pivot":"Sales","field":"Product","from":"rows","to":"rows","position":0}}"##,
            r##"{"id":"pivot.filter","params":{"pivot":"Sales","field":"Region","selected":["North","South"]}}"##,
            r##"{"id":"pivot.sort","params":{"pivot":"Sales","field":"Region","order":"desc"}}"##,
            r##"{"id":"pivot.collapse","params":{"pivot":"Sales","field":"Product","items":["Rice"]}}"##,
            r##"{"id":"pivot.layout","params":{"pivot":"Sales","layout":"tabular","subtotals":"none"}}"##,
            r##"{"id":"pivot.reportLayout","params":{"pivot":"Sales","layout":"outline"}}"##,
            r##"{"id":"pivot.subtotals","params":{"pivot":"Sales","mode":"bottom"}}"##,
            r##"{"id":"pivot.grandTotals","params":{"pivot":"Sales","mode":"rows"}}"##,
            r##"{"id":"pivot.style","params":{"pivot":"Sales","style":"PivotStyleMedium9"}}"##,
            r##"{"id":"pivot.valueSettings","params":{"pivot":"Sales","field":"Average of Sales","showAs":"percentOfGrandTotal"}}"##,
            r##"{"id":"pivot.layout","params":{"pivot":"Sales","grandTotalsRows":false,"grandTotalsCols":false,"showHeaders":false}}"##,
            r##"{"id":"pivot.valueSettings","params":{"pivot":"Sales","field":"Average of Sales","showAs":"normal"}}"##,
            r##"{"id":"pivot.layout","params":{"pivot":"Sales","grandTotalsRows":true,"showHeaders":true}}"##,
            r##"{"id":"cell.set","params":{"cell":"C2","input":"100"}}"##,
            r##"{"id":"pivot.refresh","params":{"pivot":"Sales"}}"##,
            r##"{"id":"pivot.removeField","params":{"pivot":"Sales","field":"Product"}}"##,
            r##"{"id":"pivot.list","params":{}}"##,
        ],
        view: Some(r##"{"row":0,"col":5,"rows":8,"cols":4}"##),
        inspect: false,
        commands: false,
    },
    Script {
        name: "pivot tables: refusals, replace, calculated fields, dates and charts",
        file: None,
        steps: &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Region","Product","Sales","Date"],["North","Tea",10,45292],["South","Tea",20,45323],["North","Rice",5,45352],["South","Rice",15,45383],["North","Tea",7,45413],["East","Milk",12,45444]]}}"##,
            r##"{"id":"cell.set","params":{"cell":"F3","input":"in the way"}}"##,
            r##"{"id":"insert.recommendedPivotTables","params":{"source":"A1:D7"}}"##,
            r##"{"id":"insert.recommendedPivotTables","params":{"source":"A1:D7","apply":1,"destination":"Sheet1!K20"}}"##,
            r##"{"id":"insert.pivotTable","params":{"source":"A1:D7","destination":"Sheet1!F2","name":"Sales","rows":["Region"],"values":["Sales"]}}"##,
            r##"{"id":"insert.pivotTable","params":{"source":"A1:D7","destination":"Sheet1!F2","name":"Sales","rows":["Region"],"values":["Sales"],"replace":true}}"##,
            r##"{"id":"pivot.addField","params":{"pivot":"Sales","field":"Nope","area":"rows"}}"##,
            r##"{"id":"pivot.addField","params":{"pivot":"Sales","field":"Date","area":"columns"}}"##,
            r##"{"id":"pivot.group","params":{"pivot":"Sales","field":"Date","by":"quarters"}}"##,
            r##"{"id":"pivot.calculatedField","params":{"pivot":"Sales","name":"Tax","formula":"=Sales*0.1"}}"##,
            r##"{"id":"pivot.grandTotals","params":{"pivot":"Sales","mode":"off"}}"##,
            r##"{"id":"insert.pivotChart","params":{"pivot":"Sales","type":"column","at":"F14"}}"##,
            r##"{"id":"pivot.addField","params":{"pivot":"Nope","field":"Sales","area":"values"}}"##,
            r##"{"id":"pivot.filter","params":{"pivot":"Sales","field":"Region","selected":[]}}"##,
            r##"{"id":"pivot.group","params":{"pivot":"Sales","field":"Region","by":"months"}}"##,
            r##"{"id":"insert.pivotTable","params":{"source":"A1:D7","destination":"Sheet1!K2","name":"sales","rows":["Region"]}}"##,
            r##"{"id":"insert.pivotTable","params":{"source":"A1:D7","destination":"Sheet1!B2","rows":["Region"]}}"##,
            r##"{"id":"pivot.sort","params":{"pivot":"Sales","field":"Region","order":"sideways"}}"##,
            r##"{"id":"pivot.addField","params":{"pivot":"Sales","field":"Tax","area":"rows"}}"##,
            r##"{"id":"pivot.calculatedField","params":{"pivot":"Sales","name":"Tax","delete":true}}"##,
            "charts",
            r##"{"id":"pivot.changeSource","params":{"pivot":"Sales","source":"A1:C7"}}"##,
            r##"{"id":"pivot.fields","params":{"pivot":"Sales"}}"##,
            r##"{"id":"pivot.delete","params":{"pivot":"Sales"}}"##,
            r##"{"id":"pivot.list","params":{}}"##,
        ],
        view: Some(r##"{"row":0,"col":5,"rows":6,"cols":4}"##),
        inspect: false,
        commands: false,
    },
    Script {
        name: "pivot tables: a new sheet, report filters and a table",
        file: None,
        steps: &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Region","Product","Sales","Date"],["North","Tea",10,45292],["South","Tea",20,45323],["North","Rice",5,45352],["South","Rice",15,45383],["North","Tea",7,45413],["East","Milk",12,45444]]}}"##,
            r##"{"id":"insert.pivotTable","params":{"source":"Sheet1!A1:C7","rows":["Product"],"values":[{"field":"Sales","func":"max","name":"Top sale"}],"filters":["Region"]}}"##,
            r##"{"id":"pivot.filter","params":{"pivot":"PivotTable1","field":"Region","selected":["North"]}}"##,
            r##"{"id":"pivot.filter","params":{"pivot":"PivotTable1","field":"Region","selected":null}}"##,
            r##"{"id":"sheet.activate","params":{"sheet":"Sheet1"}}"##,
            r##"{"id":"insert.table","params":{"range":"A1:D7","name":"Orders"}}"##,
            r##"{"id":"table.summarizePivot","params":{"table":"Orders","destination":"Sheet1!F2"}}"##,
            r##"{"id":"pivot.addField","params":{"pivot":"PivotTable2","field":"Sales","area":"values","func":"count"}}"##,
            r##"{"id":"data.refreshAll","params":{}}"##,
            r##"{"id":"pivot.list","params":{}}"##,
        ],
        view: None,
        inspect: true,
        commands: false,
    },
    // R5: number-format codes Excel would refuse are refused before GridCraft stores them.
    script(
        "number format codes Excel refuses",
        &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"1234.5"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","code":"#,##0.00;[Red](#,##0.00)"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","code":"\"kg"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","code":"[Red0"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","code":"0\\"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","code":"0;0;0;@;0"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","code":"0 kg"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","format":"Purple"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"A1","code":""}}"##,
            r##"{"id":"home.formatCells","params":{"range":"A1","style":{"numFmt":"[Foo]0"}}}"##,
            r##"[{"id":"cell.set","params":{"cell":"B1","input":"2"}},{"id":"home.numberFormat","params":{"range":"B1","code":"0 \"kg\""}},{"id":"home.numberFormat","params":{"range":"A1","code":"x"}}]"##,
            // Excel's East Asian built-ins pass (review I3): the era, the era year, the weekday.
            r##"{"id":"cell.set","params":{"cell":"C1","input":"45000"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"C1","code":"[$-411]ge.m.d"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"C1","code":"[$-404]e/m/d"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"C1","code":"[$-411]aaa"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"C1","code":"上午/下午h\"时\"mm\"分\""}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"C1","code":"yyyy\"년\" mm\"월\" dd\"일\""}}"##,
        ],
        r##"{"row":0,"col":0,"rows":1,"cols":3}"##,
    ),
    // R5: a series that would hang GridCraft's weekday walk, overflow or fill more than a column
    // is refused before GridCraft runs (series.rs); ordinary series and a stopped one fill.
    script(
        "series Senko refuses",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1,45000,2958460]]}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"A1:A5","step":2}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"B1:B6","type":"date","dateUnit":"weekday","step":2}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"A1:B1048576"}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"B1:B5","type":"date","dateUnit":"weekday","step":1e20}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"C1:C30","type":"date","dateUnit":"weekday"}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"A1:A20","type":"growth","step":1e20}}"##,
            r##"{"id":"edit.fillSeries","params":{"range":"A1:A5","step":1e308}}"##,
            r##"[{"id":"cell.set","params":{"cell":"D1","input":"x"}},{"id":"edit.fillSeries","params":{"range":"A1:A20","type":"growth","step":1e20}}]"##,
            r##"{"id":"edit.fillSeries","params":{"range":"A1:A12","type":"growth","step":1e20,"stop":1e100}}"##,
        ],
        r##"{"row":0,"col":0,"rows":12,"cols":4}"##,
    ),
    // GridCraft v0.20.0: Quick Analysis totals, text to numbers, the auditing reads, a list
    // validation's entries and a moved range (editing-commands.md, "Analysis and auditing").
    script(
        "analysis, auditing and moving",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Item","Q1","Q2"],["Tea",10,20],["Milk",30,40]]}}"##,
            r##"{"id":"analysis.addTotal","params":{"range":"A1:C3","function":"sum"}}"##,
            r##"{"id":"analysis.addTotal","params":{"range":"A1:C3","function":"sum"}}"##,
            r##"{"id":"analysis.addTotal","params":{"range":"A1:C3","function":"average","overwrite":true}}"##,
            r##"{"id":"analysis.addTotal","params":{"range":"A1:C3","function":"percentTotal","direction":"rows"}}"##,
            r##"{"id":"analysis.addTotal","params":{"range":"A1:A3"}}"##,
            r##"{"id":"analysis.addSparklines","params":{"range":"A1:C3","type":"column"}}"##,
            r##"{"id":"range.setValues","params":{"range":"F1","values":[["'12"],["'3.5"],["'tea"]]}}"##,
            r##"{"id":"formulas.convertToNumber","params":{"range":"F1:F3"}}"##,
            r##"[{"id":"cell.set","params":{"cell":"H1","input":"0"}},{"id":"cell.set","params":{"cell":"H2","input":"=1/H1"}},{"id":"cell.set","params":{"cell":"H3","input":"=H2+B2"}}]"##,
            r##"{"id":"formulas.traceError","params":{"cell":"H3"}}"##,
            r##"{"id":"formulas.tracePrecedents","params":{"cell":"H3"}}"##,
            r##"{"id":"formulas.traceDependents","params":{"cell":"H1"}}"##,
            r##"{"id":"formulas.selectPrecedents","params":{"cell":"H3","all":true}}"##,
            r##"{"id":"formulas.selectDependents","params":{"cell":"H1"}}"##,
            r##"{"id":"formulas.selectDependents","params":{"cell":"A1"}}"##,
            r##"{"id":"formulas.removeArrows","params":{}}"##,
            r##"{"id":"selection.set","params":{"range":"A1:C3"}}"##,
            r##"{"id":"selection.nextCorner","params":{}}"##,
            r##"{"id":"data.validation","params":{"range":"J1","type":"list","formula1":"Red,Green,Dark Red"}}"##,
            r##"{"id":"data.validationList","params":{"cell":"J1","search":"re"}}"##,
            r##"{"id":"data.validationList","params":{"cell":"J2"}}"##,
            r##"{"id":"range.move","params":{"range":"F1:F3","to":"L1"}}"##,
            r##"{"id":"range.move","params":{"range":"L1:L3","to":"A1"}}"##,
            r##"{"id":"range.move","params":{"range":"L1:L3","to":"F2","overwrite":true}}"##,
        ],
        r##"{"row":0,"col":0,"rows":6,"cols":12}"##,
    ),
    // Outlines: grouping, the level buttons, where the summary lines sit, and the layout's
    // `outline` after each (editing-commands.md, "Outlines").
    script(
        "outlines",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1,2,3],[4,5,6],[7,8,9],[12,15,18]]}}"##,
            "outline",
            r##"{"id":"data.group","params":{"rows":"1:3"}}"##,
            r##"{"id":"data.group","params":{"rows":"1:2"}}"##,
            r##"{"id":"data.group","params":{"cols":"A:B"}}"##,
            "outline",
            r##"{"id":"data.showLevels","params":{"rows":1}}"##,
            "outline",
            r##"{"id":"data.showLevels","params":{"rows":3,"cols":1}}"##,
            "outline",
            r##"{"id":"data.outlineSettings","params":{}}"##,
            r##"{"id":"data.outlineSettings","params":{"summaryBelow":false,"summaryRight":false}}"##,
            r##"{"id":"data.hideDetail","params":{"rows":"1:2"}}"##,
            r##"{"id":"data.showDetail","params":{"rows":"1:2"}}"##,
            r##"{"id":"data.showLevels","params":{"rows":8,"cols":8}}"##,
            r##"{"id":"data.ungroup","params":{"rows":"1:3"}}"##,
            r##"{"id":"data.ungroup","params":{"rows":"1:3"}}"##,
            r##"{"id":"data.ungroup","params":{"cols":"A:B"}}"##,
            "outline",
        ],
        r##"{"row":0,"col":0,"rows":4,"cols":3}"##,
    ),
    // Solver: a solve keeps its model on the sheet; Save Model writes it to cells, Reset All
    // removes it and Load Model reads it back (editing-commands.md, "Solver").
    script(
        "solver models",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1],[1]]}}"##,
            r##"[{"id":"cell.set","params":{"cell":"A3","input":"=3*A1+2*A2"}},{"id":"cell.set","params":{"cell":"A4","input":"=A1+A2"}}]"##,
            r##"{"id":"data.solver","params":{"objective":"A3","goal":"max","variables":"A1:A2","constraints":["A4 <= 10","A1 <= 6"],"method":"simplex"}}"##,
            r##"{"id":"data.solverSaveModel","params":{"to":"C1"}}"##,
            r##"{"id":"data.solverSaveModel","params":{"to":"C1"}}"##,
            r##"{"id":"data.solverSaveModel","params":{"to":"C1","overwrite":true}}"##,
            r##"{"id":"data.solverReset","params":{}}"##,
            r##"{"id":"data.solver","params":{"saved":true}}"##,
            r##"{"id":"data.solverLoadModel","params":{"from":"C1"}}"##,
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[0],[0]]}}"##,
            r##"{"id":"data.solver","params":{"saved":true,"keep":false}}"##,
        ],
        r##"{"row":0,"col":0,"rows":4,"cols":1}"##,
    ),
    // PivotTables: Show Details behind a value cell, and the option that turns it off.
    Script {
        name: "pivot tables: show details",
        file: None,
        steps: &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Region","Sales"],["North",10],["South",20],["North",5]]}}"##,
            r##"{"id":"insert.pivotTable","params":{"source":"A1:B4","destination":"Sheet1!D1","name":"Sales","rows":["Region"],"values":["Sales"]}}"##,
            r##"{"id":"pivot.options","params":{"pivot":"Sales"}}"##,
            r##"{"id":"pivot.options","params":{"pivot":"Sales","enableShowDetails":false}}"##,
            r##"{"id":"pivot.showDetails","params":{"cell":"E2"}}"##,
            r##"{"id":"pivot.options","params":{"pivot":"Sales","enableShowDetails":true}}"##,
            r##"{"id":"pivot.showDetails","params":{"cell":"A1"}}"##,
            r##"{"id":"pivot.showDetails","params":{"cell":"E2"}}"##,
        ],
        view: Some(r##"{"row":0,"col":0,"rows":3,"cols":2}"##),
        inspect: true,
        commands: false,
    },
    // A chart's values block resized on the sheet (the handles of its data outline).
    script(
        "chart values range",
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Item","Qty","Price"],["Tea",3,4.5],["Rice",5,2],["Milk",2,1.25]]}}"##,
            r##"{"id":"insert.chart","params":{"range":"A1:C4","type":"column","at":"E2"}}"##,
            r##"{"id":"chart.setValuesRange","params":{"chart":1,"range":"B2:B3"}}"##,
            r##"{"id":"chart.setValuesRange","params":{"chart":1,"range":"nowhere"}}"##,
            "charts",
        ],
        r##"{"row":0,"col":0,"rows":1,"cols":1}"##,
    ),
    Script {
        name: "every command of the table is enabled",
        file: None,
        steps: &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"1"}}"##,
            r##"{"id":"cell.set","params":{"cell":"A1","input":"2"}}"##,
            r##"{"id":"edit.undo","params":{}}"##,
            r##"{"id":"edit.copy","params":{"range":"A1"}}"##,
        ],
        view: None,
        inspect: false,
        commands: true,
    },
];

const fn agent(name: &'static str, file: Option<&'static str>, steps: &'static [&'static str]) -> Script {
    Script { name, file, steps, view: None, inspect: false, commands: false }
}

/// The `SS_AGENT` cases (src/shared/sheets/agent.md), named `agent/…`: every op, and the edge
/// cases the hosts rely on. A read capped by bytes or one cut inside its first row is pinned by
/// the engine tests (tests/agent.rs) and the C harness instead: each answer is about 32 KiB.
const AGENTS: [Script; 13] = [
    agent(
        "hidden sheets and merges",
        Some("files/f04-layout.xlsx"),
        &[
            r##"agent {"op":"outline"}"##,
            r##"agent {"op":"read","sheet":0}"##,
            r##"agent {"op":"read","sheet":"hidden"}"##,
            r##"agent {"op":"read","range":"'Secret'!A1:B2"}"##,
        ],
    ),
    agent("a file with a dropped list", Some("viewer/v03-unkept-parts.xlsx"), &[r##"agent {"op":"outline"}"##]),
    agent(
        "defined names",
        Some("files/f06-names.xlsx"),
        &[
            r##"agent {"op":"outline"}"##,
            r##"agent {"op":"read","range":"Items"}"##,
            r##"agent {"op":"read","range":"Rate"}"##,
            r##"agent {"op":"read","range":"Sheet1!A2:B9"}"##,
        ],
    ),
    agent(
        "display text in the session locale",
        None,
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Item","Price","Date"],["Tea | green",1234.5,45000.75],["Two\nlines","=B2*2",null]]}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"B2:B3","format":"Number"}}"##,
            r##"{"id":"home.numberFormat","params":{"range":"C2","format":"Short Date"}}"##,
            r##"agent {"op":"read"}"##,
            r##"agent {"op":"read","formulas":true}"##,
            r##"agent {"op":"read","range":"B2:C3","format":"grid"}"##,
            r##"locale {"decimalSeparator":",","groupingSeparator":"."}"##,
            r##"agent {"op":"read","range":"B2:B3"}"##,
        ],
    ),
    agent(
        "empty ranges",
        None,
        &[
            r##"agent {"op":"read"}"##,
            r##"{"id":"cell.set","params":{"cell":"A1","input":"x"}}"##,
            r##"agent {"op":"read","range":"C3:D4"}"##,
            r##"agent {"op":"read","range":"A:C"}"##,
        ],
    ),
    // 100 columns by 25 rows: a read covers 20 rows (2,000 cells) and names the other 5.
    agent(
        "a capped read",
        None,
        &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"1"}}"##,
            r##"{"id":"edit.fillRight","params":{"range":"A1:CV1"}}"##,
            r##"{"id":"edit.fillDown","params":{"range":"A1:CV25"}}"##,
            r##"agent {"op":"read"}"##,
            r##"agent {"op":"read","range":"A21:CV25"}"##,
        ],
    ),
    agent(
        "check_edit",
        None,
        &[
            r##"agent {"op":"check_edit","commands":[{"id":"cell.set","params":{"cell":"A1","input":"1"}},{"id":"home.bold","params":{"range":"A1"}},{"id":"cell.get","params":{"cell":"A1"}},{"id":"history.list"}]}"##,
            r##"agent {"op":"check_edit","commands":[{"id":"cell.set","params":{"cell":"A1","input":"1"}},{"id":"file.open","params":{}},{"id":"insert.pivotTable","params":{"source":"A1:B2"}},{"id":"cell.set","params":{"cell":"A1","path":"/etc/hosts"}},{"id":"no.such","params":{}},{"id":"sheet.rename","params":{"sheet":0,"name":"a:b"}},{"id":"cell.set","params":{"cell":"A1","input":[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[[["x"]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]]}}]}"##,
            r##"agent {"op":"check_edit","commands":[]}"##,
            r##"agent {"op":"check_edit","commands":[{"params":{}}]}"##,
        ],
    ),
    agent(
        "summarize",
        None,
        &[
            r##"{"id":"home.insertSheet","params":{"name":"Old"}}"##,
            r##"{"id":"sheet.activate","params":{"sheet":0}}"##,
            r##"agent {"op":"summarize","before":2}"##,
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Month","Sales"],["Jan",1200],["Feb",900]]}}"##,
            r##"{"id":"cell.set","params":{"cell":"D5","input":"x"}}"##,
            r##"{"id":"home.columnWidth","params":{"cols":"B:B","width":100}}"##,
            r##"{"id":"home.insertSheet","params":{"name":"Notes"}}"##,
            r##"{"id":"cell.set","params":{"sheet":"Notes","cell":"A1","input":"hi"}}"##,
            r##"{"id":"home.deleteSheet","params":{"sheet":"Old"}}"##,
            r##"{"id":"sheet.rename","params":{"sheet":0,"name":"Data"}}"##,
            r##"agent {"op":"summarize","before":2}"##,
            r##"agent {"op":"summarize","before":99}"##,
            r##"agent {"op":"summarize","before":0}"##,
        ],
    ),
    agent(
        "a prepared edit and bad requests",
        None,
        &[
            r##"prepare [{"id":"cell.set","params":{"cell":"B2","input":"5"}},{"id":"home.insertSheet","params":{"name":"Extra"}}]"##,
            r##"agent {"op":"outline"}"##,
            r##"agent {"op":"outline","open":true}"##,
            r##"agent {"op":"read","open":true}"##,
            r##"agent {"op":"summarize","before":1}"##,
            "commit",
            r##"agent {"op":"summarize","before":1}"##,
            r##"agent {"op":"draw"}"##,
            r##"agent {"op":"read","sheet":"Nope"}"##,
            r##"agent {"op":"read","range":"A1:"}"##,
            r##"agent {"op":"read","rows":3}"##,
            r##"agent ["read"]"##,
        ],
    ),
    // Ruling: an agent edit of an .xls is refused (only --copy, an .xlsx copy, is edited):
    // check_edit says blocked/xls whatever the batch, and SS_PREPARE_EDIT refuses.
    agent(
        "an xls is edited only as a copy",
        Some("structure/s05-legacy.xls"),
        &[
            r##"agent {"op":"outline"}"##,
            r##"agent {"op":"check_edit","commands":[{"id":"cell.set","params":{"cell":"A1","input":"1"}}]}"##,
            r##"prepare [{"id":"cell.set","params":{"cell":"A1","input":"1"}}]"##,
        ],
    ),
    // R5: a prepared edit of a CSV comes back as CSV text, not a package.
    agent(
        "a prepared edit in the file's own format",
        Some("files/f08-data.csv"),
        &[r##"prepare [{"id":"cell.set","params":{"cell":"C3","input":"7"}}]"##, "commit", r##"agent {"op":"read","format":"grid"}"##],
    ),
    // Only bounded read commands run in an agent edit, and an edit's results are capped: a
    // 30,000-character cell's `cell.get` comes back as its size. The commit answers anyway.
    agent(
        "bounded reads and capped results",
        None,
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[[1,2],[3,"=REPT(\"x\",30000)"]]}}"##,
            r##"{"id":"selection.set","params":{"range":"A1:A2"}}"##,
            r##"agent {"op":"check_edit","commands":[{"id":"sheet.read"},{"id":"document.inspect"},{"id":"formulas.evaluate","params":{"formula":"=SEQUENCE(1000,1000)"}},{"id":"app.commands"}]}"##,
            r##"prepare [{"id":"cell.get","params":{"cell":"A1"}},{"id":"selection.stats"},{"id":"history.list"},{"id":"data.validate","params":{"cell":"A1","input":"5"}},{"id":"review.workbookStatistics"},{"id":"cell.get","params":{"cell":"B2"}}]"##,
            "commit",
        ],
    ),
    // The agent shares a live editor's session: the user's clipboard and history are refused,
    // and a text paste equal to the user's cut pastes text; the cut cells stay, and the user's
    // own paste still moves them.
    agent(
        "the user's clipboard and history",
        None,
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Tea"],["Rice"]]}}"##,
            r##"{"id":"edit.cut","params":{"range":"A1:A2"}}"##,
            r##"agent {"op":"check_edit","commands":[{"id":"edit.copy","params":{"range":"A1"}},{"id":"edit.cut","params":{"range":"A1"}},{"id":"edit.pasteSpecial","params":{"what":"values"}},{"id":"edit.clearClipboard"},{"id":"edit.undo"},{"id":"edit.redo"},{"id":"edit.paste","params":{"at":"C1"}}]}"##,
            r##"agent {"op":"check_edit","commands":[{"id":"edit.paste","params":{"at":"C1","text":"Tea\nRice\n"}}]}"##,
            r##"[{"id":"edit.paste","params":{"at":"C1","text":"Tea\nRice\n"}}]"##,
            r##"agent {"op":"read","format":"grid"}"##,
            r##"{"id":"edit.paste","params":{"at":"E1"}}"##,
            r##"{"id":"history.list","params":{}}"##,
        ],
    ),
];

/// The chart cases (`SS_LAYOUT`'s `charts` and `SS_CHART_RENDER`), named `chart/…`: every kind
/// GridCraft models at its anchor's size (reader/r06-charts.xlsx, ids 1 to 25), the two charts it
/// skips in the list, the dark appearance and scale, bad requests, and charts made by commands.
const CHARTS: [Script; 7] = [
    agent(
        "every kind",
        Some("reader/r06-charts.xlsx"),
        &[
            "charts",
            r##"chart {"sheet":0,"chart":1,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":2,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":3,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":4,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":5,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":6,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":7,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":8,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":9,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":10,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":11,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":12,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":13,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":14,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":15,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":16,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":17,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":18,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":19,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":20,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":21,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":22,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":23,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":24,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":25,"width":240,"height":150}"##,
        ],
    ),
    agent(
        "appearance, scale and bad requests",
        Some("reader/r06-charts.xlsx"),
        &[
            r##"chart {"chart":2,"width":240,"height":150,"appearance":"dark","scale":2}"##,
            r##"chart {"sheet":0,"chart":10,"width":120,"height":90,"scale":3}"##,
            r##"chart {"sheet":0,"chart":1,"width":240,"height":150,"scale":16}"##,
            r##"chart {"sheet":0,"chart":99,"width":240,"height":150}"##,
            r##"chart {"sheet":1,"chart":1,"width":240,"height":150}"##,
            r##"chart {"sheet":0,"chart":1,"width":0,"height":150}"##,
            r##"chart {"sheet":0,"chart":1,"width":240,"height":5000}"##,
            r##"chart {"sheet":0,"chart":1,"width":240,"height":150,"scale":17}"##,
            r##"chart {"sheet":0,"chart":1,"width":240,"height":150,"appearance":"sepia"}"##,
            r##"chart {"sheet":0,"chart":1,"width":240,"height":150,"colour":"red"}"##,
            r##"chart {"sheet":0,"chart":1}"##,
        ],
    ),
    // Review: a dark render of each family (line, pie, scatter, radar, stock, combo, box plot,
    // waterfall, treemap); columns are in "appearance, scale and bad requests".
    agent(
        "dark appearance of each family",
        Some("reader/r06-charts.xlsx"),
        &[
            r##"chart {"chart":7,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":10,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":14,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":17,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":18,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":19,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":21,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":22,"width":240,"height":150,"appearance":"dark"}"##,
            r##"chart {"chart":24,"width":240,"height":150,"appearance":"dark"}"##,
        ],
    ),
    // Review I1: the bounds, before GridCraft reads or lays out: 20,001 points in one series
    // (points), six series of 20,001 cells (cells, then points), and 300 series (series).
    agent(
        "bounds",
        None,
        &[
            r##"{"id":"cell.set","params":{"cell":"A1","input":"1"}}"##,
            r##"{"id":"edit.fillRight","params":{"range":"A1:KN1"}}"##,
            r##"{"id":"edit.fillDown","params":{"range":"A1:F20001"}}"##,
            r##"{"id":"insert.chart","params":{"range":"A1:A20001","type":"line","at":"H2"}}"##,
            r##"{"id":"insert.chart","params":{"range":"A1:F20001","type":"line","at":"H20"}}"##,
            r##"{"id":"edit.fillDown","params":{"range":"A1:KN3"}}"##,
            r##"{"id":"insert.chart","params":{"range":"A1:KN3","type":"line","at":"H40"}}"##,
            r##"{"id":"chart.selectData","params":{"chart":3,"range":"Sheet1!A1:KN3","byRows":false}}"##,
            "charts",
            r##"chart-summary {"chart":1,"width":240,"height":150}"##,
            r##"chart-summary {"chart":2,"width":240,"height":150}"##,
            r##"chart-summary {"chart":3,"width":240,"height":150}"##,
        ],
    ),
    // Review I2: series formulas reach GridCraft only when they parse as literals or are
    // references (structure/s10-chart-formulas.xlsx): the reference and the literal points are
    // drawn, the three look-alikes are dropped (`source`).
    agent(
        "series formulas that only look like literals",
        Some("structure/s10-chart-formulas.xlsx"),
        &["charts", r##"chart {"sheet":0,"chart":1,"width":240,"height":150}"##],
    ),
    // The chart commands of editing-commands.md that "charts made by commands" doesn't run.
    agent(
        "chart commands",
        None,
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Item","Qty","Price"],["Tea",3,4.5],["Rice",5,2],["Milk",2,1.25]]}}"##,
            r##"{"id":"insert.chartRecommendations","params":{"range":"A1:C4"}}"##,
            r##"{"id":"insert.recommendedCharts","params":{"range":"A1:C4"}}"##,
            r##"{"id":"chart.changeType","params":{"chart":1,"type":"bar","subtype":"stacked"}}"##,
            r##"{"id":"chart.set","params":{"chart":1,"title":"Stock","legend":"top","dataLabels":true,"gridlines":false,"style":3,"xTitle":"Item","yTitle":"Count"}}"##,
            r##"{"id":"chart.addElement","params":{"chart":1,"element":"legend","on":true,"position":"right"}}"##,
            r##"{"id":"chart.quickLayout","params":{"chart":1,"layout":2}}"##,
            r##"{"id":"chart.switchRowColumn","params":{"chart":1}}"##,
            r##"{"id":"chart.selectData","params":{"chart":1,"range":"Sheet1!A1:B4","categories":"Sheet1!A2:A4"}}"##,
            r##"{"id":"chart.changeColors","params":{"chart":1,"palette":"monochrome"}}"##,
            r##"{"id":"chart.formatSelection","params":{"chart":1,"series":0,"color":"#C00000"}}"##,
            r##"{"id":"chart.shapeFill","params":{"chart":1,"series":0,"color":"#00B050"}}"##,
            r##"{"id":"insert.shape","params":{"kind":"rectangle","at":"H20"}}"##,
            r##"{"id":"chart.shapeOutline","params":{"kind":"shape","color":"#000000"}}"##,
            r##"{"id":"home.insertSheet","params":{"name":"Report"}}"##,
            r##"{"id":"sheet.activate","params":{"sheet":"Sheet1"}}"##,
            r##"{"id":"chart.move","params":{"chart":1,"sheet":"Report","at":"B2"}}"##,
            r##"{"id":"sheet.activate","params":{"sheet":"Report"}}"##,
            "charts",
        ],
    ),
    agent(
        "charts made by commands",
        None,
        &[
            r##"{"id":"range.setValues","params":{"range":"A1","values":[["Item","Qty","Price"],["Tea",3,4.5],["Rice",5,2],["Milk",2,1.25]]}}"##,
            r##"{"id":"insert.chart","params":{"range":"A1:C4","type":"line","subtype":"markers","title":"Stock","at":"E2"}}"##,
            "charts",
            r##"chart {"chart":1,"width":300,"height":180}"##,
            r##"{"id":"chart.set","params":{"chart":1,"type":"pie","legend":"right"}}"##,
            "charts",
            r##"chart {"chart":1,"width":300,"height":180}"##,
            r##"{"id":"chart.delete","params":{"chart":1}}"##,
            "charts",
        ],
    ),
];

/// Layout cases: a file, the request, and why it is here.
const LAYOUTS: [(&str, &str); 6] = [
    ("files/f10-sizes.xlsx", r#"{"sheet":0}"#), // sizes, frozen panes, right to left, zoom
    ("files/f10-sizes.xlsx", r#"{"sheet":2}"#), // a very hidden, empty sheet
    ("files/f11-row-heights.xlsx", ""),         // truncated, and no input (the active sheet)
    ("files/f10-sizes.xlsx", r#"{"sheet":9}"#), // no such sheet: invalid
    ("files/f12-arial-default.xlsx", ""),       // Normal font Arial 10, defaultColWidth
    ("files/f13-aptos-default.xlsx", ""),       // Normal font Aptos Narrow 11
];

/// Sheet-list cases: tab colours, hidden and very hidden sheets, one plain sheet.
const SHEET_LISTS: [&str; 3] = ["files/f10-sizes.xlsx", "files/f04-layout.xlsx", "files/f01-values.xlsx"];

fn shared(rel: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../../sheets").join(rel)
}

fn read_json(rel: &str) -> Value {
    serde_json::from_slice(&std::fs::read(shared(rel)).expect(rel)).expect(rel)
}

struct Out {
    status: u32,
    session: u64,
    revision: u64,
    bytes: Vec<u8>,
}

fn call(action: u32, id: u64, revision: u64, input: &[u8]) -> Out {
    // SAFETY: `input` outlives the call; the buffer is copied before it is released.
    unsafe {
        let r = ss_call(action, id, revision, if input.is_empty() { std::ptr::null() } else { input.as_ptr() }, input.len());
        let bytes = if r.len == 0 { Vec::new() } else { std::slice::from_raw_parts(r.data, r.len).to_vec() };
        if r.buffer != 0 {
            ss_call(SS_RELEASE, r.buffer, 0, std::ptr::null(), 0);
        }
        Out { status: r.status, session: r.session, revision: r.revision, bytes }
    }
}

fn body(out: &Out) -> Value {
    serde_json::from_slice(&out.bytes).unwrap_or(Value::Null)
}

/// A step kind of the golden file's own: `SS_CHART_RENDER`, pinned as `{status, truncated,
/// capped, items}` (the number of items).
const CHART_SUMMARY: u32 = 1018;

/// The viewport every "open" case reads: the top-left 20 rows by 10 columns of the first sheet.
const VIEW: &str = r#"{"sheet":0,"row":0,"col":0,"rows":20,"cols":10}"#;

/// Opens a case's file: the session and the open's warnings, or the refusal as `{error, status}`.
/// A case without a file gets a blank workbook.
fn open(case: &Value) -> Result<(u64, Value), Value> {
    let Some(file) = case["file"].as_str() else {
        let out = call(SS_CREATE, 0, 0, &[]);
        assert_eq!(out.status, SS_OK, "create");
        return Ok((out.session, body(&out)["warnings"].clone()));
    };
    let name = file.rsplit('/').next().unwrap_or(file);
    let mut packet = (name.len() as u16).to_le_bytes().to_vec();
    packet.extend(name.as_bytes());
    packet.extend(std::fs::read(shared(file)).expect(file));
    let out = call(SS_OPEN, 0, 0, &packet);
    if out.status != SS_OK {
        return Err(json!({"error": body(&out)["code"], "status": out.status}));
    }
    Ok((out.session, body(&out)["warnings"].clone()))
}

/// Runs a case's steps from revision 1: `SS_EDIT` for a step that is a JSON array, `SS_LAYOUT`
/// for the step `layout`, `charts` or `outline`, `SS_AGENT`, `SS_PREPARE_EDIT`, `SS_COMMIT_EDIT`,
/// `SS_SET_LOCALE` or `SS_CHART_RENDER` for a step `agent {…}`, `prepare […]`, `commit`,
/// `locale {…}`, `chart {…}` or `chart-summary {…}`, else `SS_RUN`. Each answer is
/// `{status, body}`, `{status, truncated, capped, items}` for a chart summary,
/// `{status, rowHeights}`, `{status, charts}` or `{status, outline}` for a layout, `{status, xlsx}` for a prepared edit
/// (whether its bytes are a package), `{status}` for a locale, or `{status, error, reason?}` (the
/// code, and a sheet-name refusal's rule) when it failed.
fn steps(session: u64, case: &Value) -> Value {
    let mut revision = 1;
    let mut out = Vec::new();
    for step in case["steps"].as_array().map(Vec::as_slice).unwrap_or_default() {
        let step = step.as_str().expect("a step is JSON text");
        let (action, input) = if let Some(request) = step.strip_prefix("agent ") {
            (SS_AGENT, request)
        } else if let Some(batch) = step.strip_prefix("prepare ") {
            (SS_PREPARE_EDIT, batch)
        } else if let Some(locale) = step.strip_prefix("locale ") {
            (SS_SET_LOCALE, locale)
        } else if let Some(request) = step.strip_prefix("chart ") {
            (SS_CHART_RENDER, request)
        } else if let Some(request) = step.strip_prefix("chart-summary ") {
            (CHART_SUMMARY, request)
        } else if step == "commit" {
            (SS_COMMIT_EDIT, "")
        } else {
            (0, step)
        };
        if action != 0 {
            let answer = call(if action == CHART_SUMMARY { SS_CHART_RENDER } else { action }, session, revision, input.as_bytes());
            if answer.status == SS_OK {
                revision = answer.revision;
                out.push(match action {
                    // A capped chart's list is long: only what was cut and its length are pinned.
                    CHART_SUMMARY => {
                        let drawn = body(&answer);
                        let items = drawn["items"].as_array().map_or(0, Vec::len);
                        json!({"status": answer.status, "truncated": drawn["truncated"], "capped": drawn["capped"], "items": items})
                    }
                    // The prepared bytes are an .xlsx package; only that is pinned.
                    SS_PREPARE_EDIT => json!({"status": answer.status, "xlsx": answer.bytes.starts_with(b"PK\x03\x04")}),
                    SS_SET_LOCALE => json!({"status": answer.status}),
                    _ => json!({"status": answer.status, "body": body(&answer)}),
                });
            } else {
                let error = body(&answer);
                let mut refused = json!({"status": answer.status, "error": error["code"]});
                if let Some(reason) = error.get("reason") {
                    refused["reason"] = reason.clone();
                }
                out.push(refused);
            }
            continue;
        }
        if step == "layout" || step == "charts" || step == "outline" {
            let answer = call(SS_LAYOUT, session, 0, &[]);
            assert_eq!(answer.status, SS_OK, "layout");
            // `outline` is null for a sheet without grouped rows or columns (the layout has no such key).
            let key = if step == "layout" { "rowHeights" } else { step };
            out.push(json!({"status": answer.status, key: body(&answer)[key]}));
            continue;
        }
        let action = if step.starts_with('[') { SS_EDIT } else { SS_RUN };
        let answer = call(action, session, revision, step.as_bytes());
        if answer.status == SS_OK {
            revision = answer.revision;
            out.push(json!({"status": answer.status, "body": body(&answer)}));
        } else {
            let error = body(&answer);
            let mut refused = json!({"status": answer.status, "error": error["code"]});
            if let Some(reason) = error.get("reason") {
                refused["reason"] = reason.clone();
            }
            out.push(refused);
        }
    }
    json!(out)
}

/// `SS_SAVE_AS`'s metadata, `{format, warnings}`, or the refusal.
fn saved(session: u64, format: &str) -> Value {
    let out = call(SS_SAVE_AS, session, 0, format.as_bytes());
    if out.status != SS_OK {
        return json!({"error": body(&out)["code"], "status": out.status});
    }
    let len = u32::from_le_bytes(out.bytes[..4].try_into().expect("length")) as usize;
    serde_json::from_slice(&out.bytes[4..4 + len]).expect("metadata")
}

/// The bytes `SS_SAVE_AS` returns after its length-prefixed metadata.
fn saved_bytes(session: u64, format: &str) -> Vec<u8> {
    let out = call(SS_SAVE_AS, session, 0, format.as_bytes());
    assert_eq!(out.status, SS_OK, "save");
    let len = u32::from_le_bytes(out.bytes[..4].try_into().expect("length")) as usize;
    out.bytes[4 + len..].to_vec()
}

/// Whether each command in `ids` is in `SS_COMMANDS` and enabled (`null` when it is missing).
fn enabled(session: u64, ids: &[Value]) -> Value {
    let catalog = body(&call(SS_COMMANDS, session, 0, &[]));
    let mut out = serde_json::Map::new();
    for id in ids {
        let id = id.as_str().expect("id");
        let found = catalog.as_array().expect("catalog").iter().find(|c| c["id"] == id);
        out.insert(id.to_string(), found.map_or(Value::Null, |c| c["enabled"].clone()));
    }
    Value::Object(out)
}

/// The command ids editing-commands.md names in its tables: every backticked `group.command`.
fn table_commands() -> Vec<Value> {
    let table = String::from_utf8(std::fs::read(shared("editing-commands.md")).expect("editing-commands.md")).expect("utf-8");
    let mut ids: Vec<String> = Vec::new();
    for line in table.lines().filter(|l| l.starts_with('|')) {
        for (i, token) in line.split('`').enumerate() {
            let is_id = i % 2 == 1
                && token.split_once('.').is_some_and(|(group, name)| {
                    !group.is_empty()
                        && group.chars().all(|c| c.is_ascii_lowercase())
                        && !name.is_empty()
                        && name.chars().all(|c| c.is_ascii_alphanumeric())
                        && !["rs", "md", "json", "xlsx", "h"].contains(&name)
                });
            if is_id && !ids.iter().any(|x| x == token) {
                ids.push(token.to_string());
            }
        }
    }
    ids.into_iter().map(Value::from).collect()
}

/// A layout with each axis's runs as `{count, first, last}`, so a 65,536-run layout stays a
/// few lines in the golden file. The replays summarize the same way.
fn summarized(mut layout: Value) -> Value {
    for key in ["rowHeights", "colWidths"] {
        let runs = layout[key].as_array().cloned().unwrap_or_default();
        layout[key] = json!({"count": runs.len(), "first": runs.first(), "last": runs.last()});
    }
    layout
}

/// Answers one case through the ABI.
fn answer(case: &Value) -> Value {
    match case["action"].as_str().unwrap_or_default() {
        "format" => body(&call(SS_FORMAT, 0, 0, case["request"].as_str().unwrap_or_default().as_bytes())),
        "open" => {
            let (session, warnings) = match open(case) {
                Ok(opened) => opened,
                Err(refused) => return refused,
            };
            let view = body(&call(SS_VIEWPORT, session, 0, VIEW.as_bytes()));
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            json!({"viewport": view, "warnings": warnings})
        }
        "view" => {
            let (session, _) = open(case).expect("a view case's file opens");
            let view = body(&call(SS_VIEWPORT, session, 0, case["request"].as_str().unwrap_or_default().as_bytes()));
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            json!({"viewport": view})
        }
        "layout" => {
            let (session, _) = open(case).expect("a layout case's file opens");
            let out = call(SS_LAYOUT, session, 0, case["request"].as_str().unwrap_or_default().as_bytes());
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            if out.status != SS_OK {
                return json!({"error": body(&out)["code"], "status": out.status});
            }
            json!({"layout": summarized(body(&out))})
        }
        "sheets" => {
            let (session, _) = open(case).expect("a sheet-list case's file opens");
            let inspected = body(&call(SS_INSPECT, session, 0, &[]));
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            json!({"sheets": inspected["sheets"], "active": inspected["active"]})
        }
        "save" => {
            let (session, _) = open(case).expect("a save case's file opens");
            let ran = steps(session, case);
            let meta = saved(session, case["format"].as_str().expect("format"));
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            json!({"steps": ran, "save": meta})
        }
        "pdf" => {
            let (session, _) = open(case).expect("a pdf case's file opens");
            let out = call(SS_SAVE_AS, session, 0, case["request"].as_str().expect("request").as_bytes());
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            if out.status != SS_OK {
                return json!({"error": body(&out)["code"], "status": out.status});
            }
            let len = u32::from_le_bytes(out.bytes[..4].try_into().expect("length")) as usize;
            let meta: Value = serde_json::from_slice(&out.bytes[4..4 + len]).expect("metadata");
            let pdf = &out.bytes[4 + len..];
            let head = String::from_utf8_lossy(&pdf[..8.min(pdf.len())]).into_owned();
            let tail = String::from_utf8_lossy(&pdf[pdf.len().saturating_sub(16)..]).into_owned();
            json!({"save": meta, "head": head, "eof": tail.trim_end().ends_with("%%EOF")})
        }
        "resave" => {
            let (session, _) = open(case).expect("a resave case's file opens");
            let mut package = saved_bytes(session, case["format"].as_str().expect("format"));
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            if let Some(application) = case["application"].as_str() {
                package = with_application(&package, application);
            }
            let name = case["file"].as_str().expect("file").rsplit('/').next().expect("name").to_string();
            let mut packet = (name.len() as u16).to_le_bytes().to_vec();
            packet.extend(name.as_bytes());
            packet.extend(package);
            let again = call(SS_OPEN, 0, 0, &packet);
            assert_eq!(again.status, SS_OK, "open the saved package");
            assert_eq!(call(SS_CLOSE, again.session, 0, &[]).status, SS_OK);
            json!({"warnings": body(&again)["warnings"]})
        }
        "edit" => {
            let (session, _) = open(case).expect("an editing script's file opens");
            let mut answer = json!({"steps": steps(session, case)});
            if let Some(view) = case["view"].as_str() {
                answer["viewport"] = body(&call(SS_VIEWPORT, session, 0, view.as_bytes()));
            }
            if case["inspect"] == json!(true) {
                let inspected = body(&call(SS_INSPECT, session, 0, &[]));
                answer["sheets"] = inspected["sheets"].clone();
                answer["active"] = inspected["active"].clone();
            }
            if let Some(ids) = case["commands"].as_array() {
                answer["commands"] = enabled(session, ids);
            }
            assert_eq!(call(SS_CLOSE, session, 0, &[]).status, SS_OK);
            answer
        }
        other => panic!("unknown action {other}"),
    }
}

const FOLDERS: [&str; 3] = ["hostile", "structure", "files"];

fn build() -> Vec<Value> {
    let mut cases = Vec::new();
    for (i, c) in read_json("numfmt/cases.json")["cases"].as_array().expect("cases").iter().enumerate() {
        let mut request = json!({"value": c["value"], "code": c["code"]});
        for key in ["locale", "date1904"] {
            if let Some(v) = c.get(key) {
                request[key] = v.clone();
            }
        }
        cases.push(json!({"name": format!("numfmt/{i}"), "action": "format", "request": request.to_string()}));
    }
    for folder in FOLDERS {
        for c in read_json(&format!("{folder}/cases.json"))["cases"].as_array().expect("cases") {
            let file = format!("{folder}/{}", c["file"].as_str().expect("file"));
            cases.push(json!({"name": file, "action": "open", "file": file}));
        }
    }
    for file in OPENS {
        cases.push(json!({"name": file, "action": "open", "file": file}));
    }
    for (file, request) in VIEWS {
        cases.push(json!({"name": format!("view/{file} {request}"), "action": "view", "file": file, "request": request}));
    }
    for (file, request) in LAYOUTS {
        let name = format!("layout/{file}{}", if request.is_empty() { String::new() } else { format!(" {request}") });
        cases.push(json!({"name": name, "action": "layout", "file": file, "request": request}));
    }
    for file in SHEET_LISTS {
        cases.push(json!({"name": format!("sheets/{file}"), "action": "sheets", "file": file}));
    }
    for (name, file, steps, format) in SAVES {
        let mut case = json!({"name": format!("save/{name}"), "action": "save", "steps": steps, "format": format});
        if let Some(file) = file {
            case["file"] = json!(file);
        }
        cases.push(case);
    }
    for (name, file, request) in PDFS {
        cases.push(json!({"name": format!("pdf/{name}"), "action": "pdf", "file": file, "request": request}));
    }
    for (name, file, format, application) in RESAVES {
        let mut case = json!({"name": format!("resave/{name}"), "action": "resave", "file": file, "format": format});
        if let Some(application) = application {
            case["application"] = json!(application);
        }
        cases.push(case);
    }
    let table = table_commands();
    for (prefix, scripts) in [("agent", &AGENTS[..]), ("chart", &CHARTS[..])] {
        for s in scripts {
            let mut case = json!({"name": format!("{prefix}/{}", s.name), "action": "edit", "steps": s.steps});
            if let Some(file) = s.file {
                case["file"] = json!(file);
            }
            cases.push(case);
        }
    }
    for s in &SCRIPTS {
        let mut case = json!({"name": format!("edit/{}", s.name), "action": "edit", "steps": s.steps});
        if let Some(file) = s.file {
            case["file"] = json!(file);
        }
        if let Some(view) = s.view {
            case["view"] = json!(view);
        }
        if s.inspect {
            case["inspect"] = json!(true);
        }
        if s.commands {
            case["commands"] = json!(table);
        }
        cases.push(case);
    }
    for case in &mut cases {
        let expect = answer(case);
        case["expect"] = expect;
    }
    cases
}

/// What each folder's own `cases.json` pins for a file, as an ABI answer shape: `{"error": code}`
/// for a refusal, `"opened"` for a file that opens. The folders don't pin the ABI status, so the
/// comparison leaves it out; the golden file pins it, and the three replays check it.
fn pinned(folder: &str, case: &Value) -> Value {
    match folder {
        "hostile" => json!({"error": case["error"]}),
        "structure" => match case["expect"].as_str().expect("expect") {
            "opened" => json!("opened"),
            refused => json!({"error": refused.split('/').next().expect("code")}),
        },
        _ => json!("opened"),
    }
}

/// The ABI answers agree with what the engine's own tests pin: every number format shows as
/// documented (but for a gap pinned in `numfmt/senko-core-gaps.json`), and every file opens or
/// is refused with the code its folder pins (preflight #9).
fn check_against_the_folders(cases: &[Value]) {
    let gaps: Vec<u64> =
        read_json("numfmt/senko-core-gaps.json")["gaps"].as_array().expect("gaps").iter().filter_map(|g| g["index"].as_u64()).collect();
    for (i, c) in read_json("numfmt/cases.json")["cases"].as_array().expect("cases").iter().enumerate() {
        let case = cases.iter().find(|x| x["name"] == format!("numfmt/{i}").as_str()).expect("numfmt case");
        if !gaps.contains(&(i as u64)) {
            assert_eq!(case["expect"], c["expect"], "numfmt/{i}: the ABI answer disagrees with numfmt/cases.json");
        }
    }
    for folder in FOLDERS {
        for c in read_json(&format!("{folder}/cases.json"))["cases"].as_array().expect("cases") {
            let name = format!("{folder}/{}", c["file"].as_str().expect("file"));
            let case = cases.iter().find(|x| x["name"] == name.as_str()).unwrap_or_else(|| panic!("{name} missing"));
            let got = if case["expect"].get("viewport").is_some() {
                json!("opened")
            } else {
                assert!(case["expect"]["status"].as_u64().is_some_and(|s| s != u64::from(SS_OK)), "{name}: a refusal pins its status");
                json!({"error": case["expect"]["error"]})
            };
            assert_eq!(got, pinned(folder, c), "{name}: the ABI answer disagrees with {folder}/cases.json");
            if folder == "files" {
                check_texts(&name, &case["expect"]["viewport"], c);
            }
        }
    }
}

/// Every first-sheet cell `files/cases.json` lists inside the view shows the same text.
fn check_texts(name: &str, view: &Value, case: &Value) {
    let sheet = case["sheets"][0]["name"].as_str().expect("sheet");
    let shown = view["cells"].as_array().expect("cells");
    let mut checked = 0;
    for (key, want) in case["cells"].as_object().expect("cells") {
        let (on, a1) = key.rsplit_once('!').expect("Sheet!A1");
        let (letters, digits) = a1.split_at(a1.find(|c: char| c.is_ascii_digit()).expect("row"));
        let col = letters.bytes().fold(0u64, |n, b| n * 26 + u64::from(b - b'A' + 1)) - 1;
        let row = digits.parse::<u64>().expect("row") - 1;
        if on != sheet || row >= 20 || col >= 10 {
            continue;
        }
        let cell = shown.iter().find(|c| c["r"] == row && c["c"] == col);
        assert_eq!(cell.map(|c| &c["text"]), Some(&want["text"]), "{name} {key}");
        checked += 1;
    }
    assert!(checked > 0, "{name}: no listed cell is in the view");
}

/// What the R3 cases must show, whatever the regenerated file says: each refusal is the one its
/// row of editing-commands.md or warnings.md describes, and every command the table names is in
/// `SS_COMMANDS` and enabled.
fn check_editing(cases: &[Value]) {
    let case = |name: &str| cases.iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("{name} missing"));
    let statuses = |name: &str| -> Vec<u64> {
        case(name)["expect"]["steps"].as_array().expect("steps").iter().map(|s| s["status"].as_u64().expect("status")).collect()
    };
    for s in &SCRIPTS {
        let name = format!("edit/{}", s.name);
        let want: Vec<u64> = match s.name {
            "clipboard" => vec![0, 0, 0, 0, 0, 0, 0, 0, u64::from(SS_ENGINE)],
            "history" => vec![0, 0, 0, 0, 0, 0, 0, 0, 0, u64::from(SS_ENGINE), 0],
            "sheet names" => [0, 1, 1, 1, 1, 1, 1, 1, 0, 0, 1].iter().map(|s| *s as u64 * u64::from(SS_INVALID)).collect(),
            "number format codes Excel refuses" => {
                [0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0].iter().map(|s| *s as u64 * u64::from(SS_INVALID)).collect()
            }
            "series Senko refuses" => [0, 0, 0, 1, 1, 1, 1, 1, 1, 0].iter().map(|s| *s as u64 * u64::from(SS_INVALID)).collect(),
            // GridCraft's own refusals, each with its reason (checked below).
            "pivot tables: refusals, replace, calculated fields, dates and charts" => {
                let refused = [4, 6, 12, 13, 14, 15, 16, 17, 18];
                (0..s.steps.len()).map(|i| if refused.contains(&i) { u64::from(SS_ENGINE) } else { 0 }).collect()
            }
            "analysis, auditing and moving" => {
                let refused = [2, 5, 15, 21, 23];
                (0..s.steps.len()).map(|i| if refused.contains(&i) { u64::from(SS_ENGINE) } else { 0 }).collect()
            }
            "solver models" => (0..s.steps.len()).map(|i| if i == 4 || i == 7 { u64::from(SS_ENGINE) } else { 0 }).collect(),
            "pivot tables: show details" => (0..s.steps.len()).map(|i| if i == 4 || i == 6 { u64::from(SS_ENGINE) } else { 0 }).collect(),
            "chart values range" => vec![0, 0, 0, u64::from(SS_ENGINE), 0],
            _ => vec![0; s.steps.len()],
        };
        assert_eq!(statuses(&name), want, "{name}");
    }
    // GridCraft v0.20.0's editor tools: each refusal the editors act on names its reason.
    let refusals = |name: &str| -> Vec<Value> {
        case(name)["expect"]["steps"].as_array().expect("steps").iter().filter(|s| s["status"] != 0).map(|s| s["reason"].clone()).collect()
    };
    assert_eq!(
        refusals("edit/analysis, auditing and moving"),
        json!(["would_overwrite", "no_numbers", "no_cells", "no_list", "would_overwrite"]).as_array().expect("reasons").clone()
    );
    assert_eq!(refusals("edit/solver models"), [json!("would_overwrite"), Value::Null]);
    assert_eq!(refusals("edit/pivot tables: show details"), [json!("details_off"), json!("no_value_cell")]);
    let outlines: Vec<Value> = case("edit/outlines")["expect"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter_map(|s| s.get("outline").cloned())
        .collect();
    assert_eq!(outlines.first(), Some(&Value::Null), "a sheet without groups has no outline");
    assert_eq!(outlines[1], json!({"rows": 2, "cols": 1, "summaryBelow": true, "summaryRight": true}));
    assert_eq!(outlines.last(), Some(&Value::Null), "every group was removed");
    let reasons: Vec<Value> = case("edit/sheet names")["expect"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter(|s| s["status"] != 0)
        .map(|s| s["reason"].clone())
        .collect();
    assert_eq!(
        reasons,
        json!(["duplicate", "duplicate", "reserved", "invalid_char", "apostrophe", "too_long", "empty", "invalid_char"])
            .as_array()
            .expect("reasons")
            .clone()
    );
    // R5: each refused series names its bound.
    let series: Vec<Value> = case("edit/series Senko refuses")["expect"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter(|s| s["status"] != 0)
        .map(|s| s["reason"].clone())
        .collect();
    let want =
        ["series_too_long", "series_too_long", "series_out_of_range", "series_out_of_range", "series_out_of_range", "series_out_of_range"];
    assert_eq!(series, want.map(Value::from));
    // R5a item 4: each refused code names its rule; the batch with a bad code changes nothing.
    let codes: Vec<Value> = case("edit/number format codes Excel refuses")["expect"]["steps"]
        .as_array()
        .expect("steps")
        .iter()
        .filter(|s| s["status"] != 0)
        .map(|s| s["reason"].clone())
        .collect();
    let want = [
        "unclosed_quote",
        "unclosed_bracket",
        "bad_escape",
        "sections",
        "unknown_token",
        "unknown_token",
        "empty",
        "unknown_token",
        "unknown_token",
    ];
    assert_eq!(codes, want.map(Value::from).to_vec());
    // Review I1: the measured 53.25 points come back when the stored height goes away.
    for name in ["edit/auto-fit a custom row of turned text", "edit/undo a row height after the sheet was measured again"] {
        let steps = case(name)["expect"]["steps"].as_array().expect("steps").clone();
        let last = steps.iter().rev().find(|s| s.get("rowHeights").is_some()).expect("a layout step");
        assert_eq!(last["rowHeights"], json!([[0, 1, 53.25]]), "{name}");
        assert_eq!(case(name)["expect"]["viewport"]["rowHeights"], json!([[0, 1, 53.25]]), "{name}");
    }
    let accounting = &case("edit/the table's other commands")["expect"]["viewport"]["cells"];
    assert!(
        accounting
            .as_array()
            .expect("cells")
            .iter()
            .any(|c| c["r"] == 0 && c["c"] == 7 && c["text"].as_str().is_some_and(|t| t.contains('€') && !t.contains('$'))),
        "home.accounting shows its `symbol`"
    );
    // Pivot tables (editing-commands.md): the report after averaging, filtering to North and
    // South, sorting descending and a refresh that sees C2's new 100.
    let report: Vec<(Value, Value, Value)> = case("edit/pivot tables")["expect"]["viewport"]["cells"]
        .as_array()
        .expect("cells")
        .iter()
        .map(|c| (c["r"].clone(), c["c"].clone(), c["text"].clone()))
        .collect();
    assert_eq!(
        report,
        [(1, 5, "Region"), (1, 6, "Average of Sales"), (2, 5, "South"), (2, 6, "17.5"), (3, 5, "North"), (3, 6, "37.3")]
            .map(|(r, c, t)| (json!(r), json!(c), json!(t)))
    );
    let refused = &case("edit/pivot tables: refusals, replace, calculated fields, dates and charts")["expect"]["steps"];
    assert_eq!(refused[11]["body"]["result"], json!({"chart": 1, "pivot": "Sales", "series": 4}));
    // Review I3: every PivotTable refusal names its reason; no host reads the message.
    let reasons: Vec<&Value> = refused.as_array().expect("steps").iter().filter(|s| s["status"] != 0).map(|s| &s["reason"]).collect();
    let want = [
        "would_overwrite",
        "bad_field",
        "no_pivot",
        "empty_filter",
        "cannot_group",
        "name_taken",
        "overlaps_source",
        "bad_param",
        "bad_area",
    ]
    .map(Value::from);
    assert_eq!(reasons, want.iter().collect::<Vec<_>>());
    assert_eq!(refused[20]["charts"][0]["pivot"], "Sheet1!Sales", "the chart list names a PivotChart's PivotTable");
    assert_eq!(refused[21]["body"]["result"]["dropped"], json!(["Date"]), "the calculated field was deleted first");
    let new_sheet = case("edit/pivot tables: a new sheet, report filters and a table");
    assert_eq!(new_sheet["expect"]["steps"][1]["body"]["result"]["sheet"], "Sheet2");
    assert_eq!(new_sheet["expect"]["sheets"][0]["name"], "Sheet2", "a new sheet goes before the active one");
    let commands = case("edit/every command of the table is enabled")["expect"]["commands"].as_object().expect("commands").clone();
    assert!(commands.len() > 50, "{} commands named in editing-commands.md", commands.len());
    for (id, on) in commands {
        assert_eq!(on, json!(true), "{id} is missing from SS_COMMANDS or disabled");
    }
    let codes = |name: &str| -> Vec<String> {
        case(name)["expect"]["save"]["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .map(|w| w["code"].as_str().expect("code").to_string())
            .collect()
    };
    assert_eq!(codes("save/macros left out of an .xlsx"), ["macros_kept", "macros_left_out"]);
    assert_eq!(codes("save/macros kept in an .xlsm"), ["macros_kept"]);
    assert_eq!(codes("save/a CSV keeps one sheet"), ["csv_other_sheets"]);
    assert_eq!(codes("save/a CSV saves formulas as values"), ["csv_formulas_as_values"]);
    assert_eq!(codes("save/a TSV of two sheets with formulas"), ["csv_other_sheets", "csv_formulas_as_values"]);
    assert!(codes("save/a CSV without formulas").is_empty());
    assert_eq!(codes("save/open warnings come back with a save"), ["slicers", "timelines", "data_model"]);
    assert_eq!(codes("save/an .xls saved as .xlsx").last().map(String::as_str), Some("xls_saved_as_xlsx"));
    // R3a2: "warn once, then edit". The chart file warns on its first open; GridCraft's own save
    // of it doesn't; the same bytes under another program's name do again. Only `charts` differs.
    let open_codes = |name: &str| -> Vec<String> {
        case(name)["expect"]["warnings"]
            .as_array()
            .expect("warnings")
            .iter()
            .map(|w| w["code"].as_str().expect("code").to_string())
            .collect()
    };
    let first = open_codes("reader/r01-shared-parts.xlsx");
    assert!(first.iter().any(|c| c == "charts"), "{first:?}");
    let ours = open_codes("resave/a chart file saved by GridCraft");
    assert!(!ours.iter().any(|c| c == "charts"), "{ours:?}");
    let excels = open_codes("resave/a chart file saved by Excel");
    assert!(excels.iter().any(|c| c == "charts"), "{excels:?}");
    assert_eq!(excels.iter().filter(|c| *c != "charts").collect::<Vec<_>>(), ours.iter().collect::<Vec<_>>());
}

/// What the agent cases must show, whatever the regenerated file says (agent.md).
fn check_agent(cases: &[Value]) {
    let steps = |name: &str| -> Vec<Value> {
        let case = cases.iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("{name} missing"));
        case["expect"]["steps"].as_array().expect("steps").clone()
    };
    let statuses = |name: &str| -> Vec<u64> { steps(name).iter().map(|s| s["status"].as_u64().expect("status")).collect() };
    let (ok, invalid, stale) = (0, u64::from(SS_INVALID), u64::from(SS_STALE));
    for s in &AGENTS {
        let name = format!("agent/{}", s.name);
        let want: Vec<u64> = match s.name {
            "defined names" => vec![ok, ok, invalid, ok],
            "check_edit" => vec![ok, ok, invalid, invalid],
            "summarize" => [vec![ok; 11], vec![stale, stale]].concat(),
            "a prepared edit and bad requests" => [vec![ok; 7], vec![invalid; 5]].concat(),
            "an xls is edited only as a copy" => vec![ok, ok, u64::from(SS_BLOCKED)],
            _ => vec![ok; s.steps.len()],
        };
        assert_eq!(statuses(&name), want, "{name}");
    }
    // Hidden and very hidden sheets read like visible ones; merges are listed.
    let layout = steps("agent/hidden sheets and merges");
    let visibility: Vec<&Value> = layout[0]["body"]["sheets"].as_array().expect("sheets").iter().map(|s| &s["visibility"]).collect();
    assert_eq!(visibility, [&json!("visible"), &json!("hidden"), &json!("veryHidden")]);
    assert_eq!(layout[1]["body"]["merges"], json!(["A1:C1"]));
    assert_eq!((&layout[2]["body"]["sheet"], &layout[3]["body"]["sheet"]), (&json!(1), &json!(2)));
    // U-3's list.
    let unkept = steps("agent/a file with a dropped list");
    let codes: Vec<&Value> = unkept[0]["body"]["dropped"].as_array().expect("dropped").iter().map(|d| &d["code"]).collect();
    assert_eq!(codes, [&json!("slicers"), &json!("timelines"), &json!("data_model")]);
    // An empty sheet, then an empty range.
    let empty = steps("agent/empty ranges");
    assert_eq!(
        (&empty[0]["body"]["empty"], &empty[2]["body"]["empty"], &empty[3]["body"]["empty"]),
        (&json!(true), &json!(true), &json!(false))
    );
    // The cell cap: 20 of 25 rows, and the rest named.
    let capped = steps("agent/a capped read");
    assert_eq!((&capped[3]["body"]["range"], &capped[3]["body"]["next"]), (&json!("A1:CV20"), &json!("A21:CV25")));
    assert_eq!((&capped[4]["body"]["truncated"], &capped[4]["body"]["next"]), (&json!(false), &Value::Null));
    // The allowlist's reasons.
    let checked = steps("agent/check_edit");
    assert_eq!(checked[0]["body"], json!({"allowed": true, "count": 4}));
    // Bounded reads only, and capped results: the 30,000-character cell's cell.get is omitted.
    let bounded = steps("agent/bounded reads and capped results");
    let reasons: Vec<&Value> = bounded[2]["body"]["refused"].as_array().expect("refused").iter().map(|r| &r["reason"]).collect();
    assert_eq!(reasons, [&json!("not_allowed"); 4]);
    let results = bounded[4]["body"]["results"].as_array().expect("results");
    assert_eq!(results.len(), 6);
    assert!(results[..5].iter().all(|r| r.get("omitted").is_none()), "{results:?}");
    assert!(results[5]["omitted"].as_u64().is_some_and(|n| n > 60_000), "{:?}", results[5]);
    // The user's clipboard and history.
    let user = steps("agent/the user's clipboard and history");
    let reasons: Vec<&Value> = user[2]["body"]["refused"].as_array().expect("refused").iter().map(|r| &r["reason"]).collect();
    let want = ["clipboard", "clipboard", "clipboard", "clipboard", "history", "history", "clipboard"].map(Value::from);
    assert_eq!(reasons, want.iter().collect::<Vec<_>>());
    assert_eq!(user[3]["body"]["allowed"], true);
    assert_eq!(user[4]["body"]["results"], json!([{"rows": 2, "cols": 1}]), "a text paste");
    assert_eq!(user[5]["body"]["cells"], json!([["Tea", "", "Tea"], ["Rice", "", "Rice"]]), "the cut cells stayed");
    assert_eq!(user[6]["body"]["result"]["pasted"], "E1:E2", "the user's cut is still theirs");
    let reasons: Vec<&Value> = checked[1]["body"]["refused"].as_array().expect("refused").iter().map(|r| &r["reason"]).collect();
    let want = ["blocked", "not_allowed", "path", "unknown", "sheet_name", "nested"].map(Value::from);
    assert_eq!(reasons, want.iter().collect::<Vec<_>>());
    // An .xls: refused before anything is written.
    let xls = steps("agent/an xls is edited only as a copy");
    assert_eq!(xls[0]["body"]["format"], "xls");
    assert_eq!((&xls[1]["body"]["allowed"], &xls[1]["body"]["reason"]), (&json!(false), &json!("xls")));
    assert_eq!((&xls[2]["error"], &xls[2]["reason"]), (&json!("blocked"), &json!("xls")));
    // The CSV's prepared bytes are text.
    assert_eq!(steps("agent/a prepared edit in the file's own format")[0]["xlsx"], false);
    // A rename, an addition and a removal since revision 3; stale revisions.
    let summary = &steps("agent/summarize")[10]["body"];
    let changes: Vec<(&Value, &Value)> = summary["sheets"].as_array().expect("sheets").iter().map(|s| (&s["name"], &s["change"])).collect();
    assert_eq!(changes, [(&json!("Data"), &json!("edited")), (&json!("Notes"), &json!("added")), (&json!("Old"), &json!("removed"))]);
    assert_eq!(summary["sheets"][0]["was"], "Sheet1");
    // The commit returns the batch's results; the summary sees the edit before and after it.
    let prepared = steps("agent/a prepared edit and bad requests");
    assert_eq!(prepared[0]["xlsx"], true);
    assert_eq!((&prepared[1]["body"]["pending"], &prepared[1]["body"]["open"]), (&json!(true), &json!(false)));
    assert!(prepared[1]["body"].get("revision").is_none(), "headless replies carry no revision");
    assert_eq!((&prepared[2]["body"]["open"], &prepared[2]["body"]["revision"]), (&json!(true), &json!(1)));
    assert_eq!(prepared[3]["body"]["revision"], 1);
    assert_eq!(prepared[5]["body"]["results"][1]["name"], "Extra");
    assert_eq!(prepared[4]["body"]["sheets"], prepared[6]["body"]["sheets"]);
}

/// What the chart cases must show, whatever the regenerated file says (charts.rs): every kind
/// GridCraft models is listed and drawn, the one it skips is listed as unsupported, dark mode
/// changes the background only, and bad requests are invalid.
fn check_charts(cases: &[Value]) {
    let steps = |name: &str| -> Vec<Value> {
        let case = cases.iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("{name} missing"));
        case["expect"]["steps"].as_array().expect("steps").clone()
    };
    // Review I2: only the reference and the literal points are drawn.
    let look_alikes = steps("chart/series formulas that only look like literals");
    assert_eq!((&look_alikes[1]["body"]["truncated"], &look_alikes[1]["body"]["capped"]), (&json!(true), &json!(["source"])));
    let every = steps("chart/every kind");
    let list = every[0]["charts"].as_array().expect("charts");
    let kinds: Vec<&str> = list.iter().map(|c| c["kind"].as_str().expect("kind")).collect();
    let mut modelled: Vec<&str> = kinds[..25].to_vec();
    modelled.sort_unstable();
    modelled.dedup();
    assert_eq!(modelled.len(), 25, "every kind GridCraft models: {kinds:?}");
    // The surface chart, which GridCraft reads as clustered columns, then the map chart it skips.
    assert_eq!(&kinds[25..], ["columnClustered", "unsupported"]);
    assert_eq!((list[25]["id"].as_u64(), &list[26]["type"]), (Some(26), &json!("regionMap")));
    for (i, drawn) in every[1..].iter().enumerate() {
        assert_eq!(drawn["status"], 0, "chart {}", i + 1);
        assert_eq!(drawn["body"]["kind"], list[i]["kind"]);
        assert_eq!(drawn["body"]["items"][0]["type"], "clip");
        assert!(drawn["body"]["items"].as_array().is_some_and(|items| items.len() > 4), "chart {}", i + 1);
    }
    let options = steps("chart/appearance, scale and bad requests");
    let statuses: Vec<u64> = options.iter().map(|s| s["status"].as_u64().expect("status")).collect();
    assert_eq!(statuses, [0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1].map(|s| s * u64::from(SS_INVALID)));
    assert_eq!(options[0]["body"]["items"][1]["fill"], "#1F1F1F", "a dark background");
    // The chart commands all run; the moved chart is listed on its new sheet.
    let commands = steps("chart/chart commands");
    assert!(commands.iter().all(|s| s["status"] == 0), "{commands:?}");
    let moved = &commands.last().expect("charts")["charts"][0];
    assert_eq!(
        (&moved["kind"], &moved["anchor"]["row"], &moved["anchor"]["col"], &moved["title"]),
        (&json!("barStacked"), &json!(1), &json!(1), &json!("Stock"))
    );
    // The bounds: points, then cells and points, then series.
    let bounds = steps("chart/bounds");
    let capped: Vec<&Value> = bounds[9..].iter().map(|s| &s["capped"]).collect();
    assert_eq!(capped, [&json!(["points"]), &json!(["cells", "points"]), &json!(["series"])]);
    let made = steps("chart/charts made by commands");
    assert_eq!((&made[2]["charts"][0]["kind"], &made[5]["charts"][0]["kind"]), (&json!("lineMarkers"), &json!("pie")));
    assert_eq!(made[8]["charts"], json!([]));
}

/// What the PDF cases must show: valid PDFs (the header and `%%EOF`), the page counts the
/// options make, and refusals for bad options.
fn check_pdfs(cases: &[Value]) {
    let case = |name: &str| cases.iter().find(|c| c["name"] == name).unwrap_or_else(|| panic!("{name} missing"))["expect"].clone();
    for (name, _, _) in &PDFS[..5] {
        let got = case(&format!("pdf/{name}"));
        assert!(got["head"].as_str().is_some_and(|h| h.starts_with("%PDF-")) && got["eof"] == true, "{name}: {got}");
        assert!(got["save"]["pages"].as_u64().is_some_and(|p| p >= 1), "{name}: {got}");
    }
    let pages = |name: &str| case(&format!("pdf/{name}"))["save"]["pages"].as_u64().expect("pages");
    assert!(pages("one sheet in landscape on A4") <= pages("every sheet"));
    assert_eq!(pages("a range on one page"), 1);
    for name in ["an unknown paper", "options for another format"] {
        assert_eq!(case(&format!("pdf/{name}"))["status"], u64::from(SS_INVALID), "{name}");
    }
}

#[test]
fn abi_cases_match_the_pinned_file() {
    let cases = build();
    assert_eq!(cases.len(), CASES);
    check_against_the_folders(&cases);
    check_editing(&cases);
    check_agent(&cases);
    check_charts(&cases);
    check_pdfs(&cases);
    let file = json!({"viewport": VIEW, "cases": cases});
    let path = shared("senko-core-abi-cases.json");
    if std::env::var_os("SENKO_WRITE_ABI_CASES").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&file).expect("json") + "\n").expect("write");
        return;
    }
    assert_eq!(file, read_json("senko-core-abi-cases.json"), "ABI answers changed; regenerate and review");
}
