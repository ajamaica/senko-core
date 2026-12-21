use senko_images_engine::workspace::{Command, Workspace};
use serde_json::{Value, json};

fn blank() -> Workspace {
    Workspace::create(json!({"width":32,"height":24,"name":"Poster"})).unwrap()
}

#[test]
fn native_path_metadata_and_transforms_are_readonly_and_undoable() {
    let mut w = blank();
    let knots = [(4.0, 4.0), (12.0, 4.0), (4.0, 12.0)]
        .map(|(x, y)| json!({"anchor":[x,y],"in":[x,y],"out":[x,y],"smooth":false}));
    let path = json!({"subpaths":[{"closed":true,"op":"combine","knots":knots}],"fillRule":"nonzero","inverted":false});
    w.run(w.revision(), "path.set", json!({"name":"work","path":path}))
        .unwrap();
    let saved = w.save_native().unwrap();
    let version = w.revision();
    let metadata = w.inspect().unwrap();
    assert_eq!(metadata["vectorPaths"][0]["path"], path);
    assert_eq!(w.revision(), version);
    assert_eq!(w.save_native().unwrap(), saved);
    w.run(
        w.revision(),
        "shape.create",
        json!({"kind":"path","path":path,"fill":"#ff0000"}),
    )
    .unwrap();
    let before = w.preview().unwrap().rgba;
    let metadata = w.inspect().unwrap();
    let target = &metadata["transformTargets"][0];
    assert_eq!(target["kind"], "pixels");
    let layer = target["layer"].as_u64().unwrap();
    w.run(
        w.revision(),
        "edit.transform",
        json!({"layer":layer,"target":"pixels","matrix":[1,0,0,1,4,0]}),
    )
    .unwrap();
    assert_ne!(w.preview().unwrap().rgba, before);
    let metadata = w.inspect().unwrap();
    let shape = metadata["vectorPaths"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["kind"] == "shape")
        .unwrap();
    assert_eq!(
        shape["path"]["subpaths"][0]["knots"][0]["anchor"],
        json!([8.0, 4.0])
    );
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, before);
    let native = w.save_native().unwrap();
    assert_eq!(
        Workspace::open_native(&native)
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        before
    );
}

#[test]
fn a_closed_project_keeps_inspected_layer_ids_for_the_next_agent_edit() {
    let mut original = blank();
    original
        .run(
            original.revision(),
            "layer.new.layer",
            json!({"name":"Target"}),
        )
        .unwrap();
    let bytes = original.save_native().unwrap();
    let inspected = Workspace::open_native(&bytes).unwrap().inspect().unwrap();
    let id = inspected["layers"][0]["id"].as_u64().unwrap();
    let mut edited = Workspace::open_native(&bytes).unwrap();
    assert_eq!(edited.inspect().unwrap()["layers"][0]["id"], json!(id));
    edited
        .batch(
            edited.revision(),
            &[Command {
                id: "layer.setProps".into(),
                params: json!({"layer":id,"name":"Agent target"}),
            }],
        )
        .unwrap();
    assert_eq!(
        edited.inspect().unwrap()["layers"][0]["name"],
        "Agent target"
    );
}

#[test]
fn readonly_contents_and_group_layer_paths_target_the_actual_nested_layer() {
    use photocraft_engine::doc::{Group, Layer, LayerContent};
    let mut source = Workspace::create(
        json!({"name":"Contents","width":32,"height":24,"background":"transparent"}),
    )
    .unwrap();
    for (name, color) in [("Red", "#ff0000"), ("Blue", "#0000ff")] {
        source
            .run(source.revision(), "layer.new.layer", json!({"name":name}))
            .unwrap();
        source
            .run(source.revision(), "edit.fill", json!({"color":color}))
            .unwrap();
    }
    let mut doc = photocraft_format::load_from_bytes(&source.save_native().unwrap()).unwrap();
    let children = std::mem::take(&mut doc.layers);
    doc.layers.push(Layer::new(
        "Sources",
        LayerContent::Group(Group {
            children,
            expanded: true,
            artboard: None,
        }),
    ));
    let encoded = photocraft_format::save_to_bytes(&doc, &Default::default()).unwrap();
    let mut root = blank();
    root.place(root.revision(), "Contents.pcraft", &encoded)
        .unwrap();
    let before = root.preview().unwrap().rgba;
    let state = root.inspect().unwrap();
    let revision = root.revision();
    let contents = root.inspect_contents(&[vec![0]]).unwrap();
    assert_eq!(contents["layers"][0]["children"][1]["name"], "Red");
    assert_eq!(
        contents["layers"][0]["children"][1]["layerPath"],
        json!([0, 1])
    );
    assert_eq!(contents["readOnlyContentsInspection"], true);
    assert_eq!(root.inspect().unwrap(), state);
    assert_eq!(root.revision(), revision);
    assert_eq!(root.preview().unwrap().rgba, before);
    for paths in [vec![], vec![vec![]], vec![vec![999]], vec![vec![0, 0]]] {
        assert!(root.inspect_contents(&paths).is_err());
        assert_eq!(root.inspect().unwrap(), state);
    }
    root.batch(
        revision,
        &[
            Command {
                id: "layer.smartObjects.editContents".into(),
                params: json!({"layerPath":[0]}),
            },
            Command {
                id: "edit.fill".into(),
                params: json!({"layerPath":[0,1],"color":"#00ff00"}),
            },
            Command {
                id: "layer.setProps".into(),
                params: json!({"layerPath":[0,0],"visible":false}),
            },
        ],
    )
    .unwrap();
    let after = root.preview().unwrap().rgba;
    assert_ne!(after, before);
    assert_eq!(&after[..4], &[0, 255, 0, 255]);
    assert_eq!(
        Workspace::open_native(&root.save_native().unwrap())
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        after
    );
    root.run(root.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(root.preview().unwrap().rgba, before);
}

#[test]
fn contents_inspection_keeps_prepared_edits_and_invalid_paths_cannot_change_selection() {
    let mut w = blank();
    w.run(
        w.revision(),
        "layer.smartObjects.convertToSmartObject",
        json!({}),
    )
    .unwrap();
    let revision = w.revision();
    w.prepare_batch(
        revision,
        &[Command {
            id: "layer.setProps".into(),
            params: json!({"name":"Prepared"}),
        }],
    )
    .unwrap();
    w.inspect_contents(&[vec![0]]).unwrap();
    w.commit_batch(revision).unwrap();
    assert_eq!(w.inspect().unwrap()["layers"][0]["name"], "Prepared");
    for path in [
        json!([]),
        json!([-1]),
        json!([1, 0]),
        json!("0"),
        json!([999]),
    ] {
        let before = w.inspect().unwrap();
        let revision = w.revision();
        assert!(
            w.run(
                revision,
                "edit.fill",
                json!({"layerPath":path,"color":"#ff0000"})
            )
            .is_err()
        );
        assert_eq!(w.inspect().unwrap(), before);
    }
}

#[test]
fn hostile_dimensions_and_layer_counts_fail_before_pixel_decode() {
    let mut w = blank();
    let mut png = w.export_png().unwrap();
    png[16..20].copy_from_slice(&100_000u32.to_be_bytes());
    let crc = photocraft_format::zip::crc32(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());
    let error = Workspace::import_png(&png).err().unwrap().to_string();
    assert!(error.contains("exceed"), "{error}");
    let revision = w.revision();
    let before = w.preview().unwrap().rgba;
    assert!(w.place(revision, "hostile.png", &png).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, before);

    let psd = w.export("psd").unwrap();
    let mut file = photocraft_psd::PsdFile::from_bytes(&psd.bytes).unwrap();
    file.header.width = 100_000;
    assert!(
        Workspace::import("hostile.psb", &file.to_bytes().unwrap())
            .err()
            .unwrap()
            .to_string()
            .contains("working budget")
    );
    file.header.width = 32;
    file.layers_mut()[0].rect.right = 100_000;
    assert!(
        Workspace::import("hostile.psd", &file.to_bytes().unwrap())
            .err()
            .unwrap()
            .to_string()
            .contains("working budget")
    );

    let native = w.save_native().unwrap();
    let archive = photocraft_format::zip::ZipReader::new(&native).unwrap();
    let raw = archive.read_by_name("manifest.json", 8 << 20).unwrap();
    let manifest: serde_json::Value = serde_json::from_slice(&raw).unwrap();
    for oversize_layers in [false, true] {
        let mut modified = manifest.clone();
        if oversize_layers {
            let layer = modified["document"]["layers"][0].clone();
            modified["document"]["layers"] = json!(vec![layer; 2049]);
        } else {
            modified["document"]["size"]["width"] = json!(100_000);
        }
        // Deliberately omit all pixel blobs: a declaration must fail before
        // the loader even attempts to read the first referenced tile.
        let mut archive = photocraft_format::zip::ZipWriter::new();
        archive
            .add("manifest.json", &serde_json::to_vec(&modified).unwrap())
            .unwrap();
        let error = Workspace::open_native(&archive.finish().unwrap())
            .err()
            .unwrap()
            .to_string();
        assert!(
            error.contains(if oversize_layers {
                "2048 layers"
            } else {
                "working budget"
            }),
            "{error}"
        );
    }
}

#[test]
fn preferences_cannot_raise_mobile_memory_limits() {
    let mut w = blank();
    for command in [
        Command {
            id: "prefs.set".into(),
            params: json!({"path":"performance.memoryUsageMb","value":8192}),
        },
        Command {
            id: "prefs.set".into(),
            params: json!({"values":{".performance.effectCacheMb":8192}}),
        },
        Command {
            id: "prefs.reset".into(),
            params: json!({}),
        },
    ] {
        let revision = w.revision();
        assert!(w.run(revision, &command.id, command.params).is_err());
        assert_eq!(w.revision(), revision);
    }
}

#[test]
fn imported_adjustment_parameters_support_partial_edits_without_resetting_channels() {
    let mut w = blank();
    w.run(
        w.revision(),
        "layer.newAdjustmentLayer.curves",
        json!({"points":[[0,0],[128,180],[255,255]],"red":[[0,0],[128,150],[255,255]]}),
    )
    .unwrap();
    let saved = w.save_native().unwrap();
    let mut w = Workspace::open_native(&saved).unwrap();
    let inspected = w.inspect().unwrap();
    let layer = inspected["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|layer| layer["adjustmentKind"] == "curves")
        .unwrap();
    let params = layer["adjustmentParams"].clone();
    assert_eq!(params["points"][1], json!([128.0, 180.0]));
    assert_eq!(params["red"][1], json!([128.0, 150.0]));
    w.run(
        w.revision(),
        "layer.setAdjustment",
        json!({"layer":layer["id"],"blue":[[0,0],[128,100],[255,255]]}),
    )
    .unwrap();
    let inspected = w.inspect().unwrap();
    let changed = inspected["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|layer| layer["adjustmentKind"] == "curves")
        .unwrap();
    assert_eq!(changed["adjustmentParams"]["red"], params["red"]);
    assert_eq!(changed["adjustmentParams"]["points"], params["points"]);
    assert_eq!(
        changed["adjustmentParams"]["blue"][1],
        json!([128.0, 100.0])
    );
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    let inspected = w.inspect().unwrap();
    let restored = inspected["layers"]
        .as_array()
        .unwrap()
        .iter()
        .find(|layer| layer["adjustmentKind"] == "curves")
        .unwrap();
    assert_eq!(restored["adjustmentParams"], params);
}

#[test]
fn reordered_contents_tabs_still_save_the_root_and_failed_prepare_clears_old_bytes() {
    let mut w = blank();
    w.run(
        w.revision(),
        "layer.smartObjects.convertToSmartObject",
        json!({}),
    )
    .unwrap();
    w.run(w.revision(), "layer.smartObjects.editContents", json!({}))
        .unwrap();
    w.run(w.revision(), "document.move", json!({"to":0}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let saved = Workspace::open_native(&w.save_native().unwrap()).unwrap();
    assert_eq!(saved.inspect().unwrap()["name"], "Poster");
    assert_eq!(
        saved.inspect().unwrap()["layers"][0]["kind"],
        "Smart Object"
    );
    let revision = w.revision();
    w.prepare_batch(
        revision,
        &[Command {
            id: "edit.fill".into(),
            params: json!({"color":"#0000ff"}),
        }],
    )
    .unwrap();
    assert!(
        w.prepare_batch(
            revision,
            &[Command {
                id: "not.a.command".into(),
                params: json!({})
            }]
        )
        .is_err()
    );
    assert!(w.commit_batch(revision).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, saved.preview().unwrap().rgba);
    assert!(w.run(revision, "image.duplicate", json!({})).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, saved.preview().unwrap().rgba);
}

#[test]
fn agent_can_edit_nested_smart_contents_atomically_and_undo_once() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let before = w.preview().unwrap().rgba;
    let revision = w.revision();
    let mut steps = Vec::new();
    for _ in 0..2 {
        steps.push(Command {
            id: "layer.smartObjects.convertToSmartObject".into(),
            params: json!({}),
        });
        steps.push(Command {
            id: "layer.smartObjects.editContents".into(),
            params: json!({}),
        });
    }
    steps.push(Command {
        id: "edit.fill".into(),
        params: json!({"color":"#0000ff"}),
    });
    let bytes = w.prepare_batch(revision, &steps).unwrap();
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, before);
    let persisted = Workspace::open_native(&bytes).unwrap();
    let after = persisted.preview().unwrap().rgba;
    assert_ne!(after, before);
    assert_eq!(
        persisted.inspect().unwrap()["layers"][0]["kind"],
        "Smart Object"
    );
    w.commit_batch(revision).unwrap();
    assert_eq!(w.preview().unwrap().rgba, after);
    // Temporary contents canvases never replace the user's original project.
    assert_eq!(w.inspect().unwrap()["name"], "Poster");
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, before);
    assert_eq!(
        Workspace::open_native(&w.save_native().unwrap())
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        before
    );
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, after);

    let revision = w.revision();
    steps.push(Command {
        id: "not.a.command".into(),
        params: json!({}),
    });
    assert!(w.prepare_batch(revision, &steps).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, after);
}

#[test]
fn agent_smart_edits_preserve_a_contents_canvas_already_open_by_the_user() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(
        w.revision(),
        "layer.smartObjects.convertToSmartObject",
        json!({}),
    )
    .unwrap();
    w.run(w.revision(), "layer.smartObjects.editContents", json!({}))
        .unwrap();
    let before = w.preview().unwrap().rgba;
    let name = w.inspect().unwrap()["name"].clone();
    let steps = [
        Command {
            id: "layer.smartObjects.convertToSmartObject".into(),
            params: json!({}),
        },
        Command {
            id: "layer.smartObjects.editContents".into(),
            params: json!({}),
        },
        Command {
            id: "edit.fill".into(),
            params: json!({"color":"#0000ff"}),
        },
    ];
    w.batch(w.revision(), &steps).unwrap();
    assert_eq!(w.inspect().unwrap()["name"], name);
    let after = w.preview().unwrap().rgba;
    assert_ne!(after, before);
    assert_eq!(
        Workspace::open_native(&w.save_native().unwrap())
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        after
    );
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, before);
    assert_eq!(
        Workspace::open_native(&w.save_native().unwrap())
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        before
    );
}

