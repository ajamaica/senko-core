//! The display locale for number formats.
//! The engine never reads the device: the host sends the platform's separators, names and
//! numeric date pattern, and this module turns the pattern into a short-date format code.
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{Error, Result};

pub const EN_MONTHS: [&str; 12] =
    ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
pub const EN_MONTHS_SHORT: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
pub const EN_DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
pub const EN_DAYS_SHORT: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SheetLocale {
    pub decimal_separator: String,
    pub grouping_separator: String,
    pub month_names: Vec<String>,
    pub month_abbreviations: Vec<String>,
    /// Sunday first.
    pub day_names: Vec<String>,
    pub day_abbreviations: Vec<String>,
    /// Format code for built-in id 14; id 22 is this plus ` h:mm`.
    pub short_date_code: String,
}

impl Default for SheetLocale {
    fn default() -> Self {
        SheetLocale::en_us()
    }
}

impl SheetLocale {
    pub fn en_us() -> SheetLocale {
        let own = |names: &[&str]| names.iter().map(|s| s.to_string()).collect();
        SheetLocale {
            decimal_separator: ".".into(),
            grouping_separator: ",".into(),
            month_names: own(&EN_MONTHS),
            month_abbreviations: own(&EN_MONTHS_SHORT),
            day_names: own(&EN_DAYS),
            day_abbreviations: own(&EN_DAYS_SHORT),
            short_date_code: "m/d/yyyy".into(),
        }
    }

    pub fn is_en_us(&self) -> bool {
        *self == SheetLocale::en_us()
    }

    /// en-US with the given fields replaced. Accepts the fields above plus `datePattern`
    /// (the platform's numeric `yMd` pattern), which sets `shortDateCode` when that is absent.
    pub fn from_json(value: &Value) -> Result<SheetLocale> {
        let object = value.as_object().ok_or_else(|| Error::invalid("The locale must be a JSON object."))?;
        let mut locale = SheetLocale::en_us();
        let text = |key: &str| -> Result<Option<String>> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(s)) if s.chars().count() <= 64 => Ok(Some(s.clone())),
                Some(_) => Err(Error::invalid(format!("`{key}` must be a short string."))),
            }
        };
        let names = |key: &str, count: usize| -> Result<Option<Vec<String>>> {
            match object.get(key) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::Array(items)) if items.len() == count => items
                    .iter()
                    .map(|v| v.as_str().filter(|s| s.chars().count() <= 64).map(str::to_string))
                    .collect::<Option<Vec<_>>>()
                    .map(Some)
                    .ok_or_else(|| Error::invalid(format!("`{key}` must hold {count} short strings."))),
                Some(_) => Err(Error::invalid(format!("`{key}` must hold {count} strings."))),
            }
        };
        if let Some(v) = text("decimalSeparator")? {
            locale.decimal_separator = v;
        }
        if let Some(v) = text("groupingSeparator")? {
            locale.grouping_separator = v;
        }
        if let Some(v) = names("monthNames", 12)? {
            locale.month_names = v;
        }
        if let Some(v) = names("monthAbbreviations", 12)? {
            locale.month_abbreviations = v;
        }
        if let Some(v) = names("dayNames", 7)? {
            locale.day_names = v;
        }
        if let Some(v) = names("dayAbbreviations", 7)? {
            locale.day_abbreviations = v;
        }
        if let Some(pattern) = text("datePattern")? {
            locale.short_date_code = short_date_code(&pattern);
        }
        if let Some(code) = text("shortDateCode")? {
            locale.short_date_code = code;
        }
        Ok(locale)
    }
}

/// Converts a platform `yMd` pattern (ICU syntax) into a format code.
/// A run of `M` is `m` or `mm`, a run of `d` is `d` or `dd`, any run of `y` is `yyyy`, quoted
/// text stays quoted with double quotes, other non-letters are kept. Any other ASCII letter
/// means the pattern is not understood, and the result is `m/d/yyyy`.
pub fn short_date_code(pattern: &str) -> String {
    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '\'' {
            if chars.get(i + 1) == Some(&'\'') {
                out.push_str("\"'\"");
                i += 2;
                continue;
            }
            let mut literal = String::new();
            i += 1;
            while i < chars.len() {
                if chars[i] == '\'' {
                    if chars.get(i + 1) == Some(&'\'') {
                        literal.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                literal.push(chars[i]);
                i += 1;
            }
            i += 1;
            out.push('"');
            out.push_str(&literal);
            out.push('"');
            continue;
        }
        if c.is_ascii_alphabetic() {
            let mut run = 1;
            while chars.get(i + run) == Some(&c) {
                run += 1;
            }
            match c {
                'M' => out.push_str(if run == 1 { "m" } else { "mm" }),
                'd' => out.push_str(if run == 1 { "d" } else { "dd" }),
                'y' => out.push_str("yyyy"),
                _ => return "m/d/yyyy".into(),
            }
            i += run;
            continue;
        }
        out.push(c);
        i += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn platform_date_patterns_become_format_codes() {
        for (pattern, code) in [
            ("M/d/y", "m/d/yyyy"),
            ("dd.MM.y", "dd.mm.yyyy"),
            ("d/M/y", "d/m/yyyy"),
            ("y/M/d", "yyyy/m/d"),
            ("y. M. d.", "yyyy. m. d."),
            ("y年M月d日", "yyyy年m月d日"),
            ("d 'de' M 'de' y", "d \"de\" m \"de\" yyyy"),
            ("dd''MM''yy", "dd\"'\"mm\"'\"yyyy"),
            ("G y/M/d", "m/d/yyyy"),
        ] {
            assert_eq!(short_date_code(pattern), code, "{pattern}");
        }
    }

    #[test]
    fn a_locale_is_en_us_with_the_given_fields_replaced() {
        let de = SheetLocale::from_json(&json!({"decimalSeparator": ",", "datePattern": "dd.MM.y"})).expect("locale");
        assert_eq!((de.decimal_separator.as_str(), de.grouping_separator.as_str()), (",", ","));
        assert_eq!(de.short_date_code, "dd.mm.yyyy");
        assert_eq!(de.month_names[2], "March");
        assert!(SheetLocale::from_json(&json!({"monthNames": ["one"]})).is_err());
        assert!(SheetLocale::from_json(&json!([])).is_err());
        assert!(SheetLocale::from_json(&json!({})).expect("empty").is_en_us());
    }
}
