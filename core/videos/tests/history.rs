use senko_videos::workspace::Workspace;
use serde_json::{Value, json};
use std::{
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

struct Folder(PathBuf);
impl Folder {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!(
            "senko-videos-history-{}-{}",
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
        Some(&json!({"name":"History test","width":160,"height":90,"fps":24,"video":1,"audio":1})),
    )
    .unwrap()
}
fn edit(workspace: &mut Workspace, id: &str, params: Value) -> Value {
    workspace.execute(workspace.revision(), id, params).unwrap()
}
fn matte(workspace: &mut Workspace, seconds: u32) {
    edit(
        workspace,
        "file.newColorMatte",
        json!({"color":"#af451f","seconds":seconds}),
    );
}
fn jump(workspace: &mut Workspace, index: u64) -> Result<Value, String> {
    workspace.host(
        workspace.revision(),
        &json!({"op":"historyJump","index":index}),
    )
}
/// The project as the editor shows it, without the dirty flag.
fn state(workspace: &mut Workspace) -> String {
    let mut project = workspace.inspect().unwrap()["project"].clone();
    project["dirty"] = Value::Null;
    project["revision"] = Value::Null;
    project.to_string()
}
fn labels(value: &Value) -> Vec<String> {
    value
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l.as_str().unwrap().to_string())
        .collect()
}

#[test]
fn history_in_snapshot_lists_past_and_redo() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let base = workspace.inspect().unwrap()["history"]["past"]
        .as_array()
        .unwrap()
        .len();
    matte(&mut workspace, 1);
    edit(&mut workspace, "project.rename", json!({"name":"Second"}));
    edit(&mut workspace, "project.rename", json!({"name":"Third"}));
    let undone = edit(&mut workspace, "edit.undo", json!({}));
    let history = &undone["history"];
    assert_eq!(history["past"].as_array().unwrap().len(), base + 2);
    assert_eq!(labels(&history["redo"]), vec!["Rename Project"]);
    assert_eq!(labels(&history["past"])[base], "New Color Matte");
}

#[test]
fn history_jump_reaches_target_in_one_revision() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let base = workspace.inspect().unwrap()["history"]["past"]
        .as_array()
        .unwrap()
        .len() as u64;
    let mut states = vec![state(&mut workspace)];
    for seconds in 1..=4 {
        matte(&mut workspace, seconds);
        states.push(state(&mut workspace));
    }
    let before = workspace.revision();
    let result = jump(&mut workspace, base + 1).unwrap();
    assert_eq!(workspace.revision(), before + 1);
    assert_eq!(result["revision"], json!(before + 1));
    assert_eq!(result["index"], json!(base + 1));
    let history = &result["history"];
    assert_eq!(history["past"].as_array().unwrap().len() as u64, base + 1);
    assert_eq!(history["redo"].as_array().unwrap().len(), 3);
    assert_eq!(state(&mut workspace), states[1]);

    let before = workspace.revision();
    let result = jump(&mut workspace, base + 4).unwrap();
    assert_eq!(workspace.revision(), before + 1);
    assert_eq!(result["history"]["redo"].as_array().unwrap().len(), 0);
    assert_eq!(state(&mut workspace), states[4]);
}

#[test]
fn history_jump_out_of_range_is_refused() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    matte(&mut workspace, 2);
    edit(&mut workspace, "edit.undo", json!({}));
    let history = workspace.inspect().unwrap()["history"].clone();
    let past = history["past"].as_array().unwrap().len() as u64;
    let redo = history["redo"].as_array().unwrap().len() as u64;
    let revision = workspace.revision();
    let shown = state(&mut workspace);
    assert!(jump(&mut workspace, past + redo + 1).is_err());
    assert!(jump(&mut workspace, past).is_err());
    assert!(
        workspace
            .host(revision, &json!({"op":"historyJump"}))
            .is_err()
    );
    assert_eq!(workspace.revision(), revision);
    assert_eq!(state(&mut workspace), shown);
}