#[test]
fn real_layers_masks_type_and_native_reopen() {
    let mut w = blank();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Paint"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(w.revision(), "layer.layerMask.revealAll", json!({}))
        .unwrap();
    w.run(
        w.revision(),
        "type.create",
        json!({"text":"Senko", "x":2,"y":18,"size":8}),
    )
    .unwrap();
    let before = w.inspect().unwrap();
    assert!(
        before["layers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["kind"] == "type" || l["text"].is_object())
    );
    assert!(
        before["layers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["hasMask"] == true)
    );
    let pixels = w.preview().unwrap().rgba;
    let bytes = w.save_native().unwrap();
    drop(w);
    let reopened = Workspace::open_native(&bytes).unwrap();
    assert_eq!(reopened.preview().unwrap().rgba, pixels);
    assert_eq!(
        reopened.inspect().unwrap()["layers"]
            .as_array()
            .unwrap()
            .len(),
        before["layers"].as_array().unwrap().len()
    );
}

#[test]
fn agent_batch_is_atomic_and_one_undo_step() {
    let mut w = blank();
    let before = w.preview().unwrap().rgba;
    let revision = w.revision();
    let steps = vec![
        Command {
            id: "layer.new.layer".into(),
            params: json!({"name":"Ink"}),
        },
        Command {
            id: "edit.fill".into(),
            params: json!({"color":"#ff0000"}),
        },
    ];
    w.batch(revision, &steps).unwrap();
    let after = w.preview().unwrap().rgba;
    assert_ne!(before, after);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, before);
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, after);
    let rev = w.revision();
    let invalid = vec![
        steps[0].clone(),
        Command {
            id: "not.a.command".into(),
            params: json!({}),
        },
    ];
    assert!(w.batch(rev, &invalid).is_err());
    assert_eq!(w.revision(), rev);
    assert_eq!(w.preview().unwrap().rgba, after);
    assert!(w.batch(revision, &steps).is_err());
    assert_eq!(w.preview().unwrap().rgba, after);
}

#[test]
fn command_discovery_and_scoped_file_boundary() {
    let mut w = blank();
    let commands = w.commands().unwrap();
    assert!(commands.as_array().unwrap().len() > 500);
    assert!(
        commands
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "paint.stroke")
    );
    let rev = w.revision();
    assert!(
        w.run(
            rev,
            "file.save",
            json!({"path":"/tmp/should-not-exist.psd"})
        )
        .is_err()
    );
    assert!(
        w.run(
            rev,
            "image.adjustments.colorLookup",
            json!({"file":"/etc/passwd"})
        )
        .is_err()
    );
    assert!(
        w.run(
            rev,
            "layer.smartObjects.relinkToFile",
            json!({"path":"/etc/passwd"})
        )
        .is_err()
    );
    assert_eq!(w.revision(), rev);
}

