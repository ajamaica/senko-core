//! Shared, side-effect-free interpretation of a model invocation's options.
#![deny(unsafe_code)]
pub mod bridge;
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::collections::BTreeMap;
type Object = BTreeMap<String, Box<RawValue>>;
type Headers = BTreeMap<String, String>;
#[derive(Deserialize)]
struct Packet {
    input: Object,
    facts: BTreeMap<String, Value>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    passthrough: Passthrough,
    chat: Extras,
    image: Extras,
    image_config: ImageConfig,
    custom_endpoint: Option<String>,
    generation_config: Option<Object>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ImageConfig {
    prompt: Option<String>,
    n: i64,
    size: Option<String>,
    quality: Option<String>,
    endpoint_override: Option<String>,
}
#[derive(Serialize)]
struct Extras {
    body: Object,
    headers: Headers,
    warnings: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<Value>,
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Passthrough {
    active: bool,
    endpoint: Option<String>,
    method: String,
    headers: Headers,
    body: Object,
    body_mode: String,
    warnings: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Ios,
    Android,
}

const RESERVED: &[&str] = &[
    "messages",
    "model",
    "chat_model",
    "prompt",
    "n",
    "number_of_images",
    "size",
    "image_size",
    "quality",
    "generation_config",
    "endpoint",
    "image_endpoint",
    "endpoint_path",
    "extra_body",
    "extra_headers",
    "stream",
    "temperature",
    "max_tokens",
];

struct Reader<'a> {
    object: &'a Object,
    platform: Platform,
}
impl Reader<'_> {
    fn field(&self, key: &str) -> Option<&RawValue> {
        self.object.get(key).map(AsRef::as_ref).filter(|v| self.platform == Platform::Ios || kind(v) != "null")
    }
    fn headers(&self, key: &str, label: &str, warnings: &mut Vec<String>) -> Headers {
        let Some(value) = self.field(key) else { return Headers::new() };
        let Some(headers) = object(value) else {
            warnings.push(format!("{label} is not a JSON object (actual type: {}) — all custom headers were ignored.", kind(value)));
            return Headers::new();
        };
        headers.into_iter().filter_map(|(name, value)| {
            if let Some(text) = string(&value) { Some((name, text)) }
            else {
                warnings.push(format!("{label}.{name} value is not a string (actual type: {}) — this header was ignored. Header values must be JSON strings.", kind(&value)));
                None
            }
        }).collect()
    }
    fn body(&self, key: &str, label: &str, warnings: &mut Vec<String>) -> Object {
        let Some(value) = self.field(key) else { return Object::new() };
        if let Some(body) = object(value) {
            return body;
        }
        let advice = if key == "body" {
            "Wrap your body fields in an object: \"body\":{...}."
        } else {
            "Wrap your fields in an object: \"extra_body\":{...}."
        };
        warnings.push(format!("{label} is not a JSON object (actual type: {}) — ignored. {advice}", kind(value)));
        Object::new()
    }
    fn choice(&self, key: &str, choices: &[&str], upper: bool, warning: &str, warnings: &mut Vec<String>) -> String {
        let default = choices[0];
        let Some(value) = self.field(key) else { return default.into() };
        let text = string(value);
        let candidate = text.as_ref().map(|s| if upper { s.to_uppercase() } else { s.to_lowercase() });
        if let Some(c) = candidate.filter(|s| choices.contains(&s.as_str())) {
            return c;
        }
        warnings.push(warning.replace("{value}", text.as_deref().unwrap_or(kind(value))));
        default.into()
    }
}
fn kind(value: &RawValue) -> &'static str {
    match value.get().as_bytes()[0] {
        b'n' => "null",
        b't' | b'f' => "bool",
        b'"' => "string",
        b'[' => "array",
        b'{' => "object",
        _ => "number",
    }
}
fn object(value: &RawValue) -> Option<Object> {
    serde_json::from_str(value.get()).ok()
}
fn string(value: &RawValue) -> Option<String> {
    serde_json::from_str(value.get()).ok()
}

