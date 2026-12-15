//! The pinned GridCraft builds and calculates through its command surface.
use gridcraft_engine::Session;
use serde_json::json;

#[test]
fn the_pinned_gridcraft_calculates() {
    let mut session = Session::new();
    session.new_workbook();
    session.execute("cell.set", json!({"cell": "A1", "input": "=1+2"})).expect("set");
    let cell = session.execute("cell.get", json!({"cell": "A1"})).expect("get");
    assert_eq!(cell["text"], "3");
    assert_eq!(senko_sheets_engine::GRIDCRAFT_REV.len(), 40);
}