#[test]
fn export_formats_preserve_project_and_report_loss() {
    let mut w = blank();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Ink"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let revision = w.revision();
    let psd = w.export("psd").unwrap();
    assert!(psd.bytes.starts_with(b"8BPS"));
    let reopen = Workspace::import("poster.psd", &psd.bytes).unwrap();
    assert_eq!(
        reopen.inspect().unwrap()["layers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    let jpeg = w.export("jpg").unwrap();
    assert!(jpeg.bytes.starts_with(&[0xff, 0xd8]));
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap()["layers"].as_array().unwrap().len(), 2);
}

#[test]
fn smart_object_contents_save_the_containing_project() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(
        w.revision(),
        "layer.smartObjects.convertToSmartObject",
        json!({}),
    )
    .unwrap();
    w.run(w.revision(), "layer.smartObjects.editContents", json!({}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
        .unwrap();
    let content = w.preview().unwrap().rgba;
    let bytes = w.save_native().unwrap();
    let reopened = Workspace::open_native(&bytes).unwrap();
    assert!(
        reopened.inspect().unwrap()["layers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["kind"] == "Smart Object")
    );
    assert_eq!(reopened.preview().unwrap().rgba, content);
}

#[test]
fn brush_selection_and_high_depth_survive_native_roundtrip() {
    let mut w =
        Workspace::create(json!({"width":32,"height":24,"background":"transparent"})).unwrap();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":0,"y":0,"width":16,"height":24}),
    )
    .unwrap();
    w.run(
        w.revision(),
        "paint.stroke",
        json!({"points":[[2,12],[30,12]],"size":8,"color":"#ff0000"}),
    )
    .unwrap();
    let rendered = w.preview().unwrap().rgba;
    assert!(rendered[(12 * 32 + 8) * 4] > 0);
    assert_eq!(rendered[(12 * 32 + 24) * 4], 0);
    w.run(w.revision(), "image.mode.bits16", json!({})).unwrap();
    let bytes = w.save_native().unwrap();
    let reopened = Workspace::open_native(&bytes).unwrap();
    assert_eq!(reopened.inspect().unwrap()["depth"], 16);
    assert_eq!(reopened.inspect().unwrap()["hasSelection"], true);
}

/// The Pencil's samples: pressure sizes the brush, and the tilt leans its footprint through Brush Projection.
#[test]
fn stroke_points_carry_pressure_and_tilt() {
    let coverage = |points: Value, brush: Value| {
        let mut w = blank();
        let params = json!({"points":points,"size":16,"color":"#ff0000","brush":brush});
        w.run(w.revision(), "paint.stroke", params).unwrap();
        w.preview()
            .unwrap()
            .rgba
            .chunks(4)
            .filter(|p| p[0] > 200 && p[1] < 50)
            .count()
    };
    let full = coverage(json!([[8, 12, 1.0], [24, 12, 1.0]]), json!({}));
    let light = coverage(json!([[8, 12, 0.25], [24, 12, 0.25]]), json!({}));
    assert!(light * 2 < full, "light {light}, full {full}");
    let projection = json!({"shapeDynamics":{"enabled":true,"brushProjection":true}});
    let upright = coverage(
        json!([[8, 12, 1.0, 0.0, 0.0], [24, 12, 1.0, 0.0, 0.0]]),
        projection.clone(),
    );
    assert_eq!(upright, full, "an upright Pencil paints as the plain brush");
    let leaning = coverage(
        json!([[8, 12, 1.0, 0.0, 60.0], [24, 12, 1.0, 0.0, 60.0]]),
        projection,
    );
    assert_ne!(leaning, upright);
}

#[test]
fn oversized_edits_and_nested_lifecycle_never_change_the_document() {
    let mut w = blank();
    let before = w.preview().unwrap().rgba;
    let revision = w.revision();
    assert!(
        w.run(
            revision,
            "image.imageSize",
            json!({"width":16384,"height":16384})
        )
        .is_err()
    );
    let commands = [Command {
        id: "file.new".into(),
        params: json!({"width":32,"height":32}),
    }];
    assert!(w.batch(revision, &commands).is_err());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, before);
}

#[test]
fn prepared_edit_can_be_persisted_or_cancelled_without_touching_live_history() {
    let mut w = blank();
    let before = w.preview().unwrap().rgba;
    let revision = w.revision();
    let steps = [Command {
        id: "edit.fill".into(),
        params: json!({"color":"#00ff00"}),
    }];
    let prepared = w.prepare_batch(revision, &steps).unwrap();
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, before);
    assert_eq!(w.inspect().unwrap()["canUndo"], false);
    let saved = Workspace::open_native(&prepared).unwrap();
    assert_ne!(saved.preview().unwrap().rgba, before);
    w.cancel_batch();
    assert!(w.commit_batch(revision).is_err());
    assert_eq!(w.preview().unwrap().rgba, before);
    w.prepare_batch(revision, &steps).unwrap();
    w.commit_batch(revision).unwrap();
    assert_eq!(w.preview().unwrap().rgba, saved.preview().unwrap().rgba);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, before);
}

#[test]
fn placed_image_is_embedded_fitted_persistent_and_one_undo_step() {
    let mut source =
        Workspace::create(json!({"width":64,"height":48,"background":"transparent"})).unwrap();
    source
        .run(source.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let image = source.export_png().unwrap();
    let mut w = blank();
    let before = w.preview().unwrap().rgba;
    let rev = w.revision();
    assert!(w.place(rev, "bad.png", b"invalid").is_err());
    assert_eq!(w.revision(), rev);
    assert_eq!(w.preview().unwrap().rgba, before);
    w.place(rev, "Photo.png", &image).unwrap();
    let layers = w.inspect().unwrap()["layers"].as_array().unwrap().clone();
    assert_eq!(layers.len(), 2);
    assert!(
        layers
            .iter()
            .any(|layer| layer["kind"] == "Smart Object" && layer["name"] == "Photo")
    );
    let after = w.preview().unwrap().rgba;
    assert_ne!(before, after);
    assert!(w.place(rev, "Photo.png", &image).is_err());
    let bytes = w.save_native().unwrap();
    let reopened = Workspace::open_native(&bytes).unwrap();
    assert_eq!(reopened.preview().unwrap().rgba, after);
    assert_eq!(
        reopened.inspect().unwrap()["layers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, before);
    assert_eq!(w.inspect().unwrap()["layers"].as_array().unwrap().len(), 1);
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, after);
}

#[test]
fn agent_placement_prepares_without_mutating_and_commits_one_undo() {
    let source = blank().export_png().unwrap();
    let mut w = blank();
    let before = w.inspect().unwrap();
    let pixels = w.preview().unwrap().rgba;
    let bytes = w.prepare_place(w.revision(), "Photo.png", &source).unwrap();
    assert_eq!(w.inspect().unwrap(), before);
    assert_eq!(
        Workspace::open_native(&bytes).unwrap().inspect().unwrap()["layers"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    w.cancel_batch();
    assert_eq!(w.inspect().unwrap(), before);
    w.prepare_place(w.revision(), "Photo.png", &source).unwrap();
    w.commit_batch(w.revision()).unwrap();
    assert_eq!(w.inspect().unwrap()["layers"].as_array().unwrap().len(), 2);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.inspect().unwrap()["layers"].as_array().unwrap().len(), 1);
    assert_eq!(w.preview().unwrap().rgba, pixels);
}

#[test]
fn mask_canvas_modes_paint_real_masks_and_keep_project_preview_clean() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
        .unwrap();
    w.run(w.revision(), "layer.layerMask.revealAll", json!({}))
        .unwrap();
    let image = w.project_preview().unwrap().rgba;
    w.run(w.revision(), "view.layerMask", json!({"mode":"gray"}))
        .unwrap();
    assert!(
        w.preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p == [255, 255, 255, 255])
    );
    assert_eq!(w.project_preview().unwrap().rgba, image);
    // Pixel commands are injected into the shown mask, not the blue layer.
    w.run(w.revision(), "edit.fill", json!({"color":"#000000"}))
        .unwrap();
    assert!(
        w.preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p == [0, 0, 0, 255])
    );
    assert!(
        w.project_preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p[3] == 0)
    );
    w.run(w.revision(), "view.layerMask", json!({"mode":"overlay"}))
        .unwrap();
    let overlay = w.preview().unwrap().rgba;
    assert!(overlay.chunks_exact(4).all(|p| p[0] > p[1] && p[3] == 128));
    w.run(w.revision(), "view.layerMask", json!({"mode":"off"}))
        .unwrap();
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.project_preview().unwrap().rgba, image);
    let bytes = w.save_native().unwrap();
    assert_eq!(
        Workspace::open_native(&bytes)
            .unwrap()
            .project_preview()
            .unwrap()
            .rgba,
        image
    );
}

#[test]
fn return_from_nested_contents_commits_to_parent_and_preview_is_readonly() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let original = w.preview().unwrap().rgba;
    assert!(
        w.run(w.revision(), "senko.closeContents", json!({}))
            .is_err()
    );
    for _ in 0..2 {
        w.run(
            w.revision(),
            "layer.smartObjects.convertToSmartObject",
            json!({}),
        )
        .unwrap();
        w.run(w.revision(), "layer.smartObjects.editContents", json!({}))
            .unwrap();
        assert!(w.inspect().unwrap()["contentsParent"].is_string());
    }
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
        .unwrap();
    let contents = w.preview().unwrap().rgba;
    let before = w.inspect().unwrap();
    assert_eq!(w.project_preview().unwrap().rgba, contents);
    assert_eq!(w.inspect().unwrap(), before);
    w.run(w.revision(), "senko.closeContents", json!({}))
        .unwrap();
    assert!(w.inspect().unwrap()["contentsParent"].is_string());
    w.run(w.revision(), "senko.closeContents", json!({}))
        .unwrap();
    assert!(w.inspect().unwrap()["contentsParent"].is_null());
    assert_eq!(w.preview().unwrap().rgba, contents);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, original);
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    let bytes = w.save_native().unwrap();
    assert_eq!(
        Workspace::open_native(&bytes)
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        contents
    );
}

#[test]
fn native_channel_display_and_targeted_paint_preserve_other_channels() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#336699"}))
        .unwrap();
    let original = w.project_preview().unwrap().rgba;
    w.run(w.revision(), "channel.target", json!({"channel":"red"}))
        .unwrap();
    assert!(
        w.preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p == [51, 51, 51, 255])
    );
    assert_eq!(w.project_preview().unwrap().rgba, original);
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    assert!(
        w.preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p == [255, 255, 255, 255])
    );
    assert!(
        w.project_preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p == [255, 102, 153, 255])
    );
    w.run(
        w.revision(),
        "channel.target",
        json!({"channel":"composite"}),
    )
    .unwrap();
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, original);
    w.run(
        w.revision(),
        "channel.new",
        json!({"name":"Alpha","fill":"black"}),
    )
    .unwrap();
    assert!(
        w.preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p == [0, 0, 0, 255])
    );
    assert_eq!(w.project_preview().unwrap().rgba, original);
    w.run(
        w.revision(),
        "channel.setVisible",
        json!({"channel":"composite","visible":true}),
    )
    .unwrap();
    assert!(
        w.preview()
            .unwrap()
            .rgba
            .chunks_exact(4)
            .all(|p| p[0] > 140 && p[1] < 60 && p[2] < 80)
    );
    w.run(
        w.revision(),
        "channel.target",
        json!({"channel":"composite"}),
    )
    .unwrap();
    let bytes = w.save_native().unwrap();
    assert_eq!(
        Workspace::open_native(&bytes)
            .unwrap()
            .project_preview()
            .unwrap()
            .rgba,
        original
    );
}

