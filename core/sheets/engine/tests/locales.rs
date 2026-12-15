//! Senko's 23 app languages (`numfmt/senko-locales.json`, made by `tools/make_senko_locales.swift`):
//! each locale's own separators, names and short date come out of GridCraft's en-US rendering,
//! and literals stay as written.
mod support;
use gridcraft_core::{DateSystem, Value};
use senko_sheets_engine::SheetLocale;
use senko_sheets_engine::numfmt::{BUILTIN_SHORT_DATE, format};

fn shown(locale: &SheetLocale, value: f64, code: &str) -> String {
    format(&Value::Number(value), code, DateSystem::D1900, locale).text
}

/// The short date of 2023-03-15 for a format code made only of y, m, d runs, literals and quotes.
fn march_15(code: &str) -> String {
    let mut out = String::new();
    let mut rest = code;
    while let Some(c) = rest.chars().next() {
        let run = rest.chars().take_while(|&x| x == c).count();
        match (c, run) {
            ('"', _) => {
                let close = rest[1..].find('"').map_or(rest.len(), |p| p + 1);
                out.push_str(&rest[1..close]);
                rest = rest.get(close + 1..).unwrap_or("");
                continue;
            }
            ('y', _) => out.push_str("2023"),
            ('m', 1) => out.push('3'),
            ('m', _) => out.push_str("03"),
            ('d', _) => out.push_str("15"),
            (other, n) => out.extend(std::iter::repeat_n(other, n)),
        }
        rest = &rest[rest.char_indices().nth(run).map_or(rest.len(), |(i, _)| i)..];
    }
    out
}

#[test]
fn every_senko_language_formats_with_its_own_conventions() {
    let all = support::json("numfmt/senko-locales.json");
    let locales = all["locales"].as_array().expect("locales");
    assert_eq!(locales.len(), 23);
    for entry in locales {
        let language = entry["language"].as_str().expect("language");
        let locale = SheetLocale::from_json(entry).expect("locale");
        let (d, g) = (&locale.decimal_separator, &locale.grouping_separator);
        assert_eq!(shown(&locale, 1_234_567.891, "#,##0.00"), format!("1{g}234{g}567{d}89"), "{language}");
        assert_eq!(shown(&locale, -1234.5, "#,##0.00;(#,##0.00)"), format!("(1{g}234{d}50)"), "{language}");
        assert_eq!(shown(&locale, 0.125, "0.0%"), format!("12{d}5%"), "{language}");
        assert_eq!(shown(&locale, 1234.5, r#"0.00 "a.b,c""#), format!("1234{d}50 a.b,c"), "{language}");
        assert_eq!(shown(&locale, 45000.0, "mmmm"), locale.month_names[2], "{language}");
        assert_eq!(shown(&locale, 45000.0, "dddd"), locale.day_names[3], "{language}");
        assert_eq!(
            shown(&locale, 45000.0, "ddd mmm"),
            format!("{} {}", locale.day_abbreviations[3], locale.month_abbreviations[2]),
            "{language}"
        );
        assert_eq!(shown(&locale, 45000.0, BUILTIN_SHORT_DATE), march_15(&locale.short_date_code), "{language}");
    }
}
