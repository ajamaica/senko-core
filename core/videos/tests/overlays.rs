//! Host op `overlays` (action 17): the on-preview handle geometry of every visible item, read
//! without saving, bumping the revision or moving the playhead.
use senko_videos::workspace::Workspace;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

/// Ticks per second.
const SECOND: i64 = 254_016_000_000;

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "senko-overlays-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        )))
    }
}
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn edit(w: &mut Workspace, id: &str, params: Value) -> Value {
    w.execute(w.revision(), id, params)
        .unwrap_or_else(|e| panic!("{id}: {e}"))
}

/// The app fixture (VideosWorker.createFixture): 1280×720, a 6 s colour matte on V1 and a 2 s
/// "Senko" title, 72 px at (640, 360), on V2; the playhead at frame 12.
fn fixture(folder: &Folder) -> Workspace {
    let mut w = Workspace::open(
        &folder.0,
        Some(&json!({"name":"Overlays","width":1280,"height":720,"fps":24,"video":2,"audio":1})),
    )
    .unwrap();
    let matte = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#c03020","seconds":6}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":matte,"track":"V1","audio":false}),
    );
    edit(&mut w, "playhead.set", json!({"frame":0}));
    edit(
        &mut w,
        "graphics.newText",
        json!({"text":"Senko","size":72,"seconds":2,"position":[640,360]}),
    );
    edit(&mut w, "playhead.set", json!({"frame":12}));
    w
}

fn overlays(w: &mut Workspace, time: Option<i64>) -> Value {
    let mut input = json!({"op":"overlays"});
    if let Some(t) = time {
        input["time"] = json!(t);
    }
    w.host(w.revision(), &input).unwrap()
}

fn pt(v: &Value) -> (f64, f64) {
    (v[0].as_f64().unwrap(), v[1].as_f64().unwrap())
}

fn centroid(quad: &Value) -> (f64, f64) {
    let q: Vec<_> = quad.as_array().unwrap().iter().map(pt).collect();
    assert_eq!(q.len(), 4);
    (
        q.iter().map(|p| p.0).sum::<f64>() / 4.0,
        q.iter().map(|p| p.1).sum::<f64>() / 4.0,
    )
}

fn edge(quad: &Value, i: usize) -> (f64, f64) {
    let (a, b) = (pt(&quad[i]), pt(&quad[(i + 1) % 4]));
    (b.0 - a.0, b.1 - a.1)
}

fn len(v: (f64, f64)) -> f64 {
    v.0.hypot(v.1)
}

fn title_clip(w: &mut Workspace) -> Value {
    let o = overlays(w, None);
    o["items"][0]["clip"].clone()
}

