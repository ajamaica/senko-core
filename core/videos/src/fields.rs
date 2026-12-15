//! Convert upstream parameter documentation into structured native controls.
use serde_json::{Value, json};

fn split_on(text: &str, separator: char) -> Vec<&str> {
    let (mut depth, mut quoted, mut escaped, mut start) = (0i32, false, false, 0usize);
    let mut parts = Vec::new();
    for (i, c) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if c == '\\' && quoted {
            escaped = true;
            continue;
        }
        if c == '"' {
            quoted = !quoted;
            continue;
        }
        if quoted {
            continue;
        }
        match c {
            '{' | '[' | '(' => depth += 1,
            '}' | ']' | ')' => depth -= 1,
            c if c == separator && depth == 0 => {
                parts.push(text.get(start..i).unwrap_or(""));
                start = i + 1
            }
            _ => {}
        }
    }
    parts.push(text.get(start..).unwrap_or(""));
    parts
}
fn field(name: &str, ty: &str) -> Value {
    let ty = ty.trim();
    let defaults = split_on(ty, '=');
    let declared = defaults[0];
    let annotations = split_on(declared, ' ');
    let declared = annotations.first().copied().unwrap_or(declared);
    let optional = declared.ends_with('?');
    let base = declared.trim_end_matches('?');
    let choices: Vec<&str> = base
        .split('|')
        .map(|s| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty())
        .collect();
    let kind = if name == "value" || name == "effect" && base.contains("index") {
        "value"
    } else if base == "path" || name == "path" {
        "path"
    } else if base.starts_with('[') {
        "array"
    } else if base.starts_with('{') {
        "object"
    } else if base.starts_with('"') && base.trim_matches('"').starts_with("#rrggbb") {
        "color"
    } else if base.starts_with('"') && base.ends_with('"') {
        "choice"
    } else if base.starts_with("bool") {
        "bool"
    } else if base.starts_with("str") || base == "text" || base == "label" {
        "text"
    } else if base.contains("ticks") {
        "time"
    } else if base.contains('|') {
        "value"
    } else if base.contains("f32")
        || base.contains("f64")
        || base == "f"
        || base.contains("..")
        || matches!(
            base,
            "px" | "pct" | "dB" | "deg" | "x" | "y" | "w" | "h" | "dx" | "dy" | "num"
        )
        || base
            .split(',')
            .all(|v| matches!(v.trim(), "x" | "y" | "w" | "h" | "dx" | "dy"))
    {
        "number"
    } else if base.contains("id")
        || base.contains("Id")
        || base.starts_with('u')
        || base.starts_with('i')
        || base == "n"
    {
        "integer"
    } else {
        "text"
    };
    let default = defaults
        .get(1)
        .and_then(|v| serde_json::from_str::<Value>(v.trim()).ok())
        .unwrap_or(Value::Null);
    let children = if kind == "object" {
        parse(base)
    } else if kind == "array" {
        let inner = base.strip_prefix('[').unwrap_or(base);
        let inner = inner
            .trim_end_matches('…')
            .trim_end_matches(']')
            .trim_end_matches('…');
        json!([field("entry", inner)])
    } else {
        json!([])
    };
    json!({"name":name,"kind":kind,"optional":optional,"choices":if kind=="choice"{json!(choices)}else{json!([])},"default":default,"children":children})
}
/// Parse top-level fields while retaining nested arrays and object controls.
pub fn parse(doc: &str) -> Value {
    let doc = doc.trim();
    let doc = doc
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .unwrap_or(doc);
    json!(
        split_on(doc, ',')
            .into_iter()
            .filter_map(|part| {
                let part = part.trim();
                let (name, ty) = part.split_once(':')?;
                let name = name.trim().trim_matches('"');
                if name.is_empty() || name.contains(['{', '[', '…']) {
                    return None;
                }
                Some(field(name, ty))
            })
            .collect::<Vec<_>>()
    )
}