#[test]
fn history_jump_is_not_an_agent_command() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    let commands = workspace.commands().to_string();
    assert!(!commands.contains("historyJump"));
    let revision = workspace.revision();
    // The agent's `run` is `execute` with the command id.
    assert!(
        workspace
            .execute(revision, "historyJump", json!({"index":0}))
            .is_err()
    );
    assert_eq!(workspace.revision(), revision);
}

#[test]
fn in_out_points_in_snapshot() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let snapshot = workspace.inspect().unwrap();
    assert!(snapshot["inPoint"].is_null() && snapshot["outPoint"].is_null());
    edit(&mut workspace, "markers.markIn", json!({"time":48000}));
    edit(&mut workspace, "markers.markOut", json!({"time":96000}));
    let snapshot = workspace.inspect().unwrap();
    assert_eq!(snapshot["inPoint"], json!(48000));
    assert_eq!(snapshot["outPoint"], json!(96000));
}

#[test]
fn history_redo_lists_next_redo_first_and_jump_reaches_the_base() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    edit(&mut workspace, "project.rename", json!({"name":"Second"}));
    edit(&mut workspace, "markers.markIn", json!({"time":48000}));
    let full_state = state(&mut workspace);
    edit(&mut workspace, "edit.undo", json!({}));
    let undone = edit(&mut workspace, "edit.undo", json!({}));
    // The undone steps come back in the order they redo: Rename Project, then Mark In.
    assert_eq!(
        labels(&undone["history"]["redo"]),
        vec!["Rename Project", "Mark In"]
    );
    let past = undone["history"]["past"].as_array().unwrap().len() as u64;
    let before = workspace.revision();
    let result = jump(&mut workspace, 0).unwrap();
    assert!(past > 0);
    assert_eq!(workspace.revision(), before + 1);
    assert_eq!(result["history"]["past"].as_array().unwrap().len(), 0);
    assert_eq!(
        labels(&result["history"]["redo"]),
        vec![
            "New Sequence",
            "New Color Matte",
            "Rename Project",
            "Mark In"
        ]
        .into_iter()
        .map(String::from)
        .collect::<Vec<_>>()
    );
    // Row 0 is before the new project's own first step; redoing everything comes back.
    let end = result["history"]["redo"].as_array().unwrap().len() as u64;
    jump(&mut workspace, end).unwrap();
    // FilmCraft's undo does not restore the active sequence (editor state, not history), exactly
    // as step-by-step undo/redo behave; the project itself matches.
    let mut after: Value = serde_json::from_str(&state(&mut workspace)).unwrap();
    let mut full: Value = serde_json::from_str(&full_state).unwrap();
    after["activeSequence"] = Value::Null;
    full["activeSequence"] = Value::Null;
    assert_eq!(after, full);
}

#[test]
fn history_jump_across_a_lut_import_bumps_the_cache_epoch() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let lut = folder.0.join("look.cube");
    let mut cube = String::from("LUT_3D_SIZE 2\n");
    for b in 0..2 {
        for g in 0..2 {
            for r in 0..2 {
                cube.push_str(&format!("{r}.0 {g}.0 {b}.0\n"));
            }
        }
    }
    std::fs::write(&lut, cube).unwrap();
    let base = workspace.inspect().unwrap()["history"]["past"]
        .as_array()
        .unwrap()
        .len() as u64;
    workspace.test_import_lut(lut.to_str().unwrap()).unwrap();
    let imported = workspace.inspect().unwrap();
    assert_eq!(
        imported["history"]["past"].as_array().unwrap().len() as u64,
        base + 1
    );
    let epoch = workspace.test_cache_epoch();
    jump(&mut workspace, base).unwrap();
    assert_eq!(workspace.test_cache_epoch(), epoch + 1);
    jump(&mut workspace, base + 1).unwrap();
    assert_eq!(workspace.test_cache_epoch(), epoch + 2);
    // A jump that leaves the LUTs alone keeps the epoch.
    edit(&mut workspace, "project.rename", json!({"name":"Renamed"}));
    jump(&mut workspace, base + 1).unwrap();
    assert_eq!(workspace.test_cache_epoch(), epoch + 2);
}