/// Native facts contain only Foundation/JSONObject casts, not option precedence.
/// The wrapper is internal to the ABI; callers must not accept it from a tool request.
pub fn resolve(bytes: &[u8], platform: Platform) -> serde_json::Result<Vec<u8>> {
    let Packet { input, facts } = serde_json::from_slice(bytes)?;
    let facts = Value::Object(facts.into_iter().collect());
    let root = Reader { object: &input, platform };
    let mut warnings = Vec::new();
    let body = root.body("extra_body", "extra_body", &mut warnings);
    let headers = root.headers("extra_headers", "extra_headers", &mut warnings);
    let mut image_body: Object =
        input.iter().filter(|(k, _)| !RESERVED.contains(&k.as_str())).map(|(k, v)| (k.clone(), v.clone())).collect();
    image_body.extend(body.clone());

    // Resolve typed candidates in priority order; Android empty values are absent.
    let text = |scope: &str, key: &str| facts[scope][key]["text"].as_str().filter(|s| platform == Platform::Ios || !s.is_empty());
    let number = |scope: &str, key: &str| facts[scope][key]["integer"].as_i64();
    let generation = input.get("generation_config").and_then(|v| object(v));
    let nested_n = if platform == Platform::Android && generation.as_ref().is_some_and(|g| g.contains_key("n")) {
        number("generation", "n").unwrap_or(1)
    } else {
        number("generation", "n").or_else(|| number("generation", "number_of_images")).unwrap_or(1)
    };
    let n = number("root", "n").unwrap_or(nested_n).max(1);
    let endpoint = text("root", "image_endpoint").or_else(|| text("root", "endpoint"));
    let endpoint_mode = endpoint.or_else(|| text("generation", "image_endpoint")).and_then(|s| match s.to_lowercase().as_str() {
        "auto" => Some("auto"),
        "images_generations" | "images-generations" | "images-gen" => Some("images_generations"),
        "chat_completions" | "chat-completions" | "chat" => Some("chat_completions"),
        _ => None,
    });
    // Trim at the platform boundary to retain the native whitespace definition.
    let custom = ["image_endpoint", "endpoint"]
        .into_iter()
        .find(|key| text("root", key).is_some())
        .and_then(|key| facts["root"][key]["trimmed"].as_str())
        .filter(|s| s.starts_with('/'));
    let path = facts["root"]["endpoint_path"]["trimmed"].as_str().filter(|s| !s.is_empty());
    let image_config = ImageConfig {
        prompt: text("root", "prompt").filter(|s| !s.is_empty()).map(str::to_owned),
        n,
        size: text("root", "size").or_else(|| text("generation", "size")).or_else(|| text("generation", "image_size")).map(str::to_owned),
        quality: text("root", "quality").or_else(|| text("generation", "quality")).map(str::to_owned),
        endpoint_override: endpoint_mode.map(str::to_owned),
    };
    serde_json::to_vec(&Snapshot {
        passthrough: raw_options(&root, &facts["passthrough"]),
        chat: Extras { body, headers: headers.clone(), warnings: warnings.clone(), path: None },
        image: Extras { body: image_body, headers, warnings, path: Some(path.map(|s| Value::String(s.into())).unwrap_or(Value::Null)) },
        image_config,
        custom_endpoint: custom.map(str::to_owned),
        generation_config: generation_projection(generation),
    })
}

fn raw_options(root: &Reader<'_>, facts: &Value) -> Passthrough {
    let mut output = Passthrough {
        active: false,
        endpoint: None,
        method: "POST".into(),
        headers: Headers::new(),
        body: Object::new(),
        body_mode: "merge".into(),
        warnings: Vec::new(),
    };
    let warnings = &mut output.warnings;
    let envelope = root.object.get("passthrough").and_then(|v| object(v));
    if let Some(object) = envelope {
        let reader = Reader { object: &object, platform: root.platform };
        output.active = true;
        if let Some(value) = reader.field("endpoint") {
            if let Some(endpoint) = facts["endpoint"]["trimmed"].as_str().filter(|s| !s.is_empty() && kind(value) == "string") {
                output.endpoint = Some(endpoint.into());
            } else {
                warnings.push(format!("passthrough.endpoint is not a non-empty string (actual type: {}) — ignored; the default chat/completions path was used.", kind(value)));
            }
        }
        output.method = reader.choice(
            "method",
            &["POST", "GET", "PUT", "DELETE", "PATCH"],
            true,
            "method value '{value}' is not supported (supported: GET/POST/PUT/DELETE/PATCH) — sent as POST.",
            warnings,
        );
        output.headers = reader.headers("headers", "passthrough.headers", warnings);
        output.body = reader.body("body", "passthrough.body", warnings);
        output.body_mode = reader.choice(
            "body_mode",
            &["merge", "replace"],
            false,
            "body_mode value '{value}' is invalid (only merge/replace are supported) — treated as merge.",
            warnings,
        );
    } else if let Some(value) = root.field("passthrough") {
        warnings.push(format!("Top-level 'passthrough' is not a JSON object (actual type: {}) — it was ignored and this call ran in STANDARD mode. Expected shape: {{\"passthrough\":{{\"endpoint\":...,\"body\":{{...}}}}}}.", kind(value)));
    } else {
        for (name, value) in root.object {
            if RESERVED.contains(&name.as_str()) {
                continue;
            }
            let Some(object) = object(value) else { continue };
            let normalized = name.to_lowercase().replace(['_', '-'], "");
            if ["passthrough", "passthru", "passthough", "pathrough"].contains(&normalized.as_str())
                || ["endpoint", "body", "body_mode", "headers", "method"].iter().any(|k| object.contains_key(*k))
            {
                warnings.push(format!("Top-level key '{name}' looks like a passthrough envelope, but the exact key must be lowercase 'passthrough' — it was ignored and this call ran in STANDARD mode."));
            }
        }
    }
    output
}

fn generation_projection(source: Option<Object>) -> Option<Object> {
    let source = source.filter(|o| !o.is_empty())?;
    let mut output = source.clone();
    let mut image = Object::new();
    for (snake, camel) in [
        ("aspect_ratio", "aspectRatio"),
        ("image_size", "imageSize"),
        ("number_of_images", "numberOfImages"),
        ("person_generation", "personGeneration"),
    ] {
        if let Some(value) = output.remove(camel).or_else(|| output.get(snake).cloned()) {
            image.insert(camel.into(), value);
        }
        output.remove(snake);
    }
    if !image.is_empty() {
        output.insert("imageConfig".into(), serde_json::value::to_raw_value(&image).expect("valid JSON fields"));
    }
    Some(output)
}
