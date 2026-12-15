//! Number formats against Microsoft's documented behavior (`src/shared/sheets/numfmt/cases.json`,
//! written for R1; each case names its source). Cases where GridCraft's rendering differs from
//! the documentation are pinned, with GridCraft's actual output, in
//! `numfmt/senko-core-gaps.json`: a new difference fails, and so does a pinned gap that starts
//! passing (delete it from the file then). `SENKO_WRITE_GAPS=1` rewrites the file for review.
mod support;
use gridcraft_core::{CellError, DateSystem, Value};
use senko_sheets_engine::SheetLocale;
use senko_sheets_engine::numfmt::format;
use serde_json::{Value as Json, json};

fn value(v: &Json) -> Value {
    match v {
        Json::Number(n) => Value::Number(n.as_f64().unwrap_or(f64::NAN)),
        Json::Object(o) if o.contains_key("text") => Value::Text(o["text"].as_str().unwrap_or_default().into()),
        Json::Object(o) if o.contains_key("bool") => Value::Bool(o["bool"].as_bool().unwrap_or_default()),
        Json::Object(o) if o.contains_key("error") => {
            Value::Error(CellError::parse(o["error"].as_str().unwrap_or_default()).unwrap_or_else(|| panic!("error {o:?}")))
        }
        other => panic!("unknown value {other}"),
    }
}

#[test]
fn documented_number_formats_match_or_are_pinned_gaps() {
    let all = support::json("numfmt/cases.json");
    let cases = all["cases"].as_array().expect("cases");
    assert_eq!(cases.len(), 66);
    let mut gaps = Vec::new();
    for (index, case) in cases.iter().enumerate() {
        let locale = match case.get("locale") {
            Some(l) => SheetLocale::from_json(l).expect("locale"),
            None => SheetLocale::en_us(),
        };
        let system = if case.get("date1904") == Some(&json!(true)) { DateSystem::D1904 } else { DateSystem::D1900 };
        let shown = format(&value(&case["value"]), case["code"].as_str().expect("code"), system, &locale);
        let actual = serde_json::to_value(&shown).expect("display");
        if actual != case["expect"] {
            gaps.push(json!({"index": index, "code": case["code"], "value": case["value"],
                "locale": case.get("locale").is_some(), "expected": case["expect"], "actual": actual}));
        }
    }
    let path = support::shared("numfmt/senko-core-gaps.json");
    if std::env::var_os("SENKO_WRITE_GAPS").is_some() {
        std::fs::write(&path, serde_json::to_string_pretty(&json!({"gaps": gaps})).expect("json") + "\n").expect("write gaps");
        return;
    }
    assert_eq!(json!(gaps), support::json("numfmt/senko-core-gaps.json")["gaps"], "number-format results changed");
}