/// A failure after the walk (the save) restores the project, history and revision. The walk
/// itself cannot fail: it runs exactly the undo/redo counts the history's own lengths give.
#[test]
fn history_jump_restores_everything_when_the_save_fails() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    matte(&mut workspace, 2);
    let revision = workspace.revision();
    let shown = state(&mut workspace);
    let history = workspace.inspect().unwrap()["history"].clone();
    std::fs::remove_dir_all(&folder.0).unwrap();
    assert!(jump(&mut workspace, 0).is_err());
    assert_eq!(workspace.revision(), revision);
    assert_eq!(state(&mut workspace), shown);
    assert_eq!(workspace.inspect().unwrap()["history"], history);
}

fn host(workspace: &mut Workspace, input: Value) -> Result<Value, String> {
    workspace.host(workspace.revision(), &input)
}
fn past(workspace: &mut Workspace) -> Vec<String> {
    labels(&workspace.inspect().unwrap()["history"]["past"])
}
/// The project without the active sequence, which FilmCraft's undo leaves alone (editor state).
fn project(workspace: &mut Workspace) -> Value {
    let mut value: Value = serde_json::from_str(&state(workspace)).unwrap();
    value["activeSequence"] = Value::Null;
    value
}

#[test]
fn mark_squash_merges_steps() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    let before = past(&mut workspace);
    let marked = project(&mut workspace);
    assert_eq!(
        host(&mut workspace, json!({"op":"historyMark"})).unwrap(),
        json!({"marked":true})
    );
    matte(&mut workspace, 2);
    edit(&mut workspace, "project.rename", json!({"name":"Asked"}));
    edit(&mut workspace, "markers.markIn", json!({"time":48000}));
    let edited = project(&mut workspace);
    let revision = workspace.revision();
    let squashed = host(
        &mut workspace,
        json!({"op":"historySquash","label":"Senko Edit"}),
    )
    .unwrap();
    assert_eq!(squashed["squashed"], json!(true));
    assert_eq!(squashed["revision"], json!(revision + 1));
    assert_eq!(workspace.revision(), revision + 1);
    let after = past(&mut workspace);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after[..before.len()], before[..]);
    assert_eq!(after.last().unwrap(), "Senko Edit");
    assert!(squashed["history"]["redo"].as_array().unwrap().is_empty());
    assert_eq!(project(&mut workspace), edited);
    // The mark is used up.
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
    edit(&mut workspace, "edit.undo", json!({}));
    assert_eq!(project(&mut workspace), marked);
    assert_eq!(past(&mut workspace), before);
}

#[test]
fn squash_without_change_is_noop() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    let before = past(&mut workspace);
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    let revision = workspace.revision();
    let result = host(
        &mut workspace,
        json!({"op":"historySquash","label":"Senko Edit"}),
    )
    .unwrap();
    assert_eq!(result["squashed"], json!(false));
    assert_eq!(workspace.revision(), revision);
    assert_eq!(past(&mut workspace), before);

    // Every step undone again is no net change either.
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    matte(&mut workspace, 2);
    edit(&mut workspace, "edit.undo", json!({}));
    let revision = workspace.revision();
    let result = host(
        &mut workspace,
        json!({"op":"historySquash","label":"Senko Edit"}),
    )
    .unwrap();
    assert_eq!(result["squashed"], json!(false));
    assert_eq!(workspace.revision(), revision);
    assert_eq!(past(&mut workspace), before);
}

#[test]
fn squash_after_mark_trimmed_is_refused() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    workspace.test_set_history_limit(3);
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    for seconds in 1..=4 {
        matte(&mut workspace, seconds);
    }
    let steps = past(&mut workspace);
    assert_eq!(steps.len(), 3);
    let shown = project(&mut workspace);
    let revision = workspace.revision();
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
    assert_eq!(workspace.revision(), revision);
    assert_eq!(past(&mut workspace), steps);
    assert_eq!(project(&mut workspace), shown);
    // The mark is used up: the same squash finds nothing to combine.
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
}

