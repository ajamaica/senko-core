//! Localized display of number formats. GridCraft renders en-US only (built-in ids 0-49 are
//! en-US and `[$-xxx]` locale tags are ignored), so this module wraps it:
//!
//! 1. Built-in ids 14 and 22 (GridCraft keeps their en-US codes) take the locale's short date.
//! 2. The code is rewritten so every literal character (quoted text, `\c` escapes, `[$TEXT-…]`
//!    currency text, and `.` `,` used as literals in date sections) becomes a private-use
//!    character GridCraft copies through untouched, and month and weekday name tokens are
//!    wrapped in private-use markers.
//! 3. GridCraft formats the value with the rewritten code.
//! 4. For numbers only, the `.` and `,` left in the output are GridCraft's decimal point and
//!    grouping separators, so they become the locale's. Marked names become the locale's
//!    names, using GridCraft's own serial-to-date conversion. Literals are restored.
use gridcraft_core::{DateSystem, Value, date::datetime_from_serial};
use gridcraft_numfmt::{FormatColor, NumberFormat, format_value};
use serde::Serialize;

use std::collections::HashMap;

use crate::locale::SheetLocale;

/// GridCraft's codes for built-in ids 14 and 22.
pub const BUILTIN_SHORT_DATE: &str = "m/d/yyyy";
pub const BUILTIN_SHORT_DATE_TIME: &str = "m/d/yyyy h:mm";

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Display {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fill: Option<Fill>,
}

/// A repeat fill (`*c`): the character and where it goes in `text`, in UTF-16 code units.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Fill {
    #[serde(rename = "char")]
    pub ch: String,
    pub index: usize,
}

const LITERAL_BASE: u32 = 0xF0000;
const MAX_LITERALS: usize = 0xFF00;
const FILL_MARK: char = '\u{FFF00}';
const MONTH_FULL: char = '\u{FFF01}';
const MONTH_SHORT: char = '\u{FFF02}';
const MONTH_LETTER: char = '\u{FFF03}';
const DAY_FULL: char = '\u{FFF04}';
const DAY_SHORT: char = '\u{FFF05}';
const NAME_END: char = '\u{FFF06}';

pub fn format(value: &Value, code: &str, system: DateSystem, locale: &SheetLocale) -> Display {
    Formats::default().format(value, code, system, locale)
}

/// Number formats parsed once each (and rewritten once for another locale), for the many cells
/// of a viewport that share a few codes. One per call: it holds codes, not values.
#[derive(Default)]
pub struct Formats {
    parsed: HashMap<String, Prepared>,
}

struct Prepared {
    code: String,
    plain: NumberFormat,
    /// The protected code (step 2 above) and its literal table, made on first use; `Some(None)`
    /// when the code has too many literals to protect.
    protected: Option<Option<(NumberFormat, Vec<char>)>>,
}

impl Formats {
    pub fn format(&mut self, value: &Value, code: &str, system: DateSystem, locale: &SheetLocale) -> Display {
        let code = match code {
            BUILTIN_SHORT_DATE => locale.short_date_code.clone(),
            BUILTIN_SHORT_DATE_TIME => format!("{} h:mm", locale.short_date_code),
            other => other.to_string(),
        };
        let localized = !locale.is_en_us() && matches!(value, Value::Number(_));
        let Prepared { code, plain, protected } = self.parsed.entry(code).or_insert_with_key(|code| Prepared {
            code: code.clone(),
            plain: NumberFormat::parse(code),
            protected: None,
        });
        if localized
            && let Some((format, literals)) =
                protected.get_or_insert_with(|| protect(code).map(|(rewritten, literals)| (NumberFormat::parse(&rewritten), literals)))
        {
            return localize(value, format, literals, system, locale);
        }
        let out = format_value(value, plain, system);
        finish(out.text, out.color, out.fill, |t| t)
    }
}

