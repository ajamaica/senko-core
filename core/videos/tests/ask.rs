//! Ask Senko's batches: times, parameter names, the request's own selection, and `askInspect`.
use senko_videos::workspace::Workspace;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

struct Folder(PathBuf);
impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
/// A 24 fps project with two two-second mattes, back to back on V1.
fn two_clips() -> (Folder, Workspace, Vec<u64>) {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    // Tests that start in the same instant still get their own folder.
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let next = NEXT.fetch_add(1, Ordering::Relaxed);
    let folder = Folder(std::env::temp_dir().join(format!(
        "senko-videos-ask-{}-{nanos}-{next}",
        std::process::id()
    )));
    let mut w = Workspace::open(
        &folder.0,
        Some(&json!({"name":"Ask","width":160,"height":90,"fps":24,"video":1,"audio":1})),
    )
    .unwrap();
    for _ in 0..2 {
        w.execute(
            w.revision(),
            "file.newColorMatte",
            json!({"color":"#af451f","seconds":2}),
        )
        .unwrap();
    }
    // A matte arrives in the project; put each on the timeline if it isn't there yet.
    let items: Vec<u64> = mattes(&w.inspect().unwrap());
    if clips(&w.inspect().unwrap()).is_empty() {
        for (index, item) in items.iter().enumerate() {
            ask(&mut w, json!([]), json!([{"id":"timeline.place","params":{
                "item":item,"track":"V1","time":{"seconds":2 * index},"duration":{"frame":48},"insert":false}}]))
            .unwrap();
        }
    }
    let ids = clips(&w.inspect().unwrap())
        .iter()
        .map(|c| c["clip"].as_u64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    (folder, w, ids)
}
fn mattes(snapshot: &Value) -> Vec<u64> {
    fn walk(bin: &Value, out: &mut Vec<u64>) {
        for child in bin["children"].as_array().into_iter().flatten() {
            if child["children"].is_array() {
                walk(child, out);
            } else if child["type"] != "Sequence" {
                out.push(child["item"].as_u64().unwrap());
            }
        }
    }
    let mut out = Vec::new();
    walk(&snapshot["project"]["root"], &mut out);
    out
}
fn clips(snapshot: &Value) -> Vec<Value> {
    snapshot["sequence"]["video"][0]["items"]
        .as_array()
        .unwrap()
        .clone()
}
fn frames(snapshot: &Value) -> Vec<(i64, i64)> {
    clips(snapshot)
        .iter()
        .map(|c| {
            (
                c["startFrame"].as_i64().unwrap(),
                c["endFrame"].as_i64().unwrap(),
            )
        })
        .collect()
}
fn ask(w: &mut Workspace, selection: Value, commands: Value) -> Result<Value, String> {
    w.host(
        w.revision(),
        &json!({"op":"batch","label":"Senko Edit","ask":true,"selection":selection,"commands":commands}),
    )
}
fn select(w: &mut Workspace, ids: &[u64]) {
    w.execute(w.revision(), "timeline.select", json!({"clips":ids}))
        .unwrap();
}
fn selected(w: &mut Workspace) -> Value {
    w.inspect().unwrap()["sequence"]["selection"].clone()
}

#[test]
fn a_cut_lands_on_the_frame_or_second_asked_for() {
    for time in [json!({"frame":24}), json!({"seconds":1})] {
        let (_folder, mut w, _) = two_clips();
        let result = ask(
            &mut w,
            json!([]),
            json!([{"id":"timeline.razor","params":{"time":time,"track":"V1"}}]),
        )
        .unwrap();
        assert_eq!(frames(&result), [(0, 24), (24, 48), (48, 96)]);
    }
}

#[test]
fn a_bare_number_of_frames_or_seconds_is_refused() {
    let (_folder, mut w, ids) = two_clips();
    let before = frames(&w.inspect().unwrap());
    for (id, params) in [
        ("timeline.razor", json!({"time":48,"track":"V1"})),
        ("timeline.razor", json!({"time":1.5,"track":"V1"})),
        (
            "timeline.trim",
            json!({"clip":ids[1],"edge":"out","mode":"regular","delta":-12}),
        ),
        (
            "timeline.move",
            json!({"moves":[{"clip":ids[1],"track":"V1","time":96}],"insert":false}),
        ),
    ] {
        let error = ask(&mut w, json!([]), json!([{"id":id,"params":params}])).unwrap_err();
        assert!(error.contains("{\"frame\":n}"), "{id}: {error}");
    }
    assert_eq!(frames(&w.inspect().unwrap()), before);
    // Zero is the start in any unit, and ticks read from a result go back as they are.
    let end = clips(&w.inspect().unwrap())[0]["end"].clone();
    ask(
        &mut w,
        json!([]),
        json!([{"id":"playhead.set","params":{"time":0}},{"id":"playhead.set","params":{"time":end}}]),
    )
    .unwrap();
}

#[test]
fn nested_and_negative_times_convert() {
    let (_folder, mut w, ids) = two_clips();
    let result = ask(
        &mut w,
        json!([]),
        json!([
            {"id":"timeline.trim","params":{"clip":ids[1],"edge":"out","mode":"regular","delta":{"frame":-12}}},
            {"id":"timeline.move","params":{"moves":[{"clip":ids[1],"track":"V1","time":{"frame":96}}],"insert":false}},
        ]),
    )
    .unwrap();
    assert_eq!(frames(&result), [(0, 48), (96, 132)]);
}

#[test]
fn an_unknown_parameter_is_refused_with_the_known_ones() {
    let (_folder, mut w, ids) = two_clips();
    let error = ask(
        &mut w,
        json!([]),
        json!([{"id":"graphics.newText","params":{"txt":"Hello"}}]),
    )
    .unwrap_err();
    assert!(error.contains("no parameter \"txt\""), "{error}");
    assert!(error.contains("text, "), "{error}");
    let error = ask(
        &mut w,
        json!([]),
        json!([{"id":"effects.apply","params":{"clips":[ids[0]],"effect":"gaussian_blur","amount":4}}]),
    )
    .unwrap_err();
    assert!(error.contains("no parameter \"amount\""), "{error}");
    // The editor's own batches are as they were.
    w.host(
        w.revision(),
        &json!({"op":"batch","label":"Edit","commands":[
        {"id":"effects.apply","params":{"clips":[ids[0]],"effect":"gaussian_blur","amount":4}}]}),
    )
    .unwrap();
}

#[test]
fn a_batch_works_on_the_requests_clips_and_leaves_the_persons_selection() {
    let (_folder, mut w, ids) = two_clips();
    select(&mut w, &ids);
    // No clips in the request: nothing is selected, so nothing is cleared.
    let error = ask(&mut w, json!([]), json!([{"id":"edit.clear","params":{}}])).unwrap_err();
    assert!(error.contains("edit.clear"), "{error}");
    assert_eq!(frames(&w.inspect().unwrap()).len(), 2);
    assert_eq!(selected(&mut w), json!(ids));

    // One clip in the request: only that one goes, and the other stays selected.
    let result = ask(
        &mut w,
        json!([ids[0]]),
        json!([{"id":"edit.clear","params":{}}]),
    )
    .unwrap();
    assert_eq!(frames(&result), [(48, 96)]);
    assert_eq!(selected(&mut w), json!([ids[1]]));
}

#[test]
fn a_selection_the_batch_makes_stays() {
    let (_folder, mut w, ids) = two_clips();
    select(&mut w, &[ids[0]]);
    ask(
        &mut w,
        json!([ids[0]]),
        json!([{"id":"timeline.select","params":{"clips":[ids[1]]}}]),
    )
    .unwrap();
    assert_eq!(selected(&mut w), json!([ids[1]]));
}

#[test]
fn inspect_reads_current_settings_and_an_effects_parameters() {
    let (_folder, mut w, ids) = two_clips();
    let read = |w: &mut Workspace, input: Value| w.host(w.revision(), &input);
    let effect = read(&mut w, json!({"op":"askInspect","effect":"gaussian_blur"})).unwrap();
    let param = effect["params"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "number")
        .unwrap()["param"]
        .as_str()
        .unwrap()
        .to_string();
    ask(
        &mut w,
        json!([]),
        json!([{"id":"effects.apply","params":{"clips":[ids[0]],"effect":"gaussian_blur"}}]),
    )
    .unwrap();
    let find = |clip: &Value| {
        clip["effects"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["effect"] == "gaussian_blur")
            .unwrap()
            .clone()
    };
    let clip = read(&mut w, json!({"op":"askInspect","clip":ids[0]})).unwrap();
    assert_eq!(
        (clip["startFrame"].clone(), clip["endFrame"].clone()),
        (json!(0), json!(48))
    );
    let index = find(&clip)["index"].clone();
    ask(
        &mut w,
        json!([]),
        json!([{"id":"effects.setParam","params":{"clip":ids[0],"effect":index,"param":param,"value":7.0}}]),
    )
    .unwrap();
    let clip = read(&mut w, json!({"op":"askInspect","clip":ids[0]})).unwrap();
    assert_eq!(find(&clip)["params"][&param], json!(7.0));
    assert!(read(&mut w, json!({"op":"askInspect","clip":999_999})).is_err());
    assert!(read(&mut w, json!({"op":"askInspect","effect":"nope"})).is_err());
}
