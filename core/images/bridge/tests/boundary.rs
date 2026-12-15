use senko_images_bridge::si_call;

#[test]
fn contents_inspection_is_readonly_and_rejects_invalid_paths_at_the_abi() {
    // SAFETY: every input slice and returned allocation stays live until its
    // call/read ends. Every nonempty result buffer is released exactly once.
    unsafe {
        let create = br#"{"width":2,"height":1}"#;
        let opened = si_call(9, 0, 0, create.as_ptr(), create.len());
        assert_eq!(opened.status, 0);
        let id = opened.session;
        let command = br#"{"id":"layer.smartObjects.convertToSmartObject","params":{}}"#;
        let converted = si_call(13, id, 1, command.as_ptr(), command.len());
        assert_eq!(converted.status, 0);
        assert_eq!(
            si_call(8, converted.buffer, 0, std::ptr::null(), 0).status,
            0
        );
        let paths = b"[[0]]";
        let inspected = si_call(21, id, 0, paths.as_ptr(), paths.len());
        assert_eq!(inspected.status, 0);
        assert_eq!(inspected.revision, 2);
        let document: serde_json::Value =
            serde_json::from_slice(std::slice::from_raw_parts(inspected.data, inspected.len))
                .unwrap();
        assert_eq!(document["readOnlyContentsInspection"], true);
        assert_eq!(document["layers"][0]["layerPath"], serde_json::json!([0]));
        assert_eq!(
            si_call(8, inspected.buffer, 0, std::ptr::null(), 0).status,
            0
        );
        for paths in [b"[]".as_slice(), b"[[-1]]", b"[[999]]", b"null"] {
            let invalid = si_call(21, id, 0, paths.as_ptr(), paths.len());
            assert_eq!(invalid.status, 1);
            assert_eq!(si_call(8, invalid.buffer, 0, std::ptr::null(), 0).status, 0);
        }
        assert_eq!(
            si_call(21, id, 0, std::ptr::null(), (1 << 20) + 1).status,
            1
        );
        let project = si_call(22, id, 0, std::ptr::null(), 0);
        assert_eq!(project.status, 0);
        assert_eq!(
            (project.width, project.height, project.len, project.revision),
            (2, 1, 8, 2)
        );
        assert_eq!(si_call(8, project.buffer, 0, std::ptr::null(), 0).status, 0);
        assert_eq!(si_call(22, id, 0, paths.as_ptr(), paths.len()).status, 1);
        let root = si_call(11, id, 0, std::ptr::null(), 0);
        assert_eq!(root.status, 0);
        assert_eq!(root.revision, 2);
        let document: serde_json::Value =
            serde_json::from_slice(std::slice::from_raw_parts(root.data, root.len)).unwrap();
        assert_eq!(document["layers"][0]["kind"], "Smart Object");
        assert_eq!(si_call(8, root.buffer, 0, std::ptr::null(), 0).status, 0);
        assert_eq!(si_call(7, id, 0, std::ptr::null(), 0).status, 0);
    }
}
#[test]
fn null_and_lengths_and_release_are_checked() {
    // SAFETY: null and invalid lengths are rejected before accessing memory.
    unsafe {
        let error = si_call(1, 0, 0, std::ptr::null(), 0);
        assert_eq!(error.status, 1);
        assert_ne!(error.buffer, 0);
        assert_eq!(si_call(8, error.buffer, 0, std::ptr::null(), 0).status, 0);
        assert_eq!(si_call(1, 0, 0, std::ptr::null(), 1).status, 1);
        assert_eq!(si_call(1, 0, 0, std::ptr::null(), usize::MAX).status, 1);
        assert_eq!(si_call(8, 0, 0, std::ptr::null(), 0).status, 2);
    }
}

#[test]
fn concurrent_same_revision_has_one_winner() {
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&[255, 0, 0, 255])
        .unwrap();
    // SAFETY: PNG and command allocations remain live during each call; all
    // output buffers are released only after their callers finish reading.
    unsafe {
        let opened = si_call(1, 0, 0, png.as_ptr(), png.len());
        assert_eq!(opened.status, 0);
        let id = opened.session;
        let jobs: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(move || {
                    let command = br#"{"op":"invert"}"#;
                    let result = si_call(3, id, 1, command.as_ptr(), command.len());
                    if result.buffer != 0 {
                        assert_eq!(si_call(8, result.buffer, 0, std::ptr::null(), 0).status, 0);
                    }
                    result.status
                })
            })
            .collect();
        let mut statuses: Vec<_> = jobs.into_iter().map(|j| j.join().unwrap()).collect();
        statuses.sort();
        assert_eq!(statuses, [0, 3, 3, 3]);
        assert_eq!(si_call(7, id, 0, std::ptr::null(), 0).status, 0);
    }
}

