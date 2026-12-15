//! Managed-library command contract shared by both native offload hosts.
use crate::workspace::{MAX_JSON, Result, Workspace};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub const HELP: &str = "senko-videos: edit on-device video projects\n\
Usage: senko-videos list\n\
       senko-videos create '{\"name\":\"My film\",\"preset\":\"landscape\",\"fps\":30}'\n\
       senko-videos inspect|tools|jobs|close PROJECT_UUID\n\
       senko-videos run PROJECT_UUID '{\"version\":\"from inspect\",\"id\":\"command.id\",\"params\":{}}'\n\
       senko-videos package|export|cancel PROJECT_UUID '{\"version\":\"from inspect\"}'\n\
Export options include format (h264/prores/mjpeg/dnxhr/gif/wav), audio, scale,\n\
quality, bitrateKbps, burnCaptions and range. Poll jobs for completion.\n\
Only the managed Videos library is accessible. Import media through Videos.\n\
run/package/export/cancel require the latest inspection version.\n\
Edits are saved atomically and share undo history with an open native editor.\n";

pub struct Request {
    pub operation: String,
    pub root: PathBuf,
    pub params: Value,
}

fn uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
}

pub fn parse(input: &Value) -> Result<Request> {
    let args = input["args"]
        .as_array()
        .ok_or("Arguments must be an array.")?;
    let args: Vec<_> = args
        .iter()
        .map(|a| {
            a.as_str()
                .ok_or_else(|| "Arguments must be strings.".to_string())
        })
        .collect::<Result<_>>()?;
    let operation = args.first().copied().unwrap_or("help");
    let expected = match operation {
        "help" | "--help" | "-h" | "list" => 1,
        "create" | "inspect" | "tools" | "jobs" | "close" => 2,
        "run" | "package" | "export" | "cancel" => 3,
        _ => return Err(HELP.into()),
    };
    if args.len() != expected && !(args.is_empty() && operation == "help") {
        return Err(HELP.into());
    }
    let library = Path::new(
        input["library"]
            .as_str()
            .ok_or("Missing native library directory.")?,
    )
    .canonicalize()
    .map_err(|e| e.to_string())?;
    let id = if operation == "create" {
        input["newProject"].as_str()
    } else {
        args.get(1).copied()
    };
    let mut root = library.clone();
    if !matches!(operation, "help" | "--help" | "-h" | "list") {
        let id = id
            .filter(|id| uuid(id))
            .ok_or("Use a project UUID from senko-videos list.")?;
        root.push(id);
        if operation == "create" {
            if root.exists() {
                return Err("This project already exists.".into());
            }
        } else if root.canonicalize().map_err(|e| e.to_string())? != root {
            return Err("Project links are not supported.".into());
        }
    }
    let params = if operation == "create" || expected == 3 {
        let raw = if operation == "create" {
            args[1]
        } else {
            args[2]
        };
        let params: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
        if !params.is_object() {
            return Err("Options must be a JSON object.".into());
        }
        params
    } else {
        json!({})
    };
    Ok(Request {
        operation: operation.into(),
        root,
        params,
    })
}

pub fn version(root: &Path) -> Result<String> {
    let file = root.join("project.fcproj");
    if file.canonicalize().map_err(|e| e.to_string())? != file {
        return Err("Project files cannot be symbolic links.".into());
    }
    if file.metadata().map_err(|e| e.to_string())?.len() > MAX_JSON as u64 {
        return Err("Project file is too large.".into());
    }
    Ok(digest(&std::fs::read(file).map_err(|e| e.to_string())?))
}
pub fn digest(bytes: &[u8]) -> String {
    // Lowercase hex, byte by byte: the same text sha2 0.10's `{:x}` gave, so earlier
    // project versions still match. sha2 0.11 (GridCraft's) has no LowerHex for the digest.
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Request {
    pub fn check_version(&self) -> Result<()> {
        if matches!(
            self.operation.as_str(),
            "run" | "package" | "export" | "cancel"
        ) && self.params["version"].as_str() != Some(version(&self.root)?.as_str())
        {
            return Err(
                "This project changed. Inspect it again and use its latest version.".into(),
            );
        }
        Ok(())
    }
    pub fn dispatch(&self, workspace: &mut Workspace) -> Result<Value> {
        let mut output = match self.operation.as_str() {
            "inspect" | "create" => workspace.inspect()?,
            "tools" => return Ok(workspace.commands()),
            "run" => workspace.execute(
                workspace.revision(),
                self.params["id"]
                    .as_str()
                    .ok_or("Choose an editing command.")?,
                self.params
                    .get("params")
                    .cloned()
                    .unwrap_or_else(|| json!({})),
            )?,
            "package" => json!({"file":workspace.package()?,"version":workspace.version()?}),
            "export" => workspace.export(&self.params)?,
            "jobs" => {
                workspace.poll_jobs()?;
                return Ok(workspace.jobs());
            }
            "cancel" => {
                workspace.cancel();
                json!({"cancelled":true})
            }
            _ => return Err(HELP.into()),
        };
        output["projectId"] = json!(
            self.root
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or("Invalid project ID.")?
        );
        Ok(output)
    }
}

pub fn list(library: &Path) -> Result<Value> {
    let mut rows = Vec::new();
    for entry in std::fs::read_dir(library).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let id = entry.file_name().to_string_lossy().into_owned();
        if !uuid(&id) || !entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            continue;
        }
        if rows.len() >= 10_000 {
            return Err("The library exceeds 10,000 projects.".into());
        }
        let root = entry.path();
        let Ok(version) = version(&root) else {
            continue;
        };
        let bytes = std::fs::read(root.join("project.fcproj")).map_err(|e| e.to_string())?;
        let Ok(loaded) = filmcraft_format::decode(&bytes) else {
            continue;
        };
        rows.push(json!({"id":id,"name":loaded.project.name,"version":version}));
    }
    rows.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));
    Ok(json!(rows))
}