#[test]
fn undo_below_mark_clears_it() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    matte(&mut workspace, 2);
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    edit(&mut workspace, "edit.undo", json!({}));
    // Redoing back above it does not bring the mark back.
    edit(&mut workspace, "edit.redo", json!({}));
    matte(&mut workspace, 3);
    let steps = past(&mut workspace);
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
    assert_eq!(past(&mut workspace), steps);

    // A jump below the mark clears it too.
    let len = steps.len() as u64;
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    jump(&mut workspace, len - 1).unwrap();
    jump(&mut workspace, len).unwrap();
    matte(&mut workspace, 4);
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
}

#[test]
fn unmark_never_fails() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let revision = workspace.revision();
    // No mark, and at a stale revision.
    assert_eq!(
        workspace
            .host(revision + 7, &json!({"op":"historyUnmark"}))
            .unwrap(),
        json!({})
    );
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    matte(&mut workspace, 1);
    let steps = past(&mut workspace);
    assert_eq!(
        workspace.host(0, &json!({"op":"historyUnmark"})).unwrap(),
        json!({})
    );
    assert_eq!(workspace.revision(), revision + 1);
    assert_eq!(past(&mut workspace), steps);
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
}

#[test]
fn batch_is_one_step_and_all_or_nothing() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let before = past(&mut workspace);
    let revision = workspace.revision();
    let result = host(
        &mut workspace,
        json!({"op":"batch","label":"Senko Edit","commands":[
            {"id":"file.newColorMatte","params":{"seconds":1}},
            {"id":"project.rename","params":{"name":"Batched"}},
            {"id":"markers.markIn","params":{"time":48000}},
        ]}),
    )
    .unwrap();
    assert_eq!(workspace.revision(), revision + 1);
    assert_eq!(result["revision"], json!(revision + 1));
    assert_eq!(result["output"]["outputs"].as_array().unwrap().len(), 3);
    let after = past(&mut workspace);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(after.last().unwrap(), "Senko Edit");
    assert_eq!(result["project"]["name"], json!("Batched"));
    assert_eq!(result["inPoint"], json!(48000));
    // The save holds the batch.
    let mut reopened = Workspace::open(&folder.0, None).unwrap();
    assert_eq!(
        reopened.inspect().unwrap()["project"]["name"],
        json!("Batched")
    );
    drop(reopened);

    let steps = past(&mut workspace);
    let shown = project(&mut workspace);
    let revision = workspace.revision();
    let error = host(
        &mut workspace,
        json!({"op":"batch","label":"Senko Edit","commands":[
            {"id":"file.newColorMatte","params":{"seconds":2}},
            {"id":"project.rename","params":{"name":"Never"}},
            {"id":"project.rename","params":{"name":"   "}},
        ]}),
    )
    .unwrap_err();
    assert!(error.contains("index:2"), "{error}");
    assert_eq!(workspace.revision(), revision);
    assert_eq!(past(&mut workspace), steps);
    assert_eq!(project(&mut workspace), shown);

    // One undo takes the whole batch back.
    edit(&mut workspace, "edit.undo", json!({}));
    assert_eq!(past(&mut workspace), before);
    assert_eq!(workspace.inspect().unwrap()["inPoint"], Value::Null);
}

#[test]
fn batch_refuses_history_and_senko_ids() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    let steps = past(&mut workspace);
    let revision = workspace.revision();
    for id in [
        "edit.undo",
        "edit.redo",
        "history.list",
        "senko.history.mark",
        "historyJump",
        "export.start",
    ] {
        let error = host(
            &mut workspace,
            json!({"op":"batch","label":"Senko Edit","commands":[
                {"id":"project.rename","params":{"name":"Never"}},
                {"id":id,"params":{}},
            ]}),
        )
        .unwrap_err();
        assert!(error.contains("index:1"), "{id}: {error}");
    }
    for commands in [json!([]), json!(vec![json!({"id":"edit.selectAll"}); 101])] {
        assert!(
            host(
                &mut workspace,
                json!({"op":"batch","label":"Senko Edit","commands":commands})
            )
            .is_err()
        );
    }
    assert!(
        host(
            &mut workspace,
            json!({"op":"batch","commands":[{"id":"project.rename","params":{"name":"Never"}}]})
        )
        .is_err()
    );
    assert_eq!(workspace.revision(), revision);
    assert_eq!(past(&mut workspace), steps);
}