#[test]
fn stage_preview_action_returns_a_buffer_and_keeps_revision() {
    // SAFETY: every input slice and returned allocation stays live until its
    // call/read ends. Every nonempty result buffer is released exactly once.
    unsafe {
        let create = br#"{"width":4,"height":3,"background":"transparent"}"#;
        let opened = si_call(9, 0, 0, create.as_ptr(), create.len());
        assert_eq!(opened.status, 0);
        let id = opened.session;
        let live = si_call(4, id, 0, std::ptr::null(), 0);
        assert_eq!(live.status, 0);
        let before = std::slice::from_raw_parts(live.data, live.len).to_vec();
        assert_eq!(si_call(8, live.buffer, 0, std::ptr::null(), 0).status, 0);
        let steps = br##"[{"id":"edit.fill","params":{"color":"#ff0000"}}]"##;
        let staged = si_call(23, id, 1, steps.as_ptr(), steps.len());
        assert_eq!(staged.status, 0);
        assert_eq!(
            (staged.width, staged.height, staged.len, staged.revision),
            (4, 3, 48, 1)
        );
        let pixels = std::slice::from_raw_parts(staged.data, staged.len);
        assert_eq!(&pixels[..4], &[255, 0, 0, 255]);
        assert_ne!(pixels, before.as_slice());
        assert_eq!(si_call(8, staged.buffer, 0, std::ptr::null(), 0).status, 0);
        let live = si_call(4, id, 0, std::ptr::null(), 0);
        assert_eq!((live.status, live.revision), (0, 1));
        assert_eq!(std::slice::from_raw_parts(live.data, live.len), before);
        assert_eq!(si_call(8, live.buffer, 0, std::ptr::null(), 0).status, 0);
        let stale = si_call(23, id, 2, steps.as_ptr(), steps.len());
        assert_eq!(stale.status, 3);
        assert_eq!(si_call(8, stale.buffer, 0, std::ptr::null(), 0).status, 0);
        assert_eq!(
            si_call(23, id, 1, std::ptr::null(), (1 << 20) + 1).status,
            1
        );
        assert_eq!(si_call(7, id, 0, std::ptr::null(), 0).status, 0);
    }
}