/// Steps 3 and 4 for a number in another locale, with the protected code.
fn localize(value: &Value, format: &NumberFormat, literals: &[char], system: DateSystem, locale: &SheetLocale) -> Display {
    let out = format_value(value, format, system);
    let serial = match value {
        Value::Number(n) => *n,
        _ => 0.0,
    };
    let date = datetime_from_serial(system, serial);
    finish(out.text, out.color, out.fill, |text| {
        let mut result = String::with_capacity(text.len());
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            match c {
                '.' => result.push_str(&locale.decimal_separator),
                ',' => result.push_str(&locale.grouping_separator),
                MONTH_FULL | MONTH_SHORT | MONTH_LETTER | DAY_FULL | DAY_SHORT => {
                    let mut english = String::new();
                    for n in chars.by_ref() {
                        if n == NAME_END {
                            break;
                        }
                        english.push(n);
                    }
                    let local = date.as_ref().and_then(|d| {
                        let month = d.month.checked_sub(1).map(|m| m as usize);
                        let day = d.weekday as usize;
                        match c {
                            MONTH_FULL => month.and_then(|m| locale.month_names.get(m).cloned()),
                            MONTH_SHORT => month.and_then(|m| locale.month_abbreviations.get(m).cloned()),
                            MONTH_LETTER => month.and_then(|m| locale.month_names.get(m)).and_then(|n| n.chars().next()).map(String::from),
                            DAY_FULL => locale.day_names.get(day).cloned(),
                            _ => locale.day_abbreviations.get(day).cloned(),
                        }
                    });
                    result.push_str(&local.unwrap_or(english));
                }
                c if (LITERAL_BASE..LITERAL_BASE + MAX_LITERALS as u32).contains(&(c as u32)) => {
                    let index = (c as u32 - LITERAL_BASE) as usize;
                    result.push(literals.get(index).copied().unwrap_or(c));
                }
                c => result.push(c),
            }
        }
        result
    })
}

fn finish(text: String, color: Option<FormatColor>, fill: Option<(char, usize)>, map: impl FnOnce(String) -> String) -> Display {
    let marked = match fill {
        Some((_, at)) if at <= text.len() && text.is_char_boundary(at) => {
            let mut t = text;
            t.insert(at, FILL_MARK);
            t
        }
        _ => text,
    };
    let mapped = map(marked);
    let (text, fill) = match (mapped.find(FILL_MARK), fill) {
        (Some(at), Some((ch, _))) => {
            let index = mapped[..at].encode_utf16().count();
            let mut t = mapped;
            t.remove(at);
            (t, Some(Fill { ch: ch.to_string(), index }))
        }
        (_, _) => (mapped, None),
    };
    Display { text, color: color.map(color_name), fill }
}

fn color_name(color: FormatColor) -> String {
    match color {
        FormatColor::Black => "Black".into(),
        FormatColor::Blue => "Blue".into(),
        FormatColor::Cyan => "Cyan".into(),
        FormatColor::Green => "Green".into(),
        FormatColor::Magenta => "Magenta".into(),
        FormatColor::Red => "Red".into(),
        FormatColor::White => "White".into(),
        FormatColor::Yellow => "Yellow".into(),
        FormatColor::Indexed(n) => format!("Color{n}"),
    }
}

/// Rewrites `code` as described in the module docs. Returns the new code and the literal
/// table, or `None` when the code has more literals than the private-use range holds.
pub fn protect(code: &str) -> Option<(String, Vec<char>)> {
    let mut literals: Vec<char> = Vec::new();
    let mut out = String::with_capacity(code.len() * 2);
    for (index, section) in split_sections(code).iter().enumerate() {
        if index > 0 {
            out.push(';');
        }
        let date = is_date_section(section);
        let chars: Vec<char> = section.chars().collect();
        let mut i = 0;
        let mut after_seconds = false;
        while i < chars.len() {
            let c = chars[i];
            match c {
                '"' => {
                    out.push('"');
                    i += 1;
                    while i < chars.len() && chars[i] != '"' {
                        out.push(literal(&mut literals, chars[i])?);
                        i += 1;
                    }
                    if i < chars.len() {
                        out.push('"');
                    }
                    i += 1;
                    after_seconds = false;
                }
                '\\' => {
                    out.push('\\');
                    if let Some(&next) = chars.get(i + 1) {
                        out.push(literal(&mut literals, next)?);
                    }
                    i += 2;
                    after_seconds = false;
                }
                '_' | '*' => {
                    out.push(c);
                    if let Some(&next) = chars.get(i + 1) {
                        out.push(next);
                    }
                    i += 2;
                }
                '[' => {
                    let end = chars[i..].iter().position(|&x| x == ']').map(|p| i + p);
                    let Some(end) = end else {
                        out.extend(&chars[i..]);
                        break;
                    };
                    let body: String = chars[i + 1..end].iter().collect();
                    out.push('[');
                    if let Some(rest) = body.strip_prefix('$') {
                        out.push('$');
                        let (text, tail) = match rest.find('-') {
                            Some(p) => (&rest[..p], &rest[p..]),
                            None => (rest, ""),
                        };
                        for t in text.chars() {
                            out.push(literal(&mut literals, t)?);
                        }
                        out.push_str(tail);
                    } else {
                        out.push_str(&body);
                    }
                    out.push(']');
                    after_seconds = body.chars().all(|x| x.eq_ignore_ascii_case(&'s')) && !body.is_empty();
                    i = end + 1;
                }
                'm' | 'M' | 'd' | 'D' if date => {
                    let run = chars[i..].iter().take_while(|x| x.eq_ignore_ascii_case(&c)).count();
                    let month = c.eq_ignore_ascii_case(&'m');
                    let marker = match (month, run) {
                        (true, 3) => Some(MONTH_SHORT),
                        (true, 5) => Some(MONTH_LETTER),
                        (true, n) if n >= 4 => Some(MONTH_FULL),
                        (false, 3) => Some(DAY_SHORT),
                        (false, n) if n >= 4 => Some(DAY_FULL),
                        _ => None,
                    };
                    if let Some(marker) = marker {
                        out.push('\\');
                        out.push(marker);
                        out.extend(&chars[i..i + run]);
                        out.push('\\');
                        out.push(NAME_END);
                    } else {
                        out.extend(&chars[i..i + run]);
                    }
                    i += run;
                    after_seconds = false;
                }
                's' | 'S' if date => {
                    let run = chars[i..].iter().take_while(|x| x.eq_ignore_ascii_case(&c)).count();
                    out.extend(&chars[i..i + run]);
                    i += run;
                    after_seconds = true;
                }
                '.' if date && after_seconds => {
                    out.push('.');
                    i += 1;
                    while i < chars.len() && chars[i] == '0' {
                        out.push('0');
                        i += 1;
                    }
                    after_seconds = false;
                }
                '.' | ',' if date => {
                    out.push('\\');
                    out.push(literal(&mut literals, c)?);
                    i += 1;
                    after_seconds = false;
                }
                c => {
                    out.push(c);
                    i += 1;
                    after_seconds = false;
                }
            }
        }
    }
    Some((out, literals))
}

