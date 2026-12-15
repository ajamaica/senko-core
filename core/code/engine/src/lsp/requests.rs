//! The requests Senko sends a server, written for Senko: what each `LspKind` asks, whether the
//! server said it can answer it (`initialize`'s capabilities), and how its answer is bounded.
//! The answer goes to the host only through `results::shape` (caps, clamped positions, paths
//! mapped through the `PathMap`), the one place later tasks add each kind's own shape.

use super::{COMPLETION_TIMEOUT_MS, REQUEST_TIMEOUT_MS};
use crate::workspace::Pos;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Longest handle a host may hand back for a resolve request (`results.rs` mints them).
pub const MAX_HANDLE_ID_BYTES: usize = 64;
/// Largest tab size a formatting request takes.
pub const MAX_TAB_SIZE: u32 = 16;

/// What to ask. JSON: `"completion"`, `{"references": {"includeDeclaration": true}}`, ...
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum LspKind {
    Completion,
    /// `handle`: a completion item's `resolve` from this server's answer.
    CompletionResolve {
        handle: String,
    },
    Hover,
    SignatureHelp,
    Definition,
    References {
        include_declaration: bool,
    },
    PrepareRename,
    Rename {
        new_name: String,
    },
    CodeActions {
        end: Pos,
        only: Vec<String>,
    },
    /// `handle`: a code action's `action` from this server's answer.
    CodeActionResolve {
        handle: String,
    },
    /// `tab_size` (1 to `MAX_TAB_SIZE`) and `insert_spaces`: the editor's settings for the
    /// file, from the host (Task 9a).
    Format {
        tab_size: u32,
        insert_spaces: bool,
    },
    FormatRange {
        end: Pos,
        tab_size: u32,
        insert_spaces: bool,
    },
    OrganizeImports,
    DocumentSymbols,
}

/// A request about `buffer` at `revision` (which must be its current one), at `pos`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LspRequest {
    pub buffer: u64,
    pub revision: u64,
    pub pos: Pos,
    pub kind: LspKind,
}