#[test]
fn new_ops_are_host_only() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    let ids: Vec<String> = workspace
        .commands()
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
    let revision = workspace.revision();
    for op in ["historyMark", "historySquash", "historyUnmark", "batch"] {
        assert!(!ids.iter().any(|id| id == op), "{op}");
        // The agent's `run` is `execute` with the command id.
        assert!(
            workspace
                .execute(revision, op, json!({"label":"Senko Edit","commands":[]}))
                .is_err(),
            "{op}"
        );
    }
    assert_eq!(workspace.revision(), revision);
}

fn serial(workspace: &mut Workspace) -> u64 {
    workspace.inspect().unwrap()["history"]["serial"]
        .as_u64()
        .unwrap()
}

/// At a full History the limit's trim moves the marked project down one step: squash finds it.
#[test]
fn squash_at_full_history_succeeds() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    workspace.test_set_history_limit(3);
    for seconds in 1..=3 {
        matte(&mut workspace, seconds);
    }
    assert_eq!(past(&mut workspace).len(), 3);
    let marked = project(&mut workspace);
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    edit(&mut workspace, "project.rename", json!({"name":"Asked"}));
    let edited = project(&mut workspace);
    let squashed = host(
        &mut workspace,
        json!({"op":"historySquash","label":"Senko Edit"}),
    )
    .unwrap();
    assert_eq!(squashed["squashed"], json!(true));
    let steps = past(&mut workspace);
    assert_eq!(steps.len(), 3);
    assert_eq!(steps.last().unwrap(), "Senko Edit");
    assert_eq!(project(&mut workspace), edited);
    edit(&mut workspace, "edit.undo", json!({}));
    assert_eq!(project(&mut workspace), marked);

    // Several Ask steps at the limit fold too, as long as the marked project is still there.
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    matte(&mut workspace, 4);
    matte(&mut workspace, 5);
    let squashed = host(
        &mut workspace,
        json!({"op":"historySquash","label":"Senko Edit"}),
    )
    .unwrap();
    assert_eq!(squashed["squashed"], json!(true));
}

#[test]
fn history_serial_counts_pushes_only() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    workspace.test_set_history_limit(3);
    for seconds in 1..=3 {
        matte(&mut workspace, seconds);
    }
    let full = serial(&mut workspace);
    // A push at the limit trims one step: `past` keeps its length and its last label.
    let steps = past(&mut workspace);
    matte(&mut workspace, 4);
    assert_eq!(past(&mut workspace), steps);
    assert_eq!(serial(&mut workspace), full + 1);
    edit(&mut workspace, "edit.undo", json!({}));
    assert_eq!(serial(&mut workspace), full + 1);
    edit(&mut workspace, "edit.redo", json!({}));
    assert_eq!(serial(&mut workspace), full + 1);
    jump(&mut workspace, 1).unwrap();
    assert_eq!(serial(&mut workspace), full + 1);
    jump(&mut workspace, 3).unwrap();
    assert_eq!(serial(&mut workspace), full + 1);
    // State-only changes are not pushes.
    edit(&mut workspace, "playhead.set", json!({"time":24000}));
    assert_eq!(serial(&mut workspace), full + 1);
    // A batch is one push, and so is a squash.
    host(
        &mut workspace,
        json!({"op":"batch","label":"Senko Edit","commands":[
            {"id":"project.rename","params":{"name":"One"}},
            {"id":"project.rename","params":{"name":"Two"}},
        ]}),
    )
    .unwrap();
    assert_eq!(serial(&mut workspace), full + 2);
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    matte(&mut workspace, 5);
    matte(&mut workspace, 6);
    assert_eq!(serial(&mut workspace), full + 4);
    host(
        &mut workspace,
        json!({"op":"historySquash","label":"Senko Edit"}),
    )
    .unwrap();
    assert_eq!(serial(&mut workspace), full + 5);
    // A failed edit takes nothing.
    assert!(
        workspace
            .execute(workspace.revision(), "project.rename", json!({"name":" "}))
            .is_err()
    );
    assert_eq!(serial(&mut workspace), full + 5);
}