#[test]
fn quick_mask_overlay_and_selection_conversion_keep_exports_clean() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
        .unwrap();
    let original = w.project_preview().unwrap().rgba;
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":0,"y":0,"width":16,"height":24}),
    )
    .unwrap();
    w.run(
        w.revision(),
        "select.editInQuickMaskMode",
        json!({"on":true}),
    )
    .unwrap();
    let shown = w.preview().unwrap().rgba;
    assert_eq!(&shown[..4], &[0, 0, 255, 255]);
    assert_eq!(&shown[16 * 4..17 * 4], &[128, 0, 128, 255]);
    assert_eq!(w.project_preview().unwrap().rgba, original);
    w.run(
        w.revision(),
        "channel.setVisible",
        json!({"channel":"quickMask","visible":false}),
    )
    .unwrap();
    assert_eq!(w.preview().unwrap().rgba, original);
    w.run(
        w.revision(),
        "channel.setVisible",
        json!({"channel":"quickMask","visible":true}),
    )
    .unwrap();
    assert_eq!(w.preview().unwrap().rgba, shown);
    assert_eq!(
        Workspace::import_png(&w.export_png().unwrap())
            .unwrap()
            .preview()
            .unwrap()
            .rgba,
        original
    );
    w.run(
        w.revision(),
        "select.editInQuickMaskMode",
        json!({"on":false}),
    )
    .unwrap();
    assert_eq!(
        w.inspect().unwrap()["selectionBounds"],
        json!([0, 0, 16, 24])
    );
    assert_eq!(w.preview().unwrap().rgba, original);
}

fn step(id: &str, params: serde_json::Value) -> Command {
    Command {
        id: id.into(),
        params,
    }
}

fn layer_id(w: &Workspace, name: &str) -> u64 {
    fn find(layers: &serde_json::Value, name: &str) -> Option<u64> {
        layers.as_array()?.iter().find_map(|l| {
            if l["name"] == name {
                l["id"].as_u64()
            } else {
                find(&l["children"], name)
            }
        })
    }
    find(&w.inspect().unwrap()["layers"], name).unwrap()
}

#[test]
fn stage_preview_renders_without_changing_live_state() {
    let mut w =
        Workspace::create(json!({"width":64,"height":64,"background":"transparent"})).unwrap();
    w.run(
        w.revision(),
        "paint.stroke",
        json!({"points":[[8,32],[40,32]],"size":8,"color":"#ff0000"}),
    )
    .unwrap();
    let revision = w.revision();
    let live = w.preview().unwrap();
    let inspected = w.inspect().unwrap();
    let layer = inspected["transformTargets"][0]["layer"].as_u64().unwrap();
    let translate = [step(
        "edit.transform",
        json!({"layer":layer,"target":"pixels","matrix":[1,0,0,1,10,0]}),
    )];
    let staged = w.stage_preview(revision, &translate).unwrap();
    assert_eq!(staged.revision, revision);
    assert_eq!((staged.width, staged.height), (64, 64));
    assert_ne!(staged.rgba, live.rgba);
    // The translated stroke reaches x=48..; the live one ends near x=44.
    assert!(staged.rgba[(32 * 64 + 48) * 4 + 3] > 0);
    assert_eq!(live.rgba[(32 * 64 + 48) * 4 + 3], 0);
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap(), live);
    let after = w.inspect().unwrap();
    assert_eq!(after["canUndo"], inspected["canUndo"]);
    assert_eq!(after, inspected);
    // A prepared autosave transaction survives a staged preview untouched.
    let fill = [step("edit.fill", json!({"color":"#0000ff"}))];
    w.prepare_batch(revision, &fill).unwrap();
    w.stage_preview(revision, &translate).unwrap();
    w.commit_batch(revision).unwrap();
    assert_eq!(w.revision(), revision + 1);
}

#[test]
fn stage_preview_rejects_stale_revision_and_session_commands() {
    let mut w =
        Workspace::create(json!({"width":64,"height":64,"background":"transparent"})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let revision = w.revision();
    let fill = [step("edit.fill", json!({"color":"#00ff00"}))];
    assert!(matches!(
        w.stage_preview(revision + 1, &fill),
        Err(senko_images_engine::Error::Stale { .. })
    ));
    assert!(matches!(
        w.stage_preview(revision, &[step("edit.undo", json!({}))]),
        Err(senko_images_engine::Error::Invalid(_))
    ));
    assert_eq!(w.revision(), revision);
}

#[test]
fn inspect_lists_layer_bounds_topmost_first() {
    let mut w =
        Workspace::create(json!({"width":64,"height":64,"background":"transparent"})).unwrap();
    for (name, rect) in [
        ("A", [0, 0, 10, 10]),
        ("B", [20, 20, 20, 20]),
        ("Hidden", [50, 50, 4, 4]),
    ] {
        w.run(w.revision(), "layer.new.layer", json!({"name":name}))
            .unwrap();
        w.run(
            w.revision(),
            "select.rect",
            json!({"x":rect[0],"y":rect[1],"width":rect[2],"height":rect[3]}),
        )
        .unwrap();
        w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
            .unwrap();
    }
    let hidden = layer_id(&w, "Hidden");
    w.run(w.revision(), "layer.hideLayers", json!({"layer":hidden}))
        .unwrap();
    // A live selection must not clip the whole-layer bounds.
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":0,"y":0,"width":4,"height":4}),
    )
    .unwrap();
    let inspected = w.inspect().unwrap();
    assert_eq!(
        inspected["layerBounds"],
        json!([
            {"id":layer_id(&w, "B"),"bounds":[20,20,40,40],"locked":false,"background":false},
            {"id":layer_id(&w, "A"),"bounds":[0,0,10,10],"locked":false,"background":false},
        ])
    );
}

#[test]
fn layer_bounds_lock_follows_the_transform_rule() {
    let mut w = Workspace::create(json!({"width":32,"height":32,"background":"white"})).unwrap();
    let entry = |w: &Workspace, id: &serde_json::Value| {
        w.inspect().unwrap()["layerBounds"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| &entry["id"] == id)
            .cloned()
            .unwrap()
    };
    // A fresh image's Background: Move may transform it (it becomes Layer 0), but it is the
    // locked Background Auto-Select skips.
    let background = w.inspect().unwrap()["activeLayer"].clone();
    let bg = entry(&w, &background);
    assert_eq!(bg["locked"], json!(false), "{bg}");
    assert_eq!(bg["background"], json!(true), "{bg}");
    // A layer of its own with Lock Position is locked.
    w.run(w.revision(), "layer.new.layer", json!({})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let layer = w.inspect().unwrap()["activeLayer"].clone();
    w.run(
        w.revision(),
        "layer.setProps",
        json!({"layer":layer,"locks":{"position":true}}),
    )
    .unwrap();
    assert_eq!(entry(&w, &layer)["locked"], json!(true));
    // Unlocked again, inside a group whose position is locked: the group's lock reaches it.
    w.run(
        w.revision(),
        "layer.setProps",
        json!({"layer":layer,"locks":{"position":false}}),
    )
    .unwrap();
    assert_eq!(entry(&w, &layer)["locked"], json!(false));
    let group = w
        .run(w.revision(), "layer.groupLayers", json!({"layer":layer}))
        .unwrap()["layer"]
        .clone();
    w.run(
        w.revision(),
        "layer.setProps",
        json!({"layer":group,"locks":{"position":true}}),
    )
    .unwrap();
    let child = entry(&w, &layer);
    assert_eq!(child["locked"], json!(true), "{child}");
    assert_eq!(child["background"], json!(false));
}

fn outline_bbox(polyline: &serde_json::Value) -> [f64; 4] {
    let values: Vec<f64> = polyline
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_f64().unwrap())
        .collect();
    assert_eq!(values.len() % 2, 0);
    let mut bbox = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
    for point in values.chunks_exact(2) {
        bbox[0] = bbox[0].min(point[0]);
        bbox[1] = bbox[1].min(point[1]);
        bbox[2] = bbox[2].max(point[0]);
        bbox[3] = bbox[3].max(point[1]);
    }
    bbox
}

#[test]
fn selection_outline_traces_rect_and_ellipse() {
    let mut w =
        Workspace::create(json!({"width":32,"height":32,"background":"transparent"})).unwrap();
    assert!(w.inspect().unwrap().get("selectionOutline").is_none());
    for ellipse in [false, true] {
        w.run(
            w.revision(),
            "select.rect",
            json!({"x":8,"y":8,"width":16,"height":16,"ellipse":ellipse}),
        )
        .unwrap();
        let inspected = w.inspect().unwrap();
        let outline = inspected["selectionOutline"].as_array().unwrap();
        assert_eq!(outline.len(), 1, "ellipse={ellipse}: {outline:?}");
        let bbox = outline_bbox(&outline[0]);
        for (got, want) in bbox.iter().zip([8.0, 8.0, 24.0, 24.0]) {
            assert!((got - want).abs() <= 1.0, "ellipse={ellipse}: {bbox:?}");
        }
        if ellipse {
            assert!(outline[0].as_array().unwrap().len() / 2 > 8);
        }
    }
}

#[test]
fn pick_without_select_is_a_read() {
    let mut w =
        Workspace::create(json!({"width":64,"height":64,"background":"transparent"})).unwrap();
    w.run(
        w.revision(),
        "paint.stroke",
        json!({"points":[[8,32],[40,32]],"size":8,"color":"#ff0000"}),
    )
    .unwrap();
    w.run(w.revision(), "layer.new.layer", json!({})).unwrap();
    let revision = w.revision();
    let inspected = w.inspect().unwrap();
    let asked = w
        .run(
            revision,
            "layer.pickAt",
            json!({"x":20,"y":32,"target":"layer","select":false}),
        )
        .unwrap();
    assert!(asked["layer"].is_u64(), "{asked}");
    assert_ne!(asked["layer"], inspected["activeLayer"]);
    let empty = w
        .run(
            revision,
            "layer.pickAt",
            json!({"x":60,"y":4,"select":false}),
        )
        .unwrap();
    assert!(empty["layer"].is_null());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), inspected);
    // Selecting is an edit: it takes a revision (and makes the layer active).
    let picked = w
        .run(
            revision,
            "layer.pickAt",
            json!({"x":20,"y":32,"select":true}),
        )
        .unwrap();
    assert_eq!(w.revision(), revision + 1);
    assert_eq!(w.inspect().unwrap()["activeLayer"], picked["layer"]);
}

