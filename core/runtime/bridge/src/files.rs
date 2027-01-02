use super::*;
use senko_runtime::{FileAccess, FileInfo};

pub(super) struct Owner {
    filesystem: SharedRootfs,
    pub storage: Option<String>,
    access: Option<FileAccess>,
    directory: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
enum Operation {
    Stat {
        path: String,
        #[serde(default)]
        follow: bool,
    },
    List {
        path: String,
    },
    Read {
        path: String,
        #[serde(default)]
        offset: usize,
        maximum: usize,
    },
    Path {
        path: String,
        #[serde(default)]
        write: bool,
    },
    Mkdir {
        path: String,
        #[serde(default)]
        parents: bool,
    },
    Remove {
        path: String,
        #[serde(default)]
        directory: bool,
    },
    Rename {
        old: String,
        new: String,
        #[serde(default)]
        exclusive: bool,
    },
    Commit,
    Refresh,
    Changes,
}

fn info(value: FileInfo) -> serde_json::Value {
    serde_json::json!({"path": value.path, "mode": value.mode, "size": value.size, "modified": value.modified})
}

pub(super) fn dispatch(registry: &mut Registry, action: u32, id: u64, input: &[u8]) -> Reply {
    if action == 17 {
        if id != 0 || registry.files.len() >= 64 {
            return Reply::error("File view limit or invalid create handle");
        }
        let Some(next) = registry.next.checked_add(1) else {
            return Reply::error("Handle space exhausted");
        };
        let config = match parse_config(input) {
            Ok(config) => config,
            Err(error) => return Reply::error(error),
        };
        if config.storage.is_none() {
            return Reply::error("File views require a shared durable store");
        }
        if !config.args.is_empty()
            || !config.env.is_empty()
            || !config.native_commands.is_empty()
            || config.terminal.is_some()
            || config.stdin
            || config.confinement.is_some()
        {
            // Confinement is a guest session's; a host view that ignored it would fail open.
            return Reply::error("File views do not accept process configuration");
        }
        // Attaching the mounts read each folder as it is now.
        let (view, storage) = match filesystem(registry, &config) {
            Ok(value) => value,
            Err(error) => {
                registry.settle();
                return Reply::error(error);
            }
        };
        registry.next = next;
        registry.files.insert(next, Owner { filesystem: view, storage, access: None, directory: config.native_directory });
        return Reply { session: next, ..Default::default() };
    }
    if action == 19 {
        if !input.is_empty() {
            return Reply::error("File close requires empty input");
        }
        if let Some(owner) = registry.files.get(&id) {
            // Only a view that handed out host paths can have changes the host made behind the
            // filesystem's back: they are read before other views go on. Every other operation
            // of a view went through the filesystem itself.
            let read = owner.access.as_ref().map_or(Ok(()), |access| access.look_again());
            if let Err(error) = read.and_then(|()| owner.filesystem.checkpoint()) {
                return Reply::error(error);
            }
        }
        drop(registry.files.remove(&id));
        registry.settle();
        return Reply::default();
    }
    let Some(owner) = registry.files.get_mut(&id) else {
        return Reply::error("Unknown file view");
    };
    let operation: Operation = match serde_json::from_slice(input) {
        Ok(operation) => operation,
        Err(error) => return Reply::error(error),
    };
    let result = (|| -> Result<Vec<u8>, String> {
        let json = match operation {
            Operation::Stat { path, follow } => info(owner.filesystem.file_info(&path, follow).map_err(|e| e.to_string())?),
            Operation::List { path } => {
                serde_json::Value::Array(owner.filesystem.list_files(&path).map_err(|e| e.to_string())?.into_iter().map(info).collect())
            }
            Operation::Read { path, offset, maximum } => {
                return owner.filesystem.read_file(&path, offset, maximum).map_err(|e| e.to_string());
            }
            Operation::Path { path, write } => {
                if owner.access.is_none() {
                    let directory = owner.directory.as_ref().ok_or("File checkout requires native_directory")?;
                    owner.access = Some(owner.filesystem.file_access(std::path::Path::new(directory)).map_err(|e| e.to_string())?);
                }
                let path = owner.access.as_mut().unwrap().path(&path, write).map_err(|e| e.to_string())?;
                return path.into_os_string().into_string().map(String::into_bytes).map_err(|_| "Checkout path is not UTF-8".into());
            }
            Operation::Mkdir { path, parents } => {
                owner.filesystem.make_directory(&path, parents).map_err(|e| e.to_string())?;
                return Ok(Vec::new());
            }
            Operation::Remove { path, directory } => {
                owner.filesystem.remove_file(&path, directory).map_err(|e| e.to_string())?;
                return Ok(Vec::new());
            }
            Operation::Rename { old, new, exclusive } => {
                let result =
                    if exclusive { owner.filesystem.rename_file_exclusive(&old, &new) } else { owner.filesystem.rename_file(&old, &new) };
                result.map_err(|e| e.to_string())?;
                return Ok(Vec::new());
            }
            Operation::Commit => {
                if let Some(access) = owner.access.as_mut() {
                    access.commit().map_err(|e| e.to_string())?;
                } else {
                    // Nothing was changed behind the filesystem: there is only its own work to save.
                    owner.filesystem.checkpoint().map_err(|e| e.to_string())?;
                }
                return Ok(Vec::new());
            }
            Operation::Refresh => {
                owner.filesystem.refresh_mounts().map_err(|e| e.to_string())?;
                return Ok(Vec::new());
            }
            Operation::Changes => {
                // Only host paths handed out let the host change a folder behind the filesystem.
                if let Some(access) = &owner.access {
                    access.look_again().map_err(|e| e.to_string())?;
                }
                return Ok(crate::mount_changes(&owner.filesystem.take_mount_changes()));
            }
        };
        let bytes = serde_json::to_vec(&json).map_err(|e| e.to_string())?;
        if bytes.len() > OUTPUT_LIMIT {
            return Err("File metadata response exceeds output limit".into());
        }
        Ok(bytes)
    })();
    match result {
        Ok(bytes) => Reply { session: id, stdout_len: bytes.len(), bytes, ..Default::default() },
        Err(error) => Reply::error(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_views_share_store_commit_reopen_and_preserve_source() {
        let root = std::env::temp_dir().join(format!("senko-files-bridge-{}", std::process::id()));
        std::fs::create_dir(&root).unwrap();
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        let source = root.join("source");
        let native = root.join("native");
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&native).unwrap();
        std::fs::write(source.join("value"), b"original").unwrap();
        let config =
            serde_json::to_vec(&serde_json::json!({"rootfs":source, "storage":root.join("store"), "native_directory":native})).unwrap();
        let mut registry = Registry::default();
        let open = dispatch(&mut registry, 17, 0, &config);
        assert_eq!(open.status, 0, "{}", String::from_utf8_lossy(&open.bytes));
        let second = dispatch(&mut registry, 17, 0, &config);
        assert_eq!(second.status, 0);
        assert!(registry.sessions.is_empty());
        let path = dispatch(&mut registry, 18, open.session, br#"{"op":"path","path":"/value","write":true}"#);
        assert_eq!(path.status, 0);
        let checkout = std::path::PathBuf::from(String::from_utf8(path.bytes).unwrap());
        std::fs::write(&checkout, b"edited").unwrap();
        let read = br#"{"op":"read","path":"/value","maximum":65536}"#;
        assert_eq!(dispatch(&mut registry, 18, second.session, read).bytes, b"original");
        assert_eq!(dispatch(&mut registry, 18, open.session, br#"{"op":"commit"}"#).status, 0);
        assert_eq!(dispatch(&mut registry, 18, open.session, br#"{"op":"commit"}"#).status, 0);
        assert_eq!(dispatch(&mut registry, 18, second.session, read).bytes, b"edited");
        assert_eq!(dispatch(&mut registry, 19, open.session, b"").status, 0);
        assert!(!checkout.exists());
        assert_eq!(registry.stores.len(), 1);
        assert_eq!(dispatch(&mut registry, 19, second.session, b"").status, 0);
        // The store stays open, at rest, for whoever comes next.
        assert!(registry.stores.len() == 1 && registry.stores.values().all(|store| store.resting));
        let reopened = dispatch(&mut registry, 17, 0, &config);
        assert!(registry.stores.len() == 1 && registry.stores.values().all(|store| !store.resting));
        assert_eq!(dispatch(&mut registry, 18, reopened.session, read).bytes, b"edited");
        let abandoned = dispatch(&mut registry, 18, reopened.session, br#"{"op":"path","path":"/value","write":true}"#);
        std::fs::write(String::from_utf8(abandoned.bytes).unwrap(), b"discard").unwrap();
        assert_eq!(dispatch(&mut registry, 19, reopened.session, b"").status, 0);
        let reopened = dispatch(&mut registry, 17, 0, &config);
        assert_eq!(dispatch(&mut registry, 18, reopened.session, read).bytes, b"edited");
        assert_eq!(dispatch(&mut registry, 18, reopened.session, br#"{"op":"read","path":"/value","maximum":65537}"#).status, 3);
        for request in [
            br#"{"op":"mkdir","path":"/a/b","parents":true}"#.as_slice(),
            br#"{"op":"rename","old":"/value","new":"/a/b/moved"}"#,
            br#"{"op":"remove","path":"/a/b/moved"}"#,
            br#"{"op":"remove","path":"/a/b","directory":true}"#,
        ] {
            let reply = dispatch(&mut registry, 18, reopened.session, request);
            assert_eq!(reply.status, 0, "{}", String::from_utf8_lossy(&reply.bytes));
        }
        assert_eq!(dispatch(&mut registry, 19, reopened.session, b"").status, 0);
        let reopened = dispatch(&mut registry, 17, 0, &config);
        assert_eq!(dispatch(&mut registry, 18, reopened.session, br#"{"op":"list","path":"/a"}"#).bytes, b"[]");
        assert_eq!(dispatch(&mut registry, 18, reopened.session, read).status, 3);
        assert_eq!(dispatch(&mut registry, 19, reopened.session, b"").status, 0);
        assert_eq!(std::fs::read(source.join("value")).unwrap(), b"original");
    }
    #[test]
    fn a_view_reports_what_another_changed_in_a_folder_they_both_mount() {
        let root = std::env::temp_dir().join(format!("senko-files-changes-{}", std::process::id()));
        struct Cleanup(std::path::PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Cleanup(root.clone());
        for folder in ["source", "shared", "native"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(root.join("shared/old"), b"old").unwrap();
        let shared = root.join("shared").canonicalize().unwrap();
        let config = serde_json::to_vec(&serde_json::json!({
            "rootfs": root.join("source"),
            "storage": root.join("store"),
            "native_directory": root.join("native"),
            "mounts": [{"source": shared, "target": "/mnt/shared", "read_only": false}],
            "create_mount_targets": true,
        }))
        .unwrap();
        let mut registry = Registry::default();
        let ok = |reply: Reply| {
            assert_eq!(reply.status, 0, "{}", String::from_utf8_lossy(&reply.bytes));
            reply
        };
        let watcher = ok(dispatch(&mut registry, 17, 0, &config)).session;
        let writer = ok(dispatch(&mut registry, 17, 0, &config)).session;
        let changes = |registry: &mut Registry, view| -> serde_json::Value {
            serde_json::from_slice(&dispatch(registry, 18, view, br#"{"op":"changes"}"#).bytes).unwrap()
        };
        assert_eq!(changes(&mut registry, watcher), serde_json::json!([]));
        ok(dispatch(&mut registry, 18, writer, br#"{"op":"mkdir","path":"/mnt/shared/made"}"#));
        ok(dispatch(&mut registry, 18, writer, br#"{"op":"rename","old":"/mnt/shared/old","new":"/mnt/shared/made/new"}"#));
        let expected = serde_json::json!([
            {"path": "/mnt/shared/made", "host": shared.join("made"), "deleted": false, "file": false},
            {"path": "/mnt/shared/made/new", "host": shared.join("made/new"), "deleted": false, "file": true},
            {"path": "/mnt/shared/old", "host": shared.join("old"), "deleted": true, "file": false},
        ]);
        assert_eq!(changes(&mut registry, watcher), expected);
        assert_eq!(changes(&mut registry, watcher), serde_json::json!([]));
        assert_eq!(changes(&mut registry, writer), expected);
        // A view that handed out a host path looks at the folder again before it answers.
        let path = ok(dispatch(&mut registry, 18, writer, br#"{"op":"path","path":"/mnt/shared/made/new","write":true}"#));
        std::fs::write(String::from_utf8(path.bytes).unwrap(), b"written by the host").unwrap();
        assert_eq!(changes(&mut registry, writer), serde_json::json!([expected[1]]));
        ok(dispatch(&mut registry, 19, writer, b""));
        ok(dispatch(&mut registry, 19, watcher, b""));
    }
    struct Folder(std::path::PathBuf);
    impl Folder {
        fn new(name: &str) -> Self {
            let root = std::env::temp_dir().join(format!("senko-bridge-{name}-{}", std::process::id()));
            std::fs::create_dir(&root).unwrap();
            std::fs::create_dir(root.join("source")).unwrap();
            std::fs::write(root.join("source/value"), b"imported").unwrap();
            Self(root)
        }
        fn view(&self, store: &str, megabytes: usize) -> Vec<u8> {
            serde_json::to_vec(
                &serde_json::json!({"rootfs": self.0.join("source"), "storage": self.0.join(store), "rootfs_mib": megabytes}),
            )
            .unwrap()
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn ok(reply: Reply) -> Reply {
        assert_eq!(reply.status, 0, "{}", String::from_utf8_lossy(&reply.bytes));
        reply
    }
    #[test]
    fn a_store_at_rest_is_read_again_only_when_its_directory_was_replaced() {
        let folder = Folder::new("rest");
        let config = folder.view("store", 64);
        let mut registry = Registry::default();
        let view = ok(dispatch(&mut registry, 17, 0, &config)).session;
        ok(dispatch(&mut registry, 18, view, br#"{"op":"mkdir","path":"/made"}"#));
        ok(dispatch(&mut registry, 19, view, b""));
        // Nothing reads the import source once a store exists, at rest or not.
        std::fs::write(folder.0.join("source/value"), b"changed").unwrap();
        let read = br#"{"op":"read","path":"/value","maximum":64}"#;
        let view = ok(dispatch(&mut registry, 17, 0, &config)).session;
        assert_eq!(ok(dispatch(&mut registry, 18, view, read)).bytes, b"imported");
        assert_eq!(ok(dispatch(&mut registry, 18, view, br#"{"op":"list","path":"/made"}"#)).bytes, b"[]");
        // In use, a store keeps the budget it was opened with; at rest it takes the next one.
        assert_eq!(dispatch(&mut registry, 17, 0, &folder.view("store", 32)).status, 3);
        ok(dispatch(&mut registry, 19, view, b""));
        let view = ok(dispatch(&mut registry, 17, 0, &folder.view("store", 32))).session;
        assert_eq!(ok(dispatch(&mut registry, 18, view, br#"{"op":"list","path":"/made"}"#)).bytes, b"[]");
        ok(dispatch(&mut registry, 19, view, b""));
        // The host removes the store: the next view imports again instead of serving what it held.
        std::fs::remove_dir_all(folder.0.join("store")).unwrap();
        let view = ok(dispatch(&mut registry, 17, 0, &config)).session;
        assert_eq!(ok(dispatch(&mut registry, 18, view, read)).bytes, b"changed");
        assert_eq!(dispatch(&mut registry, 18, view, br#"{"op":"list","path":"/made"}"#).status, 3);
        ok(dispatch(&mut registry, 19, view, b""));
        assert_eq!(registry.stores.len(), 1);
    }
    #[test]
    fn stores_at_rest_make_room_for_another_and_stores_in_use_do_not() {
        let folder = Folder::new("limit");
        let mut registry = Registry::default();
        let mut views = Vec::new();
        for store in 0..STORE_LIMIT {
            views.push(ok(dispatch(&mut registry, 17, 0, &folder.view(&store.to_string(), 64))).session);
        }
        assert_eq!(dispatch(&mut registry, 17, 0, &folder.view("extra", 64)).status, 3);
        ok(dispatch(&mut registry, 19, views.remove(0), b""));
        ok(dispatch(&mut registry, 19, views.remove(0), b""));
        assert_eq!(registry.stores.len(), STORE_LIMIT);
        views.push(ok(dispatch(&mut registry, 17, 0, &folder.view("extra", 64))).session);
        // Both resting stores closed; the two in use and the new one remain.
        assert_eq!(registry.stores.len(), STORE_LIMIT - 1);
        for view in views {
            ok(dispatch(&mut registry, 19, view, b""));
        }
    }
}
