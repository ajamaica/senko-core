//! The static language table: file detection, grammars and highlight queries. Grammars are
//! linked crates and queries are the grammars' own `queries/*.scm` (see `queries/LICENSES.md`);
//! nothing is loaded at run time.

use tree_sitter::{Language as TsLanguage, Query};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    Swift,
    Kotlin,
    Rust,
    TypeScript,
    Tsx,
    JavaScript,
    Python,
    Json,
    Yaml,
    Toml,
    Markdown,
    Html,
    Css,
    Bash,
    C,
    ObjC,
    Java,
    Go,
    Sql,
    Plain,
}

impl Language {
    pub const ALL: [Language; 20] = [
        Language::Swift,
        Language::Kotlin,
        Language::Rust,
        Language::TypeScript,
        Language::Tsx,
        Language::JavaScript,
        Language::Python,
        Language::Json,
        Language::Yaml,
        Language::Toml,
        Language::Markdown,
        Language::Html,
        Language::Css,
        Language::Bash,
        Language::C,
        Language::ObjC,
        Language::Java,
        Language::Go,
        Language::Sql,
        Language::Plain,
    ];

    /// The lowercase name the bridge reports (`"swift"`, `"plain"`).
    pub fn name(self) -> &'static str {
        match self {
            Language::Swift => "swift",
            Language::Kotlin => "kotlin",
            Language::Rust => "rust",
            Language::TypeScript => "typescript",
            Language::Tsx => "tsx",
            Language::JavaScript => "javascript",
            Language::Python => "python",
            Language::Json => "json",
            Language::Yaml => "yaml",
            Language::Toml => "toml",
            Language::Markdown => "markdown",
            Language::Html => "html",
            Language::Css => "css",
            Language::Bash => "bash",
            Language::C => "c",
            Language::ObjC => "objc",
            Language::Java => "java",
            Language::Go => "go",
            Language::Sql => "sql",
            Language::Plain => "plain",
        }
    }

    /// The language id a language server knows it by (LSP's `languageId`).
    pub fn lsp_id(self) -> &'static str {
        match self {
            Language::Tsx => "typescriptreact",
            Language::Bash => "shellscript",
            Language::ObjC => "objective-c",
            Language::Plain => "plaintext",
            other => other.name(),
        }
    }

    /// The token `ToggleLineComment` puts in front of a line; `None` where the language has only
    /// block comments or none (JSON, Markdown, HTML, CSS, plain text).
    pub fn line_comment(self) -> Option<&'static str> {
        Some(match self {
            Language::Swift
            | Language::Kotlin
            | Language::Rust
            | Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::C
            | Language::ObjC
            | Language::Java
            | Language::Go => "//",
            Language::Python | Language::Yaml | Language::Toml | Language::Bash => "#",
            Language::Sql => "--",
            Language::Json
            | Language::Markdown
            | Language::Html
            | Language::Css
            | Language::Plain => return None,
        })
    }

    /// One indent level, used by `Indent`, `Outdent`, `NewLine` and soft-tab backspace.
    pub fn indent(self) -> &'static str {
        match self {
            Language::Go => "\t",
            Language::TypeScript
            | Language::Tsx
            | Language::JavaScript
            | Language::Json
            | Language::Yaml
            | Language::Toml
            | Language::Markdown
            | Language::Html
            | Language::Css
            | Language::Bash
            | Language::Sql => "  ",
            Language::Swift
            | Language::Kotlin
            | Language::Rust
            | Language::Python
            | Language::C
            | Language::ObjC
            | Language::Java
            | Language::Plain => "    ",
        }
    }

    pub(crate) fn index(self) -> usize {
        Self::ALL.iter().position(|l| *l == self).unwrap_or(0)
    }
}

/// Picks a language from the file name's extension (or a few well-known names), then from a
/// `#!` first line. Anything else is `Plain`.
pub fn language_for(path: &str, first_line: &str) -> Language {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    let by_name = match name {
        ".bashrc" | ".bash_profile" | ".profile" | ".zshrc" | ".zprofile" | ".zshenv" => {
            Some(Language::Bash)
        }
        _ => None,
    };
    if let Some(l) = by_name {
        return l;
    }
    if let Some((stem, ext)) = name.rsplit_once('.')
        && !stem.is_empty()
        && let Some(l) = by_extension(&ext.to_ascii_lowercase())
    {
        return l;
    }
    from_shebang(first_line).unwrap_or(Language::Plain)
}

fn by_extension(ext: &str) -> Option<Language> {
    Some(match ext {
        "swift" => Language::Swift,
        "kt" | "kts" => Language::Kotlin,
        "rs" => Language::Rust,
        "ts" | "mts" | "cts" => Language::TypeScript,
        "tsx" => Language::Tsx,
        "js" | "jsx" | "mjs" | "cjs" => Language::JavaScript,
        "py" | "pyi" => Language::Python,
        "json" | "jsonc" => Language::Json,
        "yaml" | "yml" => Language::Yaml,
        "toml" => Language::Toml,
        "md" | "markdown" => Language::Markdown,
        "html" | "htm" => Language::Html,
        "css" => Language::Css,
        "sh" | "bash" | "zsh" => Language::Bash,
        "c" | "h" => Language::C,
        "m" | "mm" => Language::ObjC,
        "java" => Language::Java,
        "go" => Language::Go,
        "sql" => Language::Sql,
        _ => return None,
    })
}

