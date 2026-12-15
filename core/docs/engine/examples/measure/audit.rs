//! `measure <file> audit [password]`: one JSON line about one file, for the D1c quality report.
//!
//! - `refused`: the open's error code, reason and message, when Senko doesn't open the file
//!   (nothing else is measured then).
//! - `package`: every part of the `.docx` package before and after one open and `.docx` save
//!   (an encrypted file is compared decrypted on both sides; a `.doc` has no package before):
//!   `kept` byte-identical, `regenerated` (same name, other bytes), `dropped` (with the content
//!   type and root element that say what it held), `added`. `losses`, per regenerated XML part:
//!   element names that occur fewer times (`elements`, name: [before, after]), attributes gone
//!   from every element (`attributes`, `element@attribute`: count before), and attribute values
//!   that occur fewer times (`values`: lost and gained values, lower-cased so hex case doesn't
//!   count). `application` and `compatibilityMode` are `app.xml`'s and `settings.xml`'s, before
//!   and after.
//! - `text`: the body's plain text and the other stories' (headers, footers, notes, comments,
//!   text boxes) after one and after two open-save round trips, against the text as first opened:
//!   `identical`, or the exact difference (the common prefix length and the differing middles).
//!   `counts` gives comments, tracked revisions, stories and media before and after one trip.
//!   `resave` compares the first saved `.docx` with the one saved after reopening it.
//! - `timings`: milliseconds for each step, on a newly opened document each time, [`RUNS`] times
//!   in this one process, or the step's error. The first run is cold (WordCraft loads the fonts
//!   it needs the first time it lays text out); the later ones reuse them.
use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::time::Instant;

use senko_docs_engine::{DocsDocument, PageRequest};
use serde_json::{Value, json};
use wordcraft_doc::{Document, StoryRef};

/// Each step is timed this many times.
pub const RUNS: usize = 5;
/// Every format `save_as` writes, `.docx` first.
const FORMATS: [&str; 7] = ["docx", "pdf", "md", "odt", "rtf", "html", "txt"];
/// Longest differing middle printed, in characters.
const MAX_SHOWN: usize = 300;

pub fn audit(name: &str, bytes: &[u8], password: Option<&str>) -> Value {
    let first = match DocsDocument::open(name, bytes, password) {
        Ok(d) => d,
        Err(e) => {
            return json!({"file": name, "bytes": bytes.len(), "refused": {"code": e.code, "reason": e.reason, "message": e.message}});
        }
    };
    let mut out = json!({
        "file": name,
        "bytes": bytes.len(),
        "warnings": first.warnings(),
        "encrypted": first.is_encrypted(),
    });
    out["timings"] = timings(name, bytes, password);
    let (package, text) = round_trips(name, bytes, password, first);
    out["package"] = package;
    out["text"] = text;
    out
}

fn ms(start: Instant) -> f64 {
    (start.elapsed().as_secs_f64() * 10_000.0).round() / 10.0
}

/// Each step on a fresh document, [`RUNS`] times: `{step: {"ms": [..]} | {"error": ..}}`, plus
/// the page count and each saved format's size.
fn timings(name: &str, bytes: &[u8], password: Option<&str>) -> Value {
    let mut steps: BTreeMap<String, Result<Vec<f64>, String>> = BTreeMap::new();
    let mut record = |step: &str, result: Result<f64, String>| {
        let entry = steps.entry(step.to_string()).or_insert_with(|| Ok(Vec::new()));
        match (entry.as_mut(), result) {
            (Ok(list), Ok(ms)) => list.push(ms),
            (Ok(_), Err(e)) => *entry = Err(e),
            (Err(_), _) => {}
        }
    };
    let (mut pages, mut sizes) = (Value::Null, serde_json::Map::new());
    for _ in 0..RUNS {
        let start = Instant::now();
        let mut document = match DocsDocument::open(name, bytes, password) {
            Ok(d) => d,
            Err(e) => {
                record("open", Err(e.message));
                continue;
            }
        };
        record("open", Ok(ms(start)));
        let start = Instant::now();
        record("layout", crate::layout_every_page(&mut document).map(|()| ms(start)));
        let start = Instant::now();
        match document.page(&PageRequest { page: 0, raster: None }) {
            Ok(senko_docs_engine::PageOutput::Display(list)) => {
                record("display", Ok(ms(start)));
                pages = list["pages"].clone();
            }
            Ok(_) => record("display", Err("no display list".into())),
            Err(e) => record("display", Err(e.message)),
        }
        let start = Instant::now();
        let raster = serde_json::from_str(crate::RASTER).map_err(|e| e.to_string());
        record("raster", raster.and_then(|r| document.page(&r).map(|_| ms(start)).map_err(|e| e.message)));
        for format in FORMATS {
            let start = Instant::now();
            match document.save_as(format) {
                Ok(saved) => {
                    record(format, Ok(ms(start)));
                    sizes.insert(format.into(), json!(saved.bytes.len()));
                }
                Err(e) => record(format, Err(format!("{:?}: {}", e.code, e.message))),
            }
        }
    }
    let mut out = serde_json::Map::new();
    for (step, result) in steps {
        out.insert(
            step,
            match result {
                Ok(list) => json!({"ms": list}),
                Err(e) => json!({"error": e}),
            },
        );
    }
    json!({"steps": out, "pages": pages, "sizes": sizes})
}

