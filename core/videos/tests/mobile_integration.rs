mod common;
use senko_videos::{transfer, workspace::Workspace};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
                "senko-mobile-{}-{}",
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
fn create(folder: &Folder) -> Workspace {
    Workspace::open(&folder.0,Some(&json!({"name":"Mobile integration","width":96,"height":64,"fps":24,"video":2,"audio":2}))).unwrap()
}
fn edit(w: &mut Workspace, id: &str, p: Value) -> Value {
    w.execute(w.revision(), id, p).unwrap()
}
fn host(w: &mut Workspace, p: Value) -> Value {
    w.host(w.revision(), &p).unwrap()
}
fn tone() -> Vec<u8> {
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&16036u32.to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&16u32.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&1u16.to_le_bytes());
    b.extend_from_slice(&8000u32.to_le_bytes());
    b.extend_from_slice(&16000u32.to_le_bytes());
    b.extend_from_slice(&2u16.to_le_bytes());
    b.extend_from_slice(&16u16.to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&16000u32.to_le_bytes());
    for i in 0..8000 {
        let sample = (16000.0 * (i as f64 * 440.0 / 8000.0 * std::f64::consts::TAU).sin()) as i16;
        b.extend_from_slice(&sample.to_le_bytes());
    }
    b
}
#[test]
fn missing_media_opens_and_relinks_without_losing_timeline_or_history() {
    let f = Folder::new();
    let mut w = create(&f);
    let bytes = tone();
    std::fs::write(f.0.join("assets/tone.wav"), &bytes).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    drop(w);
    std::fs::remove_file(f.0.join("assets/tone.wav")).unwrap();
    let mut w = Workspace::open(&f.0, None).unwrap();
    let missing = host(&mut w, json!({"op":"offline"}));
    assert_eq!(missing[0]["item"], item);
    std::fs::write(f.0.join("assets/owned__tone.wav"), &bytes).unwrap();
    let linked = host(
        &mut w,
        json!({"op":"relink","item":item,"name":"owned__tone.wav"}),
    );
    assert_eq!(linked["output"]["relinked"][0]["item"], item);
    assert!(
        host(&mut w, json!({"op":"offline"}))
            .as_array()
            .unwrap()
            .is_empty()
    );
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(host(&mut w, json!({"op":"offline"}))[0]["item"], item);
    edit(&mut w, "edit.redo", json!({}));
    drop(w);
    let mut reopened = Workspace::open(&f.0, None).unwrap();
    assert!(
        host(&mut reopened, json!({"op":"offline"}))
            .as_array()
            .unwrap()
            .is_empty()
    );
}
#[test]
fn waveform_is_decoded_and_scopes_describe_rendered_pixels() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/tone.wav"), tone()).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    let waveform = host(&mut w, json!({"op":"waveform","item":item,"bins":64}));
    assert_eq!(waveform["peaks"].as_array().unwrap().len(), 64);
    assert!(
        waveform["peaks"]
            .as_array()
            .unwrap()
            .iter()
            .all(|v| v.as_f64().unwrap() > 0.45)
    );
    let matte = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#ff0000","seconds":2}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":matte,"track":"V1","time":0,"audio":false}),
    );
    let scopes = host(&mut w, json!({"op":"scopes"}));
    assert!(scopes["histogram"]["peakBin"]["r"].as_u64().unwrap() > 200);
    assert_eq!(scopes["histogram"]["peakBin"]["g"], 0);
    assert!(scopes["waveform"]["traces"].is_object());
}
#[test]
fn transfer_cancellation_cleans_partial_bundles_and_progress_is_independent() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/large.bin"), vec![3; 4 << 20]).unwrap();
    let token = transfer::sv_transfer_new();
    assert_ne!(token, 0);
    transfer::sv_transfer_cancel(token);
    assert!(
        senko_videos::bundle::package_with_transfer(&mut w, token)
            .unwrap_err()
            .contains("cancelled")
    );
    assert_eq!(std::fs::read_dir(f.0.join("exports")).unwrap().count(), 0);
    transfer::sv_transfer_release(token);
    let token = transfer::sv_transfer_new();
    let bundle = senko_videos::bundle::package_with_transfer(&mut w, token).unwrap();
    assert!(transfer::sv_transfer_done(token) >= 4 << 20);
    assert_eq!(
        transfer::sv_transfer_done(token),
        transfer::sv_transfer_total(token)
    );
    transfer::sv_transfer_release(token);
    let imported = Folder::new();
    std::fs::create_dir(&imported.0).unwrap();
    std::fs::copy(
        f.0.join("exports").join(bundle),
        imported.0.join("incoming.zip"),
    )
    .unwrap();
    let token = transfer::sv_transfer_new();
    transfer::sv_transfer_cancel(token);
    assert!(senko_videos::bundle::import_with_transfer(&imported.0, token).is_err());
    assert!(!imported.0.join("project.fcproj").exists());
    assert!(!imported.0.join(".unpack").exists());
    transfer::sv_transfer_release(token);
}
#[test]
fn native_interchange_round_trips_all_offered_formats_without_ambient_paths() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/tone.wav"), tone()).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    for format in ["edl", "xml", "fcpxml", "otio", "aaf", "omf"] {
        let output = host(&mut w, json!({"op":"interchangeExport","format":format}));
        let name = output["file"].as_str().unwrap();
        assert!(f.0.join("exports").join(name).metadata().unwrap().len() > 0);
        let target = Folder::new();
        let mut imported = create(&target);
        std::fs::copy(
            f.0.join("exports").join(name),
            target.0.join("assets").join(name),
        )
        .unwrap();
        let result = host(&mut imported, json!({"op":"interchangeImport","name":name}));
        assert!(
            !result["output"]["sequences"].as_array().unwrap().is_empty(),
            "{format}: {result}"
        );
        let saved = std::fs::read_to_string(target.0.join("project.fcproj")).unwrap();
        assert!(!saved.contains(&f.0.to_string_lossy().to_string()));
        drop(imported);
        assert!(Workspace::open(&target.0, None).is_ok(), "{format}");
    }
}
#[test]
fn mask_tracking_polls_and_atomically_saves_generated_keyframes() {
    let f = Folder::new();
    let mut w = create(&f);
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 96, 64);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().unwrap();
        let pixels: Vec<u8> = (0..96 * 64)
            .flat_map(|i| {
                let v = ((i * 173 + i / 96 * 79) % 256) as u8;
                [v, v, v]
            })
            .collect();
        writer.write_image_data(&pixels).unwrap();
    }
    std::fs::write(f.0.join("assets/pattern.png"), bytes).unwrap();
    let item = w.import(w.revision(), "pattern.png").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false,"durationFrames":24}),
    );
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    edit(
        &mut w,
        "masks.add",
        json!({"clip":clip,"shape":"rectangle","effect":"opacity","center":[48,32],"size":[64,40]}),
    );
    let revision = w.revision();
    edit(
        &mut w,
        "masks.track",
        json!({"clip":clip,"effect":"opacity","mask":0,"frames":3}),
    );
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        w.poll_jobs().unwrap();
        if w.jobs()[0]["finished"] == true {
            break;
        }
        assert!(Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    w.poll_jobs().unwrap();
    assert!(w.revision() > revision);
    let keys = w.inspect().unwrap()["masks"]["masks"][0]["pathKeyframes"].clone();
    assert!(!keys.as_array().unwrap().is_empty());
    drop(w);
    let mut reopened = Workspace::open(&f.0, None).unwrap();
    assert_eq!(
        reopened.inspect().unwrap()["masks"]["masks"][0]["pathKeyframes"],
        keys
    );
}

