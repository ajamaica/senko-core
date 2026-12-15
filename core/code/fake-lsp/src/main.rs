//! `senko-fake-lsp <script.json> [--record <file>]`: see `lib.rs`. Tests only.

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let (script, record) = match args.as_slice() {
        [script] => (script, None),
        [script, flag, record] if flag == "--record" => (script, Some(record)),
        _ => {
            eprintln!("usage: senko-fake-lsp <script.json> [--record <file>]");
            std::process::exit(2);
        }
    };
    let code = senko_fake_lsp::run(script.as_ref(), record.map(AsRef::as_ref));
    std::process::exit(code);
}
