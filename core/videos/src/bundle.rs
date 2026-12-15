//! Portable project bundles. Only the project and flat managed assets travel;
//! playback proxies and exports stay on their original device.
use crate::workspace::{MAX_JSON, Result, Workspace};
use std::{
    collections::HashSet,
    fs::{self, File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    path::Path,
};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

/// Maximum stored bundle size, including media and ZIP headers.
pub const MAX_BUNDLE: u64 = 2 << 30;
const MAX_ENTRIES: usize = 10_001;

fn asset_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 180
        && !name.contains(['/', '\\', '\0'])
        && name != "."
        && name != ".."
}

/// Save and stream a stored ZIP into the project's exports folder.
pub fn package(workspace: &mut Workspace) -> Result<String> {
    package_with_transfer(workspace, 0)
}
pub fn package_with_transfer(workspace: &mut Workspace, token: u64) -> Result<String> {
    let transfer = crate::transfer::get(token)?;
    workspace.save()?;
    let root = workspace.root();
    let mut entries = vec![("project.fcproj".to_string(), root.join("project.fcproj"))];
    for entry in fs::read_dir(root.join("assets")).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let name = entry
            .file_name()
            .into_string()
            .map_err(|_| "Invalid media filename.")?;
        if !asset_name(&name) || !entry.file_type().map_err(|e| e.to_string())?.is_file() {
            return Err("Project assets must be ordinary files, without links or folders.".into());
        }
        entries.push((format!("assets/{name}"), entry.path()));
        if entries.len() > MAX_ENTRIES {
            return Err("A portable project can contain at most 10,000 media files.".into());
        }
    }
    let mut total = 0u64;
    for (_, path) in &entries {
        total = total
            .checked_add(path.metadata().map_err(|e| e.to_string())?.len())
            .ok_or("Project is too large.")?;
        if total > MAX_BUNDLE - (4 << 20) {
            return Err("Portable projects are limited to 2 GiB including media.".into());
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    transfer
        .total
        .store(total, std::sync::atomic::Ordering::Relaxed);
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| e.to_string())?
        .as_nanos();
    let name = format!("project-{stamp}.senkovideo.zip");
    let destination = root.join("exports").join(&name);
    let temporary = destination.with_extension("partial");
    let result = (|| -> Result<()> {
        let mut writer = ZipWriter::new(
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temporary)
                .map_err(|e| e.to_string())?,
        );
        for (name, path) in entries {
            writer
                .start_file(
                    name,
                    SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
                )
                .map_err(|e| e.to_string())?;
            transfer
                .copy(
                    &mut File::open(path).map_err(|e| e.to_string())?,
                    &mut writer,
                    MAX_BUNDLE,
                )
                .map_err(|e| e.to_string())?;
        }
        writer
            .finish()
            .map_err(|e| e.to_string())?
            .sync_all()
            .map_err(|e| e.to_string())?;
        transfer.check()?;
        fs::rename(&temporary, &destination).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map(|()| name)
}

// Bound central-directory allocation before asking the ZIP reader to parse it.
// Senko bundles use ordinary stored ZIPs, no ZIP64 or archive comments.
fn checked_archive(path: &Path) -> Result<ZipArchive<File>> {
    let mut file = File::open(path).map_err(|e| e.to_string())?;
    let size = file.metadata().map_err(|e| e.to_string())?.len();
    if !(22..=MAX_BUNDLE).contains(&size) {
        return Err("Choose a Senko project bundle smaller than 2 GiB.".into());
    }
    file.seek(SeekFrom::End(-22)).map_err(|e| e.to_string())?;
    let mut end = [0u8; 22];
    file.read_exact(&mut end).map_err(|e| e.to_string())?;
    let count = usize::from(u16::from_le_bytes([end[10], end[11]]));
    let directory_size = u32::from_le_bytes(end[12..16].try_into().unwrap()) as u64;
    let directory_offset = u32::from_le_bytes(end[16..20].try_into().unwrap()) as u64;
    if size >= 42 {
        file.seek(SeekFrom::End(-42)).map_err(|e| e.to_string())?;
        let mut locator = [0u8; 4];
        file.read_exact(&mut locator).map_err(|e| e.to_string())?;
        if locator == *b"PK\x06\x07" {
            return Err("ZIP64 project bundles are not supported.".into());
        }
    }
    if &end[..4] != b"PK\x05\x06"
        || end[4..8] != [0; 4]
        || end[8..10] != end[10..12]
        || end[20..22] != [0; 2]
        || !(1..=MAX_ENTRIES).contains(&count)
        || directory_size > 4 << 20
        || directory_offset + directory_size != size - 22
    {
        return Err("This is not a supported Senko project bundle.".into());
    }
    file.seek(SeekFrom::Start(0)).map_err(|e| e.to_string())?;
    let archive = ZipArchive::new(file).map_err(|e| e.to_string())?;
    if archive.len() != count {
        return Err("Project bundle contains duplicate entries.".into());
    }
    Ok(archive)
}

/// Import `incoming.zip` into a new host-owned project directory. Existing
/// projects are never replaced. Validate in staging before publishing files.
pub fn import(root: &Path) -> Result<Workspace> {
    import_with_transfer(root, 0)
}
pub fn import_with_transfer(root: &Path, token: u64) -> Result<Workspace> {
    let transfer = crate::transfer::get(token)?;
    let root = root.canonicalize().map_err(|e| e.to_string())?;
    let entries = fs::read_dir(&root)
        .map_err(|e| e.to_string())?
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    if entries.len() != 1
        || entries[0].file_name() != "incoming.zip"
        || !entries[0].file_type().map_err(|e| e.to_string())?.is_file()
    {
        return Err(
            "Import a project into a new directory; existing projects cannot be replaced.".into(),
        );
    }
    let mut archive = checked_archive(&root.join("incoming.zip"))?;
    transfer.total.store(
        root.join("incoming.zip")
            .metadata()
            .map_err(|e| e.to_string())?
            .len(),
        std::sync::atomic::Ordering::Relaxed,
    );
    let staging = root.join(".unpack");
    fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let result = (|| -> Result<Workspace> {
        fs::create_dir(staging.join("assets")).map_err(|e| e.to_string())?;
        let mut seen = HashSet::new();
        let mut total = 0u64;
        for index in 0..archive.len() {
            let mut entry = archive.by_index(index).map_err(|e| e.to_string())?;
            let name = entry.name().to_string();
            if !entry.is_file()
                || entry.compression() != CompressionMethod::Stored
                || !(name == "project.fcproj"
                    || name.strip_prefix("assets/").is_some_and(asset_name))
                || !seen.insert(name.clone())
            {
                return Err(
                    "Bundle contains an unsupported file, duplicate name or unsafe path.".into(),
                );
            }
            let size = entry.size();
            total = total.checked_add(size).ok_or("Project is too large.")?;
            if total > MAX_BUNDLE || (name == "project.fcproj" && size > MAX_JSON as u64) {
                return Err("Project bundle exceeds its size limit.".into());
            }
            let mut output = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(staging.join(&name))
                .map_err(|e| e.to_string())?;
            if transfer.copy(
                &mut Read::by_ref(&mut entry).take(size + 1),
                &mut output,
                size,
            )? != size
            {
                return Err("Project bundle is incomplete.".into());
            }
        }
        if !seen.contains("project.fcproj") {
            return Err("Bundle has no project file.".into());
        }
        let mut validated = Workspace::open(&staging, None)?;
        if !filmcraft_engine::relink::scan(&validated.session.project, &*validated.session.services)
            .is_empty()
        {
            return Err("Project bundle is missing referenced media.".into());
        }
        if serde_json::to_vec(&validated.inspect()?)
            .map_err(|e| e.to_string())?
            .len()
            > MAX_JSON
        {
            return Err("Project inspection exceeds 16 MiB.".into());
        }
        drop(validated);
        transfer.check()?;
        fs::rename(staging.join("assets"), root.join("assets")).map_err(|e| e.to_string())?;
        fs::rename(staging.join("project.fcproj"), root.join("project.fcproj"))
            .map_err(|e| e.to_string())?;
        Workspace::open(&root, None)
    })();
    let _ = fs::remove_dir_all(&staging);
    if result.is_err() {
        let _ = fs::remove_file(root.join("project.fcproj"));
        let _ = fs::remove_dir_all(root.join("assets"));
        let _ = fs::remove_dir_all(root.join("exports"));
    } else {
        let _ = fs::remove_file(root.join("incoming.zip"));
    }
    result
}