#[test]
fn overlays_list_title_layer_then_clip() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let o = overlays(&mut w, None);
    assert_eq!(o["frame"], json!([1280, 720]));
    assert_eq!(o["time"], json!(SECOND / 2), "defaults to the playhead");
    let items = o["items"].as_array().unwrap();
    // title layer, title clip box, matte clip
    assert_eq!(items.len(), 3, "{o:#}");
    let layer = &items[0];
    assert_eq!(layer["kind"], "layer");
    assert_eq!(layer["text"], "Senko");
    assert_eq!(layer["track"], "V2");
    assert_eq!(layer["layer"], 0);
    // Point text sits with its origin (baseline, left edge for left-aligned text) at its
    // position, so the box centre is right of and above (640, 360), exactly where FilmCraft's
    // own `graphics.list` puts it (canvas = frame and Motion untouched: identity).
    let list = edit(&mut w, "graphics.list", json!({"clip":layer["clip"]}))["output"].clone();
    assert_eq!(layer["quad"], list["layers"][0]["quad"], "{list:#}");
    let (cx, cy) = centroid(&layer["quad"]);
    assert!(cx > 640.0 && cy < 360.0, "centroid ({cx}, {cy})");
    let (x0, y1) = pt(&layer["quad"][3]);
    assert!(
        (x0 - 640.0).abs() <= 1.0 && y1 > 360.0,
        "bottom-left ({x0}, {y1})"
    );
    assert_eq!(layer["position"], json!([640.0, 360.0]));
    assert_eq!(layer["pivot"], json!([640.0, 360.0]));
    assert_eq!(layer["parent"], json!([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
    let clip = &items[1];
    assert_eq!(clip["kind"], "clip");
    assert_eq!(clip["clip"], layer["clip"]);
    assert_eq!(
        clip["quad"],
        json!([[0.0, 0.0], [1280.0, 0.0], [1280.0, 720.0], [0.0, 720.0]])
    );
    assert_eq!(clip["parent"], json!([1.0, 0.0, 0.0, 1.0, 0.0, 0.0]));
    assert_eq!(clip["sourceSize"], json!([1280, 720]));
    let matte = &items[2];
    assert_eq!(matte["kind"], "clip");
    assert_eq!(matte["track"], "V1");
    assert_eq!(matte["position"], json!([640.0, 360.0]));
    assert_eq!(matte["anchor"], json!([640.0, 360.0]));
    assert_eq!(matte["scale"], 100.0);
    assert_eq!(matte["path"], json!([]));
    assert_eq!(matte["adjustment"], false);
    assert_eq!(layer["locked"], false);
}

fn apply(m: &Value, p: (f64, f64)) -> (f64, f64) {
    let m: Vec<f64> = m
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    (
        m[0] * p.0 + m[2] * p.1 + m[4],
        m[1] * p.0 + m[3] * p.1 + m[5],
    )
}

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() < 1e-6 && (a.1 - b.1).abs() < 1e-6
}

#[test]
fn overlays_follow_a_trimmed_clips_full_motion() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let matte = overlays(&mut w, Some(SECOND * 3))["items"][0]["clip"].clone();
    // start and source in at 1 s
    edit(
        &mut w,
        "timeline.trim",
        json!({"clip":matte,"edge":"in","mode":"regular","delta":SECOND}),
    );
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0].clone();
    assert_eq!(clip["start"], json!(SECOND), "{clip:#}");
    assert_eq!(clip["sourceIn"], json!(SECOND), "{clip:#}");
    for (param, value) in [
        ("scale", json!(50)),
        ("anchor", json!([300, 200])),
        ("rotation", json!(30)),
        ("position", json!([500, 400])),
    ] {
        edit(
            &mut w,
            "effects.setParam",
            json!({"clip":matte,"effect":"motion","param":param,"value":value}),
        );
    }
    let o = overlays(&mut w, Some(SECOND * 3));
    let item = &o["items"][0];
    assert_eq!(item["clip"], matte);
    assert_eq!(item["scale"], 50.0);
    assert_eq!(item["rotation"], 30.0);
    assert_eq!(item["anchor"], json!([300.0, 200.0]));
    assert_eq!(item["position"], json!([500.0, 400.0]));
    let anchor = pt(&item["anchor"]);
    assert!(near(apply(&item["matrix"], anchor), pt(&item["pivot"])));
    assert!(near(pt(&item["pivot"]), (500.0, 400.0)));
    let (w0, h0) = pt(&item["sourceSize"]);
    for (i, corner) in [(0.0, 0.0), (w0, 0.0), (w0, h0), (0.0, h0)]
        .into_iter()
        .enumerate()
    {
        assert!(
            near(apply(&item["matrix"], corner), pt(&item["quad"][i])),
            "corner {i}"
        );
    }
    // top edge: half the source width, at 30°
    let e = edge(&item["quad"], 0);
    assert!((len(e) - w0 / 2.0).abs() < 1e-6);
    assert!((e.1.atan2(e.0).to_degrees() - 30.0).abs() < 1e-6);
}

#[test]
fn overlays_follow_clip_motion() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let before = overlays(&mut w, None);
    let clip = title_clip(&mut w);
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clip,"effect":"motion","param":"position","value":[740,360]}),
    );
    let after = overlays(&mut w, None);
    let (bx, by) = centroid(&before["items"][0]["quad"]);
    let (ax, ay) = centroid(&after["items"][0]["quad"]);
    assert!((ax - bx - 100.0).abs() < 1e-6 && (ay - by).abs() < 1e-6);
    let tx = |o: &Value| o["items"][0]["parent"][4].as_f64().unwrap();
    assert!((tx(&after) - tx(&before) - 100.0).abs() < 1e-6);
    assert_eq!(after["items"][0]["pivot"], json!([740.0, 360.0]));
    assert_eq!(after["items"][1]["position"], json!([740.0, 360.0]));
    assert_eq!(after["items"][1]["pivot"], json!([740.0, 360.0]));
}

#[test]
fn overlays_report_rotation_and_scale() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let before = overlays(&mut w, None);
    let clip = title_clip(&mut w);
    edit(
        &mut w,
        "graphics.set",
        json!({"clip":clip,"layer":0,"props":{"rotation":45,"scale":50}}),
    );
    let after = overlays(&mut w, None);
    let layer = &after["items"][0];
    assert_eq!(layer["rotation"], 45.0);
    assert_eq!(layer["scale"], 50.0);
    assert_eq!(layer["scaleWidth"], 50.0);
    for i in 0..4 {
        let (b, a) = (
            len(edge(&before["items"][0]["quad"], i)),
            len(edge(&layer["quad"], i)),
        );
        assert!((a - b / 2.0).abs() < 1e-6, "edge {i}: {b} -> {a}");
    }
    let e = edge(&layer["quad"], 0);
    let angle = e.1.atan2(e.0).to_degrees();
    assert!((angle - 45.0).abs() < 1e-6, "{angle}");
}

