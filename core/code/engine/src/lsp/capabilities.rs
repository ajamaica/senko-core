//! What Senko tells a server in `initialize`, written for Senko on `lsp-types`.
//!
//! Positions are UTF-16 only (`general.positionEncodings: ["utf-16"]`; the engine's columns are
//! UTF-16). `processId` is `null` (the server runs in another process space: a build machine)
//! and there is no `rootPath`, only `rootUri` and one workspace folder. No semantic tokens,
//! inlay hints or code lens. `workspace/didChangeWatchedFiles` is not dynamically registered, and
//! the client sends no watched-file changes: while a server runs, edits reach it only as
//! document notifications for open files (ruling, Task 1b).

use lsp_types::{ClientCapabilities, ClientInfo, InitializeParams, Url, WorkspaceFolder};
use serde_json::{Value, json};

/// `clientInfo.name`.
pub const CLIENT_NAME: &str = "Senko Code";

/// The capabilities, as typed values. Built from JSON so the shape reads like the protocol;
/// `capabilities_are_typed` (unit test) checks every field survives the round trip.
pub fn client_capabilities() -> ClientCapabilities {
    serde_json::from_value(capabilities_json()).unwrap_or_default()
}

pub(crate) fn capabilities_json() -> Value {
    let markup = json!(["markdown", "plaintext"]);
    json!({
        "general": {
            "positionEncodings": ["utf-16"],
            "staleRequestSupport": {"cancel": true, "retryOnContentModified": []}
        },
        "workspace": {
            // Never applied (fix round 1, review m3): a server's edits come in answers only.
            "applyEdit": false,
            "workspaceEdit": {
                "documentChanges": true,
                // A delete is never applied on a server's word.
                "resourceOperations": ["create", "rename"],
                "failureHandling": "abort"
            },
            "didChangeConfiguration": {"dynamicRegistration": false},
            "didChangeWatchedFiles": {"dynamicRegistration": false},
            "workspaceFolders": true,
            "configuration": true
        },
        "window": {
            "workDoneProgress": true,
            "showMessage": {},
            "showDocument": {"support": false}
        },
        "textDocument": {
            "synchronization": {"dynamicRegistration": false, "didSave": false, "willSave": false, "willSaveWaitUntil": false},
            "completion": {
                "completionItem": {
                    "snippetSupport": true,
                    "documentationFormat": markup,
                    "deprecatedSupport": true,
                    "insertReplaceSupport": false,
                    "resolveSupport": {"properties": ["documentation", "detail", "additionalTextEdits"]}
                },
                "contextSupport": true
            },
            "hover": {"contentFormat": markup},
            "signatureHelp": {
                "signatureInformation": {"documentationFormat": markup, "parameterInformation": {"labelOffsetSupport": true}}
            },
            "definition": {"linkSupport": false},
            "references": {},
            "documentSymbol": {"hierarchicalDocumentSymbolSupport": true},
            "formatting": {},
            "rangeFormatting": {},
            "codeAction": {
                "codeActionLiteralSupport": {"codeActionKind": {"valueSet": [
                    "", "quickfix", "refactor", "refactor.extract", "refactor.inline", "refactor.rewrite",
                    "source", "source.organizeImports"
                ]}},
                "isPreferredSupport": true,
                "dataSupport": true,
                "resolveSupport": {"properties": ["edit"]}
            },
            "rename": {"prepareSupport": true},
            "publishDiagnostics": {"relatedInformation": false, "versionSupport": true}
        }
    })
}

/// `initialize`'s params for a project at `root_uri` (a `file://` URI as the server sees it).
/// `None` when `root_uri` is not one.
#[allow(deprecated)] // `root_path`: left out on purpose (None is not serialized).
pub fn initialize_params(root_uri: &str, initialization_options: Option<Value>) -> Option<Value> {
    let url = Url::parse(root_uri).ok().filter(|u| u.scheme() == "file")?;
    let name = url
        .path_segments()
        .and_then(|mut s| s.rfind(|s| !s.is_empty()).map(str::to_string))
        .unwrap_or_else(|| "project".to_string());
    let params = InitializeParams {
        process_id: None,
        root_path: None,
        root_uri: Some(url.clone()),
        initialization_options,
        capabilities: client_capabilities(),
        trace: None,
        workspace_folders: Some(vec![WorkspaceFolder { uri: url, name }]),
        client_info: Some(ClientInfo {
            name: CLIENT_NAME.to_string(),
            version: None,
        }),
        locale: None,
        work_done_progress_params: Default::default(),
    };
    serde_json::to_value(params).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every key of `want` is in `got` with the same value (lsp-types may add nulls, never drop).
    fn covers(want: &Value, got: &Value, at: &str) {
        match (want, got) {
            (Value::Object(w), Value::Object(g)) => {
                for (k, v) in w {
                    covers(v, g.get(k).unwrap_or(&Value::Null), &format!("{at}.{k}"));
                }
            }
            _ => assert_eq!(want, got, "{at}"),
        }
    }

    #[test]
    fn capabilities_are_typed() {
        let typed = serde_json::to_value(client_capabilities()).unwrap();
        covers(&capabilities_json(), &typed, "capabilities");
    }

    #[test]
    fn initialize_has_no_root_path_and_a_null_process_id() {
        let p = initialize_params("file:///work/demo", None).unwrap();
        assert!(p.get("rootPath").is_none());
        assert_eq!(p["processId"], Value::Null);
        assert_eq!(p["rootUri"], "file:///work/demo");
        assert_eq!(p["workspaceFolders"][0]["name"], "demo");
        assert_eq!(p["clientInfo"]["name"], CLIENT_NAME);
        assert!(initialize_params("https://example.com/x", None).is_none());
    }
}