/// The package and text comparisons; consumes the document opened first.
fn round_trips(name: &str, bytes: &[u8], password: Option<&str>, mut first: DocsDocument) -> (Value, Value) {
    let saved = |document: &mut DocsDocument| document.save_as("docx").map(|s| s.bytes).map_err(|e| format!("{:?}: {}", e.code, e.message));
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let again = format!("{stem}.docx");
    let reopen = |bytes: &[u8]| DocsDocument::open(&again, bytes, password).map_err(|e| format!("{:?}: {}", e.code, e.message));
    let before_text = texts(first.document());
    let before_counts = counts(first.document());
    let once = match saved(&mut first) {
        Ok(b) => b,
        Err(e) => return (json!({"error": e}), json!({"error": e})),
    };
    drop(first);
    let package = compare_packages(name, bytes, &once, password);
    let mut second = match reopen(&once) {
        Ok(d) => d,
        Err(e) => return (package, json!({"error": format!("reopening the saved .docx: {e}")})),
    };
    let one_text = texts(second.document());
    let one_counts = counts(second.document());
    let twice_bytes = saved(&mut second);
    drop(second);
    let resave = match &twice_bytes {
        Ok(b) => compare_resave(&once, b, password),
        Err(e) => json!({"error": e}),
    };
    let twice = twice_bytes.and_then(|b| reopen(&b));
    let two = match twice {
        Ok(d) => {
            let two_text = texts(d.document());
            json!({"body": diff(&before_text.0, &two_text.0), "stories": diff(&before_text.1, &two_text.1)})
        }
        Err(e) => json!({"error": e}),
    };
    let text = json!({
        "chars": before_text.0.chars().count(),
        "storyChars": before_text.1.chars().count(),
        "one": {"body": diff(&before_text.0, &one_text.0), "stories": diff(&before_text.1, &one_text.1)},
        "two": two,
        "counts": {"before": before_counts, "after": one_counts},
        "resave": resave,
    });
    (package, text)
}

/// The body's text, and every other story's text (sorted, so renumbered stories still compare).
fn texts(doc: &Document) -> (String, String) {
    let mut others: Vec<String> =
        doc.parts.iter().map(|(id, part)| format!("[{:?}] {}", part.kind, doc.plain_text(StoryRef::Part(*id)))).collect();
    others.sort();
    (doc.plain_text(StoryRef::Body), others.join("\n"))
}

fn counts(doc: &Document) -> Value {
    json!({"comments": doc.comments.len(), "revisions": doc.revisions.len(), "stories": doc.parts.len(), "media": doc.media.len()})
}

/// `"identical"`, or the length of the common prefix (in characters) and the two middles that
/// differ (after removing the common suffix), each cut at [`MAX_SHOWN`] characters.
fn diff(before: &str, after: &str) -> Value {
    if before == after {
        return json!("identical");
    }
    let (a, b): (Vec<char>, Vec<char>) = (before.chars().collect(), after.chars().collect());
    let prefix = a.iter().zip(&b).take_while(|(x, y)| x == y).count();
    let max_suffix = a.len().min(b.len()) - prefix;
    let suffix = a.iter().rev().zip(b.iter().rev()).take(max_suffix).take_while(|(x, y)| x == y).count();
    let middle = |s: &[char]| {
        let mid = &s[prefix..s.len() - suffix];
        let shown: String = mid.iter().take(MAX_SHOWN).collect();
        if mid.len() > MAX_SHOWN { format!("{shown}…(+{} chars)", mid.len() - MAX_SHOWN) } else { shown }
    };
    json!({"prefix": prefix, "before": middle(&a), "after": middle(&b), "beforeChars": a.len(), "afterChars": b.len()})
}

/// The zip parts of a Word package (decrypted first when it is encrypted), or why there are none.
fn parts(bytes: &[u8], password: Option<&str>) -> Result<BTreeMap<String, Vec<u8>>, String> {
    let plain;
    let bytes = if wordcraft_docx::is_encrypted(bytes) {
        plain = wordcraft_docx::decrypt(bytes, password).map_err(|e| e.to_string())?;
        &plain[..]
    } else {
        bytes
    };
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| e.to_string())?;
        if entry.is_dir() {
            continue;
        }
        let mut data = Vec::new();
        entry.read_to_end(&mut data).map_err(|e| e.to_string())?;
        out.insert(entry.name().to_string(), data);
    }
    Ok(out)
}