impl LspKind {
    pub fn method(&self) -> &'static str {
        match self {
            LspKind::Completion => "textDocument/completion",
            LspKind::CompletionResolve { .. } => "completionItem/resolve",
            LspKind::Hover => "textDocument/hover",
            LspKind::SignatureHelp => "textDocument/signatureHelp",
            LspKind::Definition => "textDocument/definition",
            LspKind::References { .. } => "textDocument/references",
            LspKind::PrepareRename => "textDocument/prepareRename",
            LspKind::Rename { .. } => "textDocument/rename",
            LspKind::CodeActions { .. } | LspKind::OrganizeImports => "textDocument/codeAction",
            LspKind::CodeActionResolve { .. } => "codeAction/resolve",
            LspKind::Format { .. } => "textDocument/formatting",
            LspKind::FormatRange { .. } => "textDocument/rangeFormatting",
            LspKind::DocumentSymbols => "textDocument/documentSymbol",
        }
    }

    /// How long the client waits for the answer.
    pub fn timeout_ms(&self) -> u64 {
        match self {
            LspKind::Completion | LspKind::CompletionResolve { .. } => COMPLETION_TIMEOUT_MS,
            _ => REQUEST_TIMEOUT_MS,
        }
    }

    /// The range end a ranged request carries (checked against the buffer like `pos`).
    pub fn end(&self) -> Option<Pos> {
        match self {
            LspKind::CodeActions { end, .. } | LspKind::FormatRange { end, .. } => Some(*end),
            _ => None,
        }
    }

    /// Whether the server's `capabilities` say it answers this.
    pub(crate) fn supported(&self, caps: &Value) -> bool {
        let on = |v: Option<&Value>| v.is_some_and(|v| !v.is_null() && *v != Value::Bool(false));
        let resolve = |provider: &str| {
            caps.get(provider).and_then(|p| p.get("resolveProvider")) == Some(&Value::Bool(true))
        };
        match self {
            LspKind::Completion => on(caps.get("completionProvider")),
            LspKind::CompletionResolve { .. } => resolve("completionProvider"),
            LspKind::Hover => on(caps.get("hoverProvider")),
            LspKind::SignatureHelp => on(caps.get("signatureHelpProvider")),
            LspKind::Definition => on(caps.get("definitionProvider")),
            LspKind::References { .. } => on(caps.get("referencesProvider")),
            LspKind::PrepareRename => {
                caps.get("renameProvider")
                    .and_then(|p| p.get("prepareProvider"))
                    == Some(&Value::Bool(true))
            }
            LspKind::Rename { .. } => on(caps.get("renameProvider")),
            LspKind::CodeActions { .. } => on(caps.get("codeActionProvider")),
            // A server that lists its kinds must list organize imports (or all of `source`).
            LspKind::OrganizeImports => match caps.get("codeActionProvider") {
                Some(Value::Object(p)) => match p.get("codeActionKinds") {
                    Some(Value::Array(kinds)) => kinds
                        .iter()
                        .any(|k| matches!(k.as_str(), Some("source" | "source.organizeImports"))),
                    _ => true,
                },
                other => on(other),
            },
            LspKind::CodeActionResolve { .. } => resolve("codeActionProvider"),
            LspKind::Format { .. } => on(caps.get("documentFormattingProvider")),
            LspKind::FormatRange { .. } => on(caps.get("documentRangeFormattingProvider")),
            LspKind::DocumentSymbols => on(caps.get("documentSymbolProvider")),
        }
    }

    /// Whether the answer may hold a workspace edit (held with the request's baseline).
    pub(crate) fn edits(&self) -> bool {
        matches!(
            self,
            LspKind::Rename { .. }
                | LspKind::CodeActions { .. }
                | LspKind::CodeActionResolve { .. }
                | LspKind::Format { .. }
                | LspKind::FormatRange { .. }
                | LspKind::OrganizeImports
        )
    }

    /// The formatting options a request carries: `(tab_size, insert_spaces)`.
    pub fn format_options(&self) -> Option<(u32, bool)> {
        match self {
            LspKind::Format {
                tab_size,
                insert_spaces,
            }
            | LspKind::FormatRange {
                tab_size,
                insert_spaces,
                ..
            } => Some((*tab_size, *insert_spaces)),
            _ => None,
        }
    }

    /// The handle a resolve request carries.
    pub fn handle(&self) -> Option<&str> {
        match self {
            LspKind::CompletionResolve { handle } | LspKind::CodeActionResolve { handle } => {
                Some(handle)
            }
            _ => None,
        }
    }

    /// The request's params for the document at `uri`. `context` is the code-action context's
    /// diagnostics (LSP shape); `doc_end` the end of the text (organize imports covers it all);
    /// `held` the server value a resolve's handle stands for.
    pub(crate) fn params(
        &self,
        uri: &str,
        pos: Pos,
        context: Vec<Value>,
        doc_end: Pos,
        held: Option<Value>,
    ) -> Value {
        let at = |p: Pos| json!({"line": p.line, "character": p.col});
        let doc = json!({"uri": uri});
        let positioned = json!({"textDocument": doc, "position": at(pos)});
        match self {
            LspKind::Completion
            | LspKind::Hover
            | LspKind::SignatureHelp
            | LspKind::Definition
            | LspKind::PrepareRename => positioned,
            LspKind::CompletionResolve { .. } | LspKind::CodeActionResolve { .. } => {
                held.unwrap_or(Value::Null)
            }
            LspKind::References {
                include_declaration,
            } => {
                json!({"textDocument": doc, "position": at(pos), "context": {"includeDeclaration": include_declaration}})
            }
            LspKind::Rename { new_name } => {
                json!({"textDocument": doc, "position": at(pos), "newName": new_name})
            }
            LspKind::CodeActions { end, only } => {
                let mut context = json!({"diagnostics": context});
                if !only.is_empty() {
                    context["only"] = json!(only);
                }
                json!({"textDocument": doc, "range": {"start": at(pos), "end": at(*end)}, "context": context})
            }
            LspKind::OrganizeImports => json!({
                "textDocument": doc,
                "range": {"start": at(Pos { line: 0, col: 0 }), "end": at(doc_end)},
                "context": {"diagnostics": [], "only": ["source.organizeImports"]}
            }),
            LspKind::Format {
                tab_size,
                insert_spaces,
            } => json!({"textDocument": doc,
                "options": {"tabSize": tab_size, "insertSpaces": insert_spaces}}),
            LspKind::FormatRange {
                end,
                tab_size,
                insert_spaces,
            } => json!({
                "textDocument": doc,
                "range": {"start": at(pos), "end": at(*end)},
                "options": {"tabSize": tab_size, "insertSpaces": insert_spaces}
            }),
            LspKind::DocumentSymbols => json!({"textDocument": doc}),
        }
    }
}
