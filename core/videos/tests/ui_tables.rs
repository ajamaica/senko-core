//! The shared Videos UI tables (src/shared/videos/ui) agree with the adapter, so the iOS and
//! Android mirrors never name a command or parameter the engine doesn't have.
use senko_videos::workspace::Workspace;
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::PathBuf};

fn table(name: &str) -> Value {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../videos/ui")
        .join(name);
    serde_json::from_slice(&std::fs::read(&path).unwrap_or_else(|e| panic!("{path:?}: {e}")))
        .unwrap_or_else(|e| panic!("{path:?}: {e}"))
}

/// The adapter's commands by id (as `tools` and the editors see them).
fn commands() -> BTreeMap<String, Value> {
    let dir = std::env::temp_dir().join(format!(
        "senko-ui-tables-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let w = Workspace::open(
        &dir,
        Some(&json!({"name":"Tables","width":96,"height":64,"fps":24})),
    )
    .unwrap();
    let commands = w.commands();
    let _ = std::fs::remove_dir_all(&dir);
    commands
        .as_array()
        .unwrap()
        .iter()
        .map(|c| (c["id"].as_str().unwrap().to_string(), c.clone()))
        .collect()
}

#[test]
fn command_labels_name_supported_commands_and_their_exact_params() {
    let labels = table("command-labels.json");
    let commands = commands();
    let notes = labels["notes"].clone();
    for key in ["schema", "choicesFrom", "bound", "arrays"] {
        assert!(
            notes[key].as_str().is_some_and(|s| !s.is_empty()),
            "notes.{key}"
        );
    }
    let labels = labels["commands"].as_object().expect("commands");
    for id in [
        "file.newColorMatte",
        "clip.audioGain",
        "effects.apply",
        "clip.scaleToFrameSize",
        "sequence.addEdit",
        "edit.clear",
        "masks.add",
        "masks.set",
        "mixer.setStrip",
        "timeline.trim",
        "timeline.move",
        "sequence.settings",
    ] {
        assert!(labels.contains_key(id), "{id} is curated");
    }
    for (id, label) in labels {
        let command = commands
            .get(id)
            .unwrap_or_else(|| panic!("{id}: no such adapter command"));
        assert_eq!(command["supported"], true, "{id} is supported");
        for key in ["title", "symbol", "icon"] {
            assert!(
                label[key].as_str().is_some_and(|s| !s.is_empty()),
                "{id}.{key}"
            );
        }
        let fields: BTreeMap<&str, &Value> = command["fields"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| (f["name"].as_str().unwrap(), f))
            .collect();
        let params = label["params"].as_object().expect("params");
        // Every field is curated (shown or hidden): a form never meets a parameter it doesn't know.
        let named: Vec<&str> = params.keys().map(String::as_str).collect();
        let known: Vec<&str> = fields.keys().copied().collect();
        assert_eq!(named.len(), known.len(), "{id}: {named:?} vs {known:?}");
        for (name, param) in params {
            let field = fields
                .get(name.as_str())
                .unwrap_or_else(|| panic!("{id}.{name}: no such parameter"));
            let kind = field["kind"].as_str().unwrap();
            let control = param["control"].as_str().unwrap();
            assert!(
                param["label"].as_str().is_some_and(|s| !s.is_empty()),
                "{id}.{name}.label"
            );
            let fits = match control {
                "slider" => matches!(kind, "number" | "array"),
                "swatch" => kind == "color",
                "toggle" => kind == "bool",
                "menu" => matches!(kind, "choice" | "text" | "value"),
                "timecode" => matches!(kind, "time" | "array"),
                "text" => kind == "text",
                "hidden" => true,
                _ => false,
            };
            assert!(fits, "{id}.{name}: {control} for a {kind} field");
            if control == "slider" {
                let step = param["step"].as_f64().expect("step");
                let min = param["min"].as_f64().expect("min");
                assert!(step > 0.0, "{id}.{name}.step");
                match param["max"].as_f64() {
                    Some(max) => assert!(min < max && step <= max - min, "{id}.{name} range"),
                    None => {
                        let bound = param["bound"].as_str().unwrap_or_default();
                        assert!(
                            matches!(bound, "frame" | "source"),
                            "{id}.{name}: max or a frame/source bound"
                        );
                        assert!(
                            notes["bound"]
                                .as_str()
                                .unwrap()
                                .contains(&format!("\"{bound}\"")),
                            "{id}.{name}: bound documented"
                        );
                    }
                }
            }
            if let Some(unit) = param.get("unit") {
                assert!(
                    matches!(unit.as_str(), Some("px" | "%" | "dB" | "s" | "°" | "×")),
                    "{id}.{name}.unit {unit}"
                );
            }
            let dynamic = param.get("choicesFrom").map(|from| from.as_str().unwrap());
            if let Some(from) = dynamic {
                assert_eq!(
                    control, "menu",
                    "{id}.{name}: choicesFrom belongs to a menu"
                );
                assert!(
                    matches!(
                        from,
                        "mixer.submixes" | "mixer.strips" | "effects" | "fonts" | "fonts.styles"
                    ),
                    "{id}.{name}: choicesFrom {from} is documented in notes.choicesFrom"
                );
                assert!(notes["choicesFrom"].as_str().unwrap().contains(from));
            }
            if let Some(choices) = param.get("choices") {
                assert_eq!(control, "menu", "{id}.{name}: choices belong to a menu");
                let mut named: Vec<&str> = choices
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect();
                // Every static choice is a value the engine documents, quoted.
                let doc = command["params"].as_str().unwrap();
                let quoted = |c: &str| {
                    doc.contains(&format!("\"{c}\""))
                        || field["choices"].as_array().unwrap().iter().any(|e| e == c)
                };
                for choice in &named {
                    assert!(
                        quoted(choice),
                        "{id}.{name}: {choice} is not an engine value"
                    );
                }
                if dynamic.is_none() {
                    // A fixed enum: every value labelled, no others.
                    let mut engine: Vec<&str> = field["choices"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|c| c.as_str().unwrap())
                        .collect();
                    named.sort_unstable();
                    engine.sort_unstable();
                    assert_eq!(
                        named, engine,
                        "{id}.{name}: every choice labelled, no others"
                    );
                }
            }
        }
    }
    // The ember default the apps share.
    let matte = &commands["file.newColorMatte"]["fields"];
    assert_eq!(matte[0]["name"], "color");
    assert_eq!(matte[0]["default"], "#AF451F");
}

/// The rule Videos' VideosLayout follows on both platforms. `height` already counts an on-screen keyboard back in;
/// `crease` is a half-open fold's crease from the area's top (None: the device lies flat), and tabletop comes first.
fn layout(width: f64, height: f64, accessibility: bool, crease: Option<f64>) -> &'static str {
    if let Some(crease) = crease {
        if crease >= 160.0 && height - crease >= 140.0 {
            return "tabletop";
        }
    }
    if !accessibility && width >= 700.0 && height >= 480.0 {
        "wide"
    } else if width > height && height < 480.0 {
        "landscape"
    } else {
        "compact"
    }
}

