//! Task 2a: the language-server catalogue (`servers/servers.json`, `lsp::config`) and the path
//! map between the project and a build machine's mirror (`lsp::paths`).
//!
//! Phase 5 runs language servers on the build machine only: every row's host is the machine,
//! and the catalogue has no device install, download or checksum fields at all.

use senko_code_engine::languages::Language;
use senko_code_engine::lsp::config::{
    self, CATALOGUE, HostKind, config_for, configs, parse_catalogue,
};
use senko_code_engine::lsp::paths::{MAX_PATH_BYTES, MAX_URI_BYTES, Mapped, PathMap};
use senko_code_engine::lsp::{Host, Launch};
use senko_code_engine::workspace::Code;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const GATE: &str = include_str!("../../../../../../docs/design/code/lsp-gate.md");

fn machine_map() -> PathMap {
    PathMap::new(
        PathBuf::from("/Users/me/Code/p"),
        vec!["/var/m/p".to_string()],
    )
    .unwrap()
}

fn is_project(mapped: &Mapped) -> bool {
    matches!(mapped, Mapped::Project(_))
}

// ---- the catalogue ----

/// A pinned row: id, languages, commands.
type Row = (
    &'static str,
    &'static [Language],
    &'static [&'static [&'static str]],
);

/// The languages with no server row: SQL and plain text, and the seven light languages the
/// gate never measured and the brief meant for the device (fix-round ruling I1). They get the
/// fallback (word completion and outline, Task 4a).
const FALLBACK: [Language; 9] = [
    Language::Sql,
    Language::Plain,
    Language::Json,
    Language::Css,
    Language::Html,
    Language::Yaml,
    Language::Bash,
    Language::Toml,
    Language::Markdown,
];

/// Languages without a gate row that may still have a row: the brief's own build-machine
/// servers (C, Go, Java, Objective-C), and TSX, which the TypeScript server serves with
/// TypeScript.
const BRIEF_MACHINE_ROWS: [Language; 5] = [
    Language::C,
    Language::Go,
    Language::Java,
    Language::ObjC,
    Language::Tsx,
];

/// Every language has a server row or is one of `FALLBACK`.
#[test]
fn every_language_has_a_config_or_a_reason() {
    assert!(!configs().is_empty(), "the shipped catalogue did not load");
    for language in Language::ALL {
        let config = config_for(language);
        match language {
            l if FALLBACK.contains(&l) => {
                assert!(config.is_none(), "{language:?} has no server: the fallback")
            }
            _ => {
                let config = config.unwrap_or_else(|| panic!("{language:?} has no server row"));
                assert!(config.languages.contains(&language));
            }
        }
    }
    // A language is served by one row only, so `config_for` is never a guess.
    for language in Language::ALL {
        let rows = configs()
            .iter()
            .filter(|c| c.languages.contains(&language))
            .count();
        assert!(rows <= 1, "{language:?} is in {rows} rows");
    }
    // Ids are unique and found by `config`.
    for c in configs() {
        assert_eq!(config::config(&c.id).map(|f| &f.id), Some(&c.id));
        assert_eq!(
            configs().iter().filter(|o| o.id == c.id).count(),
            1,
            "duplicate id {}",
            c.id
        );
    }
    assert!(config::config("nope").is_none());
}

/// The gate's "Default host per language" table: every row's language has a server whose
/// host is the one the row names. Under the build-machine-only ruling every row says build
/// machine, and so does every config. And no config serves a language the gate has no row for,
/// except the brief's own build-machine rows (`BRIEF_MACHINE_ROWS`).
#[test]
fn defaults_match_gate() {
    let section = GATE
        .split("## Default host per language")
        .nth(1)
        .and_then(|rest| rest.split("\n## ").next())
        .expect("the gate has its per-language table");
    let mut rows = 0;
    let mut gated = Vec::new();
    for line in section.lines().filter(|l| l.starts_with('|')) {
        let cells: Vec<&str> = line.trim_matches('|').split('|').map(str::trim).collect();
        if cells[0] == "Language" || cells[0].starts_with("---") {
            continue;
        }
        let host = match cells[1] {
            "build machine" => HostKind::Machine,
            other => panic!(
                "the gate names a host this catalogue does not have: {other:?} (build machine only)"
            ),
        };
        for name in cells[0].split(',').map(str::trim) {
            let language = Language::ALL
                .into_iter()
                .find(|l| l.name().eq_ignore_ascii_case(name))
                .unwrap_or_else(|| panic!("gate language {name:?} is not a Senko language"));
            let config =
                config_for(language).unwrap_or_else(|| panic!("gate row {name:?} has no config"));
            assert_eq!(config.default_host, host, "{name}");
            gated.push(language);
            rows += 1;
        }
    }
    assert!(rows >= 6, "read {rows} gate languages");
    for c in configs() {
        assert_eq!(
            c.default_host,
            HostKind::Machine,
            "{} runs on the build machine only",
            c.id
        );
        for language in &c.languages {
            assert!(
                gated.contains(language) || BRIEF_MACHINE_ROWS.contains(language),
                "{} serves {language:?}, which has no gate row",
                c.id
            );
        }
    }
}

/// The exact rows, as the start card will show them. A change here is a change to what the
/// person is asked to allow, so it must be deliberate.
#[test]
fn catalogue_rows_are_exact() {
    let want: &[Row] = &[
        (
            "typescript",
            &[Language::TypeScript, Language::Tsx, Language::JavaScript],
            &[&["typescript-language-server", "--stdio"]],
        ),
        (
            "pyright",
            &[Language::Python],
            &[&["pyright-langserver", "--stdio"]],
        ),
        ("rust-analyzer", &[Language::Rust], &[&["rust-analyzer"]]),
        (
            "sourcekit-lsp",
            &[Language::Swift, Language::ObjC],
            &[&["xcrun", "sourcekit-lsp"], &["sourcekit-lsp"]],
        ),
        (
            "kotlin",
            &[Language::Kotlin],
            &[&["kotlin-lsp", "--stdio"], &["kotlin-language-server"]],
        ),
        ("clangd", &[Language::C], &[&["clangd"]]),
        ("gopls", &[Language::Go], &[&["gopls"]]),
        ("jdtls", &[Language::Java], &[&["jdtls"]]),
    ];
    assert_eq!(configs().len(), want.len());
    for (c, (id, languages, candidates)) in configs().iter().zip(want) {
        assert_eq!(c.id, *id);
        assert_eq!(c.languages, *languages, "{id}");
        let got: Vec<Vec<&str>> = c
            .remote
            .candidates
            .iter()
            .map(|a| a.iter().map(String::as_str).collect())
            .collect();
        let want: Vec<Vec<&str>> = candidates.iter().map(|a| a.to_vec()).collect();
        assert_eq!(got, want, "{id}");
        assert!(
            !c.display_name.is_empty() && c.display_name.len() <= 64,
            "{id}"
        );
    }
}

/// No row and no field belongs to an on-device server: the parser refuses them, so a device
/// install recipe, download URL or checksum can't come back by accident.
#[test]
fn every_server_runs_on_the_build_machine() {
    let catalogue: Value = serde_json::from_str(CATALOGUE).unwrap();
    for row in catalogue["servers"].as_array().unwrap() {
        assert_eq!(row["defaultHost"], "machine", "{row}");
    }
    let lower = CATALOGUE.to_ascii_lowercase();
    for word in [
        "\"device\"",
        "apk",
        "npm",
        "http",
        "sha256",
        "sha512",
        "integrity",
        "install",
        "download",
    ] {
        assert!(!lower.contains(word), "the catalogue mentions {word}");
    }
    for (field, value) in [
        (
            "device",
            json!({"npm": ["pyright@1.1.407"], "argv": ["pyright-langserver", "--stdio"]}),
        ),
        ("installBytes", json!(40_000_000)),
        ("download", json!("https://example.com/server.tar.gz")),
        ("sha256", json!("00")),
        ("env", json!({"PATH": "/x"})),
    ] {
        let text = with_row(|row| {
            row[field] = value.clone();
        });
        assert!(
            parse_catalogue(&text).is_err(),
            "a row with {field} was accepted"
        );
    }
    let text = with_row(|row| row["defaultHost"] = json!("device"));
    assert!(
        parse_catalogue(&text).is_err(),
        "a device host was accepted"
    );
}

/// Commands are argv lists of plain words: no shell syntax, no quoting, no paths, no
/// options in the program name, no control characters.
#[test]
fn argv_has_no_shell() {
    for c in configs() {
        for argv in &c.remote.candidates {
            assert!(!argv.is_empty(), "{}", c.id);
            assert!(!argv[0].starts_with('-'), "{}: {argv:?}", c.id);
            for arg in argv {
                assert!(!arg.is_empty(), "{}", c.id);
                assert!(
                    arg.chars()
                        .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.')),
                    "{}: {arg:?} is not a plain word",
                    c.id
                );
            }
        }
    }
    for bad in [
        "a;b",
        "a|b",
        "a&b",
        "$HOME",
        "`id`",
        "a\nb",
        "a\rb",
        "a\0b",
        "a b",
        "'a'",
        "\"a\"",
        "a>b",
        "a<b",
        "*",
        "~/x",
        "/usr/bin/x",
        "$(id)",
        "a\\b",
        "",
    ] {
        let text = with_row(|row| row["remote"]["candidates"] = json!([["server", bad]]));
        assert!(
            parse_catalogue(&text).is_err(),
            "argument {bad:?} was accepted"
        );
        let text = with_row(|row| row["remote"]["candidates"] = json!([[bad]]));
        assert!(
            parse_catalogue(&text).is_err(),
            "program {bad:?} was accepted"
        );
    }
    let text = with_row(|row| row["remote"]["candidates"] = json!([["-server"]]));
    assert!(
        parse_catalogue(&text).is_err(),
        "a program starting with - was accepted"
    );
    let text = with_row(|row| row["remote"]["candidates"] = json!([[]]));
    assert!(
        parse_catalogue(&text).is_err(),
        "an empty command was accepted"
    );
    let text = with_row(|row| row["remote"]["candidates"] = json!([]));
    assert!(
        parse_catalogue(&text).is_err(),
        "a row without a command was accepted"
    );
    // Root markers are plain file names.
    for bad in ["../Cargo.toml", "a/b", "", ".", "..", "a\0b"] {
        let text = with_row(|row| row["rootMarkers"] = json!([bad]));
        assert!(
            parse_catalogue(&text).is_err(),
            "root marker {bad:?} was accepted"
        );
    }
    // The shipped text round-trips through the strict parser.
    assert_eq!(parse_catalogue(CATALOGUE).unwrap().as_slice(), configs());
}

/// `launch` hands out only a listed command, unchanged, with no environment and the mirror as
/// its folder; `client_spec` fills the hub's spec from the row.
#[test]
fn machine_launch_takes_only_a_listed_candidate() {
    let kotlin = config_for(Language::Kotlin).unwrap();
    let map = machine_map();
    let launch = kotlin.launch(1, &map).unwrap();
    assert_eq!(
        launch,
        Launch {
            argv: vec!["kotlin-language-server".into()],
            env: Vec::new(),
            cwd: "/var/m/p".into(),
            memory_mib: None
        }
    );
    assert!(kotlin.launch(2, &map).is_none());
    // The folder is always the map's canonical mirror root, whatever else the map holds.
    let two = PathMap::new(
        PathBuf::from("/Users/me/p"),
        vec!["/var/m/p".into(), "/private/var/m/p".into()],
    )
    .unwrap();
    assert_eq!(kotlin.launch(0, &two).unwrap().cwd, "/var/m/p");
    let ts = config_for(Language::Tsx).unwrap();
    let spec = ts.client_spec("mac", machine_map(), ts.launch(0, &map).unwrap());
    assert_eq!(spec.host, Host::Machine { id: "mac".into() });
    assert_eq!(spec.server, "typescript");
    assert_eq!(
        spec.languages,
        ["typescript", "typescriptreact", "javascript"]
    );
    assert_eq!(spec.paths.root_uri().as_str(), "file:///var/m/p");
}

/// rust-analyzer on a machine runs with build scripts, proc macros and check-on-save off
/// (project code it would otherwise run: `cargo check` on save builds and runs `build.rs` and
/// loads proc macros), both in `initializationOptions` and in `workspace/configuration`. The
/// gate's rust-analyzer (2024.11.25) spells check-on-save `checkOnSave: <bool>`; the old
/// `checkOnSave.enable` object form can't share that key, and that version reads the bool.
#[test]
fn rust_analyzer_turns_off_project_code() {
    let ra = config_for(Language::Rust).unwrap();
    let settings = ra.settings.as_ref().unwrap();
    for options in [
        ra.init_options.as_ref().unwrap(),
        &settings["rust-analyzer"],
    ] {
        assert_eq!(
            options["cargo"]["buildScripts"]["enable"], false,
            "{options}"
        );
        assert_eq!(options["procMacro"]["enable"], false, "{options}");
        assert_eq!(options["checkOnSave"], false, "{options}");
    }
}

/// Names shown to the person never name an operating system.
#[test]
fn catalogue_text_names_no_operating_system() {
    let lower = CATALOGUE.to_ascii_lowercase();
    for os in ["linux", "android", "ubuntu", "alpine", "debian", "windows"] {
        assert!(!lower.contains(os), "servers.json mentions {os}");
    }
}

/// The shipped catalogue with its first row changed by `edit`.
fn with_row(edit: impl FnOnce(&mut Value)) -> String {
    let mut catalogue: Value = serde_json::from_str(CATALOGUE).unwrap();
    edit(&mut catalogue["servers"][0]);
    catalogue.to_string()
}

// ---- the path map ----

#[test]
fn path_map_round_trips() {
    let map = PathMap::new(
        PathBuf::from("/Users/me/p"),
        vec!["/var/senko/shared/Code/p".to_string()],
    )
    .unwrap();
    let uri = map.to_server("src/a b/ü.swift").unwrap();
    assert_eq!(
        uri.as_str(),
        "file:///var/senko/shared/Code/p/src/a%20b/%C3%BC.swift"
    );
    assert_eq!(
        map.from_server(uri.as_str()),
        Mapped::Project("src/a b/ü.swift".into())
    );
    for rel in [
        "a.rs",
        "x/#y?.md",
        "100%/z",
        "it's/q\"uote",
        "dots/..x/x..",
        "émoji/🦊.ts",
        "plus+and=eq",
        ".hidden/.env",
        "%2e%2e",
    ] {
        let uri = map.to_server(rel).unwrap();
        assert_eq!(
            map.from_server(uri.as_str()),
            Mapped::Project(rel.into()),
            "{rel} via {uri}"
        );
    }
    // A root with characters that need encoding.
    let map = PathMap::new(
        PathBuf::from("/Users/me/p"),
        vec!["/Users/me/it's work/p".to_string()],
    )
    .unwrap();
    let uri = map.to_server("a b.c").unwrap();
    assert_eq!(uri.as_str(), "file:///Users/me/it%27s%20work/p/a%20b.c");
    assert_eq!(map.root_uri().as_str(), "file:///Users/me/it%27s%20work/p");
    assert_eq!(
        map.from_server(uri.as_str()),
        Mapped::Project("a b.c".into())
    );
    // Unencoded characters a server may send as they are.
    assert_eq!(
        map.from_server("file:///Users/me/it's work/p/a b.c"),
        Mapped::Project("a b.c".into())
    );
}

#[test]
fn path_map_refuses_escapes() {
    let map = PathMap::new(
        PathBuf::from("/Users/me/p"),
        vec!["/var/senko/shared/Code/p".to_string()],
    )
    .unwrap();
    for uri in [
        "file:///var/senko/shared/Code/p/../q/x",
        "http://x/y",
        "file:///var/senko/shared/Code/p2/x",
    ] {
        let mapped = map.from_server(uri);
        assert!(
            matches!(mapped, Mapped::Refused | Mapped::External(_)),
            "{uri} → {mapped:?}"
        );
    }
    assert_eq!(
        map.from_server("file:///var/senko/shared/Code/p/../q/x"),
        Mapped::Refused
    );
    assert_eq!(map.from_server("http://x/y"), Mapped::Refused);
    assert_eq!(
        map.from_server("file:///var/senko/shared/Code/p2/x"),
        Mapped::External("/var/senko/shared/Code/p2/x".into())
    );
}

#[test]
fn remote_root_symlink_maps() {
    let map = PathMap::new(
        PathBuf::from("/Users/me/p"),
        vec!["/var/m/p".to_string(), "/private/var/m/p".to_string()],
    )
    .unwrap();
    assert_eq!(
        map.from_server("file:///var/m/p/src/a.rs"),
        Mapped::Project("src/a.rs".into())
    );
    assert_eq!(
        map.from_server("file:///private/var/m/p/src/a.rs"),
        Mapped::Project("src/a.rs".into())
    );
    // The first root is the one the server is told about.
    assert_eq!(
        map.to_server("src/a.rs").unwrap().as_str(),
        "file:///var/m/p/src/a.rs"
    );
    assert_eq!(map.server_roots(), ["/var/m/p", "/private/var/m/p"]);
    // Roots inside one another would give one file two project paths: refused.
    for roots in [["/m/a/b", "/m/a"], ["/m/a", "/m/a/b"]] {
        let roots: Vec<String> = roots.into_iter().map(String::from).collect();
        let err = PathMap::new(PathBuf::from("/Users/me/p"), roots).unwrap_err();
        assert_eq!(err.code(), Code::BadPath);
    }
}

/// Everything a server sends is untrusted: each of these is refused, or (for a clean path
/// outside the mirror) external, and never names a project path it should not.
#[test]
fn path_map_refuses_hostile_uris() {
    let map = machine_map();
    let refused = [
        // Traversal, plain and encoded, single and mixed case, and `.` segments.
        "file:///var/m/p/../q/x",
        "file:///var/m/p/a/../../q",
        "file:///var/m/p/..",
        "file:///var/m/p/./a",
        "file:///var/m/p/%2e%2e/x",
        "file:///var/m/p/%2E%2E/x",
        "file:///var/m/p/.%2e/x",
        "file:///var/m/p/%2e./x",
        "file:///var/m/p/%2e/x",
        "file:///var/m/%2e%2e/p/x",
        // A separator hidden in an escape, or a backslash in any form.
        "file:///var/m/p/a%2Fb",
        "file:///var/m/p/a%2fb",
        "file:///var/m/p/..%2F..%2Fx",
        "file:///var/m/p/a%5Cb",
        "file:///var/m/p/a\\..\\..\\x",
        // Other schemes, or no scheme.
        "http://x/var/m/p/a",
        "https://localhost/var/m/p/a",
        "vscode-remote://ssh-remote+mac/var/m/p/a",
        "untitled:Untitled-1",
        "jdt://contents/java.base/java/lang/String.class",
        "file:/var/m/p/a",
        "file:var/m/p/a",
        "/var/m/p/a",
        "var/m/p/a",
        "",
        "file://",
        "file:///",
        // Other hosts, ports and credentials.
        "file://evil/var/m/p/a",
        "file://evil.example/var/m/p/a",
        "file://127.0.0.1/var/m/p/a",
        "file://localhost:22/var/m/p/a",
        "file://user@localhost/var/m/p/a",
        "file://localhost./var/m/p/a",
        "file://%6cocalhost/var/m/p/a",
        // Queries and fragments.
        "file:///var/m/p/a?x=1",
        "file:///var/m/p/a#L1",
        // Empty segments.
        "file:///var/m/p//a",
        "file:////var/m/p/a",
        // Malformed escapes and bytes that are not UTF-8.
        "file:///var/m/p/a%",
        "file:///var/m/p/a%4",
        "file:///var/m/p/a%zz",
        "file:///var/m/p/%FF.rs",
        "file:///var/m/p/%C3.rs",
        "file:///var/m/p/%C0%AF.rs",
        "file:///var/m/p/%ED%A0%80.rs",
        // NUL and control characters, encoded and raw.
        "file:///var/m/p/a%00.rs",
        "file:///var/m/p/a\0.rs",
        "file:///var/m/p/a%0A.rs",
        "file:///var/m/p/a\n.rs",
        "file:///var/m/p/a\r.rs",
        "file:///var/m/p/a\t.rs",
        "file:///var/m/p/a%7F.rs",
        "file:///var/m/p/a%C2%85.rs",
        // The project root itself names no file.
        "file:///var/m/p",
        "file:///var/m/p/",
    ];
    for uri in refused {
        assert_eq!(map.from_server(uri), Mapped::Refused, "{uri:?}");
    }
    // Overlong: the whole URI, and one name.
    let long = format!("file:///var/m/p/{}", "a/".repeat(MAX_URI_BYTES));
    assert_eq!(map.from_server(&long), Mapped::Refused);
    // Short enough as a URI, too long as a path (4 KiB).
    let deep = format!("file:///var/m/p/{}x", "a/".repeat(2_100));
    assert!(deep.len() < MAX_URI_BYTES);
    assert_eq!(map.from_server(&deep), Mapped::Refused);
    // Short enough as a path, too long as a URI (8 KiB).
    let escaped = format!("file:///var/m/p/{}x", "%41%41%41/".repeat(900));
    assert!(escaped.len() > MAX_URI_BYTES);
    assert_eq!(map.from_server(&escaped), Mapped::Refused);
    assert!(is_project(&map.from_server(&format!(
        "file:///var/m/p/{}x",
        "%41%41%41/".repeat(700)
    ))));
    let name = format!("file:///var/m/p/{}", "a".repeat(256));
    assert_eq!(map.from_server(&name), Mapped::Refused);
    assert_eq!(
        map.from_server(&format!("file:///var/m/p/{}", "%41".repeat(256))),
        Mapped::Refused
    );
    let huge = format!("file:///var/m/p/{}", "x".repeat(4 << 20));
    assert_eq!(map.from_server(&huge), Mapped::Refused);
    // Decoded once: a double-encoded `..` is a file literally named `%2e%2e`, inside the project.
    assert_eq!(
        map.from_server("file:///var/m/p/%252e%252e/x"),
        Mapped::Project("%2e%2e/x".into())
    );
    assert_eq!(
        map.from_server("file:///var/m/p/a%252Fb"),
        Mapped::Project("a%2Fb".into())
    );
    // The mirror's siblings that share its prefix are outside it.
    for uri in [
        "file:///var/m/p2/x",
        "file:///var/m/p-old/x",
        "file:///var/m/p%32/x",
        "file:///var/m/p%20/x",
        "file:///var/m/P/x",
    ] {
        let mapped = map.from_server(uri);
        assert!(matches!(mapped, Mapped::External(_)), "{uri} → {mapped:?}");
    }
    assert_eq!(
        map.from_server("file:///var/m/p2/x"),
        Mapped::External("/var/m/p2/x".into())
    );
    // Allowed forms: `localhost`, any case of the scheme and host.
    assert_eq!(
        map.from_server("file://localhost/var/m/p/a.rs"),
        Mapped::Project("a.rs".into())
    );
    assert_eq!(
        map.from_server("FILE://LocalHost/var/m/p/a.rs"),
        Mapped::Project("a.rs".into())
    );
    assert_eq!(
        map.from_server("file:///etc/hosts"),
        Mapped::External("/etc/hosts".into())
    );
}

/// `to_server` names only paths under the mirror: anything that is not a clean relative path
/// is refused, and every URI it makes starts with the root URI and a `/`.
#[test]
fn to_server_stays_in_the_mirror() {
    let map = machine_map();
    for rel in [
        "",
        "/etc/passwd",
        "../x",
        "a/../../x",
        "a/./b",
        ".",
        "..",
        "a//b",
        "a/",
        "a\\b",
        "a\0b",
        "a\nb",
        "a\u{7}b",
        "a\u{85}b",
    ] {
        let err = map.to_server(rel).unwrap_err();
        assert_eq!(err.code(), Code::BadPath, "{rel:?}");
    }
    // Paths whose URI `from_server` would refuse as too long are refused here too, so a file
    // the server is told about always maps back.
    let wide = vec!["\u{e9}".repeat(120); 16].join("/");
    assert!(wide.len() < MAX_PATH_BYTES);
    let deep = format!("{}x", "a/".repeat(2_045));
    for rel in [wide.as_str(), deep.as_str()] {
        assert_eq!(map.to_server(rel).unwrap_err().code(), Code::BadPath);
    }
    let fits = vec!["\u{e9}".repeat(120); 10].join("/");
    assert_eq!(
        map.from_server(map.to_server(&fits).unwrap().as_str()),
        Mapped::Project(fits.clone())
    );
    let root = format!("{}/", map.root_uri());
    for rel in ["a", "a/b", "%2e%2e", ".git/config", "a b"] {
        let uri = map.to_server(rel).unwrap();
        assert!(uri.as_str().starts_with(&root), "{uri}");
        assert_eq!(map.from_server(uri.as_str()), Mapped::Project(rel.into()));
    }
}

#[test]
fn path_map_refuses_bad_roots() {
    let local = PathBuf::from("/Users/me/p");
    for roots in [
        vec![],
        vec!["relative/p"],
        vec!["/"],
        vec!["/var/../p"],
        vec!["/var/./p"],
        vec!["/var//p"],
        vec!["/var/p/"],
        vec!["/var/p\0"],
        vec!["/var/p\n"],
    ] {
        let roots: Vec<String> = roots.into_iter().map(String::from).collect();
        let err = PathMap::new(local.clone(), roots.clone()).unwrap_err();
        assert_eq!(err.code(), Code::BadPath, "{roots:?}");
    }
    assert_eq!(
        PathMap::new(PathBuf::from("relative"), vec!["/m/p".into()])
            .unwrap_err()
            .code(),
        Code::BadPath
    );
    let many: Vec<String> = (0..9).map(|i| format!("/m/p{i}")).collect();
    assert!(
        PathMap::new(local.clone(), many).is_err(),
        "a handful of roots at most"
    );
    // A second root equal to the first is kept once.
    let map = PathMap::new(local, vec!["/m/p".into(), "/m/p".into()]).unwrap();
    assert_eq!(map.server_roots(), ["/m/p"]);
}

/// Random and mutated input never panics, and a `Project` answer is always a clean relative
/// path that maps back to the same URI's place under the mirror.
#[test]
fn path_map_never_panics() {
    let map = machine_map();
    let pieces = [
        "file://",
        "/var/m/p",
        "/",
        "..",
        ".",
        "%",
        "%2e",
        "%2F",
        "%25",
        "%FF",
        "%C3%BC",
        "a",
        "ü",
        "\\",
        "?",
        "#",
        "\0",
        "\n",
        "localhost",
        "//",
        "%00",
        "p2",
        "🦊",
        "%E2%80%AE",
    ];
    let mut seed: u64 = 0x5eed_2a2a;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let (mut projects, mut externals) = (0, 0);
    for i in 0..50_000 {
        let n = (next() % 10) as usize;
        // A third start inside the mirror and a third beside it, so the mapping paths are
        // exercised, not only refusals.
        let mut uri = String::from(["file:///var/m/p/", "file:///var/m/", ""][i % 3]);
        for _ in 0..n {
            uri.push_str(pieces[(next() % pieces.len() as u64) as usize]);
        }
        if let Mapped::Project(rel) = map.from_server(&uri) {
            projects += 1;
            assert!(
                !rel.is_empty() && !rel.starts_with('/'),
                "{uri:?} → {rel:?}"
            );
            assert!(
                rel.split('/')
                    .all(|s| !s.is_empty() && s != "." && s != ".."),
                "{uri:?} → {rel:?}"
            );
            assert!(
                !rel.chars().any(|c| c.is_control() || c == '\\'),
                "{uri:?} → {rel:?}"
            );
            assert_eq!(
                map.from_server(map.to_server(&rel).unwrap().as_str()),
                Mapped::Project(rel.clone())
            );
        }
        if let Mapped::External(path) = map.from_server(&uri) {
            externals += 1;
            assert!(
                path.starts_with('/')
                    && !path
                        .split('/')
                        .skip(1)
                        .any(|s| s.is_empty() || s == "." || s == ".."),
                "{uri:?} → {path:?}"
            );
            assert!(
                !path.chars().any(|c| c.is_control() || c == '\\'),
                "{uri:?} → {path:?}"
            );
            assert!(
                !path.starts_with("/var/m/p/"),
                "{uri:?} → {path:?} is in the project"
            );
        }
    }
    assert!(
        projects > 1_000 && externals > 100,
        "{projects} project, {externals} external"
    );
}

/// On the device a project path resolves only inside the project folder, links included.
#[test]
fn local_path_stays_in_the_project() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir(root.join("src")).unwrap();
    std::fs::write(root.join("src/a.rs"), "").unwrap();
    std::fs::write(outside.path().join("secret"), "").unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(outside.path(), root.join("out")).unwrap();
    let map = PathMap::new(root.clone(), vec!["/var/m/p".into()]).unwrap();
    assert_eq!(map.local_root(), root.as_path());
    assert_eq!(map.local_path("src/a.rs").unwrap(), root.join("src/a.rs"));
    for rel in ["../x", "/etc/passwd", "", "a\0b"] {
        assert!(map.local_path(rel).is_err(), "{rel:?}");
    }
    #[cfg(unix)]
    {
        let err = map.local_path("out/secret").unwrap_err();
        assert_eq!(err.code(), Code::Escapes);
    }
    // A mapped answer goes through the same door.
    let Mapped::Project(rel) = map.from_server("file:///var/m/p/src/a.rs") else {
        panic!()
    };
    assert!(Path::new(&map.local_path(&rel).unwrap()).starts_with(&root));
}
