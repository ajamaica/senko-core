// Command-line check of the Swift Sheets wrapper (src/ios/Office/Sheets/SheetsEngine.swift)
// against libsenko_core. scripts/tests/test_senko_core_ios.sh runs it on the Mac and in the
// simulator. Usage: WrapperHarness <f02-formulas.xlsx>
import Foundation

@main struct Harness {
    static func main() async throws {
        let file = try Data(contentsOf: URL(fileURLWithPath: CommandLine.arguments[1]))
        let engine = try await SheetsEngine(name: "f02-formulas.xlsx", file: file)
        let ran = try await engine.run(Data(#"{"id":"cell.set","params":{"cell":"A1","input":"5"}}"#.utf8), revision: 1)
        precondition(ran.revision == 2)
        do {
            _ = try await engine.run(Data(#"{"id":"cell.set","params":{"cell":"A1","input":"6"}}"#.utf8), revision: 1)
            preconditionFailure("accepted a stale edit")
        } catch let error as SheetsEngine.BridgeError {
            precondition(error.code == "stale")
        }
        let view = try await engine.viewport(Data(#"{"row":0,"col":1,"rows":1,"cols":1}"#.utf8)).json() as? [String: Any]
        let cells = view?["cells"] as? [[String: Any]]
        precondition(cells?.first?["text"] as? String == "10")
        let typed = try await engine.viewport(SheetViewport.Request(row: 0, col: 0, rows: 3, cols: 3))
        precondition(typed.cells.contains { $0.row == 0 && $0.col == 1 && $0.text == "10" && $0.formula })
        let layout = try await engine.layout(sheet: nil)
        precondition(layout.name == "Formulas" && layout.defaultColWidth == 48 && !layout.truncated)
        let tabs = try await engine.sheets()
        precondition(tabs.sheets.map(\.name) == ["Formulas"] && tabs.sheets.first?.visibility == .visible)
        let saved = try await engine.save(as: "xlsx")
        precondition(saved.bytes.starts(with: [0x50, 0x4B]) && saved.sheetWarnings.isEmpty)
        let outline = try await engine.agent(Data(#"{"op":"outline","open":true}"#.utf8)).json() as? [String: Any]
        precondition(outline?["name"] as? String == "f02-formulas.xlsx" && outline?["revision"] as? Int == 2)
        let headless = try await engine.agent(Data(#"{"op":"outline"}"#.utf8)).json() as? [String: Any]
        precondition(headless?["open"] as? Bool == false && headless?["revision"] == nil, "a headless outline has no revision")
        let read = try await engine.agent(Data(#"{"op":"read","range":"B1","formulas":true}"#.utf8)).json() as? [String: Any]
        precondition((read?["markdown"] as? String)?.contains("→ 10 |") == true)
        let charts = try await engine.layoutJSON().json() as? [String: Any]
        precondition((charts?["charts"] as? [Any])?.isEmpty == true)
        do {
            _ = try await engine.chartRender(Data(#"{"chart":1,"width":300,"height":200}"#.utf8))
            preconditionFailure("rendered a chart the sheet doesn't have")
        } catch let error as SheetsEngine.BridgeError {
            precondition(error.code == "invalid")
        }
        let csv = try await engine.save(as: "csv")
        precondition(csv.sheetWarnings.map(\.code) == ["csv_formulas_as_values"] && csv.sheetWarnings.first?.effect == .changed)
        precondition(csv.warnings.isEmpty, "the R2 strings leave the CSV note out")
        try await engine.close()
        let reopened = try await SheetsEngine(name: "saved.xlsx", file: saved.bytes)
        try await reopened.close()
        let shown = try await SheetsEngine.format(Data(##"{"value":1234.5,"code":"#,##0.00","locale":{"decimalSeparator":",","groupingSeparator":"."}}"##.utf8)).json() as? [String: Any]
        precondition(shown?["text"] as? String == "1.234,50")
        print("Swift PASS: open, run, stale, viewport, typed viewport, layout, sheets, agent, charts, save, typed warnings, reopen, format")
    }
}
