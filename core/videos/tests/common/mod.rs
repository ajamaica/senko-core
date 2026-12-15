//! Fixtures shared by the integration tests (`mod common;`).
use senko_videos::workspace::Workspace;
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

fn edit(w: &mut Workspace, id: &str, params: Value) -> Value {
    w.execute(w.revision(), id, params).unwrap()
}

/// A 2-second H.264 MP4 made with the engine's export: the (moving) counting leader at half
/// opacity over colour bars, so motion and chroma both show in the decoded pictures.
pub fn h264_clip(size: (u32, u32)) -> Vec<u8> {
    let folder = std::env::temp_dir().join(format!(
        "senko-clip-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let mut w = Workspace::open(
        &folder,
        Some(&json!({"name":"Test clip","width":size.0,"height":size.1,"fps":24,"video":2,"audio":1})),
    )
    .unwrap();
    let bars = edit(&mut w, "file.newBarsAndTone", json!({"seconds":2}))["output"]["item"].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":bars,"track":"V1","time":0,"audio":false}),
    );
    let leader = edit(&mut w, "file.newCountingLeader", json!({}))["output"]["item"].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":leader,"track":"V2","time":0,"audio":false}),
    );
    let state = w.inspect().unwrap();
    let top = &state["sequence"]["video"][1]["items"][0];
    let clip = top["clip"].clone();
    let opacity = top["effects"]
        .as_array()
        .unwrap()
        .iter()
        .position(|e| e["effect"] == "opacity")
        .unwrap();
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clip,"effect":opacity,"param":"opacity","value":50}),
    );
    // The leader runs 8 s: end it with the bars.
    edit(
        &mut w,
        "timeline.trim",
        json!({"clip":clip,"edge":"out","deltaFrames":-(8 * 24 - 48)}),
    );
    let result = w.export(&json!({"format":"h264","audio":false})).unwrap();
    let deadline = Instant::now() + Duration::from_secs(600);
    loop {
        let jobs = w.jobs();
        if jobs[0]["finished"] == true {
            assert!(jobs[0]["result"]["error"].is_null(), "{jobs}");
            break;
        }
        assert!(Instant::now() < deadline, "export stalled");
        std::thread::sleep(Duration::from_millis(20));
    }
    let bytes = std::fs::read(
        folder
            .join("exports")
            .join(result["file"].as_str().unwrap()),
    )
    .unwrap();
    drop(w);
    let _ = std::fs::remove_dir_all(&folder);
    bytes
}