#[test]
fn raw_blocks_preserve_picture_audio_and_reject_changed_revisions() {
    let f = Folder::new();
    let mut w = create(&f);
    let matte = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#ff0000","seconds":1}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":matte,"track":"V1","time":0,"audio":false}),
    );
    std::fs::write(f.0.join("assets/tone.wav"), tone()).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    let revision = w.revision();
    let packet = w
        .raw_frame(&json!({"expected":revision,"frame":0,"scale":1}))
        .unwrap();
    assert_eq!(packet.len(), 8 + 96 * 64 * 4);
    assert_eq!(&packet[..8], &[96, 0, 0, 0, 64, 0, 0, 0]);
    assert!(
        packet[8..]
            .chunks_exact(4)
            .all(|p| p[0] > 250 && p[1] < 3 && p[2] < 3 && p[3] == 255)
    );
    let hdr = w
        .raw_frame(&json!({"expected":revision,"frame":0,"scale":1,"hdr":true}))
        .unwrap();
    assert_eq!(hdr.len(), 8 + 96 * 64 * 8);
    let audio = w
        .raw_audio(&json!({"expected":revision,"start":0,"frames":1024}))
        .unwrap();
    assert_eq!(&audio[..4], &48000u32.to_le_bytes());
    assert_eq!(&audio[4..8], &2u32.to_le_bytes());
    assert_eq!(audio.len(), 8 + 1024 * 4);
    assert!(
        audio[8..]
            .chunks_exact(2)
            .map(|p| i16::from_le_bytes(p.try_into().unwrap()).unsigned_abs())
            .max()
            .unwrap()
            > 10000
    );
    let mono = w
        .raw_audio(&json!({"expected":revision,"item":item,"start":0,"frames":1024}))
        .unwrap();
    assert_eq!(&mono[..4], &16000u32.to_le_bytes());
    assert_eq!(&mono[4..8], &1u32.to_le_bytes());
    assert_eq!(mono.len(), 8 + 1024 * 2);
    edit(&mut w, "edit.undo", json!({}));
    assert!(
        w.raw_frame(&json!({"expected":revision,"frame":0}))
            .is_err()
    );
    assert!(w.raw_audio(&json!({"expected":revision})).is_err());
}
#[test]
fn gpu_preview_matches_reference_pixels_and_uses_real_compositor_when_available() {
    let f = Folder::new();
    let mut w = create(&f);
    let item = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#c26742","seconds":1}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false}),
    );
    let before = host(&mut w, json!({"op":"gpu"}));
    let cpu = w
        .raw_frame(&json!({"expected":w.revision(),"frame":0,"scale":1}))
        .unwrap();
    let gpu = w
        .raw_frame(&json!({"expected":w.revision(),"frame":0,"scale":1,"gpu":true}))
        .unwrap();
    assert_eq!(gpu.len(), cpu.len());
    assert!(
        gpu[8..]
            .iter()
            .zip(&cpu[8..])
            .all(|(a, b)| a.abs_diff(*b) <= 2)
    );
    if before["available"] == true {
        assert!(
            host(&mut w, json!({"op":"gpu"}))["frames"]
                .as_u64()
                .unwrap()
                > before["frames"].as_u64().unwrap()
        );
    }
}
#[test]
fn timed_transcripts_generate_real_timeline_captions() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/tone.wav"), tone()).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    edit(
        &mut w,
        "transcript.set",
        json!({"item":item,"transcript":{"language":"en","source":"system-on-device","speakers":[{"name":"Speaker 1"}],"words":[{"text":"Hello","start":0,"end":127008000000i64,"speaker":0},{"text":"Senko","start":127008000000i64,"end":254016000000i64,"speaker":0}]}}),
    );
    let result = edit(&mut w, "transcript.createCaptions", json!({}));
    assert!(result["output"].is_object());
    let words = edit(&mut w, "transcript.inspect", json!({}));
    assert_eq!(words["output"]["words"].as_array().unwrap().len(), 2);
    let saved = std::fs::read_to_string(f.0.join("project.fcproj")).unwrap();
    assert!(saved.contains("Hello Senko"));
    drop(w);
    assert!(Workspace::open(&f.0, None).is_ok());
}

