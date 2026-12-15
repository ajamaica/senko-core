//! WordCraft's command catalog at the pin, and what Senko blocks of it.
use senko_docs_engine::commands::{BLOCKED, authorize, blocked_reason};
use senko_docs_engine::{DocsDocument, ErrorCode};
use serde_json::json;
use wordcraft_engine::Session;

fn catalog() -> Vec<(String, String)> {
    let session = Session::new(wordcraft_doc::Document::new());
    session.registry.all().iter().map(|c| (c.id.to_string(), c.params.to_string())).collect()
}

/// The catalog is pinned, so a new upstream command fails here until it is classified in
/// `src/commands.rs`. `SENKO_WRITE_COMMAND_IDS=1` rewrites the list.
#[test]
fn the_command_list_is_pinned() {
    let ids: Vec<String> = catalog().into_iter().map(|(id, _)| id).collect();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/command-ids.txt");
    if std::env::var_os("SENKO_WRITE_COMMAND_IDS").is_some() {
        std::fs::write(&path, ids.join("\n") + "\n").expect("write");
        return;
    }
    let pinned = std::fs::read_to_string(&path).expect("command-ids.txt");
    assert_eq!(ids.join("\n") + "\n", pinned, "WordCraft's commands changed: classify new ones in src/commands.rs, then rewrite the list");
}

#[test]
fn every_blocked_id_is_a_command() {
    let ids: Vec<String> = catalog().into_iter().map(|(id, _)| id).collect();
    for (id, _) in BLOCKED {
        assert!(ids.iter().any(|c| c == id), "{id} is blocked but WordCraft has no such command");
    }
}

/// Every command that takes a host file path is blocked by id, or refused when it is given one;
/// Read Aloud and its siblings are blocked whatever their parameters.
#[test]
fn file_paths_and_speech_never_reach_wordcraft() {
    for (id, params) in catalog() {
        if params.contains("\"path\": string") || params.contains("\"path\"?: string") {
            let refused = authorize(&id, &json!({"path": "/etc/hosts"})).expect_err(&id);
            assert_eq!(refused.code, ErrorCode::Blocked, "{id}");
        }
        if id.starts_with("readAloud.") || id == "review.readAloud" {
            assert!(blocked_reason(&id).is_some(), "{id}");
        }
    }
}

/// `WD_COMMANDS` offers WordCraft's catalog without the blocked commands.
#[test]
fn the_catalog_leaves_out_blocked_commands() {
    let document = DocsDocument::create().expect("create");
    let listed = document.commands().expect("commands");
    let ids: Vec<&str> = listed.as_array().expect("list").iter().filter_map(|c| c["id"].as_str()).collect();
    assert_eq!(ids.len(), catalog().len() - BLOCKED.len());
    assert!(ids.contains(&"text.insert") && ids.contains(&"format.bold"));
    for (id, _) in BLOCKED {
        assert!(!ids.contains(id), "{id} is offered");
    }
}
