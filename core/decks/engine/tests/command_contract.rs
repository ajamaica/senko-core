//! What a command may be given, and what it does with a wrong value: a clear refusal, never a silent guess.
use senko_decks_engine::Deck;
use serde_json::{Value, json};

fn run(deck: &mut Deck, id: &str, params: Value) -> Value {
    let revision = deck.revision();
    deck.execute(id, &params, revision).unwrap_or_else(|e| panic!("{id} {params}: {e}"))
}

/// The edit is refused and the presentation is byte for byte what it was.
fn refused(deck: &mut Deck, id: &str, params: Value) -> String {
    let before = deck.native_bytes().unwrap();
    let revision = deck.revision();
    let error = deck.execute(id, &params, revision).err().unwrap_or_else(|| panic!("{id} {params} was accepted"));
    assert!(!error.contains("internal error"), "{id} {params}: {error}");
    assert_eq!(deck.revision(), revision, "{id} {params}");
    assert_eq!(deck.native_bytes().unwrap(), before, "{id} {params} changed the presentation");
    error
}

fn document(deck: &Deck) -> Value {
    deck.query("document.inspect", &json!({})).unwrap()
}

#[test]
fn no_command_reads_a_host_file() {
    let mut deck = Deck::create(&json!({})).unwrap();
    let file = std::env::temp_dir().join("senko-decks-path-guard.txt");
    std::fs::write(&file, b"private host file").unwrap();
    let path = file.to_str().unwrap();
    for (id, params) in [
        ("design.background", json!({"picture":true,"path":path})),
        ("design.background", json!({"picture":null,"path":path,"all":true})),
        ("shape.fill", json!({"picture":true,"path":path})),
        ("insert.picture", json!({"path":path})),
        ("picture.change", json!({"path":path})),
        ("insert.audio", json!({"path":path})),
        ("insert.video", json!({"path":path})),
    ] {
        assert_eq!(refused(&mut deck, id, params), "Import media through the native file picker.", "{id}");
    }
    std::fs::remove_file(&file).unwrap();
    assert_eq!(document(&deck)["media"], json!([]));
}