#[test]
fn interpolated_curves_and_compound_keyframe_edits_use_one_undo_step() {
    let f = Folder::new();
    let mut w = create(&f);
    let item = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#c26742","seconds":2}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false}),
    );
    let state = w.inspect().unwrap();
    let clip = state["sequence"]["video"][0]["items"][0]["clip"].clone();
    let effect = state["sequence"]["video"][0]["items"][0]["effects"]
        .as_array()
        .unwrap()
        .iter()
        .position(|e| e["effect"] == "opacity")
        .unwrap();
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clip,"effect":effect,"param":"opacity","value":0,"keyframe":true,"time":0}),
    );
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clip,"effect":effect,"param":"opacity","value":100,"keyframe":true,"time":254016000000i64}),
    );
    edit(
        &mut w,
        "effects.setInterpolation",
        json!({"clip":clip,"effect":effect,"param":"opacity","mediaTime":0,"interpolation":"easeOut"}),
    );
    let curve = host(
        &mut w,
        json!({"op":"keyframeCurve","clip":clip,"effect":effect,"param":"opacity"}),
    );
    assert_eq!(curve["series"][0].as_array().unwrap().len(), 129);
    assert!(curve["series"][0][64].as_f64().unwrap() < 49.0);
    let before = w.inspect().unwrap();
    let revision = w.revision();
    host(
        &mut w,
        json!({"op":"keyframeEdit","clip":clip,"effect":effect,"param":"opacity","mediaTime":0,"to":63504000000i64,"value":20,"interpolation":"easeOut"}),
    );
    assert_eq!(w.revision(), revision + 1);
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(w.inspect().unwrap()["sequence"], before["sequence"]);
    let revision = w.revision();
    assert!(w.host(revision,&json!({"op":"keyframeEdit","clip":clip,"effect":effect,"param":"opacity","mediaTime":0,"to":0,"value":70,"interpolation":"unknown"})).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap()["sequence"], before["sequence"]);
    let project = f.0.join("project.fcproj");
    let backup = f.0.join("saved-backup");
    std::fs::rename(&project, &backup).unwrap();
    std::fs::create_dir(&project).unwrap();
    assert!(w.host(revision, &json!({"op":"keyframeEdit","clip":clip,"effect":effect,"param":"opacity","mediaTime":0,"to":63504000000i64,"value":80,"interpolation":"linear"})).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap()["sequence"], before["sequence"]);
    std::fs::remove_dir(&project).unwrap();
    std::fs::rename(&backup, &project).unwrap();
}
#[test]
fn multicam_grid_renders_independent_angles_and_cuts_survive_reopen() {
    let f = Folder::new();
    let mut w = create(&f);
    let red = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#ff0000","seconds":2}),
    )["output"]["item"]
        .clone();
    let green = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#00ff00","seconds":2}),
    )["output"]["item"]
        .clone();
    edit(&mut w, "project.select", json!({"items":[red,green]}));
    let source = edit(
        &mut w,
        "clip.createMulticam",
        json!({"items":[red,green],"method":"in","audio":"camera1","name":"Cameras"}),
    )["output"]["sequence"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":source,"track":"V1","frame":0}),
    );
    let red = w.angle_preview(&json!({"angle":0,"frame":0})).unwrap();
    let green = w.angle_preview(&json!({"angle":1,"frame":0})).unwrap();
    assert_ne!(red, green);
    assert_eq!(
        host(&mut w, json!({"op":"multicam"}))["cameras"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    edit(
        &mut w,
        "multicam.cutToCamera",
        json!({"angle":1,"frame":12}),
    );
    let preview = w.preview(12).unwrap();
    drop(w);
    let reopened = Workspace::open(&f.0, None).unwrap();
    assert_eq!(reopened.preview(12).unwrap(), preview);
}
fn project_name(w: &mut Workspace) -> Value {
    w.inspect().unwrap()["project"]["name"].clone()
}
#[test]
fn rename_updates_name_and_persists() {
    let f = Folder::new();
    let mut w = create(&f);
    let revision = w.revision();
    let renamed = host(&mut w, json!({"op":"rename","name":"Trip"}));
    assert_eq!(renamed["project"]["name"], "Trip");
    // The root bin is named after the project, as FilmCraft's new projects are.
    assert_eq!(renamed["project"]["root"]["name"], "Trip");
    assert_eq!(renamed["revision"], revision + 1);
    assert_eq!(w.revision(), revision + 1);
    assert_eq!(renamed["project"]["dirty"], false);
    // Undo restores the old name in one step, as any edit.
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(project_name(&mut w), "Mobile integration");
    edit(&mut w, "edit.redo", json!({}));
    drop(w);
    let mut reopened = Workspace::open(&f.0, None).unwrap();
    assert_eq!(project_name(&mut reopened), "Trip");
    // The agent's command id renames through the same path.
    let renamed = edit(
        &mut reopened,
        "project.rename",
        json!({"name":" Road trip "}),
    );
    assert_eq!(renamed["project"]["name"], "Road trip");
}
#[test]
fn rename_rejects_blank_and_trims() {
    let f = Folder::new();
    let mut w = create(&f);
    let revision = w.revision();
    for blank in ["   ", "", "\n\t"] {
        assert_eq!(
            w.host(revision, &json!({"op":"rename","name":blank})),
            Err("Enter a project name.".to_string())
        );
    }
    assert!(w.host(revision, &json!({"op":"rename"})).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(project_name(&mut w), "Mobile integration");
    let long = "a".repeat(200);
    assert_eq!(
        host(&mut w, json!({"op":"rename","name":long}))["project"]["name"],
        "a".repeat(80)
    );
    // Cut by characters, never inside one; trimmed on both sides of the cut.
    let emoji = format!("  {}", "é".repeat(79) + " 🎬🎬");
    let name = host(&mut w, json!({"op":"rename","name":emoji}))["project"]["name"].clone();
    assert_eq!(name, "é".repeat(79));
    let name =
        host(&mut w, json!({"op":"rename","name":"  Summer\ttrip \n"}))["project"]["name"].clone();
    assert_eq!(name, "Summer\ttrip");
    // A stale revision is refused like any other edit.
    assert!(
        w.host(revision, &json!({"op":"rename","name":"Late"}))
            .is_err()
    );
}
#[test]
fn rename_keeps_playback_cache() {
    use senko_videos::player::{PlayState, PlayerConfig};
    let f = Folder::new();
    let mut w = create(&f);
    let matte = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#2040c0","seconds":1}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":matte,"track":"V1","time":0,"audio":false}),
    );
    let player = w
        .start_player(
            w.revision(),
            PlayerConfig {
                start_frame: 0,
                max_edge: 640,
                gpu: false,
            },
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while player.status().ready_to < 23 {
        assert!(Instant::now() < deadline, "{:?}", player.status());
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_ne!(player.status().state, PlayState::Failed as u32);
    player.stop();
    let ready = w.ready_ranges(640);
    assert_eq!(ready, vec![(0, 23)]);
    host(&mut w, json!({"op":"rename","name":"Trip"}));
    assert_eq!(w.ready_ranges(640), ready);
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(project_name(&mut w), "Mobile integration");
    assert_eq!(w.ready_ranges(640), ready);
    edit(&mut w, "edit.redo", json!({}));
    assert_eq!(w.ready_ranges(640), ready);
}
#[test]
fn rename_to_the_same_name_is_a_no_op() {
    let f = Folder::new();
    let mut w = create(&f);
    host(&mut w, json!({"op":"rename","name":"Trip"}));
    let revision = w.revision();
    let history = edit(&mut w, "history.list", json!({}))["output"].clone();
    let revision_after_query = w.revision();
    assert_eq!(revision_after_query, revision + 1);
    let saved = std::fs::read(f.0.join("project.fcproj")).unwrap();
    let same = host(&mut w, json!({"op":"rename","name":" Trip "}));
    assert_eq!(same["project"]["name"], "Trip");
    assert_eq!(same["output"]["unchanged"], true);
    assert_eq!(same["revision"], revision_after_query);
    assert_eq!(w.revision(), revision_after_query);
    let same = edit(&mut w, "project.rename", json!({"name":"Trip"}));
    assert_eq!(same["output"]["unchanged"], true);
    assert_eq!(w.revision(), revision_after_query);
    assert_eq!(std::fs::read(f.0.join("project.fcproj")).unwrap(), saved);
    assert_eq!(
        edit(&mut w, "history.list", json!({}))["output"],
        history,
        "no undo step"
    );
}
#[test]
fn fonts_lists_the_bundled_title_families() {
    let f = Folder::new();
    let mut w = create(&f);
    let revision = w.revision();
    let fonts = host(&mut w, json!({"op":"fonts"}));
    let inter = fonts
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["family"] == "Inter")
        .expect("Inter is bundled");
    assert!(!inter["styles"].as_array().unwrap().is_empty());
    assert_eq!(w.revision(), revision);
    // A family from the list draws a title.
    edit(
        &mut w,
        "graphics.newText",
        json!({"text":"Senko","font":"Inter","seconds":1}),
    );
}
/// The generator of the only color matte named `name` in the saved project file.
fn saved_matte(f: &Folder, name: &str) -> Value {
    fn find(v: &Value, name: &str) -> Option<Value> {
        match v {
            Value::Object(map) => {
                if map.get("name").and_then(Value::as_str) == Some(name)
                    && let Some(found) = find_key(v, "ColorMatte")
                {
                    return Some(found);
                }
                map.values().find_map(|v| find(v, name))
            }
            Value::Array(items) => items.iter().find_map(|v| find(v, name)),
            _ => None,
        }
    }
    fn find_key(v: &Value, key: &str) -> Option<Value> {
        match v {
            Value::Object(map) => map
                .get(key)
                .cloned()
                .or_else(|| map.values().find_map(|v| find_key(v, key))),
            Value::Array(items) => items.iter().find_map(|v| find_key(v, key)),
            _ => None,
        }
    }
    let saved: Value =
        serde_json::from_slice(&std::fs::read(f.0.join("project.fcproj")).unwrap()).unwrap();
    find(&saved, name).unwrap_or_else(|| panic!("no color matte {name} in {saved}"))
}
#[test]
fn color_matte_defaults_to_ember() {
    let f = Folder::new();
    let mut w = create(&f);
    edit(
        &mut w,
        "file.newColorMatte",
        json!({"seconds":1,"name":"Default"}),
    );
    edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#AF451F","seconds":1,"name":"Ember"}),
    );
    edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#ff0000","seconds":1,"name":"Red"}),
    );
    assert_eq!(saved_matte(&f, "Default"), saved_matte(&f, "Ember"));
    assert_ne!(saved_matte(&f, "Default"), saved_matte(&f, "Red"));
    let commands = w.commands();
    let matte = commands
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "file.newColorMatte")
        .unwrap();
    let color = matte["fields"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["name"] == "color")
        .unwrap();
    assert_eq!(color["default"], "#AF451F");
}
/// Float effect parameters carry FilmCraft's slider range and precision beside the hard clamp, so the apps' sliders run
/// over a usable range (Motion's Scale: 0…100 on the track, up to 10 000 typed).
#[test]
fn effect_floats_report_their_soft_range() {
    let f = Folder::new();
    let mut w = create(&f);
    let snapshot = w.inspect().unwrap();
    let effects = snapshot["effects"].as_array().unwrap();
    let motion = effects
        .iter()
        .find(|e| e["id"] == "motion")
        .expect("motion");
    let scale = motion["paramInfo"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == "scale")
        .expect("scale");
    assert_eq!(scale["type"], "float");
    assert_eq!(scale["max"], 10000.0);
    assert_eq!(scale["softMin"], 0.0);
    assert_eq!(scale["softMax"], 100.0);
    assert_eq!(scale["decimals"], 1);
    for effect in effects {
        for info in effect["paramInfo"].as_array().unwrap() {
            if info["type"] == "float" {
                let (min, max) = (info["min"].as_f64().unwrap(), info["max"].as_f64().unwrap());
                let (lo, hi) = (
                    info["softMin"].as_f64().unwrap(),
                    info["softMax"].as_f64().unwrap(),
                );
                assert!(
                    min <= lo && lo < hi && hi <= max,
                    "{} {}: {lo}…{hi} in {min}…{max}",
                    effect["id"],
                    info["id"]
                );
                assert!(info["decimals"].as_u64().is_some());
            } else {
                assert!(info.get("softMin").is_none());
            }
        }
    }
}
#[test]
fn clips_carry_their_media_bounds_for_the_timeline_trim_preview() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/tone.wav"), tone()).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0}),
    );
    let matte = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#ff0000","seconds":2}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":matte,"track":"V1","time":0,"audio":false}),
    );
    let tone = w.inspect().unwrap()["sequence"]["audio"][0]["items"][0].clone();
    edit(
        &mut w,
        "timeline.trim",
        json!({"clip":tone["clip"],"edge":"in","mode":"regular","deltaFrames":6}),
    );
    let snapshot = w.inspect().unwrap();
    let tone = &snapshot["sequence"]["audio"][0]["items"][0];
    // One second of 8 kHz audio; the media starts at 0 even after the In edge moved.
    assert_eq!(tone["mediaStart"], 0);
    assert_eq!(tone["mediaDuration"], 254_016_000_000i64);
    assert!(tone["sourceIn"].as_i64().unwrap() > 0);
    // A synthetic matte has unlimited handles.
    let matte = &snapshot["sequence"]["video"][0]["items"][0];
    assert_eq!(matte["mediaStart"], 0);
    assert!(matte["mediaDuration"].is_null(), "{matte:#}");
}
/// One second in ticks.
const SECOND: i64 = 254_016_000_000;
/// A 2-second color matte placed on V1 at 0: its clip id.
fn matte_clip(w: &mut Workspace) -> Value {
    let matte = edit(
        w,
        "file.newColorMatte",
        json!({"color":"#2040c0","seconds":2}),
    )["output"]["item"]
        .clone();
    edit(
        w,
        "timeline.place",
        json!({"item":matte,"track":"V1","time":0,"audio":false}),
    );
    w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone()
}
fn jpeg(frame: &Value) -> Vec<u8> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(frame["jpeg"].as_str().unwrap())
        .unwrap()
}
fn sources(frames: &Value) -> Vec<i64> {
    frames["frames"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["source"].as_i64().unwrap())
        .collect()
}
#[test]
fn clip_frames_returns_count_tiles_at_height() {
    let f = Folder::new();
    let mut w = create(&f);
    let clip = matte_clip(&mut w);
    let tiles = host(
        &mut w,
        json!({"op":"clipFrames","clip":clip,"count":4,"height":48}),
    );
    assert_eq!(tiles["height"], 48);
    // The 96×64 matte's aspect at 48 px.
    assert_eq!(tiles["width"], 72);
    let frames = tiles["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 4);
    for frame in frames {
        let picture =
            image::load_from_memory_with_format(&jpeg(frame), image::ImageFormat::Jpeg).unwrap();
        assert_eq!((picture.width(), picture.height()), (72, 48));
    }
    let sources = sources(&tiles);
    assert!(sources.windows(2).all(|p| p[0] <= p[1]), "{sources:?}");
    assert!(sources.iter().all(|s| s % (SECOND / 4) == 0), "{sources:?}");
    // A missing clip fails as `clipWaveform` does.
    let revision = w.revision();
    assert_eq!(
        w.host(revision, &json!({"op":"clipFrames","clip":999_999})),
        w.host(revision, &json!({"op":"clipWaveform","clip":999_999}))
    );
    assert!(
        w.host(revision, &json!({"op":"clipFrames","clip":999_999}))
            .is_err()
    );
}
#[test]
fn clip_frames_clamps_count_and_height() {
    let f = Folder::new();
    let mut w = create(&f);
    let clip = matte_clip(&mut w);
    let tiles = host(
        &mut w,
        json!({"op":"clipFrames","clip":clip,"count":500,"height":4}),
    );
    assert_eq!(tiles["height"], 24);
    assert_eq!(tiles["frames"].as_array().unwrap().len(), 24);
    let tiles = host(&mut w, json!({"op":"clipFrames","clip":clip}));
    assert_eq!(tiles["height"], 64);
    assert_eq!(tiles["frames"].as_array().unwrap().len(), 8);
}
#[test]
fn clip_frames_empty_for_audio_only_and_missing_media() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/tone.wav"), tone()).unwrap();
    let item = w.import(w.revision(), "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"video":false}),
    );
    let clip = w.inspect().unwrap()["sequence"]["audio"][0]["items"][0]["clip"].clone();
    let tiles = host(&mut w, json!({"op":"clipFrames","clip":clip}));
    assert_eq!(tiles["frames"], json!([]));
    // A picture whose file went missing: no slate tiles.
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, 96, 64);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&vec![200; 96 * 64 * 3])
            .unwrap();
    }
    std::fs::write(f.0.join("assets/still.png"), bytes).unwrap();
    let still = w.import(w.revision(), "still.png").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":still,"track":"V1","time":0,"audio":false,"durationFrames":24}),
    );
    drop(w);
    std::fs::remove_file(f.0.join("assets/still.png")).unwrap();
    let mut w = Workspace::open(&f.0, None).unwrap();
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    let tiles = host(&mut w, json!({"op":"clipFrames","clip":clip}));
    assert_eq!(tiles["frames"], json!([]), "{tiles}");
}
#[test]
fn clip_frames_reuses_cache_across_edits() {
    let f = Folder::new();
    let mut w = create(&f);
    let clip = matte_clip(&mut w);
    let request = json!({"op":"clipFrames","clip":clip,"start":0,"duration":2 * SECOND,"count":8});
    let first = host(&mut w, request.clone());
    assert_eq!(sources(&first).len(), 8);
    let decodes = w.filmstrip_decodes();
    assert!(decodes > 0);
    edit(
        &mut w,
        "timeline.trim",
        json!({"clip":clip,"edge":"out","mode":"regular","deltaFrames":-24}),
    );
    let second = host(&mut w, request);
    let mut matched = 0;
    for frame in second["frames"].as_array().unwrap() {
        if let Some(earlier) = first["frames"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["source"] == frame["source"])
        {
            assert_eq!(earlier["jpeg"], frame["jpeg"]);
            matched += 1;
        }
    }
    assert!(matched > 0, "{first} {second}");
    // Every tile of the trimmed clip lies on a grid point the first call decoded.
    assert_eq!(w.filmstrip_decodes(), decodes);
}
#[test]
fn clip_frames_reversed_clip_is_in_sequence_order() {
    let f = Folder::new();
    let mut w = create(&f);
    let clip = matte_clip(&mut w);
    edit(
        &mut w,
        "clip.speedDuration",
        json!({"clips":[clip],"speed":100,"reverse":true}),
    );
    let tiles = host(&mut w, json!({"op":"clipFrames","clip":clip,"count":4}));
    let sources = sources(&tiles);
    assert_eq!(sources.len(), 4);
    assert!(sources.windows(2).all(|p| p[0] > p[1]), "{sources:?}");
}
#[test]
fn clip_frames_never_open_the_players_source() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/clip.mp4"), common::h264_clip((320, 180))).unwrap();
    let item = w.import(w.revision(), "clip.mp4").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false}),
    );
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    let item = item.as_u64().unwrap();
    // As at launch: the player has opened nothing yet.
    w.forget_session_sources();
    assert!(!w.session_has_source(item));
    let tiles = host(
        &mut w,
        json!({"op":"clipFrames","clip":clip,"count":3,"height":48}),
    );
    assert_eq!(tiles["frames"].as_array().unwrap().len(), 3, "{tiles}");
    // The tiles came from the filmstrip's own pool; the session's (the player's decoders) is
    // untouched, so the player still makes its own decoder on its first frame.
    assert!(w.filmstrip_has_source(item));
    assert!(!w.session_has_source(item));
}
#[test]
fn clip_frames_decodes_real_video() {
    let f = Folder::new();
    let mut w = create(&f);
    std::fs::write(f.0.join("assets/clip.mp4"), common::h264_clip((320, 180))).unwrap();
    let item = w.import(w.revision(), "clip.mp4").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false}),
    );
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    let tiles = host(
        &mut w,
        json!({"op":"clipFrames","clip":clip,"count":3,"height":48}),
    );
    assert_eq!(tiles["height"], 48);
    // 320×180 square pixels at 48 px: 85.3 → 85.
    assert_eq!(tiles["width"], 85);
    let frames = tiles["frames"].as_array().unwrap();
    assert_eq!(frames.len(), 3, "{tiles}");
    let pictures: Vec<_> = frames
        .iter()
        .map(|frame| {
            image::load_from_memory_with_format(&jpeg(frame), image::ImageFormat::Jpeg)
                .unwrap()
                .to_rgb8()
        })
        .collect();
    for picture in &pictures {
        assert_eq!((picture.width(), picture.height()), (85, 48));
        // Colour bars under the leader: a real picture, not one flat colour.
        let first = picture.get_pixel(0, 0);
        assert!(
            picture
                .pixels()
                .any(|p| p.0.iter().zip(first.0).any(|(a, b)| a.abs_diff(b) > 40))
        );
    }
    // The leader moves: tiles from different times differ.
    assert_ne!(jpeg(&frames[0]), jpeg(&frames[2]));
    let sources = sources(&tiles);
    assert!(sources.windows(2).all(|p| p[0] < p[1]), "{sources:?}");
}