#[test]
fn batch_of_100_commands_is_accepted() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let before = past(&mut workspace);
    let commands: Vec<Value> = (0..100)
        .map(|i| json!({"id":"project.rename","params":{"name":format!("Name {i}")}}))
        .collect();
    let result = host(
        &mut workspace,
        json!({"op":"batch","label":"Senko Edit","commands":commands}),
    )
    .unwrap();
    assert_eq!(result["output"]["outputs"].as_array().unwrap().len(), 100);
    assert_eq!(result["project"]["name"], json!("Name 99"));
    assert_eq!(past(&mut workspace).len(), before.len() + 1);
}

#[test]
fn batch_of_editor_state_only_adds_no_step() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 2);
    let steps = past(&mut workspace);
    let revision = workspace.revision();
    let result = host(
        &mut workspace,
        json!({"op":"batch","label":"Senko Edit","commands":[
            {"id":"playhead.set","params":{"time":24000}},
        ]}),
    )
    .unwrap();
    assert_eq!(result["output"]["changed"], json!(false));
    assert_eq!(workspace.revision(), revision + 1);
    assert_eq!(past(&mut workspace), steps);
}

#[test]
fn failed_batch_keeps_the_cache_epoch() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    let epoch = workspace.test_cache_epoch();
    assert!(
        host(
            &mut workspace,
            json!({"op":"batch","label":"Senko Edit","commands":[
                {"id":"file.newColorMatte","params":{"seconds":1}},
                {"id":"edit.undo","params":{}},
            ]}),
        )
        .is_err()
    );
    assert_eq!(workspace.test_cache_epoch(), epoch);
}

#[test]
fn squash_restores_history_when_the_save_fails() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    matte(&mut workspace, 1);
    matte(&mut workspace, 2);
    let revision = workspace.revision();
    let history = workspace.inspect().unwrap()["history"].clone();
    std::fs::remove_dir_all(&folder.0).unwrap();
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
    assert_eq!(workspace.revision(), revision);
    assert_eq!(workspace.inspect().unwrap()["history"], history);
}

#[test]
fn history_limit_test_op_trims_and_squash_refuses_after_trim() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    for seconds in 1..=3 {
        matte(&mut workspace, seconds);
    }
    let serial = workspace.inspect().unwrap()["history"]["serial"].clone();
    let revision = workspace.revision();
    let last = past(&mut workspace).last().cloned();
    assert!(host(&mut workspace, json!({"op":"historyLimitTest","limit":0})).is_err());
    assert!(host(&mut workspace, json!({"op":"historyLimitTest","limit":51})).is_err());
    assert_eq!(
        host(&mut workspace, json!({"op":"historyLimitTest","limit":1})).unwrap(),
        json!({"limit":1})
    );
    assert_eq!(past(&mut workspace).len(), 1, "trimmed to the limit now");
    assert_eq!(past(&mut workspace).last().cloned(), last);
    assert_eq!(workspace.revision(), revision, "no revision");
    assert_eq!(
        workspace.inspect().unwrap()["history"]["serial"],
        serial,
        "no push"
    );
    // Two batches at limit 1 trim the marked project out: the squash refuses, History stays.
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    for seconds in [4, 5] {
        host(
            &mut workspace,
            json!({"op":"batch","label":"Senko Edit","commands":[{"id":"file.newColorMatte","params":{"color":"#2040c0","seconds":seconds}}]}),
        )
        .unwrap();
    }
    let steps = past(&mut workspace);
    assert_eq!(steps, vec!["Senko Edit".to_string()]);
    assert!(
        host(
            &mut workspace,
            json!({"op":"historySquash","label":"Senko Edit"})
        )
        .is_err()
    );
    assert_eq!(past(&mut workspace), steps);
}

