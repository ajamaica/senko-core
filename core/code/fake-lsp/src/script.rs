//! The script format (`src/shared/code/lsp-fixtures/README.md` has the full description):
//!
//! ```json
//! {"capabilities": {...},
//!  "on": {"<method>": {"delayMs": n, "result": v, "error": {"code": n, "message": s},
//!                      "notify": [{"method": s, "params": v}], "request": [{"method": s, "params": v}],
//!                      "exit": n}},
//!  "modes": {"exitOnStart": n, "exitAfterInitialize": n | true, "stderrFloodBytes": n,
//!            "notifyFlood": {"count": n, "method": s, "params": v}, "oversizedBytes": n,
//!            "garbageHeader": true}}
//! ```
//!
//! Strings in `result`, `error`, `notify` and `request` are templates: `{{uri}}`, `{{version}}`,
//! `{{line}}`, `{{col}}` come from the message being answered (`textDocument.uri`,
//! `textDocument.version`, `position.line`, `position.character`), `{{root}}` from
//! `initialize`'s `rootUri`. A string that is exactly one placeholder of a number
//! (`"{{line}}"`) becomes that number.

use serde_json::{Map, Value};
use std::path::Path;

#[derive(Debug, Clone, Default)]
pub struct Rule {
    pub delay_ms: u64,
    pub result: Option<Value>,
    pub error: Option<Value>,
    pub notify: Vec<Value>,
    pub request: Vec<Value>,
    pub exit: Option<i32>,
}

#[derive(Debug, Clone, Default)]
pub struct NotifyFlood {
    pub count: u64,
    pub method: String,
    pub params: Value,
}

#[derive(Debug, Clone, Default)]
pub struct Modes {
    /// Exit with this code before reading anything.
    pub exit_on_start: Option<i32>,
    /// Exit with this code right after answering `initialize`.
    pub exit_after_initialize: Option<i32>,
    /// Write this many bytes of numbered lines to stderr at start, then
    /// `senko-fake-lsp: stderr flood done`.
    pub stderr_flood_bytes: u64,
    /// After `initialized`, send `count` copies of this notification.
    pub notify_flood: Option<NotifyFlood>,
    /// After answering `initialize`, send one message whose body is this many bytes.
    pub oversized_bytes: Option<u64>,
    /// Write a header that is not one at start.
    pub garbage_header: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Script {
    pub capabilities: Value,
    pub on: Map<String, Value>,
    pub modes: Modes,
}

fn field<'a>(object: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    object.get(name).filter(|v| !v.is_null())
}

fn known(object: &Map<String, Value>, allowed: &[&str], what: &str) -> Result<(), String> {
    match object.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(k) => Err(format!("{what}: unknown field {k:?}")),
        None => Ok(()),
    }
}

fn code(value: &Value, what: &str) -> Result<i32, String> {
    match value {
        Value::Bool(true) => Ok(1),
        Value::Number(n) => n.as_i64().and_then(|n| i32::try_from(n).ok()).ok_or_else(|| format!("{what}: not an exit code")),
        _ => Err(format!("{what}: not an exit code")),
    }
}

fn count(value: &Value, what: &str) -> Result<u64, String> {
    value.as_u64().ok_or_else(|| format!("{what}: not a count"))
}

impl Rule {
    pub fn parse(value: &Value, what: &str) -> Result<Rule, String> {
        let object = value.as_object().ok_or_else(|| format!("{what}: not an object"))?;
        known(object, &["delayMs", "result", "error", "notify", "request", "exit"], what)?;
        let list = |name: &str| -> Result<Vec<Value>, String> {
            match object.get(name) {
                None | Some(Value::Null) => Ok(Vec::new()),
                Some(Value::Array(items)) => {
                    for item in items {
                        let ok = item.get("method").and_then(Value::as_str).is_some();
                        if !ok {
                            return Err(format!("{what}.{name}: each item needs a method"));
                        }
                    }
                    Ok(items.clone())
                }
                Some(_) => Err(format!("{what}.{name}: not a list")),
            }
        };
        Ok(Rule {
            delay_ms: field(object, "delayMs").map(|v| count(v, what)).transpose()?.unwrap_or(0),
            // `"result": null` is a real answer, so `result` keeps nulls.
            result: object.get("result").cloned(),
            error: field(object, "error").cloned(),
            notify: list("notify")?,
            request: list("request")?,
            exit: field(object, "exit").map(|v| code(v, what)).transpose()?,
        })
    }
}