/// The wide row holding the monitor and transport beside the inspector: the monitor (55 % of the height less the
/// transport, at most a 16:9 frame of its column, at least 120) and its 72-point transport, but at least half the height.
fn wide_top_row(width: f64, height: f64) -> f64 {
    let column = (width - 80.0 - 320.0 - 48.0).max(0.0);
    let monitor = (height * 0.55 - 72.0).min(column * 9.0 / 16.0).max(120.0);
    (monitor + 72.0).max(height * 0.5)
}

/// Tabletop's split, from the area's top: (upper, flat_top). `visible` is the height the keyboard leaves. With the keyboard
/// up the flat half keeps 220 above it (Photos' TABLETOP_TYPING_ROOM), the upright half giving way down to 160.
fn tabletop_split(crease: f64, visible: f64, keyboard: f64) -> (f64, f64) {
    let line = if keyboard > 0.0 {
        crease.min((visible - 220.0 - 8.0).max(160.0))
    } else {
        crease
    };
    (line - 8.0, line + 8.0)
}

/// Whether tabletop's flat half scrolls: accessibility text, or a resting flat half (`height` with the keyboard counted
/// in) under 260 (transport 72, spacing 12, context bar 48, tool strip 64, timeline header 64).
fn tabletop_flat_scrolls(height: f64, crease: f64, accessibility: bool) -> bool {
    accessibility || height - (crease + 8.0) < 72.0 + 12.0 + 48.0 + 64.0 + 64.0
}

