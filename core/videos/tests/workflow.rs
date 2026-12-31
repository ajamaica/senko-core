use senko_videos::{
    fields, sv_call,
    workspace::{Workspace, supported},
};
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
                "senko-videos-{}-{}",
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
fn create(root: &Folder) -> Workspace {
    Workspace::open(
        &root.0,
        Some(&json!({"name":"Bridge test","width":160,"height":90,"fps":24,"video":1,"audio":1})),
    )
    .unwrap()
}
fn edit(workspace: &mut Workspace, id: &str, params: Value) -> Value {
    workspace.execute(workspace.revision(), id, params).unwrap()
}
fn matte(workspace: &mut Workspace) -> Value {
    let item = edit(
        workspace,
        "file.newColorMatte",
        json!({"color":"#af451f","seconds":2}),
    )["output"]["item"]
        .clone();
    edit(
        workspace,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false}),
    );
    item
}

#[test]
fn mask_geometry_controls_render_and_survive_history_and_reopen() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace);
    let clip = workspace.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    assert!(supported("masks.add"));
    assert!(supported("masks.track"));
    edit(
        &mut workspace,
        "masks.add",
        json!({"clip":clip,"effect":"opacity","shape":"rectangle","center":[80,45],"size":[80,50]}),
    );
    edit(
        &mut workspace,
        "masks.set",
        json!({"clip":clip,"effect":"opacity","mask":0,"feather":0,"inverted":false}),
    );
    let inspection = workspace.inspect().unwrap();
    assert_eq!(
        inspection["masks"]["masks"][0]["path"]["vertices"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
    let masked = workspace.preview(0).unwrap();
    edit(
        &mut workspace,
        "masks.set",
        json!({"clip":clip,"effect":"opacity","mask":0,"inverted":true}),
    );
    assert_ne!(masked, workspace.preview(0).unwrap());
    edit(&mut workspace, "edit.undo", json!({}));
    assert_eq!(masked, workspace.preview(0).unwrap());
    let reopened = Workspace::open(&folder.0, None).unwrap();
    assert_eq!(masked, reopened.preview(0).unwrap());
    let parsed = fields::parse(r#"{"feather":px?,"opacity":pct?,"path":path?,"to":[x,y]}"#);
    assert_eq!(parsed[0]["kind"], "number");
    assert_eq!(parsed[2]["kind"], "path");
    assert_eq!(parsed[3]["children"][0]["kind"], "number");
}

#[test]
fn agent_edits_share_the_ui_session_and_reject_stale_versions_and_escapes() {
    let folder = Folder::new();
    std::fs::create_dir_all(&folder.0).unwrap();
    let id = "e1000000-0000-4000-8000-000000000001";
    let request = |args: Value| json!({"library":folder.0,"newProject":id,"args":args});
    let (status, _, _, created) = ffi(
        16,
        0,
        0,
        request(json!([
            "create",
            r#"{"name":"Agent film","width":160,"height":90,"fps":24}"#
        ])),
    );
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&created));
    let (status, handle, _, _) = ffi(2, 0, 0, json!({"root":folder.0.join(id)}));
    assert_eq!(status, 0);
    let (_, _, _, bytes) = ffi(16, 0, 0, request(json!(["inspect", id])));
    let before: Value = serde_json::from_slice(&bytes).unwrap();
    let edit_request = json!({"version":before["version"],"id":"file.newColorMatte","params":{"seconds":2,"color":"#c26742"}});
    let (status, _, _, bytes) = ffi(
        16,
        0,
        0,
        request(json!(["run", id, edit_request.to_string()])),
    );
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&bytes));
    let edited: Value = serde_json::from_slice(&bytes).unwrap();
    assert_ne!(before["version"], edited["version"]);
    let (_, _, revision, bytes) = ffi(3, handle, 0, json!({}));
    assert_eq!(revision, 2);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()["version"],
        edited["version"]
    );
    assert_ne!(
        ffi(
            16,
            0,
            0,
            request(json!(["run", id, edit_request.to_string()]))
        )
        .0,
        0
    );
    assert_ne!(
        ffi(16, 0, 0, request(json!(["inspect", "../outside"]))).0,
        0
    );
    assert_ne!(ffi(16, 0, 0, request(json!(["run",id,json!({"version":edited["version"],"id":"file.import","params":{"path":"/tmp/outside"}}).to_string()]))).0, 0);
    ffi(10, handle, 0, json!({}));
    let (status, _, _, bytes) = ffi(16, 0, 0, request(json!(["list"])));
    assert_eq!(status, 0);
    assert_eq!(
        serde_json::from_slice::<Value>(&bytes).unwrap()[0]["name"],
        "Agent film"
    );
    let placement = json!({"version":edited["version"],"id":"timeline.place","params":{"item":edited["output"]["item"],"track":"V1","time":0,"audio":false}});
    let (status, _, _, bytes) = ffi(16, 0, 0, request(json!(["run", id, placement.to_string()])));
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&bytes));
    let placed: Value = serde_json::from_slice(&bytes).unwrap();
    let export = json!({"version":placed["version"],"format":"h264","audio":false});
    let (status, _, _, bytes) = ffi(16, 0, 0, request(json!(["export", id, export.to_string()])));
    assert_eq!(status, 0, "{}", String::from_utf8_lossy(&bytes));
    let export: Value = serde_json::from_slice(&bytes).unwrap();
    let (status, handle, _, _) = ffi(2, 0, 0, json!({"root":folder.0.join(id)}));
    assert_eq!(
        status, 0,
        "Native editor must adopt the agent's export session."
    );
    assert_ne!(
        ffi(16, 0, 0, request(json!(["close", id]))).0,
        0,
        "The agent cannot close a native editor."
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let (status, _, _, bytes) = ffi(16, 0, 0, request(json!(["jobs", id])));
        assert_eq!(status, 0);
        let jobs: Value = serde_json::from_slice(&bytes).unwrap();
        if jobs[0]["finished"] == true {
            assert!(jobs[0]["result"]["error"].is_null(), "{jobs}");
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(
        folder
            .0
            .join(id)
            .join("exports")
            .join(export["file"].as_str().unwrap())
            .metadata()
            .unwrap()
            .len()
            > 0
    );
    assert_eq!(ffi(10, handle, 0, json!({})).0, 0);
    let bad_id = "e1000000-0000-4000-8000-000000000002";
    assert_ne!(ffi(16,0,0,json!({"library":folder.0,"newProject":bad_id,"args":["create",r#"{"preset":"unsupported"}"#]})).0,0);
    assert!(
        !folder.0.join(bad_id).exists(),
        "Failed creation must not leave a partial project."
    );
}

fn phone_jpeg(orientation: u8) -> Vec<u8> {
    use image::ImageEncoder;
    let image = image::RgbImage::from_fn(32, 16, |x, _| {
        image::Rgb(if x < 16 { [255, 0, 0] } else { [0, 0, 255] })
    });
    let mut bytes = Vec::new();
    let mut encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 100);
    encoder
        .set_icc_profile(b"fixture-colour-profile".to_vec())
        .unwrap();
    encoder
        .set_exif_metadata(vec![
            b'I',
            b'I',
            42,
            0,
            8,
            0,
            0,
            0,
            1,
            0,
            0x12,
            1,
            3,
            0,
            1,
            0,
            0,
            0,
            orientation,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
        ])
        .unwrap();
    encoder.encode_image(&image).unwrap();
    bytes
}

#[test]
fn phone_jpeg_orientation_is_applied_before_probe_render_and_save() {
    use image::ImageDecoder;
    for orientation in 1..=8 {
        let folder = Folder::new();
        let mut w = create(&folder);
        let original = phone_jpeg(orientation);
        let path = folder.0.join("assets/phone.jpg");
        std::fs::write(&path, &original).unwrap();
        let revision = w.revision();
        let item = w.import(revision, "phone.jpg").unwrap()["output"]["items"][0].clone();
        let mut decoder = image::ImageReader::open(&path)
            .unwrap()
            .into_decoder()
            .unwrap();
        assert_eq!(
            decoder.orientation().unwrap(),
            image::metadata::Orientation::NoTransforms,
            "orientation {orientation}"
        );
        assert_eq!(
            decoder.icc_profile().unwrap().unwrap(),
            b"fixture-colour-profile"
        );
        assert_eq!(
            decoder.dimensions(),
            if orientation >= 5 { (16, 32) } else { (32, 16) }
        );
        if orientation == 1 {
            assert_eq!(std::fs::read(&path).unwrap(), original);
        }
        edit(
            &mut w,
            "timeline.place",
            json!({"item":item,"track":"V1","frame":0}),
        );
        let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
        edit(&mut w, "timeline.select", json!({"clips":[clip]}));
        edit(&mut w, "clip.scaleToFrameSize", json!({}));
        let preview = w.preview(0).unwrap();
        let rgba = image::load_from_memory(&preview).unwrap().to_rgba8();
        let first = if orientation >= 5 { (80, 15) } else { (20, 45) };
        let second = if orientation >= 5 {
            (80, 75)
        } else {
            (140, 45)
        };
        let blue_first = matches!(orientation, 2 | 3 | 7 | 8);
        for (point, blue) in [(first, blue_first), (second, !blue_first)] {
            let pixel = rgba.get_pixel(point.0, point.1);
            assert!(
                if blue {
                    pixel[2] > 240 && pixel[0] < 15
                } else {
                    pixel[0] > 240 && pixel[2] < 15
                },
                "orientation {orientation}: {pixel:?}"
            );
        }
        drop(w);
        assert_eq!(
            Workspace::open(&folder.0, None)
                .unwrap()
                .preview(0)
                .unwrap(),
            preview
        );
    }
}

#[test]
fn failed_oriented_photo_import_restores_owned_file_project_and_revision() {
    let folder = Folder::new();
    let mut w = create(&folder);
    let original = phone_jpeg(3);
    let path = folder.0.join("assets/phone.jpg");
    std::fs::write(&path, &original).unwrap();
    let before = w.inspect().unwrap();
    std::fs::rename(
        folder.0.join("project.fcproj"),
        folder.0.join("saved.fcproj"),
    )
    .unwrap();
    std::fs::create_dir(folder.0.join("project.fcproj")).unwrap();
    let revision = w.revision();
    assert!(w.import(revision, "phone.jpg").is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
    assert_eq!(std::fs::read(path).unwrap(), original);
    assert_eq!(folder.0.join("assets").read_dir().unwrap().count(), 1);
}

#[test]
fn fitted_media_and_portable_project_preserve_pixels_and_assets() {
    let folder = Folder::new();
    let mut w = create(&folder);
    let image = std::fs::File::create(folder.0.join("assets/small.png")).unwrap();
    let mut encoder = png::Encoder::new(image, 32, 16);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&vec![255; 32 * 16 * 4])
        .unwrap();
    let revision = w.revision();
    let item = w.import(revision, "small.png").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","frame":0}),
    );
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    edit(&mut w, "timeline.select", json!({"clips":[clip]}));
    let original = w.preview(0).unwrap();
    let fitted = edit(&mut w, "clip.scaleToFrameSize", json!({}));
    assert_eq!(
        fitted["sequence"]["video"][0]["items"][0]["scaleToFrame"],
        true
    );
    let preview = w.preview(0).unwrap();
    assert_ne!(original, preview);
    let mut reader = png::Decoder::new(std::io::Cursor::new(&preview))
        .read_info()
        .unwrap();
    let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
    reader.next_frame(&mut pixels).unwrap();
    assert_eq!(
        &pixels[(45 * 160 + 10) * 4..(45 * 160 + 10) * 4 + 3],
        &[255, 255, 255]
    );
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(w.preview(0).unwrap(), original);
    edit(&mut w, "edit.redo", json!({}));
    let archive = w.package().unwrap();
    // A project JSON without its referenced asset must never become a project.
    let missing = Folder::new();
    std::fs::create_dir_all(&missing.0).unwrap();
    let mut zip =
        zip::ZipWriter::new(std::fs::File::create(missing.0.join("incoming.zip")).unwrap());
    zip.start_file("project.fcproj", zip::write::SimpleFileOptions::default())
        .unwrap();
    std::io::Write::write_all(
        &mut zip,
        &std::fs::read(folder.0.join("project.fcproj")).unwrap(),
    )
    .unwrap();
    zip.finish().unwrap();
    let failure = match senko_videos::bundle::import(&missing.0) {
        Err(error) => error,
        Ok(_) => panic!("Missing media was accepted"),
    };
    assert!(failure.contains("missing"));
    assert!(!missing.0.join("project.fcproj").exists());
    let imported = Folder::new();
    std::fs::create_dir_all(&imported.0).unwrap();
    std::fs::copy(
        folder.0.join("exports").join(archive),
        imported.0.join("incoming.zip"),
    )
    .unwrap();
    let mut reopened = senko_videos::bundle::import(&imported.0).unwrap();
    assert_eq!(reopened.preview(0).unwrap(), preview);
    assert_eq!(
        reopened.inspect().unwrap()["sequence"]["video"][0]["items"][0]["scaleToFrame"],
        true
    );
    assert!(!imported.0.join("incoming.zip").exists());
    assert!(
        !imported
            .0
            .join("exports")
            .read_dir()
            .unwrap()
            .any(|e| e.unwrap().path().is_file())
    );
    let json = std::fs::read_to_string(imported.0.join("project.fcproj")).unwrap();
    assert!(json.contains("assets/small.png"));
    assert!(!json.contains(folder.0.to_str().unwrap()));
    drop(reopened);
    assert_eq!(
        Workspace::open(&imported.0, None)
            .unwrap()
            .preview(0)
            .unwrap(),
        preview
    );
}

#[test]
fn portable_import_rejects_paths_duplicates_missing_media_and_invalid_projects() {
    use std::io::Write;
    for names in [
        vec!["../escape"],
        vec!["/escape"],
        vec!["assets/../escape"],
        vec!["exports/movie.mp4"],
        vec!["assets/link/nested.png"],
        vec!["project.fcproj"],
        vec!["assets/only.png"],
    ] {
        let folder = Folder::new();
        std::fs::create_dir_all(&folder.0).unwrap();
        let mut zip =
            zip::ZipWriter::new(std::fs::File::create(folder.0.join("incoming.zip")).unwrap());
        for name in names {
            zip.start_file(name, zip::write::SimpleFileOptions::default())
                .unwrap();
            zip.write_all(b"invalid project or media").unwrap();
        }
        zip.finish().unwrap();
        assert!(senko_videos::bundle::import(&folder.0).is_err());
        assert!(!folder.0.join("project.fcproj").exists());
        assert!(!folder.0.join("assets").exists());
        assert!(!folder.0.join(".unpack").exists());
    }
    let folder = Folder::new();
    let mut w = create(&folder);
    let packed = w.package().unwrap();
    std::fs::copy(
        folder.0.join("exports").join(packed),
        folder.0.join("incoming.zip"),
    )
    .unwrap();
    let before = std::fs::read(folder.0.join("project.fcproj")).unwrap();
    assert!(senko_videos::bundle::import(&folder.0).is_err());
    assert_eq!(
        std::fs::read(folder.0.join("project.fcproj")).unwrap(),
        before
    );
    for mode in ["duplicate", "entries", "zip64", "checksum", "link"] {
        let target = Folder::new();
        std::fs::create_dir_all(&target.0).unwrap();
        let path = target.0.join("incoming.zip");
        let mut writer = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        writer
            .start_file("assets/a.png", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(b"fixture-a").unwrap();
        if mode == "link" {
            writer
                .add_symlink(
                    "assets/b.png",
                    "../../outside",
                    zip::write::SimpleFileOptions::default(),
                )
                .unwrap();
        } else {
            writer
                .start_file("assets/b.png", zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(b"fixture-b").unwrap();
        }
        writer.finish().unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        let end = bytes.len() - 22;
        match mode {
            "duplicate" => {
                let positions: Vec<_> = bytes
                    .windows(12)
                    .enumerate()
                    .filter_map(|(i, b)| (b == b"assets/b.png").then_some(i))
                    .collect();
                for i in positions {
                    bytes[i..i + 12].copy_from_slice(b"assets/a.png");
                }
            }
            "entries" => {
                bytes[end + 8..end + 12].fill(255);
            }
            "zip64" => {
                bytes[end - 20..end - 16].copy_from_slice(b"PK\x06\x07");
            }
            "checksum" => {
                let i = bytes.windows(9).position(|b| b == b"fixture-a").unwrap();
                bytes[i] ^= 1;
            }
            _ => {}
        }
        std::fs::write(&path, bytes).unwrap();
        assert!(senko_videos::bundle::import(&target.0).is_err(), "{mode}");
        assert!(!target.0.join("assets").exists());
        assert!(!target.0.join(".unpack").exists());
    }
}

/// A project just made has nothing to undo: making it and its sequence are not edits.
#[test]
fn a_new_project_has_nothing_to_undo() {
    let folder = Folder::new();
    let mut w = create(&folder);
    let made = w.inspect().unwrap();
    assert_eq!(made["canUndo"], false);
    assert_eq!(made["canRedo"], false);
    assert_eq!(made["history"]["past"], json!([]));
    assert!(
        made["sequence"]["video"].is_array(),
        "the sequence is there"
    );
    let edited = edit(&mut w, "project.rename", json!({"name":"Renamed"}));
    assert_eq!(edited["canUndo"], true);
    let undone = edit(&mut w, "edit.undo", json!({}));
    assert_eq!(undone["canUndo"], false);
    assert!(
        undone["sequence"]["video"].is_array(),
        "undo stops at the new project"
    );
}

#[test]
fn an_export_is_named_after_the_project() {
    use senko_videos::workspace::export_stem;
    assert_eq!(export_stem("Summer trip"), "Summer trip");
    assert_eq!(export_stem("  a/b\\c: d?  "), "a b c d");
    assert_eq!(export_stem("..hidden.."), "hidden");
    assert_eq!(export_stem("Año nuevo 🎆"), "Año nuevo 🎆");
    assert_eq!(export_stem("line\nbreak\ttab"), "line break tab");
    assert_eq!(export_stem(" /:. "), "video");
    assert_eq!(export_stem(&"x".repeat(200)).chars().count(), 80);

    let folder = Folder::new();
    let mut w = create(&folder);
    matte(&mut w);
    edit(&mut w, "project.rename", json!({"name":"Summer: trip/1"}));
    let result = w.export(&json!({"format":"gif","audio":false})).unwrap();
    assert_eq!(result["file"], "Summer trip 1.gif");
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while w.jobs().as_array().unwrap().last().unwrap()["finished"] != true {
        assert!(std::time::Instant::now() < deadline, "export stalled");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(folder.0.join("exports/Summer trip 1.gif").exists());
}

/// A sequence that ends inside a frame exports the whole frames the editor counts.
#[test]
fn an_export_ends_on_a_whole_frame() {
    use senko_videos::workspace::whole_frame_range;
    let frame = 10_584_000_000;
    assert_eq!(whole_frame_range(194 * frame, frame, None, None), None);
    assert_eq!(
        whole_frame_range(194 * frame + frame * 3 / 8, frame, None, None),
        Some((0, 194 * frame))
    );
    assert_eq!(
        whole_frame_range(194 * frame + 1, frame, Some(24 * frame), None),
        Some((24 * frame, 194 * frame))
    );
    assert_eq!(
        whole_frame_range(194 * frame + 1, frame, None, Some(100 * frame)),
        None,
        "an Out mark sets the end"
    );
    assert_eq!(whole_frame_range(frame / 2, frame, None, None), None);
    assert_eq!(whole_frame_range(frame + 1, 0, None, None), None);
}

#[test]
fn every_offered_video_export_decodes_with_an_independent_reader() {
    let folder = Folder::new();
    let mut w = create(&folder);
    let item = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#af451f","seconds":0.125}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"V1","frame":0,"audio":false}),
    );
    for (format, codec) in [
        ("prores", "prores"),
        ("mjpeg", "mjpeg"),
        ("dnxhr", "dnxhd"),
        ("gif", "gif"),
    ] {
        let result = w.export(&json!({"format":format,"audio":false})).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        loop {
            let jobs = w.jobs();
            if jobs.as_array().unwrap().last().unwrap()["finished"] == true {
                assert!(
                    jobs.as_array().unwrap().last().unwrap()["result"]["error"].is_null(),
                    "{format}: {jobs}"
                );
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "{format} export stalled"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let file = folder
            .0
            .join("exports")
            .join(result["file"].as_str().unwrap());
        assert!(file.metadata().unwrap().len() > 100);
        if let Ok(probe) = std::env::var("SENKO_FFPROBE") {
            let output = std::process::Command::new(probe)
                .args(["-v", "error", "-show_streams", "-of", "json"])
                .arg(&file)
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{format}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            let stream: Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(stream["streams"][0]["codec_name"], codec);
            assert_eq!(stream["streams"][0]["width"], 160);
            assert_eq!(stream["streams"][0]["height"], 90);
        }
        if let Ok(ffmpeg) = std::env::var("SENKO_FFMPEG") {
            let output = std::process::Command::new(ffmpeg)
                .args(["-v", "error", "-i"])
                .arg(&file)
                .args([
                    "-frames:v",
                    "1",
                    "-f",
                    "rawvideo",
                    "-pix_fmt",
                    "rgba",
                    "pipe:1",
                ])
                .output()
                .unwrap();
            assert!(
                output.status.success(),
                "{format}: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            assert_eq!(output.stdout.len(), 160 * 90 * 4);
            let pixel = (45 * 160 + 80) * 4;
            for (actual, expected) in output.stdout[pixel..pixel + 3].iter().zip([175u8, 69, 31]) {
                assert!(
                    actual.abs_diff(expected) < 25,
                    "{format} decoded colour mismatch: {}",
                    actual
                );
            }
        }
    }
}

#[test]
fn edits_reopen_and_export_through_shared_engine() {
    let folder = Folder::new();
    let mut w = create(&folder);
    matte(&mut w);
    let before = w.inspect().unwrap()["sequence"].clone();
    edit(
        &mut w,
        "sequence.addEdit",
        json!({"time":254_016_000_000i64}),
    );
    assert_eq!(
        w.inspect().unwrap()["sequence"]["video"][0]["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(w.inspect().unwrap()["sequence"], before);
    edit(&mut w, "edit.redo", json!({}));
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][1]["clip"].clone();
    edit(
        &mut w,
        "timeline.trim",
        json!({"clip":clip,"edge":"out","deltaFrames":-6}),
    );
    let mut expected = w.inspect().unwrap()["sequence"].clone();
    // FilmCraft persists the sequence and playhead, while selection is transient.
    expected["selection"] = json!([]);
    let preview = w.preview(0).unwrap();
    assert!(preview.starts_with(b"\x89PNG\r\n\x1a\n"));
    drop(w);
    let mut w = Workspace::open(&folder.0, None).unwrap();
    assert_eq!(w.inspect().unwrap()["sequence"], expected);
    assert_eq!(w.preview(0).unwrap(), preview);
    let result = w.export(&json!({"format":"h264","audio":true})).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let jobs = w.jobs();
        if jobs[0]["finished"] == true {
            assert!(jobs[0]["result"]["error"].is_null(), "{jobs}");
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    let file = folder
        .0
        .join("exports")
        .join(result["file"].as_str().unwrap());
    assert!(file.metadata().unwrap().len() > 100);
    if let Ok(probe) = std::env::var("SENKO_FFPROBE") {
        let output = std::process::Command::new(probe)
            .args(["-v", "error", "-show_streams", "-of", "json"])
            .arg(&file)
            .output()
            .unwrap();
        assert!(output.status.success());
        let data: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(data["streams"][0]["codec_name"], "h264");
        assert_eq!(data["streams"][0]["width"], 160);
        assert_eq!(data["streams"][0]["height"], 90);
    }
    // Import the independently readable container and relocate the whole project.
    std::fs::copy(file, folder.0.join("assets/clip.mp4")).unwrap();
    let revision = w.revision();
    let imported = w.import(revision, "clip.mp4").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":imported,"track":"V1","frame":48,"audio":false}),
    );
    let imported_preview = w.preview(48).unwrap();
    let mut reader = png::Decoder::new(std::io::Cursor::new(&imported_preview))
        .read_info()
        .unwrap();
    let mut rgba = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut rgba).unwrap();
    let pixel = ((info.height / 2 * info.width + info.width / 2) * 4) as usize;
    for (actual, expected) in rgba[pixel..pixel + 3].iter().zip([175u8, 69, 31]) {
        assert!(
            actual.abs_diff(expected) < 15,
            "Imported frame is not the exported copper matte."
        );
    }
    drop(w);
    let serialized = std::fs::read_to_string(folder.0.join("project.fcproj")).unwrap();
    assert!(!serialized.contains(folder.0.to_str().unwrap()));
    assert!(serialized.contains("assets/clip.mp4"));
    let moved = Folder::new();
    std::fs::rename(&folder.0, &moved.0).unwrap();
    let mut reopened = Workspace::open(&moved.0, None).unwrap();
    assert!(!reopened.inspect().unwrap()["project"].is_null());
    assert_eq!(reopened.preview(48).unwrap(), imported_preview);
}

#[test]
fn titles_effects_keyframes_and_imported_audio_use_real_project_state() {
    let folder = Folder::new();
    let mut w = create(&folder);
    matte(&mut w);
    let clip = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    edit(
        &mut w,
        "effects.apply",
        json!({"clips":[clip],"effect":"gaussian_blur"}),
    );
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clip,"effect":"gaussian_blur","param":"blurriness","value":8}),
    );
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clip,"effect":"opacity","param":"opacity","value":30,"keyframe":true,"time":0}),
    );
    edit(
        &mut w,
        "effects.setParam",
        json!({"clip":clip,"effect":"opacity","param":"opacity","value":100,"keyframe":true,"time":254_016_000_000i64}),
    );
    edit(
        &mut w,
        "graphics.newText",
        json!({"text":"Senko","size":18,"seconds":2,"position":[80,45]}),
    );
    assert!(!w.preview(12).unwrap().is_empty());
    let mut bytes = Vec::new();
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&16036u32.to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&8000u32.to_le_bytes());
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    bytes.extend_from_slice(&2u16.to_le_bytes());
    bytes.extend_from_slice(&16u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&16000u32.to_le_bytes());
    for i in 0..8000 {
        let sample = (8000.0 * (i as f64 * 440.0 / 8000.0 * std::f64::consts::TAU).sin()) as i16;
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    std::fs::write(folder.0.join("assets/tone.wav"), bytes).unwrap();
    let revision = w.revision();
    let item = w.import(revision, "tone.wav").unwrap()["output"]["items"][0].clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":item,"track":"A1","time":0,"audio":true,"video":false}),
    );
    let audio = w.inspect().unwrap()["sequence"]["audio"][0]["items"][0]["clip"].clone();
    edit(&mut w, "timeline.select", json!({"clips":[audio]}));
    edit(
        &mut w,
        "clip.audioGain",
        json!({"clips":[audio],"mode":"set","db":-6}),
    );
    assert_eq!(
        w.inspect().unwrap()["sequence"]["audio"][0]["items"][0]["gainDb"].as_f64(),
        Some(-6.0)
    );
    let exported = w.export(&json!({"format":"wav","audio":true})).unwrap();
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    while w.jobs()[0]["finished"] != true {
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(w.jobs()[0]["result"]["error"].is_null());
    let file = folder
        .0
        .join("exports")
        .join(exported["file"].as_str().unwrap());
    assert!(file.metadata().unwrap().len() > 1000);
    if let Ok(probe) = std::env::var("SENKO_FFPROBE") {
        let output = std::process::Command::new(probe)
            .args(["-v", "error", "-show_streams", "-of", "json"])
            .arg(file)
            .output()
            .unwrap();
        assert!(output.status.success());
        let value: Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(value["streams"][0]["sample_rate"], "48000");
    }
}

#[test]
fn failures_preserve_project_revision_and_save() {
    let folder = Folder::new();
    let mut w = create(&folder);
    matte(&mut w);
    let revision = w.revision();
    let before = w.inspect().unwrap();
    let saved = std::fs::read(folder.0.join("project.fcproj")).unwrap();
    assert!(w.execute(revision - 1, "edit.undo", json!({})).is_err());
    assert!(
        w.execute(
            revision,
            "file.newSequence",
            json!({"width":8192,"height":8192,"fps":30})
        )
        .is_err()
    );
    assert!(
        w.execute(
            revision,
            "graphics.newFromFile",
            json!({"path":"/etc/passwd"})
        )
        .is_err()
    );
    assert!(w.import(revision, "../outside.mp4").is_err());
    assert!(w.export(&json!([])).is_err());
    assert!(w.preview(i64::MAX).unwrap().starts_with(b"\x89PNG"));
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
    assert_eq!(
        std::fs::read(folder.0.join("project.fcproj")).unwrap(),
        saved
    );
    assert!(!supported("sequence.deleteRenderFiles"));
    assert!(!supported("essentialSound.savePreset"));
}

#[test]
fn native_project_presets_set_dimensions_rate_and_survive_reopen() {
    for (preset, width, height) in [
        ("landscape", 1920, 1080),
        ("portrait", 1080, 1920),
        ("square", 1080, 1080),
    ] {
        let folder = Folder::new();
        let mut w = Workspace::open(
            &folder.0,
            Some(&json!({"name":"Native preset","preset":preset,"fps":24,"video":3,"audio":3})),
        )
        .unwrap();
        let settings = w.inspect().unwrap()["sequence"]["settings"].clone();
        assert_eq!(settings["width"], width);
        assert_eq!(settings["height"], height);
        assert_eq!(settings["frame_rate"], json!({"num":24,"den":1}));
        assert!(w.preview(0).unwrap().starts_with(b"\x89PNG\r\n\x1a\n"));
        drop(w);
        let mut reopened = Workspace::open(&folder.0, None).unwrap();
        assert_eq!(
            reopened.inspect().unwrap()["sequence"]["settings"],
            settings
        );
    }
    let folder = Folder::new();
    assert!(Workspace::open(&folder.0, Some(&json!({"preset":"unknown"}))).is_err());
    assert!(!folder.0.join("project.fcproj").exists());
    assert!(Workspace::open(&folder.0, Some(&json!({"preset":7}))).is_err());
    let mut w = Workspace::open(&folder.0, Some(&json!({"preset":"square","width":1920}))).unwrap();
    assert_eq!(w.inspect().unwrap()["sequence"]["settings"]["width"], 1080);
    assert_eq!(
        w.inspect().unwrap()["sequence"]["settings"]["frame_rate"],
        json!({"num":30,"den":1})
    );
}

#[test]
fn frame_based_move_trim_copy_and_history_preserve_real_tracks() {
    let folder = Folder::new();
    let mut w = Workspace::open(
        &folder.0,
        Some(
            &json!({"name":"Timing controls","width":160,"height":90,"fps":24,"video":3,"audio":1}),
        ),
    )
    .unwrap();
    matte(&mut w);
    let sequence = w.inspect().unwrap()["sequence"].clone();
    let clip = sequence["video"][0]["items"][0]["clip"].clone();
    let target = sequence["video"][1]["id"].clone();
    edit(&mut w, "timeline.select", json!({"clips":[clip]}));
    edit(
        &mut w,
        "timeline.move",
        json!({"moves":[{"clip":clip,"track":target,"time":12 * (254_016_000_000i64 / 24)}],"insert":false,"copy":false,"linked":true}),
    );
    let moved = w.inspect().unwrap()["sequence"].clone();
    assert_eq!(moved["video"][0]["items"], json!([]));
    assert_eq!(moved["video"][1]["items"][0]["startFrame"], 12);
    assert_eq!(moved["selection"], json!([clip]));
    edit(
        &mut w,
        "timeline.trim",
        json!({"clip":clip,"edge":"out","mode":"regular","deltaFrames":-6}),
    );
    assert_eq!(
        w.inspect().unwrap()["sequence"]["video"][1]["items"][0]["durationFrames"],
        42
    );
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(
        w.inspect().unwrap()["sequence"]["video"][1]["items"][0]["durationFrames"],
        48
    );
    let copy_track = moved["video"][2]["id"].clone();
    let copied = edit(&mut w, "timeline.move", json!({"moves":[{"clip":clip,"track":copy_track,"time":48 * (254_016_000_000i64 / 24)}],"insert":false,"copy":true,"linked":true}))["output"]["copied"][0].clone();
    assert_ne!(copied, clip);
    assert_eq!(
        w.inspect().unwrap()["sequence"]["selection"],
        json!([copied])
    );
    edit(&mut w, "edit.undo", json!({}));
    assert_eq!(
        w.inspect().unwrap()["sequence"]["video"][2]["items"],
        json!([])
    );
    edit(&mut w, "edit.redo", json!({}));
    drop(w);
    let mut reopened = Workspace::open(&folder.0, None).unwrap();
    let sequence = reopened.inspect().unwrap()["sequence"].clone();
    assert_eq!(sequence["video"][1]["items"][0]["clip"], clip);
    assert_eq!(sequence["video"][1]["items"][0]["startFrame"], 12);
    assert_eq!(sequence["video"][2]["items"][0]["clip"], copied);
    assert_eq!(sequence["video"][2]["items"][0]["startFrame"], 48);
    assert_eq!(sequence["video"][2]["items"][0]["durationFrames"], 48);
}

#[test]
fn field_metadata_retains_nested_objects_and_types() {
    let fields = fields::parse(
        r#"{"moves":[{"clip":id,"track":id,"time":ticks}],"optional":bool?,"mode":"regular|ripple"}"#,
    );
    assert_eq!(fields[0]["children"][0]["children"][2]["name"], "time");
    assert_eq!(fields[0]["children"][0]["children"][2]["kind"], "time");
    assert_eq!(fields[1]["optional"], true);
    assert_eq!(fields[2]["choices"], json!(["regular", "ripple"]));
}

#[test]
fn field_metadata_distinguishes_colors_nested_defaults_and_alternative_time_keys() {
    let fields = fields::parse(
        r##"{"color":"#rrggbb","caption":"#rrggbb[aa]"?,"settings":{"size":f32=24,"enabled":bool?},"delta":ticks|"deltaFrames":i64,"mode":"regular"|"ripple","opacity":0..1? (fraction),"track":id|"V2"}"##,
    );
    assert_eq!(fields[0]["kind"], "color");
    assert_eq!(fields[1]["optional"], true);
    assert_eq!(fields[2]["kind"], "object");
    assert_eq!(fields[2]["optional"], false);
    assert_eq!(fields[2]["children"][0]["default"], 24);
    assert_eq!(fields[2]["children"][1]["optional"], true);
    assert_eq!(fields[3]["kind"], "time");
    assert_eq!(fields[4]["choices"], json!(["regular", "ripple"]));
    assert_eq!(fields[5]["optional"], true);
    assert_eq!(fields[6]["kind"], "value");
}

#[test]
fn field_metadata_handles_open_array_documentation_and_full_catalogue() {
    assert_eq!(fields::parse(r#"{"items":[id, ...}"#)[0]["kind"], "array");
    let folder = Folder::new();
    let w = create(&folder);
    let commands = w.commands();
    let matte = commands
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "file.newColorMatte")
        .unwrap();
    assert_eq!(matte["fields"][0]["default"], "#AF451F");
    assert_eq!(matte["fields"][1]["default"], 5.0);
    assert!(commands.as_array().unwrap().len() > 600);
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .all(|c| c["fields"].is_array())
    );
}

fn ffi(action: u32, handle: u64, revision: u64, input: Value) -> (u32, u64, u64, Vec<u8>) {
    let bytes = serde_json::to_vec(&input).unwrap();
    // SAFETY: input allocation lives through the call. Output is copied before release.
    let reply = unsafe { sv_call(action, handle, revision, bytes.as_ptr(), bytes.len()) };
    let output = if reply.len == 0 {
        Vec::new()
    } else {
        unsafe { std::slice::from_raw_parts(reply.data, reply.len).to_vec() }
    };
    if reply.buffer != 0 {
        let release = unsafe { sv_call(11, reply.buffer, 0, std::ptr::null(), 0) };
        assert_eq!(release.status, 0);
    }
    (reply.status, reply.session, reply.revision, output)
}

#[test]
fn abi_handles_buffers_errors_and_duplicate_windows() {
    let folder = Folder::new();
    let (status, handle, revision, _) = ffi(
        1,
        0,
        0,
        json!({"root":folder.0,"params":{"width":160,"height":90,"fps":24}}),
    );
    assert_eq!(status, 0);
    assert_eq!(ffi(2, 0, 0, json!({"root":folder.0})).0, 1);
    for _ in 0..80 {
        assert_eq!(ffi(3, handle, revision, json!({})).0, 0);
        assert_eq!(ffi(5, handle, revision, json!({"id":"file.open"})).0, 1);
    }
    assert_eq!(ffi(10, handle, revision, json!({})).0, 0);
    assert_eq!(ffi(3, handle, revision, json!({})).0, 1);
    let (status, handle, revision, _) = ffi(2, 0, 0, json!({"root":folder.0}));
    assert_eq!(status, 0);
    assert_eq!(ffi(10, handle, revision, json!({})).0, 0);
    // SAFETY: null with a nonzero size is rejected before a slice is constructed.
    assert_eq!(unsafe { sv_call(3, 0, 0, std::ptr::null(), 1) }.status, 1);
}

#[test]
fn timeline_transition_chip_commands_are_one_step_each() {
    let folder = Folder::new();
    let mut w = create(&folder);
    matte(&mut w);
    let second = edit(
        &mut w,
        "file.newColorMatte",
        json!({"color":"#1f45af","seconds":2}),
    )["output"]["item"]
        .clone();
    edit(
        &mut w,
        "timeline.place",
        json!({"item":second,"track":"V1","time":508_032_000_000i64,"audio":false}),
    );
    let first = w.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    // The "+" chip on the first clip's Out edge: the default transition, centred on the cut.
    let applied = edit(
        &mut w,
        "sequence.applyVideoTransition",
        json!({"clip":first,"edge":"out"}),
    );
    let chips = applied["sequence"]["video"][0]["transitions"].clone();
    assert_eq!(chips.as_array().unwrap().len(), 1, "{chips:#}");
    let id = chips[0]["id"].clone();
    // The duration slider: frames, one step.
    let set = edit(
        &mut w,
        "sequence.setTransition",
        json!({"transition":id,"frames":12}),
    );
    assert_eq!(
        set["sequence"]["video"][0]["transitions"][0]["duration"],
        12 * 10_584_000_000i64
    );
    // A type tap: setTransition can't change the effect, so the edge is re-applied with the type and the current
    // length; the old transition is replaced in that one step.
    let effect = chips[0]["effect"].as_str().unwrap().to_string();
    let other = w.inspect().unwrap()["effects"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["kind"] == "VideoTransition")
        .map(|e| e["id"].as_str().unwrap().to_string())
        .find(|e| *e != effect)
        .unwrap();
    let swapped = edit(
        &mut w,
        "sequence.applyVideoTransition",
        json!({"clip":first,"edge":"out","effect":other,"frames":12}),
    );
    let after = swapped["sequence"]["video"][0]["transitions"].clone();
    assert_eq!(after.as_array().unwrap().len(), 1, "{after:#}");
    assert_eq!(after[0]["effect"], json!(other));
    assert_eq!(after[0]["duration"], 12 * 10_584_000_000i64);
    let undone = edit(&mut w, "edit.undo", json!({}));
    assert_eq!(
        undone["sequence"]["video"][0]["transitions"][0]["effect"],
        json!(effect)
    );
    assert_eq!(undone["sequence"]["video"][0]["transitions"][0]["id"], id);
    // Remove: one step.
    let removed = edit(
        &mut w,
        "sequence.removeTransition",
        json!({"transitions":[id]}),
    );
    assert!(
        removed["sequence"]["video"][0]["transitions"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let back = edit(&mut w, "edit.undo", json!({}));
    assert_eq!(
        back["sequence"]["video"][0]["transitions"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