#[test]
fn read_only_commands_keep_revision_and_history() {
    let mut w =
        Workspace::create(json!({"width":64,"height":64,"background":"transparent"})).unwrap();
    w.run(
        w.revision(),
        "paint.stroke",
        json!({"points":[[8,32],[40,32]],"size":8,"color":"#ff0000"}),
    )
    .unwrap();
    let revision = w.revision();
    let live = w.preview().unwrap();
    let inspected = w.inspect().unwrap();
    let sampled = w
        .run(
            revision,
            "document.sampleColor",
            json!({"x":20,"y":32,"size":3,"sampleLayer":"all"}),
        )
        .unwrap();
    assert_eq!(sampled, json!([1.0, 0.0, 0.0, 1.0]));
    let pixel = w
        .run(revision, "document.pixel", json!({"x":20,"y":32}))
        .unwrap();
    assert!(pixel.is_array());
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap(), live);
    let after = w.inspect().unwrap();
    assert_eq!(after["canUndo"], inspected["canUndo"]);
    assert_eq!(after["history"], inspected["history"]);
    assert_eq!(after, inspected);
    // A stale revision is still refused, and a prepared autosave edit survives a sample.
    assert!(
        w.run(revision - 1, "document.sampleColor", json!({"x":1,"y":1}))
            .is_err()
    );
    w.prepare_batch(revision, &[step("edit.fill", json!({"color":"#0000ff"}))])
        .unwrap();
    w.run(revision, "document.sampleColor", json!({"x":1,"y":1}))
        .unwrap();
    w.commit_batch(revision).unwrap();
    assert_eq!(w.revision(), revision + 1);
}

#[test]
fn read_only_sample_drops_a_floating_piece_with_a_revision() {
    let mut w = Workspace::create(json!({"width":32,"height":32,"background":"white"})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":4,"y":4,"width":8,"height":8}),
    )
    .unwrap();
    w.run(w.revision(), "select.float", json!({"dx":5,"dy":0}))
        .unwrap();
    let revision = w.revision();
    let history = w.inspect().unwrap()["history"].clone();
    // The sample drops the piece (a Move step upstream), so it must take a revision like an edit.
    let sampled = w
        .run(
            revision,
            "document.sampleColor",
            json!({"x":10,"y":6,"size":1,"sampleLayer":"all"}),
        )
        .unwrap();
    assert!(sampled.is_array());
    let after = w.inspect().unwrap()["history"].clone();
    assert_ne!(after, history, "dropping the piece is a history step");
    assert_eq!(w.revision(), revision + 1);
    // With nothing floating, a sample is a read again.
    let revision = w.revision();
    w.run(revision, "document.sampleColor", json!({"x":1,"y":1}))
        .unwrap();
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap()["history"], after);
}

fn layer_entry(w: &Workspace, id: u64) -> serde_json::Value {
    fn find(layers: &serde_json::Value, id: u64) -> Option<serde_json::Value> {
        layers.as_array()?.iter().find_map(|l| {
            if l["id"] == id {
                Some(l.clone())
            } else {
                find(&l["children"], id)
            }
        })
    }
    find(&w.inspect().unwrap()["layers"], id).unwrap()
}

#[test]
fn inspect_lists_layer_locks_and_history_position() {
    let mut w =
        Workspace::create(json!({"width":32,"height":32,"background":"transparent"})).unwrap();
    w.run(w.revision(), "layer.new.layer", json!({"name":"A"}))
        .unwrap();
    let layer = layer_id(&w, "A");
    assert_eq!(
        layer_entry(&w, layer)["locks"],
        json!({"all":false,"position":false,"pixels":false,"transparency":false})
    );
    w.run(
        w.revision(),
        "layer.setProps",
        json!({"layer":layer,"locks":{"position":true}}),
    )
    .unwrap();
    assert_eq!(layer_entry(&w, layer)["locks"]["position"], true);
    assert_eq!(layer_entry(&w, layer)["locks"]["pixels"], false);
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    let inspected = w.inspect().unwrap();
    let history = inspected["history"].as_array().unwrap().len();
    assert_eq!(inspected["historyIndex"], json!(history - 1));
    assert_eq!(inspected["redoHistory"].as_array().unwrap().len(), 1);
}

fn five_edits() -> Workspace {
    let mut w =
        Workspace::create(json!({"width":16,"height":16,"background":"transparent"})).unwrap();
    for color in ["#110000", "#220000", "#330000", "#440000", "#550000"] {
        w.run(w.revision(), "edit.fill", json!({"color":color}))
            .unwrap();
    }
    assert_eq!(w.inspect().unwrap()["history"].as_array().unwrap().len(), 6);
    w
}

#[test]
fn history_jump_reaches_target_in_one_revision() {
    let mut w = five_edits();
    let revision = w.revision();
    w.run(revision, "senko.history.jump", json!({"index":1}))
        .unwrap();
    assert_eq!(w.revision(), revision + 1);
    let inspected = w.inspect().unwrap();
    assert_eq!(inspected["history"].as_array().unwrap().len(), 2);
    assert_eq!(inspected["historyIndex"], 1);
    assert_eq!(inspected["redoHistory"].as_array().unwrap().len(), 4);
    w.run(w.revision(), "senko.history.jump", json!({"index":4}))
        .unwrap();
    assert_eq!(w.revision(), revision + 2);
    let inspected = w.inspect().unwrap();
    assert_eq!(inspected["history"].as_array().unwrap().len(), 5);
    assert_eq!(inspected["redoHistory"].as_array().unwrap().len(), 1);
}

#[test]
fn history_jump_is_host_only() {
    let mut w = five_edits();
    let commands = w.commands().unwrap();
    assert!(
        !commands
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "senko.history.jump")
    );
    let revision = w.revision();
    let before = w.inspect().unwrap();
    for steps in [
        vec![step("senko.history.jump", json!({"index":1}))],
        vec![
            step("edit.fill", json!({"color":"#00ff00"})),
            step("senko.history.jump", json!({"index":1})),
        ],
    ] {
        assert!(matches!(
            w.prepare_batch(revision, &steps),
            Err(senko_images_engine::Error::Invalid(_))
        ));
        assert!(matches!(
            w.batch(revision, &steps),
            Err(senko_images_engine::Error::Invalid(_))
        ));
        assert!(matches!(
            w.stage_preview(revision, &steps),
            Err(senko_images_engine::Error::Invalid(_))
        ));
    }
    for params in [
        json!({"index":6}),
        json!({"index":-1}),
        json!({}),
        json!({"index":"1"}),
    ] {
        assert!(matches!(
            w.run(revision, "senko.history.jump", params),
            Err(senko_images_engine::Error::Invalid(_))
        ));
    }
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
}

#[test]
fn layer_thumbnail_isolates_one_layer_with_its_mask() {
    let mut w = Workspace::create(json!({"width":40,"height":20,"background":"white"})).unwrap();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Red"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let red = layer_id(&w, "Red");
    let revision = w.revision();
    let before = w.inspect().unwrap();
    let thumb = w.layer_thumbnail(red, 20).unwrap();
    assert_eq!((thumb.width, thumb.height), (20, 10));
    assert_eq!(thumb.rgba.len(), 20 * 10 * 4);
    assert_eq!(&thumb.rgba[..4], &[255, 0, 0, 255]);
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
    // Hide the left half through a mask: the thumbnail shows it transparent.
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":20,"y":0,"width":20,"height":20}),
    )
    .unwrap();
    w.run(w.revision(), "layer.layerMask.revealSelection", json!({}))
        .unwrap();
    assert_eq!(layer_entry(&w, red)["hasMask"], true);
    let masked = w.layer_thumbnail(red, 20).unwrap();
    assert_eq!(masked.rgba[3], 0, "masked-out pixel stays transparent");
    let right = (5 * 20 + 15) * 4;
    assert_eq!(&masked.rgba[right..right + 4], &[255, 0, 0, 255]);
    assert!(w.layer_thumbnail(red, 0).is_err());
    assert!(w.layer_thumbnail(red, 257).is_err());
    assert!(w.layer_thumbnail(999_999, 20).is_err());
}

/// The 40×20 white image with an opaque red "Red" layer on top (active).
fn red_layer_image() -> (Workspace, u64) {
    let mut w = Workspace::create(json!({"width":40,"height":20,"background":"white"})).unwrap();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Red"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let red = layer_id(&w, "Red");
    (w, red)
}

fn rgba_at(pixels: &[u8], width: usize, x: usize, y: usize) -> &[u8] {
    let at = (y * width + x) * 4;
    &pixels[at..at + 4]
}

#[test]
fn layer_preview_applies_steps_to_the_small_copy_only() {
    let (w, red) = red_layer_image();
    let revision = w.revision();
    let inspected = w.inspect().unwrap();
    let live = w.preview().unwrap().rgba;
    let preview = w
        .layer_preview(red, 20, &[step("image.adjustments.invert", json!({}))])
        .unwrap();
    assert_eq!((preview.width, preview.height), (20, 10));
    assert_eq!(preview.rgba.len(), 20 * 10 * 4);
    assert_eq!(&preview.rgba[..4], &[0, 255, 255, 255]);
    assert_eq!(preview.revision, revision);
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), inspected);
    assert_eq!(w.preview().unwrap().rgba, live);
    // No steps: exactly the layer thumbnail.
    assert_eq!(
        w.layer_preview(red, 20, &[]).unwrap(),
        w.layer_thumbnail(red, 20).unwrap()
    );
}