#[test]
fn overlays_report_animated_and_path() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let clip = title_clip(&mut w);
    let effect = overlays(&mut w, None)["items"][0]["effectIndex"].clone();
    for (time, position) in [(0, [200, 200]), (SECOND, [1000, 500])] {
        edit(
            &mut w,
            "effects.addKeyframe",
            json!({"clip":clip,"effect":effect,"param":"position","time":time}),
        );
        edit(
            &mut w,
            "graphics.set",
            json!({"clip":clip,"layer":0,"time":time,"props":{"position":position}}),
        );
    }
    let o = overlays(&mut w, Some(SECOND / 2));
    let layer = &o["items"][0];
    assert_eq!(layer["animated"]["position"], true);
    assert_eq!(layer["animated"]["scale"], false);
    assert_eq!(layer["animated"]["rotation"], false);
    assert_eq!(layer["path"], json!([[200.0, 200.0], [1000.0, 500.0]]));
    // halfway between the keyframes (linear)
    assert_eq!(layer["position"], json!([600.0, 350.0]));
    assert_eq!(o["items"][1]["animated"]["position"], false);
}

#[test]
fn overlays_is_read_only() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    w.save().unwrap();
    let file = w.root().join("project.fcproj");
    let modified = std::fs::metadata(&file).unwrap().modified().unwrap();
    let bytes = std::fs::read(&file).unwrap();
    let revision = w.revision();
    let playhead = w.inspect().unwrap()["sequence"]["playhead"].clone();
    std::thread::sleep(std::time::Duration::from_millis(20));
    let o = overlays(&mut w, Some(SECOND * 3));
    assert_eq!(o["revision"], json!(revision));
    overlays(&mut w, None);
    assert_eq!(w.revision(), revision);
    assert_eq!(
        std::fs::metadata(&file).unwrap().modified().unwrap(),
        modified
    );
    assert_eq!(std::fs::read(&file).unwrap(), bytes);
    assert_eq!(w.inspect().unwrap()["sequence"]["playhead"], playhead);
    assert_eq!(w.revision(), revision);
}

#[test]
fn overlays_hide_items_outside_time() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let o = overlays(&mut w, Some(SECOND * 3));
    assert_eq!(o["time"], json!(SECOND * 3));
    let items = o["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{o:#}");
    assert_eq!(items[0]["kind"], "clip");
    assert_eq!(items[0]["track"], "V1");
    assert!(
        w.host(w.revision(), &json!({"op":"overlays","time":-1}))
            .is_err()
    );
}

#[test]
fn overlays_leave_out_disabled_layers() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let clip = title_clip(&mut w);
    edit(
        &mut w,
        "graphics.newText",
        json!({"clip":clip,"text":"Two","size":40,"position":[200,100]}),
    );
    let o = overlays(&mut w, None);
    let kinds: Vec<_> = o["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["kind"].as_str().unwrap().to_string(), i["text"].clone()))
        .collect();
    assert_eq!(
        kinds,
        vec![
            ("layer".into(), json!("Two")),
            ("layer".into(), json!("Senko")),
            ("clip".into(), Value::Null),
            ("clip".into(), Value::Null),
        ],
        "top layer first"
    );
    assert_eq!(o["items"][1]["layer"], 0);
    assert_eq!(o["items"][0]["layer"], 1);
    edit(
        &mut w,
        "graphics.set",
        json!({"clip":clip,"layer":0,"props":{"enabled":false}}),
    );
    let o = overlays(&mut w, None);
    let items = o["items"].as_array().unwrap();
    assert_eq!(items.len(), 3, "{o:#}");
    assert_eq!(items[0]["text"], "Two");
    assert_eq!(items[1]["kind"], "clip");
}

#[test]
fn overlays_lock_rolling_layers_and_flag_adjustment_layers() {
    let folder = Folder::new();
    let mut w = fixture(&folder);
    let clip = title_clip(&mut w);
    edit(
        &mut w,
        "graphics.setRoll",
        json!({"clip":clip,"mode":"crawlLeft","startOffScreen":true}),
    );
    let o = overlays(&mut w, None);
    assert_eq!(o["items"][0]["kind"], "layer");
    assert_eq!(o["items"][0]["locked"], true, "{o:#}");
    edit(
        &mut w,
        "graphics.setRoll",
        json!({"clip":clip,"mode":"off"}),
    );
    assert_eq!(overlays(&mut w, None)["items"][0]["locked"], false);
    // an adjustment layer above the title, from 3 s (after the title)
    let adjustment =
        edit(&mut w, "file.newAdjustmentLayer", json!({"seconds":2}))["output"]["item"].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":adjustment,"track":"V2","time":SECOND * 3}),
    );
    let o = overlays(&mut w, Some(SECOND * 4));
    let flags: Vec<_> = o["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| (i["track"].clone(), i["adjustment"].clone()))
        .collect();
    assert_eq!(
        flags,
        vec![(json!("V2"), json!(true)), (json!("V1"), json!(false))],
        "{o:#}"
    );
}