fn literal(table: &mut Vec<char>, c: char) -> Option<char> {
    if table.len() >= MAX_LITERALS {
        return None;
    }
    table.push(c);
    char::from_u32(LITERAL_BASE + table.len() as u32 - 1)
}

/// Splits at `;` outside quotes, escapes and brackets.
fn split_sections(code: &str) -> Vec<String> {
    let mut sections = vec![String::new()];
    let mut chars = code.chars();
    let mut quoted = false;
    let mut bracket = false;
    while let Some(c) = chars.next() {
        match c {
            '"' if !bracket => quoted = !quoted,
            '[' if !quoted => bracket = true,
            ']' if !quoted => bracket = false,
            '\\' if !quoted && !bracket => {
                if let Some(last) = sections.last_mut() {
                    last.push(c);
                    if let Some(next) = chars.next() {
                        last.push(next);
                    }
                }
                continue;
            }
            ';' if !quoted && !bracket => {
                sections.push(String::new());
                continue;
            }
            _ => {}
        }
        if let Some(last) = sections.last_mut() {
            last.push(c);
        }
    }
    sections
}

/// A section with a date or time token outside quotes, escapes and brackets, or an
/// elapsed-time bracket. (`General` and `E+` exponents have none of these letters.)
pub fn is_date_section(section: &str) -> bool {
    let mut chars = section.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        if quoted {
            quoted = c != '"';
            continue;
        }
        match c {
            '"' => quoted = true,
            '\\' | '_' | '*' => {
                chars.next();
            }
            '[' => {
                let body: String = chars.by_ref().take_while(|&x| x != ']').collect();
                let lower = body.to_ascii_lowercase();
                if !lower.is_empty()
                    && (lower.chars().all(|x| x == 'h') || lower.chars().all(|x| x == 'm') || lower.chars().all(|x| x == 's'))
                {
                    return true;
                }
            }
            'y' | 'Y' | 'm' | 'M' | 'd' | 'D' | 'h' | 'H' | 's' | 'S' => return true,
            'a' | 'A' => {
                let rest: String = chars.clone().take(4).collect();
                if rest.to_ascii_uppercase().starts_with("M/PM") || rest.to_ascii_uppercase().starts_with("/P") {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

/// Why Excel would refuse a number-format code (`home.numberFormat {code}`, `home.formatCells`'s
/// `numFmt`, `pivot.valueSettings`'s `numberFormat`), as the `reason` of an `invalid` refusal.
/// GridCraft accepts any text as a code and shows what it can, so Senko checks first:
///
/// - `empty`: no code;
/// - `unclosed_quote`: a `"` without its closing one;
/// - `unclosed_bracket`: a `[` without its `]`;
/// - `bad_escape`: a `\`, `*` or `_` at the end, with no character after it;
/// - `sections`: more than four sections (positive; negative; zero; text);
/// - `unknown_token`: a letter outside quotes that isn't a format token (`y m d h s`, `AM/PM`,
///   `A/P`, `E+`/`E-`, `General`; the East Asian and Thai date tokens: `e` the era year, `g` the
///   era, `b` the Buddhist year, `aaa`/`aaaa` the Japanese and Korean weekday; `t` before a digit
///   placeholder, Thai digits), or a bracket that isn't a colour (`[Red]`, `[Color12]`), a
///   condition (`[>=100]`), a locale or currency (`[$€-407]`), an elapsed time (`[h]`, `[mm]`,
///   `[ss]`, and Thai `[ช]`, `[น]`, `[ท]`) or a number system (`[DBNum1]`, `[NatNum1]`). Letters
///   outside ASCII (`上午/下午`, Thai date letters) are literals, as Excel shows them.
pub fn check_code(code: &str) -> std::result::Result<(), &'static str> {
    if code.trim().is_empty() {
        return Err("empty");
    }
    let chars: Vec<char> = code.chars().collect();
    let mut sections = 1;
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            '"' => match chars[i + 1..].iter().position(|&q| q == '"') {
                Some(at) => i += at + 2,
                None => return Err("unclosed_quote"),
            },
            '\\' | '*' | '_' => {
                if i + 1 >= chars.len() {
                    return Err("bad_escape");
                }
                i += 2;
            }
            '[' => {
                let Some(at) = chars[i + 1..].iter().position(|&q| q == ']') else { return Err("unclosed_bracket") };
                let inner: String = chars[i + 1..i + 1 + at].iter().collect();
                if !known_bracket(&inner) {
                    return Err("unknown_token");
                }
                i += at + 2;
            }
            ';' => {
                sections += 1;
                if sections > 4 {
                    return Err("sections");
                }
                i += 1;
            }
            c if c.is_ascii_alphabetic() => {
                let rest: String = chars[i..].iter().take(7).collect::<String>().to_ascii_lowercase();
                let token = ["general", "am/pm", "a/p", "e+", "e-"].iter().find(|t| rest.starts_with(*t));
                let lower = c.to_ascii_lowercase();
                let run = chars[i..].iter().take_while(|x| x.to_ascii_lowercase() == lower).count();
                match token {
                    Some(t) => i += t.chars().count(),
                    None if matches!(lower, 'y' | 'm' | 'd' | 'h' | 's' | 'b' | 'g' | 'e') => i += 1,
                    // aaa, aaaa: the weekday in Japanese and Korean.
                    None if lower == 'a' && run >= 3 => i += run,
                    // t0, t#,##0: Thai digits.
                    None if lower == 't' && matches!(chars.get(i + 1), Some('0' | '#' | '?')) => i += 1,
                    None => return Err("unknown_token"),
                }
            }
            _ => i += 1,
        }
    }
    Ok(())
}

fn known_bracket(inner: &str) -> bool {
    let lower = inner.to_ascii_lowercase();
    const COLOURS: [&str; 8] = ["black", "blue", "cyan", "green", "magenta", "red", "white", "yellow"];
    if COLOURS.contains(&lower.as_str()) {
        return true;
    }
    if let Some(n) = lower.strip_prefix("color") {
        return n.trim().parse::<u32>().is_ok_and(|n| (1..=56).contains(&n));
    }
    if inner.starts_with('$') {
        return true;
    }
    // Elapsed hours, minutes or seconds: [h], [mm], and Thai [ช], [นน], [ทท].
    if !lower.is_empty()
        && lower.chars().all(|c| matches!(c, 'h' | 'm' | 's' | 'ช' | 'น' | 'ท'))
        && lower.chars().all(|c| c == lower.chars().next().unwrap_or('h'))
    {
        return true;
    }
    if let Some(n) = lower.strip_prefix("dbnum").or_else(|| lower.strip_prefix("natnum")) {
        return n.parse::<u32>().is_ok();
    }
    let op = ["<=", ">=", "<>", "<", ">", "="].iter().find(|op| inner.starts_with(*op));
    op.is_some_and(|op| inner[op.len()..].trim().parse::<f64>().is_ok())
}

#[cfg(test)]
mod code_tests {
    use super::check_code;

    /// Codes from Microsoft's "Number format codes" and "Review guidelines for customizing a
    /// number format" pages, and the ones Excel refuses.
    #[test]
    fn excel_codes_pass_and_broken_ones_name_their_reason() {
        for ok in [
            "General",
            "0.00",
            "#,##0",
            "#,##0.00;[Red](#,##0.00)",
            "0.00;-0.00;\"zero\";@",
            "[Blue]#,##0;[Red]-#,##0;0",
            "[>=100][Green]#,##0;[<=-100][Magenta]-#,##0;0.00",
            "[$€-407] #,##0.00",
            "_(\"$\"* #,##0.00_);_(\"$\"* \\(#,##0.00\\);_(\"$\"* \"-\"??_);_(@_)",
            "m/d/yyyy h:mm AM/PM",
            "[h]:mm:ss",
            "[mm]:ss",
            "dddd, mmmm dd, yyyy",
            "# ?/?",
            "# ??/16",
            "0.00E+00",
            "0%",
            "@",
            "\\Q0",
            "[Color10]0",
            "0.00;[Color 9]-0.00",
            "[DBNum1]General",
            "h:mm A/P",
            "0.00e+00",
        ] {
            assert_eq!(check_code(ok), Ok(()), "{ok}");
        }
        for (bad, reason) in [
            ("", "empty"),
            ("\"abc", "unclosed_quote"),
            ("0.00;\"x", "unclosed_quote"),
            ("[Red0", "unclosed_bracket"),
            ("0\\", "bad_escape"),
            ("0*", "bad_escape"),
            ("0;0;0;@;0", "sections"),
            ("abc", "unknown_token"),
            ("0 kg", "unknown_token"),
            ("[Purple]0", "unknown_token"),
            ("[Color57]0", "unknown_token"),
            ("[>x]0", "unknown_token"),
            ("aa", "unknown_token"),
            ("t", "unknown_token"),
        ] {
            assert_eq!(check_code(bad), Err(reason), "{bad:?}");
        }
    }

    /// Every built-in code passes: GridCraft's table (ids 0 to 49, en-US), and Excel's localized
    /// built-in sets (ids 27 to 36 and 50 to 81) for Japanese, Chinese (PRC and Taiwan), Korean
    /// and Thai, with the era, weekday and Thai tokens and the Hijri calendar prefix.
    #[test]
    fn every_built_in_code_passes() {
        for id in 0..=49 {
            if let Some(code) = gridcraft_numfmt::builtin_format(id) {
                assert_eq!(check_code(code), Ok(()), "{id}: {code}");
            }
        }
        for code in [
            // ja-JP
            "[$-411]ge.m.d",
            "[$-411]ggge\"年\"m\"月\"d\"日\"",
            "yyyy\"年\"m\"月\"d\"日\"",
            "h\"時\"mm\"分\"",
            "h\"時\"mm\"分\"ss\"秒\"",
            "yyyy\"年\"m\"月\"",
            "m\"月\"d\"日\"",
            "[$-411]aaa",
            "[$-411]aaaa",
            "[$-411]gge\"年\"m\"月\"d\"日\"(aaa)",
            // zh-CN
            "yyyy\"年\"m\"月\"",
            "m\"月\"d\"日\"",
            "上午/下午h\"时\"mm\"分\"",
            "上午/下午h\"时\"mm\"分\"ss\"秒\"",
            "[DBNum1][$-804]yyyy\"年\"m\"月\"d\"日\"",
            "[DBNum1][$-804]h\"时\"mm\"分\"",
            // zh-TW
            "[$-404]e/m/d",
            "[$-404]e\"年\"m\"月\"d\"日\"",
            "上午/下午 hh\"時\"mm\"分\"",
            "[$-404]ee\"年\"mm\"月\"dd\"日\"",
            // ko-KR
            "yyyy\"年\" mm\"月\" dd\"日\"",
            "yyyy\"년\" mm\"월\" dd\"일\"",
            "h\"시\" mm\"분\" ss\"초\"",
            "AM/PM h\"시\" mm\"분\"",
            "[$-412]AM/PM h:mm:ss",
            "mm-dd-yy",
            "[$-412]yyyy-mm-dd aaa",
            // th-TH
            "t0",
            "t0.00",
            "t#,##0",
            "t#,##0.00",
            "t0%",
            "t0.00%",
            "t# ?/?",
            "t# ??/??",
            "ว/ด/ปปปป",
            "ว-ดดด-ปป",
            "ช:นน:ทท",
            "[ช]:นน:ทท",
            "นน:ทท.0",
            "d/m/bb",
            "[$-D07041E]d/m/yyyy",
            // Hijri
            "B2dd/mm/yyyy",
            "[$-1010401]dd/mm/yyyy",
            "[$-2000000]B1dd/mm/yyyy",
        ] {
            assert_eq!(check_code(code), Ok(()), "{code}");
        }
    }
}