#[test]
fn layer_preview_bounds_and_refusals() {
    let (mut w, red) = red_layer_image();
    let invert = || step("image.adjustments.invert", json!({}));
    assert!(w.layer_preview(red, 0, &[invert()]).is_err());
    assert!(w.layer_preview(red, 257, &[invert()]).is_err());
    assert!(w.layer_preview(999_999, 20, &[invert()]).is_err());
    let too_many: Vec<_> = (0..=Workspace::MAX_PREVIEW_STEPS)
        .map(|_| invert())
        .collect();
    assert_eq!(too_many.len(), 17);
    assert!(w.layer_preview(red, 20, &too_many).is_err());
    for id in ["edit.undo", "layer.new.layer", "senko.history.mark"] {
        assert!(
            w.layer_preview(red, 20, &[step(id, json!({}))]).is_err(),
            "{id}"
        );
    }
    // A preview between prepare and commit leaves the prepared edit in place.
    let revision = w.revision();
    w.prepare_batch(revision, &[step("edit.fill", json!({"color":"#00ff00"}))])
        .unwrap();
    w.layer_preview(red, 20, &[invert()]).unwrap();
    w.commit_batch(revision).unwrap();
    assert_eq!(w.revision(), revision + 1);
}

#[test]
fn layer_preview_ignores_the_live_selection() {
    let (mut w, red) = red_layer_image();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":0,"y":0,"width":20,"height":20}),
    )
    .unwrap();
    let preview = w
        .layer_preview(red, 20, &[step("image.adjustments.invert", json!({}))])
        .unwrap();
    assert_eq!((preview.width, preview.height), (20, 10));
    assert_eq!(rgba_at(&preview.rgba, 20, 15, 5), &[0, 255, 255, 255]);
    assert_eq!(rgba_at(&preview.rgba, 20, 5, 5), &[0, 255, 255, 255]);
}

#[test]
fn commit_steps_is_one_labelled_undo_step() {
    let (mut w, _) = red_layer_image();
    let before = w.preview().unwrap().rgba;
    let history = w.inspect().unwrap()["history"].as_array().unwrap().len();
    let revision = w.revision();
    let out = w
        .commit_steps(
            revision,
            "Adjust",
            &[
                step("image.adjustments.exposure", json!({"exposure":1})),
                step(
                    "image.adjustments.brightnessContrast",
                    json!({"brightness":20,"contrast":10}),
                ),
                step("image.adjustments.invert", json!({})),
            ],
        )
        .unwrap();
    assert_eq!(w.revision(), revision + 1);
    assert_eq!(out["revision"], json!(revision + 1));
    assert_eq!(out["undoLabel"], "Adjust");
    assert_eq!(out["results"].as_array().unwrap().len(), 3);
    let inspected = w.inspect().unwrap();
    let entries = inspected["history"].as_array().unwrap();
    assert_eq!(entries.len(), history + 1);
    assert_eq!(entries.last().unwrap(), "Adjust");
    let after = w.preview().unwrap().rgba;
    assert_ne!(after, before);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, before);
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, after);
}

#[test]
fn commit_steps_is_atomic_and_checks_revision_and_label() {
    let (mut w, _) = red_layer_image();
    let invert = || step("image.adjustments.invert", json!({}));
    let revision = w.revision();
    let before = w.preview().unwrap().rgba;
    let history = w.inspect().unwrap()["history"].clone();
    assert!(
        w.commit_steps(
            revision,
            "Adjust",
            &[invert(), step("not.a.command", json!({}))]
        )
        .is_err()
    );
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, before);
    assert_eq!(w.inspect().unwrap()["history"], history);
    assert!(matches!(
        w.commit_steps(revision + 1, "Adjust", &[invert()]),
        Err(senko_images_engine::Error::Stale { .. })
    ));
    let long = "a".repeat(65);
    for label in ["", "Senko Edit", long.as_str(), "Line\nbreak"] {
        assert!(
            matches!(
                w.commit_steps(revision, label, &[invert()]),
                Err(senko_images_engine::Error::Invalid(_))
            ),
            "{label:?}"
        );
    }
    assert!(matches!(
        w.commit_steps(revision, "Adjust", &[]),
        Err(senko_images_engine::Error::Invalid(_))
    ));
    assert_eq!(w.revision(), revision);
    assert_eq!(w.preview().unwrap().rgba, before);
    // 64 bytes is still a label.
    w.commit_steps(revision, &"a".repeat(64), &[invert()])
        .unwrap();
    assert_eq!(w.revision(), revision + 1);
}

#[test]
fn commit_steps_respects_the_selection() {
    let (mut w, _) = red_layer_image();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":0,"y":0,"width":20,"height":20}),
    )
    .unwrap();
    w.commit_steps(
        w.revision(),
        "Adjust",
        &[step("image.adjustments.invert", json!({}))],
    )
    .unwrap();
    let preview = w.preview().unwrap();
    assert_eq!(preview.width, 40);
    assert_eq!(rgba_at(&preview.rgba, 40, 30, 10), &[255, 0, 0, 255]);
    assert_eq!(rgba_at(&preview.rgba, 40, 5, 10), &[0, 255, 255, 255]);
}

#[test]
fn commit_steps_keeps_an_ask_mark_usable() {
    let (mut w, _) = red_layer_image();
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    w.commit_steps(
        w.revision(),
        "Adjust",
        &[step("image.adjustments.invert", json!({}))],
    )
    .unwrap();
    let squashed = w
        .run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    assert_eq!(squashed["squashed"], true);
}

#[test]
fn history_jump_puts_a_floating_piece_back_first() {
    let mut w = Workspace::create(json!({"width":32,"height":32,"background":"white"})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let filled = w.preview().unwrap().rgba;
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":4,"y":4,"width":8,"height":8}),
    )
    .unwrap();
    w.run(w.revision(), "select.float", json!({"dx":5,"dy":0}))
        .unwrap();
    let history = w.inspect().unwrap()["history"].clone();
    assert_eq!(history.as_array().unwrap().len(), 3);
    // As Undo does, the piece goes back (no Move step), so the indices the panel showed still hold.
    let revision = w.revision();
    w.run(revision, "senko.history.jump", json!({"index":1}))
        .unwrap();
    assert_eq!(w.revision(), revision + 1);
    let inspected = w.inspect().unwrap();
    assert_eq!(inspected["history"].as_array().unwrap().len(), 2);
    assert_eq!(inspected["historyIndex"], 1);
    assert_eq!(inspected["redoHistory"], json!(["Rectangular Marquee"]));
    assert_eq!(w.preview().unwrap().rgba, filled);
    // Nothing floats any more: a sample is a read again.
    let revision = w.revision();
    w.run(revision, "document.sampleColor", json!({"x":1,"y":1}))
        .unwrap();
    assert_eq!(w.revision(), revision);
    // Floating again and jumping to the current step only puts the piece back.
    w.run(w.revision(), "senko.history.jump", json!({"index":2}))
        .unwrap();
    w.run(w.revision(), "select.float", json!({"dx":3,"dy":0}))
        .unwrap();
    w.run(w.revision(), "senko.history.jump", json!({"index":2}))
        .unwrap();
    assert_eq!(w.inspect().unwrap()["history"], history);
    assert_eq!(w.preview().unwrap().rgba, filled);
}

#[test]
fn history_jump_out_of_range_keeps_the_floating_piece() {
    let mut w = Workspace::create(json!({"width":32,"height":32,"background":"white"})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":4,"y":4,"width":8,"height":8}),
    )
    .unwrap();
    w.run(w.revision(), "select.float", json!({"dx":5,"dy":0}))
        .unwrap();
    let revision = w.revision();
    let before = w.inspect().unwrap();
    let floated = w.preview().unwrap().rgba;
    // A refused index changes nothing: the piece still floats where it was.
    assert!(matches!(
        w.run(revision, "senko.history.jump", json!({"index":9})),
        Err(senko_images_engine::Error::Invalid(_))
    ));
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
    assert_eq!(w.preview().unwrap().rgba, floated);
    // Still floating: a sample drops it first, which is an edit (a new revision).
    w.run(revision, "document.sampleColor", json!({"x":1,"y":1}))
        .unwrap();
    assert_eq!(w.revision(), revision + 1);
}

/// The inspection fields an undo must bring back exactly: everything but the History panel,
/// the live revision and session-wide state.
fn marked_view(w: &Workspace) -> serde_json::Value {
    let mut inspected = w.inspect().unwrap();
    let object = inspected.as_object_mut().unwrap();
    for key in [
        "revision",
        "history",
        "historyIndex",
        "redoHistory",
        "canUndo",
        "canRedo",
        "session",
        "warnings",
    ] {
        object.remove(key);
    }
    inspected
}

fn invalid<T: std::fmt::Debug>(result: senko_images_engine::Result<T>) -> bool {
    matches!(result, Err(senko_images_engine::Error::Invalid(_)))
}

#[test]
fn history_mark_squash_merges_steps() {
    let mut w = Workspace::create(json!({"width":32,"height":24,"background":"white"})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let revision = w.revision();
    let marked = w.run(revision, "senko.history.mark", json!({})).unwrap();
    // A mark only records: no new revision, no history step.
    assert_eq!(w.revision(), revision);
    let index = marked["historyIndex"].as_u64().unwrap();
    assert_eq!(json!(index), w.inspect().unwrap()["historyIndex"]);
    let pixels = w.preview().unwrap().rgba;
    let layers = w.inspect().unwrap()["layers"].as_array().unwrap().len();
    let view = marked_view(&w);
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":2,"y":2,"width":6,"height":6}),
    )
    .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Ask"}))
        .unwrap();
    let edited = marked_view(&w);
    let edited_pixels = w.preview().unwrap().rgba;
    let revision = w.revision();
    let squashed = w.run(revision, "senko.history.squash", json!({})).unwrap();
    assert_eq!(squashed["squashed"], true);
    assert_eq!(squashed["historyIndex"], json!(index + 1));
    assert_eq!(w.revision(), revision + 1);
    let inspected = w.inspect().unwrap();
    assert_eq!(inspected["historyIndex"], json!(index + 1));
    assert_eq!(
        inspected["history"].as_array().unwrap().last().unwrap(),
        "Senko Edit"
    );
    assert_eq!(inspected["redoHistory"], json!([]));
    // Selection, masks and the active layer stay as the steps left them.
    assert_eq!(marked_view(&w), edited);
    assert_eq!(w.preview().unwrap().rgba, edited_pixels);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, pixels);
    let inspected = w.inspect().unwrap();
    assert_eq!(inspected["layers"].as_array().unwrap().len(), layers);
    assert_eq!(inspected["redoHistory"].as_array().unwrap().len(), 1);
    assert_eq!(inspected["historyIndex"], json!(index));
    assert_eq!(marked_view(&w), view);
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    assert_eq!(marked_view(&w), edited);
}