fn from_shebang(first_line: &str) -> Option<Language> {
    let rest = first_line.strip_prefix("#!")?;
    // `#!/usr/bin/env -S python3 -u` and `#!/bin/bash` alike: the interpreter is the last path
    // component of the first word, or of the first non-flag word after `env`.
    let mut words = rest.split_whitespace();
    let mut prog = words.next()?.rsplit('/').next()?;
    if prog == "env" {
        prog = words.find(|w| !w.starts_with('-') && !w.contains('='))?;
    }
    let prog = prog.trim_end_matches(|c: char| c.is_ascii_digit() || c == '.');
    Some(match prog {
        "python" => Language::Python,
        "bash" | "sh" | "zsh" | "dash" | "ash" => Language::Bash,
        "node" | "nodejs" | "deno" | "bun" => Language::JavaScript,
        _ => return None,
    })
}

pub(crate) struct Def {
    pub grammar: TsLanguage,
    pub highlights: &'static str,
    pub injections: Option<&'static str>,
    pub locals: Option<&'static str>,
}

macro_rules! q {
    ($lang:literal, $file:literal) => {
        include_str!(concat!("../queries/", $lang, "/", $file, ".scm"))
    };
}

pub(crate) fn def(lang: Language) -> Option<Def> {
    Some(match lang {
        Language::Swift => Def {
            grammar: tree_sitter_swift::LANGUAGE.into(),
            highlights: q!("swift", "highlights"),
            injections: Some(q!("swift", "injections")),
            locals: Some(q!("swift", "locals")),
        },
        Language::Kotlin => Def {
            grammar: tree_sitter_kotlin_sg::LANGUAGE.into(),
            highlights: q!("kotlin", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Rust => Def {
            grammar: tree_sitter_rust::LANGUAGE.into(),
            highlights: q!("rust", "highlights"),
            injections: Some(q!("rust", "injections")),
            locals: None,
        },
        // The TypeScript highlights only add to the JavaScript ones, as the grammar's README says.
        Language::TypeScript => Def {
            grammar: tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
            highlights: concat!(
                q!("javascript", "highlights"),
                "\n",
                q!("typescript", "highlights")
            ),
            injections: None,
            locals: Some(q!("typescript", "locals")),
        },
        Language::Tsx => Def {
            grammar: tree_sitter_typescript::LANGUAGE_TSX.into(),
            highlights: concat!(
                q!("javascript", "highlights"),
                "\n",
                q!("javascript", "highlights-jsx"),
                "\n",
                q!("typescript", "highlights")
            ),
            injections: None,
            locals: Some(q!("typescript", "locals")),
        },
        Language::JavaScript => Def {
            grammar: tree_sitter_javascript::LANGUAGE.into(),
            highlights: concat!(
                q!("javascript", "highlights"),
                "\n",
                q!("javascript", "highlights-jsx")
            ),
            injections: Some(q!("javascript", "injections")),
            locals: Some(q!("javascript", "locals")),
        },
        Language::Python => Def {
            grammar: tree_sitter_python::LANGUAGE.into(),
            highlights: q!("python", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Json => Def {
            grammar: tree_sitter_json::LANGUAGE.into(),
            highlights: q!("json", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Yaml => Def {
            grammar: tree_sitter_yaml::LANGUAGE.into(),
            highlights: q!("yaml", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Toml => Def {
            grammar: tree_sitter_toml_ng::LANGUAGE.into(),
            highlights: q!("toml", "highlights"),
            injections: None,
            locals: None,
        },
        // Block structure only; the inline grammar needs injections (a later phase).
        Language::Markdown => Def {
            grammar: tree_sitter_md::LANGUAGE.into(),
            highlights: q!("markdown", "highlights"),
            injections: Some(q!("markdown", "injections")),
            locals: None,
        },
        Language::Html => Def {
            grammar: tree_sitter_html::LANGUAGE.into(),
            highlights: q!("html", "highlights"),
            injections: Some(q!("html", "injections")),
            locals: None,
        },
        Language::Css => Def {
            grammar: tree_sitter_css::LANGUAGE.into(),
            highlights: q!("css", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Bash => Def {
            grammar: tree_sitter_bash::LANGUAGE.into(),
            highlights: q!("bash", "highlights"),
            injections: None,
            locals: None,
        },
        Language::C => Def {
            grammar: tree_sitter_c::LANGUAGE.into(),
            highlights: q!("c", "highlights"),
            injections: None,
            locals: None,
        },
        // The Objective-C queries start with `; inherits: c`, so C's come first.
        Language::ObjC => Def {
            grammar: tree_sitter_objc::LANGUAGE.into(),
            highlights: concat!(q!("c", "highlights"), "\n", q!("objc", "highlights")),
            injections: Some(q!("objc", "injections")),
            locals: Some(q!("objc", "locals")),
        },
        Language::Java => Def {
            grammar: tree_sitter_java::LANGUAGE.into(),
            highlights: q!("java", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Go => Def {
            grammar: tree_sitter_go::LANGUAGE.into(),
            highlights: q!("go", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Sql => Def {
            grammar: tree_sitter_sequel::LANGUAGE.into(),
            highlights: q!("sql", "highlights"),
            injections: None,
            locals: None,
        },
        Language::Plain => return None,
    })
}

/// Compiles every query shipped for `lang` against its grammar. Catches grammar/query version
/// skew; `Plain` has nothing to check.
pub fn check_queries(lang: Language) -> Result<(), String> {
    let Some(d) = def(lang) else { return Ok(()) };
    for (what, src) in [
        ("highlights", Some(d.highlights)),
        ("injections", d.injections),
        ("locals", d.locals),
    ] {
        if let Some(src) = src {
            Query::new(&d.grammar, src).map_err(|e| format!("{what}: {e}"))?;
        }
    }
    Ok(())
}