fn is_xml(part: &str) -> bool {
    part.ends_with(".xml") || part.ends_with(".rels")
}

/// What one XML part holds: each element name's count, each attribute's values with their
/// counts (keyed `element@attribute`), and the root element.
#[derive(Default)]
struct Scan {
    elements: BTreeMap<String, u64>,
    attributes: BTreeMap<String, BTreeMap<String, u64>>,
    root: Option<String>,
}

fn scan(data: &[u8]) -> Scan {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(data);
    let (mut out, mut buf) = (Scan::default(), Vec::new());
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) => {
                let name = String::from_utf8_lossy(e.name().as_ref()).into_owned();
                out.root.get_or_insert_with(|| name.clone());
                for a in e.attributes().flatten() {
                    let key = format!("{name}@{}", String::from_utf8_lossy(a.key.as_ref()));
                    // Hex colours and the like differ only in case between writers.
                    let value = String::from_utf8_lossy(&a.value).to_ascii_lowercase();
                    *out.attributes.entry(key).or_default().entry(value).or_insert(0) += 1;
                }
                *out.elements.entry(name).or_insert(0) += 1;
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
        buf.clear();
    }
    out
}

/// The value of the first `element@attribute` whose element also has `filter` (an attribute
/// and its value), in one part.
fn attribute_of(data: Option<&Vec<u8>>, element: &[u8], filter: Option<(&[u8], &[u8])>, wanted: &[u8]) -> Option<String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(&data?[..]);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) if e.name().as_ref() == element => {
                let attrs: Vec<_> = e.attributes().flatten().collect();
                let matches = filter.is_none_or(|(k, v)| attrs.iter().any(|a| a.key.as_ref() == k && a.value.as_ref() == v));
                if matches && let Some(a) = attrs.iter().find(|a| a.key.as_ref() == wanted) {
                    return Some(String::from_utf8_lossy(&a.value).into_owned());
                }
            }
            Ok(Event::Eof) | Err(_) => return None,
            Ok(_) => {}
        }
        buf.clear();
    }
}

/// `docProps/app.xml`'s application name.
fn application(parts: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    use quick_xml::events::Event;
    let mut reader = quick_xml::Reader::from_reader(&parts.get("docProps/app.xml")?[..]);
    let (mut buf, mut inside) = (Vec::new(), false);
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e)) => inside = e.name().as_ref() == b"Application",
            Ok(Event::Text(t)) if inside => return Some(String::from_utf8_lossy(t.as_ref()).into_owned()),
            Ok(Event::End(_)) => inside = false,
            Ok(Event::Eof) | Err(_) => return None,
            Ok(_) => {}
        }
        buf.clear();
    }
}

/// Word's compatibility mode in `word/settings.xml`.
fn compatibility_mode(parts: &BTreeMap<String, Vec<u8>>) -> Option<String> {
    attribute_of(parts.get("word/settings.xml"), b"w:compatSetting", Some((b"w:name", b"compatibilityMode")), b"w:val")
}

/// Content types by part name, from `[Content_Types].xml` (overrides, then defaults by extension).
fn content_types(parts: &BTreeMap<String, Vec<u8>>) -> impl Fn(&str) -> String {
    let scanned = parts.get("[Content_Types].xml").map(|d| content_type_entries(d)).unwrap_or_default();
    let (overrides, defaults) = scanned;
    move |part: &str| {
        overrides.get(part).cloned().unwrap_or_else(|| {
            let ext = part.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
            defaults.get(&ext).cloned().unwrap_or_default()
        })
    }
}

type Entries = (BTreeMap<String, String>, BTreeMap<String, String>);

fn content_type_entries(data: &[u8]) -> Entries {
    use quick_xml::events::Event;
    let (mut overrides, mut defaults) = (BTreeMap::new(), BTreeMap::new());
    let mut reader = quick_xml::Reader::from_reader(data);
    let mut buf = Vec::new();
    loop {
        match reader.read_event_into(&mut buf) {
            Ok(Event::Start(e) | Event::Empty(e)) => {
                let attr = |key: &[u8]| {
                    e.attributes()
                        .flatten()
                        .find(|a| a.key.as_ref() == key)
                        .map(|a| String::from_utf8_lossy(&a.value).into_owned())
                        .unwrap_or_default()
                };
                match e.name().as_ref() {
                    b"Override" => {
                        overrides.insert(attr(b"PartName").trim_start_matches('/').to_string(), attr(b"ContentType"));
                    }
                    b"Default" => {
                        defaults.insert(attr(b"Extension").to_ascii_lowercase(), attr(b"ContentType"));
                    }
                    _ => {}
                }
            }
            Ok(Event::Eof) | Err(_) => break,
            Ok(_) => {}
        }
        buf.clear();
    }
    (overrides, defaults)
}