#[test]
fn history_squash_without_change_is_noop() {
    let mut w = five_edits();
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    let revision = w.revision();
    let before = w.inspect().unwrap();
    let squashed = w.run(revision, "senko.history.squash", json!({})).unwrap();
    assert_eq!(squashed, json!({"squashed":false,"historyIndex":5}));
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
    // Back at the marked step through Undo is no change either; the marked History comes back,
    // so the undone step isn't redoable.
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    let marked = w.inspect().unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    let revision = w.revision();
    assert_eq!(
        w.inspect().unwrap()["redoHistory"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let squashed = w.run(revision, "senko.history.squash", json!({})).unwrap();
    assert_eq!(squashed["squashed"], false);
    assert_eq!(w.revision(), revision);
    let after = w.inspect().unwrap();
    assert_eq!(after["redoHistory"], marked["redoHistory"]);
    assert_eq!(after["history"], marked["history"]);
}

#[test]
fn history_squash_without_net_change_restores_redo() {
    let mut source =
        Workspace::create(json!({"width":16,"height":12,"background":"transparent"})).unwrap();
    source
        .run(source.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let image = source.export_png().unwrap();
    let mut w = five_edits();
    // The user's own undone step is on the redo stack before Ask starts.
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    let before = w.inspect().unwrap();
    let past = before["historyIndex"].clone();
    assert_eq!(before["redoHistory"].as_array().unwrap().len(), 1);
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    // A fill whose mask failed: placed, then taken back.
    w.place(w.revision(), "Senko fill.png", &image).unwrap();
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    let revision = w.revision();
    let squashed = w.run(revision, "senko.history.squash", json!({})).unwrap();
    assert_eq!(squashed["squashed"], false);
    assert_eq!(w.revision(), revision);
    let after = w.inspect().unwrap();
    assert_eq!(
        after["redoHistory"], before["redoHistory"],
        "the place isn't redoable"
    );
    assert_eq!(after["historyIndex"], past);
    assert_eq!(after["history"], before["history"]);
    assert_eq!(after["layers"], before["layers"]);
}

#[test]
fn history_unmark_clears_the_mark() {
    let mut w = five_edits();
    let revision = w.revision();
    // No mark at all: still fine, and at any revision.
    assert_eq!(
        w.run(revision + 7, "senko.history.unmark", json!({}))
            .unwrap(),
        json!({})
    );
    w.run(revision, "senko.history.mark", json!({})).unwrap();
    w.run(revision, "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    let revision = w.revision();
    let before = w.inspect().unwrap();
    w.run(revision, "senko.history.unmark", json!({})).unwrap();
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
    assert!(invalid(w.run(revision, "senko.history.squash", json!({}))));
    assert!(invalid(w.run(
        revision,
        "senko.history.unmark",
        json!({"x":1})
    )));
    assert!(
        !w.commands()
            .unwrap()
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["id"] == "senko.history.unmark")
    );
    let steps = vec![step("senko.history.unmark", json!({}))];
    assert!(invalid(w.prepare_batch(revision, &steps)));
    assert!(invalid(w.batch(revision, &steps)));
    assert!(invalid(w.stage_preview(revision, &steps)));
}

#[test]
fn history_mark_is_host_only() {
    let mut w = five_edits();
    let commands = w.commands().unwrap();
    for id in ["senko.history.mark", "senko.history.squash"] {
        assert!(!commands.as_array().unwrap().iter().any(|c| c["id"] == id));
    }
    let revision = w.revision();
    let before = w.inspect().unwrap();
    for id in ["senko.history.mark", "senko.history.squash"] {
        for steps in [
            vec![step(id, json!({}))],
            vec![
                step("edit.fill", json!({"color":"#00ff00"})),
                step(id, json!({})),
            ],
        ] {
            assert!(invalid(w.prepare_batch(revision, &steps)));
            assert!(invalid(w.batch(revision, &steps)));
            assert!(invalid(w.stage_preview(revision, &steps)));
        }
        for params in [json!([]), json!(1), json!({"index":1})] {
            assert!(invalid(w.run(revision, id, params)));
        }
    }
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
}

#[test]
fn history_squash_without_mark_errors() {
    let mut w = five_edits();
    let revision = w.revision();
    assert!(invalid(w.run(revision, "senko.history.squash", json!({}))));
    assert_eq!(w.revision(), revision);
    // A squash uses the mark up.
    w.run(revision, "senko.history.mark", json!({})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    w.run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    let revision = w.revision();
    let before = w.inspect().unwrap();
    assert!(invalid(w.run(revision, "senko.history.squash", json!({}))));
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
}

#[test]
fn history_jump_clears_mark() {
    let mut w = five_edits();
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    w.run(w.revision(), "senko.history.jump", json!({"index":6}))
        .unwrap();
    assert!(invalid(w.run(
        w.revision(),
        "senko.history.squash",
        json!({})
    )));
    // Undo below the mark clears it too, even when later steps climb back past it.
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ee"}))
        .unwrap();
    assert!(invalid(w.run(
        w.revision(),
        "senko.history.squash",
        json!({})
    )));
    // Undo and redo above the mark keep it.
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    let index = w.inspect().unwrap()["historyIndex"].as_u64().unwrap();
    for color in ["#010101", "#020202"] {
        w.run(w.revision(), "edit.fill", json!({"color":color}))
            .unwrap();
    }
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    let squashed = w
        .run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    assert_eq!(squashed, json!({"squashed":true,"historyIndex":index + 1}));
}

#[test]
fn history_squash_keeps_selection_and_saves_a_valid_file() {
    let mut w = Workspace::create(json!({"width":32,"height":24,"background":"white"})).unwrap();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":1,"y":1,"width":10,"height":10}),
    )
    .unwrap();
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    let view = marked_view(&w);
    assert!(view["selectionOutline"].is_array());
    let pixels = w.preview().unwrap().rgba;
    w.run(w.revision(), "layer.new.layer", json!({"name":"Ask"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":12,"y":4,"width":12,"height":12,"ellipse":true}),
    )
    .unwrap();
    let edited = marked_view(&w);
    let edited_pixels = w.preview().unwrap().rgba;
    w.run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    assert_eq!(marked_view(&w), edited);
    // Native save and the autosave transaction right after the squash.
    let saved = w.save_native().unwrap();
    let reopened = Workspace::open_native(&saved).unwrap();
    assert_eq!(reopened.preview().unwrap().rgba, edited_pixels);
    assert_eq!(
        reopened.inspect().unwrap()["layers"],
        w.inspect().unwrap()["layers"]
    );
    let revision = w.revision();
    let prepared = w
        .prepare_batch(revision, &[step("edit.fill", json!({"color":"#ff00ff"}))])
        .unwrap();
    Workspace::open_native(&prepared).unwrap();
    w.cancel_batch();
    // One Undo is exactly the marked state, selection and active layer included.
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(marked_view(&w), view);
    assert_eq!(w.preview().unwrap().rgba, pixels);
    let reopened = Workspace::open_native(&w.save_native().unwrap()).unwrap();
    assert_eq!(reopened.preview().unwrap().rgba, pixels);
}

#[test]
fn history_mark_stays_with_its_image_across_smart_contents() {
    let mut w = blank();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(
        w.revision(),
        "layer.smartObjects.convertToSmartObject",
        json!({}),
    )
    .unwrap();
    // Edited contents saved back to the image squash with the image's own steps.
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    let index = w.inspect().unwrap()["historyIndex"].as_u64().unwrap();
    let pixels = w.project_preview().unwrap().rgba;
    let view = marked_view(&w);
    w.run(w.revision(), "layer.smartObjects.editContents", json!({}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
        .unwrap();
    w.run(w.revision(), "senko.closeContents", json!({}))
        .unwrap();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Ask"}))
        .unwrap();
    let squashed = w
        .run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    assert_eq!(squashed, json!({"squashed":true,"historyIndex":index + 1}));
    assert_ne!(w.project_preview().unwrap().rgba, pixels);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.project_preview().unwrap().rgba, pixels);
    assert_eq!(marked_view(&w), view);
    // A squash while the contents canvas is still open would fold another document's steps:
    // it is refused and the mark is used up, leaving every step undoable on its own.
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    w.run(w.revision(), "layer.smartObjects.editContents", json!({}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    let revision = w.revision();
    let before = w.inspect().unwrap();
    assert!(invalid(w.run(revision, "senko.history.squash", json!({}))));
    assert_eq!(w.revision(), revision);
    assert_eq!(w.inspect().unwrap(), before);
    w.run(w.revision(), "senko.closeContents", json!({}))
        .unwrap();
    assert!(invalid(w.run(
        w.revision(),
        "senko.history.squash",
        json!({})
    )));
    // A mark set inside the contents is cleared once that canvas closes.
    w.run(w.revision(), "layer.smartObjects.editContents", json!({}))
        .unwrap();
    w.run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
        .unwrap();
    w.run(w.revision(), "senko.closeContents", json!({}))
        .unwrap();
    assert!(invalid(w.run(
        w.revision(),
        "senko.history.squash",
        json!({})
    )));
}

#[test]
fn history_mark_drops_a_floating_piece_first() {
    let mut w = Workspace::create(json!({"width":32,"height":32,"background":"white"})).unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    w.run(
        w.revision(),
        "select.rect",
        json!({"x":4,"y":4,"width":8,"height":8}),
    )
    .unwrap();
    w.run(w.revision(), "select.float", json!({"dx":5,"dy":0}))
        .unwrap();
    let revision = w.revision();
    // As any other command does, the mark drops the piece (a Move step) and takes a revision.
    let marked = w.run(revision, "senko.history.mark", json!({})).unwrap();
    assert_eq!(w.revision(), revision + 1);
    let inspected = w.inspect().unwrap();
    assert_eq!(
        inspected["history"].as_array().unwrap().last().unwrap(),
        "Move"
    );
    assert_eq!(marked["historyIndex"], inspected["historyIndex"]);
    let pixels = w.preview().unwrap().rgba;
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    w.run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, pixels);
}

#[test]
fn history_trim_during_ask_keeps_the_mark() {
    // 16 MP: each full-canvas 8-bit raster is 64 MiB of the 256 MiB History budget. Going to
    // 16 bits doubles the canvas, so that step's trim drops states below the mark with no Undo.
    let mut w =
        Workspace::create(json!({"width":4096,"height":4096,"background":"white"})).unwrap();
    for color in ["#110000", "#220000", "#330000", "#440000"] {
        w.run(w.revision(), "edit.fill", json!({"color":color}))
            .unwrap();
    }
    let marked = w
        .run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    let index = marked["historyIndex"].as_u64().unwrap();
    let pixels = w.preview().unwrap().rgba;
    let view = marked_view(&w);
    w.run(w.revision(), "image.mode.bits16", json!({})).unwrap();
    let trimmed = w.inspect().unwrap();
    assert!(
        trimmed["historyIndex"].as_u64().unwrap() < index,
        "the budget trimmed below the mark"
    );
    assert_eq!(trimmed["redoHistory"], json!([]));
    w.run(w.revision(), "layer.new.layer", json!({"name":"Ask"}))
        .unwrap();
    w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
        .unwrap();
    let edited_pixels = w.preview().unwrap().rgba;
    let edited = marked_view(&w);
    let squashed = w
        .run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    assert_eq!(squashed["squashed"], true);
    let inspected = w.inspect().unwrap();
    assert_eq!(
        inspected["history"].as_array().unwrap().last().unwrap(),
        "Senko Edit"
    );
    assert_eq!(marked_view(&w), edited);
    assert_eq!(w.preview().unwrap().rgba, edited_pixels);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, pixels);
    assert_eq!(marked_view(&w), view);
}

#[test]
fn history_mark_batch_place_squash() {
    let mut source =
        Workspace::create(json!({"width":16,"height":12,"background":"transparent"})).unwrap();
    source
        .run(source.revision(), "edit.fill", json!({"color":"#ff0000"}))
        .unwrap();
    let image = source.export_png().unwrap();
    let mut w = Workspace::create(json!({"width":32,"height":24,"background":"white"})).unwrap();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Base"}))
        .unwrap();
    let marked = w
        .run(w.revision(), "senko.history.mark", json!({}))
        .unwrap();
    let index = marked["historyIndex"].as_u64().unwrap();
    let pixels = w.preview().unwrap().rgba;
    let view = marked_view(&w);
    // The Ask path: an agent-style edit (its own "Senko Edit"), a placed result, then a command.
    w.batch(
        w.revision(),
        &[
            step("select.rect", json!({"x":2,"y":2,"width":8,"height":8})),
            step("edit.fill", json!({"color":"#00ff00"})),
        ],
    )
    .unwrap();
    w.place(w.revision(), "Result.png", &image).unwrap();
    w.run(w.revision(), "layer.new.layer", json!({"name":"Notes"}))
        .unwrap();
    // Two layers selected at the end: redo must bring that selection back.
    let base = layer_id(&w, "Base");
    w.run(
        w.revision(),
        "layer.select",
        json!({"layer":base,"mode":"toggle"}),
    )
    .unwrap();
    let edited = marked_view(&w);
    assert_eq!(edited["selectedLayers"].as_array().unwrap().len(), 2);
    let edited_pixels = w.preview().unwrap().rgba;
    let squashed = w
        .run(w.revision(), "senko.history.squash", json!({}))
        .unwrap();
    assert_eq!(squashed, json!({"squashed":true,"historyIndex":index + 1}));
    assert_eq!(marked_view(&w), edited);
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, pixels);
    assert_eq!(marked_view(&w), view);
    w.run(w.revision(), "edit.redo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().rgba, edited_pixels);
    let redone = marked_view(&w);
    assert_eq!(redone["layers"], edited["layers"]);
    assert_eq!(redone["selectedLayers"], edited["selectedLayers"]);
    assert_eq!(redone["activeLayer"], edited["activeLayer"]);
}

#[test]
fn history_delete_and_purge_below_the_mark_clear_it() {
    for (id, params) in [
        ("history.deleteState", json!({"state":3})),
        ("edit.purge.histories", json!({})),
    ] {
        let mut w = five_edits();
        w.run(w.revision(), "senko.history.mark", json!({}))
            .unwrap();
        w.run(w.revision(), "edit.fill", json!({"color":"#00ff00"}))
            .unwrap();
        w.run(w.revision(), id, params).unwrap();
        w.run(w.revision(), "edit.fill", json!({"color":"#0000ff"}))
            .unwrap();
        assert!(
            invalid(w.run(w.revision(), "senko.history.squash", json!({}))),
            "{id}"
        );
    }
}

/// A scan as a PNG: `photo` (x, y, width, height) of busy colours on tinted, noisy, unevenly lit
/// paper with a few dust specks. `sky` rows at the photo's top are one pale colour.
fn scan(size: (u32, u32), photo: (u32, u32, u32, u32), sky: u32) -> Vec<u8> {
    let (w, h) = size;
    let mut seed = 7u32;
    let mut noise = move |span: u32| {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (seed >> 16) % span
    };
    let mut rgb = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            let inside =
                x >= photo.0 && y >= photo.1 && x < photo.0 + photo.2 && y < photo.1 + photo.3;
            let shade = noise(7) + 14 * (w - x) / w;
            let pixel = if inside && y < photo.1 + sky {
                [205, 222, 236]
            } else if inside {
                [60 + noise(150), 20 + (x * 3 + y) % 120, 20 + (y * 5) % 140]
            } else if noise(900) == 0 {
                [90, 90, 90]
            } else {
                [234 - shade, 254 - shade, 253 - shade]
            };
            rgb.extend(pixel.map(|v| v as u8));
        }
    }
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, w, h);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&rgb).unwrap();
    writer.finish().unwrap();
    out
}

fn trim_scan(bytes: &[u8]) -> (Workspace, u32, u32) {
    let mut w = Workspace::import_png(bytes).unwrap();
    let step = step("image.trim", json!({"basedOn":"border"}));
    w.batch(w.revision(), &[step]).unwrap();
    let preview = w.preview().unwrap();
    (w, preview.width, preview.height)
}

#[test]
fn trimming_a_scan_border_finds_a_photo_in_the_corner_or_the_middle() {
    let bytes = scan((394, 512), (0, 0, 368, 279), 0);
    let mut plain = Workspace::import_png(&bytes).unwrap();
    plain
        .run(
            plain.revision(),
            "image.trim",
            json!({"basedOn":"bottomRight"}),
        )
        .unwrap();
    let kept = plain.preview().unwrap();
    assert!(kept.height > 500, "the exact Trim leaves scanned paper");

    let (mut w, width, height) = trim_scan(&bytes);
    assert!((364..=368).contains(&width), "{width}");
    assert!((275..=279).contains(&height), "{height}");
    w.run(w.revision(), "edit.undo", json!({})).unwrap();
    assert_eq!(w.preview().unwrap().height, 512, "one Undo step");

    let (_, width, height) = trim_scan(&scan((400, 300), (50, 40, 240, 180), 0));
    assert!((236..=240).contains(&width), "{width}");
    assert!((176..=180).contains(&height), "{height}");
}

#[test]
fn trimming_a_scan_border_keeps_a_pale_sky_and_refuses_without_a_border() {
    let (_, _, height) = trim_scan(&scan((400, 300), (50, 40, 240, 180), 40));
    assert!((174..=180).contains(&height), "the sky stays: {height}");

    for bytes in [
        scan((200, 150), (0, 0, 200, 150), 0),
        scan((200, 150), (0, 0, 0, 0), 0),
    ] {
        let mut w = Workspace::import_png(&bytes).unwrap();
        let before = w.revision();
        let error = w
            .run(before, "image.trim", json!({"basedOn":"border"}))
            .unwrap_err();
        assert!(error.to_string().contains("border"), "{error}");
        assert_eq!(w.revision(), before);
        assert_eq!(w.preview().unwrap().width, 200);
    }
    let commands = blank().commands().unwrap();
    let trim = commands
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == "image.trim")
        .unwrap();
    assert!(trim["params"].as_str().unwrap().contains("border"));
}

#[test]
fn commands_say_whether_a_batch_takes_them() {
    let w = blank();
    let commands = w.commands().unwrap();
    let batch = |id: &str| {
        commands
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["id"] == id)
            .unwrap()["batch"]
            .as_bool()
            .unwrap()
    };
    for id in [
        "tools.setColors",
        "prefs.set",
        "actions.play",
        "image.duplicate",
        "channel.split",
    ] {
        assert!(!batch(id), "{id}");
    }
    for id in ["image.crop", "select.subject", "document.sampleColor"] {
        assert!(batch(id), "{id}");
    }
}

#[test]
fn a_filter_on_an_adjustment_layer_names_the_layer_with_pixels() {
    let mut w = Workspace::import_png(&scan((64, 48), (0, 0, 64, 48), 0)).unwrap();
    let photo = w.inspect().unwrap()["activeLayer"].as_u64().unwrap();
    let adjustment = step("layer.newAdjustmentLayer.colorBalance", json!({}));
    w.batch(w.revision(), &[adjustment]).unwrap();
    for (id, params) in [
        ("filter.blur.gaussianBlur", json!({"radius":3})),
        ("image.autoTone", json!({})),
        ("layer.removeBackground", json!({})),
    ] {
        let error = w
            .batch(w.revision(), &[step(id, params.clone())])
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(&format!("layer.select with {{\"layer\":{photo}}}")),
            "{id}: {error}"
        );
    }
    let blur = [
        step("layer.select", json!({"layer":photo})),
        step("filter.blur.gaussianBlur", json!({"radius":3})),
    ];
    w.batch(w.revision(), &blur).unwrap();
}