#[test]
fn layer_thumbnail_is_read_only_and_bounded() {
    // SAFETY: every input slice and returned allocation stays live until its
    // call/read ends. Every nonempty result buffer is released exactly once.
    unsafe {
        let create = br#"{"width":400,"height":300,"background":"white"}"#;
        let opened = si_call(9, 0, 0, create.as_ptr(), create.len());
        assert_eq!(opened.status, 0);
        let id = opened.session;
        let inspected = si_call(11, id, 0, std::ptr::null(), 0);
        assert_eq!(inspected.status, 0);
        let before = std::slice::from_raw_parts(inspected.data, inspected.len).to_vec();
        assert_eq!(
            si_call(8, inspected.buffer, 0, std::ptr::null(), 0).status,
            0
        );
        let document: serde_json::Value = serde_json::from_slice(&before).unwrap();
        let layer = document["layers"][0]["id"].as_u64().unwrap();
        let input = format!(r#"{{"layer":{layer},"size":64}}"#);
        let thumb = si_call(24, id, 0, input.as_ptr(), input.len());
        assert_eq!(thumb.status, 0);
        assert_eq!(
            (thumb.width, thumb.height, thumb.len, thumb.revision),
            (64, 48, 64 * 48 * 4, 1)
        );
        assert_eq!(
            &std::slice::from_raw_parts(thumb.data, thumb.len)[..4],
            &[255, 255, 255, 255]
        );
        assert_eq!(si_call(8, thumb.buffer, 0, std::ptr::null(), 0).status, 0);
        for bad in [
            format!(r#"{{"layer":{layer},"size":0}}"#),
            format!(r#"{{"layer":{layer},"size":1000}}"#),
            format!(r#"{{"layer":{layer}}}"#),
            r#"{"layer":999999,"size":64}"#.to_string(),
            "null".to_string(),
        ] {
            let invalid = si_call(24, id, 0, bad.as_ptr(), bad.len());
            assert_eq!(invalid.status, 1, "{bad}");
            assert_eq!(si_call(8, invalid.buffer, 0, std::ptr::null(), 0).status, 0);
        }
        assert_eq!(si_call(24, id, 0, std::ptr::null(), 0).status, 1);
        assert_eq!(si_call(24, id, 0, std::ptr::null(), 257).status, 1);
        let after = si_call(11, id, 0, std::ptr::null(), 0);
        assert_eq!((after.status, after.revision), (0, 1));
        assert_eq!(std::slice::from_raw_parts(after.data, after.len), before);
        assert_eq!(si_call(8, after.buffer, 0, std::ptr::null(), 0).status, 0);
        assert_eq!(si_call(7, id, 0, std::ptr::null(), 0).status, 0);
    }
}

#[test]
fn layer_preview_and_labelled_commit_round_trip() {
    // SAFETY: every input slice and returned allocation stays live until its
    // call/read ends. Every nonempty result buffer is released exactly once.
    unsafe {
        let create = br#"{"width":4,"height":2,"background":"white"}"#;
        let opened = si_call(9, 0, 0, create.as_ptr(), create.len());
        assert_eq!(opened.status, 0);
        let id = opened.session;
        let inspected = si_call(11, id, 0, std::ptr::null(), 0);
        assert_eq!(inspected.status, 0);
        let document: serde_json::Value =
            serde_json::from_slice(std::slice::from_raw_parts(inspected.data, inspected.len))
                .unwrap();
        assert_eq!(
            si_call(8, inspected.buffer, 0, std::ptr::null(), 0).status,
            0
        );
        let layer = document["layers"][0]["id"].as_u64().unwrap();
        let input = format!(
            r#"{{"layer":{layer},"size":4,"steps":[{{"id":"image.adjustments.invert","params":{{}}}}]}}"#
        );
        let preview = si_call(25, id, 0, input.as_ptr(), input.len());
        assert_eq!(preview.status, 0);
        assert_eq!(
            (preview.width, preview.height, preview.len, preview.revision),
            (4, 2, 4 * 2 * 4, 1)
        );
        assert_eq!(
            &std::slice::from_raw_parts(preview.data, preview.len)[..4],
            &[0, 0, 0, 255]
        );
        assert_eq!(si_call(8, preview.buffer, 0, std::ptr::null(), 0).status, 0);
        for bad in [
            format!(r#"{{"layer":{layer},"size":4,"steps":[],"extra":1}}"#),
            format!(r#"{{"layer":{layer},"size":4}}"#),
            format!(r#"{{"layer":{layer},"size":0,"steps":[]}}"#),
        ] {
            let invalid = si_call(25, id, 0, bad.as_ptr(), bad.len());
            assert_eq!(invalid.status, 1, "{bad}");
            assert_eq!(si_call(8, invalid.buffer, 0, std::ptr::null(), 0).status, 0);
        }
        let live = si_call(4, id, 0, std::ptr::null(), 0);
        assert_eq!((live.status, live.revision), (0, 1));
        assert_eq!(
            &std::slice::from_raw_parts(live.data, live.len)[..4],
            &[255, 255, 255, 255]
        );
        assert_eq!(si_call(8, live.buffer, 0, std::ptr::null(), 0).status, 0);

        let commit =
            br#"{"label":"Adjust","steps":[{"id":"image.adjustments.invert","params":{}}]}"#;
        let committed = si_call(26, id, 1, commit.as_ptr(), commit.len());
        assert_eq!((committed.status, committed.revision), (0, 2));
        let output: serde_json::Value =
            serde_json::from_slice(std::slice::from_raw_parts(committed.data, committed.len))
                .unwrap();
        assert_eq!(output["revision"], 2);
        assert_eq!(output["undoLabel"], "Adjust");
        assert_eq!(output["results"].as_array().unwrap().len(), 1);
        assert_eq!(
            si_call(8, committed.buffer, 0, std::ptr::null(), 0).status,
            0
        );
        let live = si_call(4, id, 0, std::ptr::null(), 0);
        assert_eq!((live.status, live.revision), (0, 2));
        assert_eq!(
            &std::slice::from_raw_parts(live.data, live.len)[..4],
            &[0, 0, 0, 255]
        );
        assert_eq!(si_call(8, live.buffer, 0, std::ptr::null(), 0).status, 0);
        let stale = si_call(26, id, 1, commit.as_ptr(), commit.len());
        assert_eq!(stale.status, 3);
        assert_eq!(si_call(8, stale.buffer, 0, std::ptr::null(), 0).status, 0);
        for bad in [
            br#"{"label":"Adjust","steps":[],"extra":1}"#.as_slice(),
            br#"{"label":"Senko Edit","steps":[{"id":"image.adjustments.invert"}]}"#,
            br#"{"steps":[{"id":"image.adjustments.invert"}]}"#,
        ] {
            let invalid = si_call(26, id, 2, bad.as_ptr(), bad.len());
            assert_eq!(invalid.status, 1);
            assert_eq!(si_call(8, invalid.buffer, 0, std::ptr::null(), 0).status, 0);
        }
        assert_eq!(si_call(27, id, 2, std::ptr::null(), 0).status, 1);
        assert_eq!(
            si_call(25, id, 0, std::ptr::null(), (1 << 20) + 1).status,
            1
        );
        assert_eq!(si_call(7, id, 0, std::ptr::null(), 0).status, 0);
    }
}