#[test]
fn layout_cases_follow_the_rule() {
    let cases = table("layout-cases.json");
    for case in cases.as_array().unwrap() {
        let width = case["width"].as_f64().unwrap();
        // The height input is the visible height plus the keyboard's (absent: none).
        let height = case["height"].as_f64().unwrap() + case["keyboard"].as_f64().unwrap_or(0.0);
        assert_eq!(
            layout(
                width,
                height,
                case["accessibility"].as_bool().unwrap(),
                case["crease"].as_f64()
            ),
            case["expect"].as_str().unwrap(),
            "{case}"
        );
        if let Some(row) = case["wideTopRow"].as_f64() {
            assert!(
                (wide_top_row(width, height) - row).abs() < 0.5,
                "wide top row: {case}"
            );
        }
        if let Some(split) = case["tabletopSplit"].as_array() {
            let crease = case["crease"]
                .as_f64()
                .expect("a tabletop split needs a crease");
            let visible = case["height"].as_f64().unwrap();
            let keyboard = case["keyboard"].as_f64().unwrap_or(0.0);
            let (upper, flat_top) = tabletop_split(crease, visible, keyboard);
            assert_eq!(
                (upper, flat_top),
                (split[0].as_f64().unwrap(), split[1].as_f64().unwrap()),
                "tabletop split: {case}"
            );
        }
        if let Some(scrolls) = case["tabletopFlatScrolls"].as_bool() {
            let crease = case["crease"]
                .as_f64()
                .expect("tabletopFlatScrolls needs a crease");
            let accessibility = case["accessibility"].as_bool().unwrap();
            assert_eq!(
                tabletop_flat_scrolls(height, crease, accessibility),
                scrolls,
                "tabletop flat half scrolls: {case}"
            );
        }
    }
}

/// Each platform's EditorHeaderRules (iOS src/ios/Views/EditorKit/EditorHeaderRules.swift,
/// Android ui/editor/EditorHeaderRules.kt) for a label `label` wide: (items shown, label shown).
fn header(platform: &str, width: f64, label: f64, items: &[Value]) -> (Vec<Value>, bool) {
    let n = items.len() as f64;
    let (min, done): (f64, fn(f64, f64) -> f64) = match platform {
        // margin 16, Done icon capsule 52, gap 24, pill = n·48 + 2·(4+4); labelled Done = label + 62.4
        "ios" => (
            2.0 * 16.0 + 52.0 + 24.0 + n * 48.0 + 16.0,
            |shown: f64, label: f64| 2.0 * 16.0 + label + 62.4 + 24.0 + shown * 48.0 + 16.0,
        ),
        // margin 12, slot 48, gap 8, capsule = n·48 + 2·4; labelled Done = max(58, label + 48)
        "android" => (
            2.0 * 12.0 + 48.0 + 8.0 + n * 48.0 + 2.0 * 4.0,
            |shown: f64, label: f64| {
                2.0 * 12.0 + (label + 48.0).max(58.0) + 8.0 + shown * 48.0 + 2.0 * 4.0
            },
        ),
        other => panic!("platform {other}"),
    };
    let shown: Vec<Value> = if width >= min {
        items.to_vec()
    } else {
        items.iter().filter(|i| *i != "redo").cloned().collect()
    };
    let fits = done(shown.len() as f64, label) <= width;
    (shown, fits)
}

#[test]
fn header_cases_follow_each_platforms_rules() {
    let cases = table("header-cases.json");
    let mut seen = std::collections::BTreeSet::new();
    for case in cases.as_array().unwrap() {
        let platform = case["platform"].as_str().unwrap();
        let width = case["width"].as_f64().unwrap();
        let (items, done) = header(
            platform,
            width,
            case["labelWidth"].as_f64().unwrap(),
            case["items"].as_array().unwrap(),
        );
        assert_eq!(json!(items), case["expectItems"], "{case}");
        assert_eq!(done, case["expectDoneLabel"].as_bool().unwrap(), "{case}");
        assert!(items.iter().any(|i| i == "share"), "Share never folds");
        seen.insert((
            platform.to_string(),
            width as i64,
            case["doneLabel"].as_str().unwrap().to_string(),
        ));
    }
    for platform in ["ios", "android"] {
        for width in [402, 375, 360, 320] {
            for label in ["Done", "Fertig"] {
                assert!(
                    seen.contains(&(platform.into(), width, label.into())),
                    "{platform} {width} {label}"
                );
            }
        }
    }
}

