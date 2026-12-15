//! Filesystem command policy from pinned PhotoCraft automation workspace.rs.
//! Copyright PhotoCraft contributors; MIT OR Apache-2.0, notices in src/shared/core/licenses/photocraft.
//! Files are supplied through Senko-owned byte APIs, never ambient engine paths.
use serde_json::Value;

pub fn authorize_engine_command(id: &str, params: &Value) -> std::result::Result<(), crate::Error> {
    let safe_file_command = matches!(
        id,
        "file.fileInfo"
            | "file.automate.fitImage"
            | "file.automate.conditionalModeChange"
            | "file.scripts.flattenAllLayerEffects"
            | "file.scripts.flattenAllMasks"
            | "file.scripts.deleteAllEmptyLayers"
            | "file.export.exportPreferences"
    );
    if id.starts_with("file.") && !safe_file_command {
        return Err(command_error(id));
    }
    // Contents commands re-check the resolved source in the engine before any disk read.
    // Photoshop's embedded linked-layer blocks count as in-memory sources too.
    let in_memory_smart_command = matches!(
        id,
        "layer.smartObjects.convertToSmartObject"
            | "layer.smartObjects.editContents"
            | "layer.smartObjects.convertToLayers"
            | "layer.smartObjects.saveContents"
    );
    if (id.starts_with("layer.smartObjects.") && !in_memory_smart_command)
        || id == "prefs.reset"
        || matches!(
            id,
            "pattern.import"
                | "pattern.export"
                | "edit.presets.migratePresets"
                | "measurementLog.export"
                | "layer.videoLayers.newVideoLayerFromFile"
                | "layer.videoLayers.replaceFootage"
                | "layer.videoLayers.reloadFrame"
        )
        || command_uses_ambient_path(id, params)
        || profile_command_may_read_ambient(id, params)
        || preferences_may_grant_ambient_paths(id, params)
        || params_contain_ambient_path(id, params)
    {
        return Err(command_error(id));
    }
    Ok(())
}

/// [`authorize_engine_command`] as the function pointer [`photocraft_engine::Session::authorize`]
/// stores. `actions.play` calls it for every nested step.
pub fn authorize_engine_step(id: &str, params: &Value) -> photocraft_engine::Result<()> {
    authorize_engine_command(id, params)
        .map_err(|e| photocraft_engine::EngineError::Other(e.to_string()))
}

fn params_contain_ambient_path(id: &str, params: &Value) -> bool {
    let keys: &[&str] = match id {
        "image.adjustments.colorLookup"
        | "layer.newAdjustmentLayer.colorLookup"
        | "layer.setAdjustment" => &["file"],
        "filter.distort.displace" => &["mapPath"],
        "layer.quickExportAsPng"
        | "layer.exportAs"
        | "image.applyDataSet"
        | "layer.smartObjects.editContents"
        | "layer.smartObjects.convertToLayers" => &["path"],
        "image.mode.rgb" | "image.mode.grayscale" | "image.mode.cmyk" | "image.mode.lab" => {
            &["profile"]
        }
        "edit.assignProfile"
        | "edit.convertToProfile"
        | "edit.profileInfo"
        | "view.proofSetup"
        | "view.gamutWarning" => &["profile"],
        "edit.colorSettings" => &["workingRgb", "workingCmyk", "workingGray"],
        _ => &[],
    };
    keys.iter().any(|key| {
        params
            .get(*key)
            .and_then(Value::as_str)
            .is_some_and(|value| {
                if matches!(*key, "file" | "mapPath" | "path") {
                    !value.is_empty()
                } else {
                    looks_like_path(value)
                }
            })
    })
}

fn profile_command_may_read_ambient(id: &str, params: &Value) -> bool {
    if matches!(
        id,
        "color.profileMismatch" | "edit.colorSettings" | "view.proofSetup"
    ) {
        return true;
    }
    matches!(
        id,
        "edit.assignProfile" | "edit.convertToProfile" | "edit.profileInfo"
    ) && params
        .get("profile")
        .and_then(Value::as_str)
        .is_some_and(|profile| {
            matches!(
                profile,
                "working"
                    | "default"
                    | "working-cmyk"
                    | "workingCmyk"
                    | "working-rgb"
                    | "workingRgb"
                    | "working-gray"
                    | "workingGray"
            )
        })
}

fn preferences_may_grant_ambient_paths(id: &str, params: &Value) -> bool {
    if id != "prefs.set" {
        return false;
    }
    let direct = params
        .get("path")
        .and_then(Value::as_str)
        .is_some_and(preference_uses_ambient_filesystem);
    let batch = params
        .get("values")
        .and_then(Value::as_object)
        .is_some_and(|values| {
            values
                .keys()
                .any(|path| preference_uses_ambient_filesystem(path))
        });
    direct || batch
}

fn preference_uses_ambient_filesystem(path: &str) -> bool {
    // The engine skips empty segments (`.scriptEvents.enabled` sets `scriptEvents.enabled`), so
    // judge the first non-empty one; no segment at all is the whole-preferences update.
    let Some(section) = path.split('.').find(|segment| !segment.is_empty()) else {
        return true;
    };
    matches!(
        section,
        "colorSettings"
            | "scriptEvents"
            | "historyLog"
            | "plugIns"
            | "scratchDisks"
            | "performance"
    )
}

fn command_uses_ambient_path(id: &str, params: &Value) -> bool {
    match id {
        "brush.presets.importAbr"
        | "gradient.presets.importGrd"
        | "plugin.install"
        | "swatches.import" => {
            // `data` wins over `path` in these commands; any `path` without it reads the filesystem.
            params.get("data").is_none() && params.get("path").is_some()
        }
        // With a `path` the file is written there; without one the bytes come back as `data`.
        "swatches.export" => params.get("path").is_some(),
        "plugin.reload" => true,
        _ => false,
    }
}

fn looks_like_path(value: &str) -> bool {
    value.contains('/')
        || value.contains('\\')
        || value.contains(':')
        || value.to_ascii_lowercase().ends_with(".icc")
        || value.to_ascii_lowercase().ends_with(".icm")
}

fn command_error(id: &str) -> crate::Error {
    crate::Error::Invalid(format!(
        "automation command `{id}` uses ambient filesystem paths and is disabled; use capability-scoped document methods"
    ))
}