impl Script {
    pub fn parse(text: &str) -> Result<Script, String> {
        let value: Value = serde_json::from_str(text).map_err(|e| format!("script: {e}"))?;
        let object = value.as_object().ok_or("script: not an object")?;
        known(object, &["capabilities", "on", "modes", "comment"], "script")?;
        let on = match object.get("on") {
            None => Map::new(),
            Some(Value::Object(on)) => on.clone(),
            Some(_) => return Err("on: not an object".into()),
        };
        for (method, rule) in &on {
            Rule::parse(rule, &format!("on.{method}"))?;
        }
        let mut modes = Modes::default();
        if let Some(value) = object.get("modes") {
            let m = value.as_object().ok_or("modes: not an object")?;
            known(
                m,
                &["exitOnStart", "exitAfterInitialize", "stderrFloodBytes", "notifyFlood", "oversizedBytes", "garbageHeader"],
                "modes",
            )?;
            modes.exit_on_start = field(m, "exitOnStart").map(|v| code(v, "exitOnStart")).transpose()?;
            modes.exit_after_initialize = match field(m, "exitAfterInitialize") {
                Some(Value::Bool(false)) | None => None,
                Some(v) => Some(code(v, "exitAfterInitialize")?),
            };
            modes.stderr_flood_bytes = field(m, "stderrFloodBytes").map(|v| count(v, "stderrFloodBytes")).transpose()?.unwrap_or(0);
            modes.oversized_bytes = field(m, "oversizedBytes").map(|v| count(v, "oversizedBytes")).transpose()?;
            modes.garbage_header = field(m, "garbageHeader").and_then(Value::as_bool).unwrap_or(false);
            if let Some(flood) = field(m, "notifyFlood") {
                let f = flood.as_object().ok_or("notifyFlood: not an object")?;
                known(f, &["count", "method", "params"], "notifyFlood")?;
                modes.notify_flood = Some(NotifyFlood {
                    count: f.get("count").map(|v| count(v, "notifyFlood.count")).transpose()?.unwrap_or(0),
                    method: f.get("method").and_then(Value::as_str).ok_or("notifyFlood.method: missing")?.to_string(),
                    params: f.get("params").cloned().unwrap_or(Value::Null),
                });
            }
        }
        Ok(Script { capabilities: object.get("capabilities").cloned().unwrap_or_else(|| Value::Object(Map::new())), on, modes })
    }

    pub fn load(path: &Path) -> Result<Script, String> {
        let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Script::parse(&text)
    }

    pub fn rule(&self, method: &str) -> Option<Rule> {
        // Checked by `parse`.
        self.on.get(method).and_then(|v| Rule::parse(v, method).ok())
    }
}

/// What a template can name, taken from the message being answered.
#[derive(Debug, Clone, Default)]
pub struct Vars {
    pub root: Option<String>,
    pub uri: Option<String>,
    pub version: Option<i64>,
    pub line: Option<u64>,
    pub col: Option<u64>,
}

impl Vars {
    pub fn from_params(root: Option<&str>, params: &Value) -> Vars {
        let document = params.get("textDocument");
        let position = params.get("position").or_else(|| params.pointer("/range/start"));
        Vars {
            root: root.map(str::to_string),
            uri: document.and_then(|d| d.get("uri")).and_then(Value::as_str).map(str::to_string),
            version: document.and_then(|d| d.get("version")).and_then(Value::as_i64),
            line: position.and_then(|p| p.get("line")).and_then(Value::as_u64),
            col: position.and_then(|p| p.get("character")).and_then(Value::as_u64),
        }
    }

    fn number(&self, name: &str) -> Option<Value> {
        match name {
            "version" => self.version.map(Value::from),
            "line" => self.line.map(Value::from),
            "col" => self.col.map(Value::from),
            _ => None,
        }
    }

    fn text(&self, name: &str) -> Option<String> {
        match name {
            "root" => self.root.clone(),
            "uri" => self.uri.clone(),
            _ => self.number(name).map(|n| n.to_string()),
        }
    }

    pub fn apply(&self, value: &Value) -> Value {
        match value {
            Value::String(s) => {
                if let Some(name) = s.strip_prefix("{{").and_then(|s| s.strip_suffix("}}"))
                    && let Some(n) = self.number(name)
                {
                    return n;
                }
                let mut out = s.clone();
                for name in ["root", "uri", "version", "line", "col"] {
                    let key = format!("{{{{{name}}}}}");
                    if out.contains(&key) {
                        out = out.replace(&key, &self.text(name).unwrap_or_default());
                    }
                }
                Value::String(out)
            }
            Value::Array(items) => Value::Array(items.iter().map(|v| self.apply(v)).collect()),
            Value::Object(map) => {
                // Keys are templates too: a `WorkspaceEdit`'s `changes` is keyed by URI.
                Value::Object(
                    map.iter()
                        .map(|(k, v)| match self.apply(&Value::String(k.clone())) {
                            Value::String(k) => (k, self.apply(v)),
                            other => (other.to_string(), self.apply(v)),
                        })
                        .collect(),
                )
            }
            other => other.clone(),
        }
    }
}