/// Values of one `element@attribute` that occur fewer times after (lost) or more (gained).
fn value_changes(before: &BTreeMap<String, u64>, after: &BTreeMap<String, u64>) -> (Vec<String>, Vec<String>) {
    let fewer = |a: &BTreeMap<String, u64>, b: &BTreeMap<String, u64>| -> Vec<String> {
        a.iter().filter(|(v, n)| b.get(*v).copied().unwrap_or(0) < **n).map(|(v, _)| v.clone()).collect()
    };
    (fewer(before, after), fewer(after, before))
}

/// What a part kept in name but lost inside: elements that occur fewer times, attributes that are
/// gone from every element (`element@attribute`: count before), and attributes whose values
/// changed (lost and gained values, lower-cased).
fn part_losses(before: &Scan, after: &Scan) -> Value {
    let elements: serde_json::Map<String, Value> = before
        .elements
        .iter()
        .filter_map(|(element, &n)| {
            let m = after.elements.get(element).copied().unwrap_or(0);
            (m < n).then(|| (element.clone(), json!([n, m])))
        })
        .collect();
    let (mut gone, mut changed) = (serde_json::Map::new(), serde_json::Map::new());
    for (key, values) in &before.attributes {
        match after.attributes.get(key) {
            None => {
                gone.insert(key.clone(), json!(values.values().sum::<u64>()));
            }
            Some(other) => {
                let (lost, gained) = value_changes(values, other);
                if !lost.is_empty() {
                    changed.insert(key.clone(), json!({"lost": lost, "gained": gained}));
                }
            }
        }
    }
    json!({"elements": elements, "attributes": gone, "values": changed})
}

fn compare_packages(name: &str, before: &[u8], after: &[u8], password: Option<&str>) -> Value {
    let after = match parts(after, password) {
        Ok(p) => p,
        Err(e) => return json!({"error": format!("the saved .docx isn't a zip package: {e}")}),
    };
    let before = match parts(before, password) {
        Ok(p) => p,
        Err(e) => {
            return json!({
                "before": Value::Null,
                "why": format!("{name} isn't a zip package: {e}"),
                "after": after.len(),
                "application": [Value::Null, application(&after)],
                "compatibilityMode": [Value::Null, compatibility_mode(&after)],
            });
        }
    };
    let (type_before, type_after) = (content_types(&before), content_types(&after));
    let (mut kept, mut regenerated, mut dropped, mut added) = (vec![], vec![], vec![], vec![]);
    let mut losses = serde_json::Map::new();
    for (part, data) in &before {
        match after.get(part) {
            Some(other) if other == data => kept.push(json!(part)),
            Some(other) => {
                regenerated.push(json!(part));
                if is_xml(part) {
                    let found = part_losses(&scan(data), &scan(other));
                    let empty = ["elements", "attributes", "values"].iter().all(|k| found[k].as_object().is_none_or(|o| o.is_empty()));
                    if !empty {
                        losses.insert(part.clone(), found);
                    }
                }
            }
            None => {
                let root = if is_xml(part) { scan(data).root } else { None };
                dropped.push(json!({"part": part, "type": type_before(part), "root": root, "bytes": data.len()}));
            }
        }
    }
    for part in after.keys() {
        if !before.contains_key(part) {
            added.push(json!({"part": part, "type": type_after(part)}));
        }
    }
    json!({
        "before": before.len(),
        "after": after.len(),
        "kept": kept,
        "regenerated": regenerated,
        "dropped": dropped,
        "added": added,
        "losses": losses,
        "application": [application(&before), application(&after)],
        "compatibilityMode": [compatibility_mode(&before), compatibility_mode(&after)],
    })
}

/// The first saved `.docx` against the second (opened from the first and saved again): which
/// parts changed, with their sizes.
fn compare_resave(once: &[u8], twice: &[u8], password: Option<&str>) -> Value {
    let (Ok(a), Ok(b)) = (parts(once, password), parts(twice, password)) else {
        return json!({"error": "a saved .docx isn't a zip package"});
    };
    let changed: Vec<Value> = a
        .keys()
        .chain(b.keys().filter(|k| !a.contains_key(*k)))
        .filter(|k| a.get(*k) != b.get(*k))
        .map(|k| json!({"part": k, "first": a.get(k).map(Vec::len), "second": b.get(k).map(Vec::len)}))
        .collect();
    json!({"sameBytes": once == twice, "changed": changed})
}