/// Effect names and parameter labels (and menu options) as the editors show them: the catalog the
/// iOS and Android string tables translate (src/shared/videos/ui/effects.json). A FilmCraft update
/// that renames or adds an effect fails here; rerun with `SENKO_UPDATE_EFFECTS=1` to rewrite the
/// file, then translate the new strings (scripts/office/office_strings.py --source videos check).
#[test]
fn effect_catalog_matches_shared_json() {
    let dir = std::env::temp_dir().join(format!(
        "senko-effect-catalog-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let mut w = Workspace::open(
        &dir,
        Some(&json!({"name":"Effects","width":96,"height":64,"fps":24})),
    )
    .unwrap();
    let snapshot = w.inspect().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let effects: Vec<Value> = snapshot["effects"]
        .as_array()
        .expect("effects")
        .iter()
        .map(|effect| {
            let params: Vec<Value> = effect["paramInfo"]
                .as_array()
                .expect("paramInfo")
                .iter()
                .map(|info| {
                    let mut param = json!({"id": info["id"], "label": info["label"]});
                    if let Some(options) = info["options"].as_array().filter(|o| !o.is_empty()) {
                        param["options"] = json!(options);
                    }
                    param
                })
                .collect();
            json!({"id": effect["id"], "name": effect["name"], "params": params})
        })
        .collect();
    let expected = serde_json::to_string_pretty(&json!({
        "notes": "Generated by the senko-videos test effect_catalog_matches_shared_json \
                  (SENKO_UPDATE_EFFECTS=1 rewrites it). Effect names, parameter labels and menu \
                  options are string keys in sentence case (videoTitle) on iOS and Android.",
        "effects": effects,
    }))
    .unwrap()
        + "\n";
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../videos/ui/effects.json");
    if std::env::var_os("SENKO_UPDATE_EFFECTS").is_some() {
        std::fs::write(&path, &expected).unwrap();
    }
    let actual = std::fs::read_to_string(&path).unwrap_or_default();
    assert!(
        actual == expected,
        "{path:?} differs from the engine's effect catalog; rerun with SENKO_UPDATE_EFFECTS=1 and translate the new strings"
    );
}

/// Every transition the panel lists (the engine's `Video Transitions` folders) has its own icon in
/// transition-icons.json, under its folder, and no two in a folder share one (iOS or Android).
#[test]
fn transition_icons_cover_the_catalog_one_each() {
    let icons = table("transition-icons.json");
    let listed: BTreeMap<String, Value> = icons["transitions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| (t["id"].as_str().unwrap().to_string(), t.clone()))
        .collect();
    let catalog: Vec<(String, String)> = filmcraft_engine::project::effect_defs()
        .iter()
        .filter(|d| d.kind == filmcraft_engine::project::EffectKind::VideoTransition)
        .filter(|d| d.category.first() == Some(&"Video Transitions"))
        .map(|d| (d.id.to_string(), d.category[1].to_string()))
        .collect();
    assert!(!catalog.is_empty());
    for (id, folder) in &catalog {
        let entry = listed.get(id).unwrap_or_else(|| panic!("{id}: no icon"));
        assert_eq!(entry["folder"], json!(folder), "{id}");
        for platform in ["ios", "android"] {
            assert!(
                entry[platform].as_str().is_some_and(|s| !s.is_empty()),
                "{id}.{platform}"
            );
        }
    }
    assert_eq!(listed.len(), catalog.len(), "no stale ids");
    for platform in ["ios", "android"] {
        let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
        for (id, folder) in &catalog {
            let icon = listed[id][platform].as_str().unwrap().to_string();
            if let Some(other) = seen.insert((folder.clone(), icon.clone()), id.clone()) {
                panic!("{platform}: {id} and {other} share {icon} in {folder}");
            }
        }
    }
    let folder_icon = |f: &str| {
        icons["folders"]
            .as_array()
            .unwrap()
            .iter()
            .find(|x| x["folder"] == f)
            .unwrap()["ios"]
            .clone()
    };
    assert_ne!(
        listed["cross_dissolve"]["ios"],
        folder_icon("Dissolve"),
        "cross dissolve has its own icon"
    );
}