/// A background job (mask tracking) pushes History on `poll_jobs`, outside `finish_edit`: the
/// serial still counts it, and the next edit counts as its own push.
#[test]
fn serial_counts_push_after_background_job() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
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
    std::fs::write(folder.0.join("assets/pattern.png"), bytes).unwrap();
    let item = workspace
        .import(workspace.revision(), "pattern.png")
        .unwrap()["output"]["items"][0]
        .clone();
    edit(
        &mut workspace,
        "timeline.place",
        json!({"item":item,"track":"V1","time":0,"audio":false,"durationFrames":24}),
    );
    let clip = workspace.inspect().unwrap()["sequence"]["video"][0]["items"][0]["clip"].clone();
    edit(
        &mut workspace,
        "masks.add",
        json!({"clip":clip,"shape":"rectangle","effect":"opacity","center":[48,32],"size":[64,40]}),
    );
    edit(
        &mut workspace,
        "masks.track",
        json!({"clip":clip,"effect":"opacity","mask":0,"frames":3}),
    );
    let steps = past(&mut workspace).len();
    let before = serial(&mut workspace);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        workspace.poll_jobs().unwrap();
        if workspace.jobs()[0]["finished"] == true {
            break;
        }
        assert!(std::time::Instant::now() < deadline);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    workspace.poll_jobs().unwrap();
    let pushed = (past(&mut workspace).len() - steps) as u64;
    assert!(pushed > 0, "tracking pushes a History step");
    assert_eq!(serial(&mut workspace), before + pushed);
    // The next push counts too (Ask's first batch after tracking).
    host(
        &mut workspace,
        json!({"op":"batch","label":"Senko Edit","commands":[
            {"id":"project.rename","params":{"name":"After tracking"}},
        ]}),
    )
    .unwrap();
    assert_eq!(serial(&mut workspace), before + pushed + 1);
}

/// Ask steps that cancel out leave no empty step: the squash drops them, clears redo and still
/// makes one revision.
#[test]
fn squash_of_edits_that_cancel_out_leaves_no_step() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    let name = workspace.inspect().unwrap()["project"]["name"].clone();
    let before = past(&mut workspace);
    let marked = project(&mut workspace);
    host(&mut workspace, json!({"op":"historyMark"})).unwrap();
    edit(&mut workspace, "project.rename", json!({"name":"Asked"}));
    edit(&mut workspace, "project.rename", json!({"name":name}));
    let revision = workspace.revision();
    let result = host(
        &mut workspace,
        json!({"op":"historySquash","label":"Senko Edit"}),
    )
    .unwrap();
    assert_eq!(result["squashed"], json!(false));
    assert_eq!(result["revision"], json!(revision + 1));
    assert_eq!(workspace.revision(), revision + 1);
    assert_eq!(past(&mut workspace), before);
    assert!(
        workspace.inspect().unwrap()["history"]["redo"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(project(&mut workspace), marked);
}

/// A batch whose commands cancel out pushes no step.
#[test]
fn batch_that_cancels_out_adds_no_step() {
    let folder = Folder::new();
    let mut workspace = create(&folder);
    matte(&mut workspace, 1);
    let name = workspace.inspect().unwrap()["project"]["name"].clone();
    let steps = past(&mut workspace);
    let count = serial(&mut workspace);
    let result = host(
        &mut workspace,
        json!({"op":"batch","label":"Senko Edit","commands":[
            {"id":"project.rename","params":{"name":"Asked"}},
            {"id":"project.rename","params":{"name":name}},
        ]}),
    )
    .unwrap();
    assert_eq!(result["output"]["changed"], json!(false));
    assert_eq!(past(&mut workspace), steps);
    assert_eq!(serial(&mut workspace), count);
}
