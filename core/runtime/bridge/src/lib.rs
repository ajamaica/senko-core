//! Mobile boundary for the shared interpreter. All guest state stays on one worker.
#![allow(unsafe_code)]
use senko_runtime::{
    Confinement, DirectoryMount, LegacyEntry, Limits, Machine, NativeCommand, NativeIo, NetworkPolicy, Rootfs, RunState, SharedRootfs,
};
use serde::Deserialize;
mod files;
use std::{
    collections::BTreeMap,
    io::Read,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
};

const INPUT_LIMIT: usize = 65536;
const OUTPUT_LIMIT: usize = 8 << 20;
const BUFFER_LIMIT: usize = 32 << 20;
const SESSION_LIMIT: usize = 32;
const STORE_LIMIT: usize = 4;
const MAPPED_MEMORY_LIMIT: usize = 512 << 20;

#[repr(C)]
#[derive(Default)]
pub struct SrResult {
    pub status: u32,
    pub code: u32,
    pub session: u64,
    pub value: u64,
    pub buffer: u64,
    pub data: *const u8,
    pub len: usize,
    pub stdout_len: usize,
    pub stderr_len: usize,
}
#[derive(Default)]
struct Reply {
    status: u32,
    code: u32,
    session: u64,
    value: u64,
    bytes: Vec<u8>,
    stdout_len: usize,
    stderr_len: usize,
}
impl Reply {
    fn error(message: impl ToString) -> Self {
        Self { status: 3, bytes: message.to_string().into_bytes(), ..Self::default() }
    }
}
struct Owner {
    machine: Machine,
    cancelled: Arc<AtomicBool>,
    failed: bool,
    storage: Option<String>,
    last_checkpoint: std::time::Instant,
    memory_limit: usize,
}
#[derive(Default)]
struct Registry {
    next: u64,
    sessions: BTreeMap<u64, Owner>,
    /// Every open store by its directory. A store stays open after its last session or file view
    /// closes, so the next one starts without reading the store again; see `settle`.
    stores: BTreeMap<String, Store>,
    files: BTreeMap<u64, files::Owner>,
}
struct Store {
    filesystem: SharedRootfs,
    budget: usize,
    /// Nothing has used the store since `settle` put it to rest.
    resting: bool,
}
impl Registry {
    fn uses(&self, store: &str) -> bool {
        self.sessions.values().any(|owner| owner.storage.as_deref() == Some(store))
            || self.files.values().any(|owner| owner.storage.as_deref() == Some(store))
    }
    /// Put every store nothing uses to rest. Call after a session or file view is dropped, and
    /// after a failed start. A store that cannot save what it still holds is closed instead, so
    /// the next session reads what was last saved.
    fn settle(&mut self) {
        let idle: Vec<String> =
            self.stores.iter().filter(|(path, store)| !store.resting && !self.uses(path)).map(|(path, _)| path.clone()).collect();
        for path in idle {
            let store = self.stores.get_mut(&path).unwrap();
            if store.filesystem.checkpoint().is_ok() {
                store.filesystem.rest();
                store.resting = true;
            } else {
                self.stores.remove(&path);
            }
        }
    }
}
#[derive(Default)]
struct Buffers {
    next: u64,
    bytes: usize,
    values: BTreeMap<u64, Vec<u8>>,
}
fn buffers() -> &'static Mutex<Buffers> {
    static BUFFERS: OnceLock<Mutex<Buffers>> = OnceLock::new();
    BUFFERS.get_or_init(Default::default)
}
fn cancellations() -> &'static Mutex<BTreeMap<u64, Arc<AtomicBool>>> {
    static FLAGS: OnceLock<Mutex<BTreeMap<u64, Arc<AtomicBool>>>> = OnceLock::new();
    FLAGS.get_or_init(Default::default)
}
struct Request {
    action: u32,
    id: u64,
    input: Vec<u8>,
    reply: mpsc::SyncSender<Reply>,
}
fn worker() -> &'static Result<Mutex<mpsc::SyncSender<Request>>, String> {
    static WORKER: OnceLock<Result<Mutex<mpsc::SyncSender<Request>>, String>> = OnceLock::new();
    WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel::<Request>(1);
        std::thread::Builder::new()
            .name("senko-runtime".into())
            .stack_size(4 << 20)
            .spawn(move || {
                let mut registry = Registry::default();
                while let Ok(request) = rx.recv() {
                    let reply = catch_unwind(AssertUnwindSafe(|| dispatch(&mut registry, request.action, request.id, &request.input)))
                        .unwrap_or_else(|_| {
                            // Sessions may share filesystem state. Do not reuse any state
                            // affected by an unexpected invariant failure; committed stores remain.
                            registry.sessions.clear();
                            registry.stores.clear();
                            cancellations().lock().unwrap_or_else(|e| e.into_inner()).clear();
                            Reply::error("Runtime boundary failed; all sessions closed")
                        });
                    let _ = request.reply.send(reply);
                }
            })
            .map_err(|e| e.to_string())?;
        Ok(Mutex::new(tx))
    })
}

/// # Safety
/// Input must be readable for `len` bytes, or null with zero length. It is copied
/// before dispatch. Returned memory is immutable and valid until `sr_release`.
/// Serialize operations within a session; calls from different host threads are supported.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sr_call(action: u32, id: u64, input: *const u8, len: usize) -> SrResult {
    catch_unwind(AssertUnwindSafe(|| {
        if len > INPUT_LIMIT || input.is_null() && len != 0 {
            return SrResult { status: 3, ..Default::default() };
        }
        let bytes = if len == 0 { Vec::new() } else { unsafe { std::slice::from_raw_parts(input, len) }.to_vec() };
        let Ok(worker) = worker() else {
            return SrResult { status: 3, ..Default::default() };
        };
        let tx = worker.lock().unwrap_or_else(|e| e.into_inner());
        let mut buffers = buffers().lock().unwrap_or_else(|e| e.into_inner());
        // Reserve enough reply space before mutating guest state. Close never needs space.
        if action != 6 && action != 19 && (buffers.values.len() >= 32 || buffers.bytes > BUFFER_LIMIT - OUTPUT_LIMIT) {
            return SrResult { status: 5, ..Default::default() };
        }
        let (reply, rx) = mpsc::sync_channel(1);
        if tx.send(Request { action, id, input: bytes, reply }).is_err() {
            return SrResult { status: 3, ..Default::default() };
        }
        let reply = rx.recv().unwrap_or_else(|_| Reply::error("Runtime worker stopped"));
        let mut result = SrResult {
            status: reply.status,
            code: reply.code,
            session: reply.session,
            value: reply.value,
            stdout_len: reply.stdout_len,
            stderr_len: reply.stderr_len,
            ..Default::default()
        };
        if !reply.bytes.is_empty() {
            if buffers.values.len() >= 32 || reply.bytes.len() > BUFFER_LIMIT.saturating_sub(buffers.bytes) {
                return SrResult { status: 3, ..Default::default() };
            }
            let Some(next) = buffers.next.checked_add(1) else {
                return SrResult { status: 3, ..Default::default() };
            };
            buffers.next = next;
            result.buffer = next;
            result.data = reply.bytes.as_ptr();
            result.len = reply.bytes.len();
            buffers.bytes += result.len;
            buffers.values.insert(next, reply.bytes);
        }
        result
    }))
    .unwrap_or_else(|_| SrResult { status: 3, ..Default::default() })
}
/// Cancel promptly, including during a slice. Cancellation is permanent for the session.
#[unsafe(no_mangle)]
pub extern "C" fn sr_cancel(id: u64) {
    if let Some(flag) = cancellations().lock().unwrap_or_else(|e| e.into_inner()).get(&id) {
        flag.store(true, Ordering::Relaxed);
    }
}
/// Release an owned result buffer once no host reader uses it. Unknown handles are harmless.
#[unsafe(no_mangle)]
pub extern "C" fn sr_release(id: u64) {
    if id == 0 {
        return;
    }
    let mut buffers = buffers().lock().unwrap_or_else(|e| e.into_inner());
    if let Some(bytes) = buffers.values.remove(&id) {
        buffers.bytes -= bytes.len();
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    rootfs: String,
    #[serde(default)]
    storage: Option<String>,
    #[serde(default)]
    legacy_metadata: Option<String>,
    #[serde(default)]
    legacy_android: bool,
    #[serde(default)]
    mounts: Vec<MountConfig>,
    #[serde(default)]
    create_mount_targets: bool,
    #[serde(default)]
    native_commands: Vec<NativeConfig>,
    #[serde(default)]
    native_directory: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    env: Vec<String>,
    #[serde(default)]
    network: Network,
    #[serde(default)]
    terminal: Option<[u16; 2]>,
    #[serde(default)]
    stdin: bool,
    #[serde(default = "memory_limit")]
    memory_mib: usize,
    #[serde(default = "rootfs_limit")]
    rootfs_mib: usize,
    #[serde(default = "instruction_limit")]
    instructions: u64,
    /// A Code project's shell: what this session may change and see (`Confinement`).
    #[serde(default)]
    confinement: Option<ConfinementConfig>,
}
#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Network {
    #[default]
    Disabled,
    Loopback,
    Host,
    External,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConfinementConfig {
    writable: Vec<String>,
    #[serde(default)]
    readable: Vec<String>,
    #[serde(default)]
    hidden: Vec<String>,
    /// Keep every repository's config, hooks, info and objects/info in the writable roots read-only.
    #[serde(default)]
    protect_git: bool,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MountConfig {
    source: String,
    target: String,
    #[serde(default = "read_only")]
    read_only: bool,
    /// An app-owned folder, not one the user connected: links in it that could
    /// leave it are removed. Absent means a connected folder, left alone.
    #[serde(default)]
    app_owned: bool,
}
fn read_only() -> bool {
    true
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NativeConfig {
    path: String,
    handler: String,
}
fn memory_limit() -> usize {
    256
}
fn rootfs_limit() -> usize {
    256
}
fn instruction_limit() -> u64 {
    2_000_000_000
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyManifest {
    version: u32,
    entries: Vec<LegacyRow>,
    #[serde(default)]
    mounts: Vec<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LegacyRow {
    path: String,
    inode: u64,
    mode: u32,
    uid: u32,
    gid: u32,
    rdev: u32,
}
fn import_rootfs(config: &Config, budget: usize) -> Result<Rootfs, senko_runtime::Error> {
    let source = std::path::Path::new(&config.rootfs);
    if config.legacy_android {
        return Rootfs::import_android(source, budget);
    }
    let Some(path) = &config.legacy_metadata else {
        return Rootfs::import(source, budget);
    };
    let read = || -> Result<(Vec<LegacyEntry>, Vec<String>), String> {
        let path = std::path::Path::new(path);
        if !std::fs::symlink_metadata(path).map_err(|e| e.to_string())?.is_file() {
            return Err("Legacy metadata must be a regular file".into());
        }
        let mut bytes = Vec::new();
        std::fs::File::open(path).map_err(|e| e.to_string())?.take((16 << 20) + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
        if bytes.len() > 16 << 20 {
            return Err("Legacy metadata exceeds 16 MiB".into());
        }
        let manifest: LegacyManifest = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if manifest.version != 3 {
            return Err("Unsupported legacy metadata version".into());
        }
        let entries = manifest
            .entries
            .into_iter()
            .map(|row| LegacyEntry { path: row.path, inode: row.inode, mode: row.mode, uid: row.uid, gid: row.gid, rdev: row.rdev })
            .collect();
        Ok((entries, manifest.mounts))
    };
    let (entries, mounts) = read().map_err(senko_runtime::Error::Io)?;
    Rootfs::import_legacy_with_mounts(source, &entries, &mounts, budget)
}
fn parse_config(input: &[u8]) -> Result<Config, String> {
    let config: Config = serde_json::from_slice(input).map_err(|e| e.to_string())?;
    if config.mounts.len() > 64
        || config.native_commands.len() > 128
        || config.legacy_android && config.legacy_metadata.is_some()
        || config.args.len() > 256
        || config.env.len() > 256
        || !(1..=512).contains(&config.memory_mib)
        || !(1..=512).contains(&config.rootfs_mib)
        || config.instructions == 0
        || config.instructions > 100_000_000_000
    {
        return Err("Invalid runtime configuration bounds".into());
    }
    Ok(config)
}
fn filesystem(registry: &mut Registry, config: &Config) -> Result<(SharedRootfs, Option<String>), String> {
    let budget = config.rootfs_mib << 20;
    let storage = config
        .storage
        .clone()
        .map(|path| -> Result<String, String> {
            // The folder is there for every session but the first: it is made when it is missing,
            // not asked for again each time.
            let named = senko_runtime::folder_name(path.as_ref()).or_else(|error| match error.kind() {
                std::io::ErrorKind::NotFound => std::fs::create_dir_all(&path).and_then(|()| senko_runtime::folder_name(path.as_ref())),
                _ => Err(error),
            });
            named
                .map_err(|error| match error.kind() {
                    std::io::ErrorKind::NotADirectory => "Runtime storage must be an app-owned directory".to_owned(),
                    _ => error.to_string(),
                })?
                .into_os_string()
                .into_string()
                .map_err(|_| "Storage path must be UTF-8".into())
        })
        .transpose()?;
    let fs = if let Some(path) = &storage {
        if !registry.uses(path) {
            // A store at rest is only as good as its directory: the host may have removed or
            // replaced it since. It also takes whatever budget its next user asks for.
            if registry.stores.get(path).is_some_and(|store| store.budget != budget || !store.filesystem.store_intact()) {
                registry.stores.remove(path);
            }
            if !registry.stores.contains_key(path) && registry.stores.len() >= STORE_LIMIT {
                let idle: Vec<String> = registry.stores.keys().filter(|path| !registry.uses(path)).cloned().collect();
                idle.iter().for_each(|path| drop(registry.stores.remove(path)));
            }
        }
        if let Some(store) = registry.stores.get_mut(path) {
            if budget != store.budget {
                return Err("Shared filesystem budget differs from existing sessions".into());
            }
            store.resting = false;
            store.filesystem.clone()
        } else {
            if registry.stores.len() >= STORE_LIMIT {
                return Err("Runtime shared store limit".into());
            }
            let filesystem = SharedRootfs::new(
                Rootfs::persistent_with(std::path::Path::new(path), budget, || import_rootfs(config, budget)).map_err(|e| e.to_string())?,
            );
            registry.stores.insert(path.clone(), Store { filesystem: filesystem.clone(), budget, resting: false });
            filesystem
        }
    } else {
        SharedRootfs::new(import_rootfs(config, budget).map_err(|e| e.to_string())?)
    };
    let mounts: Vec<_> = config
        .mounts
        .iter()
        .map(|mount| DirectoryMount {
            source: mount.source.clone().into(),
            target: mount.target.clone(),
            read_only: mount.read_only,
            app_owned: mount.app_owned,
        })
        .collect();
    if config.create_mount_targets {
        fs.prepare_mount_targets(&mounts.iter().map(|mount| mount.target.clone()).collect::<Vec<_>>()).map_err(|e| e.to_string())?;
    }
    if let Some(confinement) = &config.confinement {
        // Writable roots outside every mount (the project's HOME) are made in the shared base,
        // without following guest links; ones inside a mount must already exist there.
        let inside = |root: &String| mounts.iter().any(|mount| root == &mount.target || root.starts_with(&format!("{}/", mount.target)));
        let base: Vec<_> = confinement.writable.iter().filter(|root| !inside(root)).cloned().collect();
        fs.prepare_mount_targets(&base).map_err(|e| e.to_string())?;
    }
    // A confined session always gets a view of its own to carry the policy.
    let view =
        if mounts.is_empty() && config.confinement.is_none() { fs.clone() } else { fs.with_mounts(&mounts).map_err(|e| e.to_string())? };
    Ok((view, storage))
}
fn create(registry: &mut Registry, input: &[u8]) -> Result<(Machine, Option<String>, usize), String> {
    let config = parse_config(input)?;
    if config.args.is_empty() {
        return Err("Runtime process requires argv".into());
    }
    let confinement = config
        .confinement
        .as_ref()
        .map(|c| {
            Confinement::new(&c.writable, &c.readable, &c.hidden).map(|policy| if c.protect_git { policy.protecting_git() } else { policy })
        })
        .transpose()
        .map_err(|e| e.to_string())?;
    let (view, storage) = filesystem(registry, &config)?;
    let mut random = [0; 16];
    std::fs::File::open("/dev/urandom").and_then(|mut f| f.read_exact(&mut random)).map_err(|e| e.to_string())?;
    let memory_limit = config.memory_mib << 20;
    let available = MAPPED_MEMORY_LIMIT.saturating_sub(registry.sessions.values().map(|owner| owner.machine.memory_bytes()).sum());
    let mut machine = Machine::from_shared_rootfs(
        view,
        &config.args[0],
        &config.args,
        &config.env,
        random,
        Limits { memory_bytes: memory_limit.min(available), instructions: config.instructions, output_bytes: OUTPUT_LIMIT - 4096 },
    )
    .map_err(|e| e.to_string())?;
    if let Some(directory) = &config.native_directory {
        machine.configure_native_directory(std::path::Path::new(directory)).map_err(|error| error.to_string())?;
    }
    if !config.native_commands.is_empty() {
        let commands: Vec<_> = config
            .native_commands
            .iter()
            .map(|command| NativeCommand { path: command.path.clone(), handler: command.handler.clone() })
            .collect();
        machine.register_native_commands(&commands).map_err(|e| e.to_string())?;
    }
    machine
        .set_network_policy(match config.network {
            Network::Disabled => NetworkPolicy::Disabled,
            Network::Loopback => NetworkPolicy::Loopback,
            Network::Host => NetworkPolicy::Host,
            Network::External => NetworkPolicy::External,
        })
        .map_err(|e| e.to_string())?;
    // Last, after the host's own setup (built-in and native command stubs) used the view.
    if let Some(confinement) = confinement {
        machine.confine(confinement).map_err(|e| e.to_string())?;
    }
    if config.stdin {
        machine.open_stdin();
    }
    if let Some([columns, rows]) = config.terminal {
        machine.enable_terminal(columns, rows).map_err(|e| e.to_string())?;
    }
    Ok((machine, storage, memory_limit))
}
/// Changes in mounted folders as JSON: `[{"path", "host", "deleted", "file"}]`. A host path that
/// is not UTF-8 is left out; the apps could not name it either.
pub(crate) fn mount_changes(changes: &[senko_runtime::MountChange]) -> Vec<u8> {
    let changes: Vec<_> = changes
        .iter()
        .filter_map(|change| {
            Some(serde_json::json!({"path": change.path, "host": change.host.to_str()?, "deleted": change.deleted, "file": change.file}))
        })
        .collect();
    serde_json::Value::Array(changes).to_string().into_bytes()
}
fn dispatch(registry: &mut Registry, action: u32, id: u64, input: &[u8]) -> Reply {
    if (17..=19).contains(&action) {
        return files::dispatch(registry, action, id, input);
    }
    if action == 1 {
        if id != 0 || registry.sessions.len() >= SESSION_LIMIT {
            return Reply::error("Runtime session limit or invalid create handle");
        }
        let Some(next) = registry.next.checked_add(1) else {
            return Reply::error("Session handle space exhausted");
        };
        let (machine, storage, memory_limit) = match create(registry, input) {
            Ok(value) => value,
            Err(error) => {
                registry.settle();
                return Reply::error(error);
            }
        };
        registry.next = next;
        let cancelled = Arc::new(AtomicBool::new(false));
        cancellations().lock().unwrap_or_else(|e| e.into_inner()).insert(next, cancelled.clone());
        registry
            .sessions
            .insert(next, Owner { machine, cancelled, failed: false, storage, last_checkpoint: std::time::Instant::now(), memory_limit });
        return Reply { session: next, ..Default::default() };
    }
    if action == 6 {
        if let Some(owner) = registry.sessions.get_mut(&id)
            && let Err(error) = owner.machine.checkpoint()
        {
            return Reply::error(error); // Keep the handle and dirty state for retry.
        }
        // The session's view of the filesystem goes with it, before its store is put to rest.
        drop(registry.sessions.remove(&id));
        registry.settle();
        cancellations().lock().unwrap_or_else(|e| e.into_inner()).remove(&id);
        return Reply::default();
    }
    let available_memory = if action == 2 {
        MAPPED_MEMORY_LIMIT.saturating_sub(
            registry.sessions.iter().filter(|(session, _)| **session != id).map(|(_, owner)| owner.machine.memory_bytes()).sum(),
        )
    } else {
        0
    };
    let Some(owner) = registry.sessions.get_mut(&id) else {
        return Reply::error("Unknown runtime session");
    };
    if action == 7 && input.is_empty() {
        return match owner.machine.checkpoint() {
            Ok(()) => Reply { session: id, ..Default::default() },
            Err(error) => Reply::error(error),
        };
    }
    // What a command changed is asked after it ended, however it ended.
    if action == 20 && input.is_empty() {
        return match owner.machine.mount_changes() {
            Ok(changes) => {
                let bytes = mount_changes(&changes);
                Reply { session: id, stdout_len: bytes.len(), bytes, ..Default::default() }
            }
            Err(error) => Reply::error(error),
        };
    }
    if owner.failed {
        if action == 2 && input.is_empty() {
            let mut bytes = owner.machine.take_stdout();
            let stdout_len = bytes.len();
            let stderr = owner.machine.take_stderr();
            let stderr_len = stderr.len();
            bytes.extend(stderr);
            bytes.extend_from_slice(b"Runtime session failed; close it before creating another");
            return Reply { status: 3, session: id, bytes, stdout_len, stderr_len, ..Default::default() };
        }
        return Reply::error("Runtime session failed; close it before creating another");
    }
    if (8..=16).contains(&action) && owner.cancelled.load(Ordering::Relaxed) {
        return Reply { status: 4, session: id, ..Default::default() };
    }
    let mut reply = Reply { session: id, ..Default::default() };
    match action {
        2 if input.is_empty() => {
            if let Err(error) = owner.machine.set_memory_limit(owner.memory_limit.min(available_memory)) {
                return Reply::error(error);
            }
            let state = owner.machine.run_slice(&owner.cancelled, 250_000);
            reply.bytes = owner.machine.take_stdout();
            reply.stdout_len = reply.bytes.len();
            let stderr = owner.machine.take_stderr();
            reply.stderr_len = stderr.len();
            reply.bytes.extend(stderr);
            match state {
                Ok(RunState::Ready) => {}
                Ok(RunState::Waiting) => reply.status = 1,
                Ok(RunState::Exited(exit)) => {
                    reply.status = 2;
                    reply.code = u32::from(exit.code);
                    reply.value = exit.unsupported_syscalls;
                }
                Err(error) => {
                    owner.failed = true;
                    reply.status = if error == senko_runtime::Error::Cancelled { 4 } else { 3 };
                    reply.bytes.extend(error.to_string().bytes().take(4096));
                }
            }
            if reply.status >= 2 || owner.last_checkpoint.elapsed() >= std::time::Duration::from_secs(1) {
                if let Err(error) = owner.machine.checkpoint() {
                    owner.failed = true;
                    reply.status = 3;
                    reply.bytes.extend(error.to_string().bytes().take(4096));
                } else {
                    owner.last_checkpoint = std::time::Instant::now();
                }
            }
        }
        16 if input.is_empty() => owner.machine.renew_budget(),
        3 => match owner.machine.write_stdin(input) {
            Ok(count) => reply.value = count as u64,
            Err(e) => return Reply::error(e),
        },
        4 if input.is_empty() => owner.machine.close_stdin(),
        5 if input.len() == 4 => {
            let columns = u16::from_le_bytes([input[0], input[1]]);
            let rows = u16::from_le_bytes([input[2], input[3]]);
            if let Err(e) = owner.machine.resize_terminal(columns, rows) {
                return Reply::error(e);
            }
        }
        8 if input.is_empty() => {
            if let Some(request) = owner.machine.take_native_request() {
                reply.value = request.id;
                reply.bytes = serde_json::to_vec(&serde_json::json!({"id":request.id,"pid":request.pid,"handler":request.handler,
                    "args":request.args,"env":request.env,"cwd":request.cwd}))
                .unwrap();
                reply.stdout_len = reply.bytes.len();
            } else {
                reply.status = 1;
            }
        }
        9 if input.len() == 12 => {
            let job = u64::from_le_bytes(input[..8].try_into().unwrap());
            let maximum = u32::from_le_bytes(input[8..].try_into().unwrap()) as usize;
            if !(1..=65536).contains(&maximum) {
                return Reply::error("Invalid native read size");
            }
            let result = owner.machine.native_read(job, maximum);
            return native_reply(owner, id, result);
        }
        10 if input.len() >= 9 => {
            let job = u64::from_le_bytes(input[..8].try_into().unwrap());
            let result = owner.machine.native_write(job, u64::from(input[8]), &input[9..]);
            return native_reply(owner, id, result);
        }
        11 if input.len() == 9 => {
            let job = u64::from_le_bytes(input[..8].try_into().unwrap());
            match owner.machine.finish_native(job, input[8]) {
                Ok(true) => {}
                Ok(false) => reply.status = 4,
                Err(error) => return Reply::error(error),
            }
        }
        12 if input.len() == 8 => {
            let job = u64::from_le_bytes(input.try_into().unwrap());
            if owner.machine.native_pending(job) {
                reply.value = if owner.machine.native_stopped(job) { 2 } else { 1 };
            } else {
                reply.status = 4;
            }
        }
        13 if input.is_empty() => {
            if let Err(error) = owner.machine.refresh_mounts() {
                return Reply::error(error);
            }
        }
        15 if input.len() == 9 && input[8] != 0 => {
            let job = u64::from_le_bytes(input[..8].try_into().unwrap());
            if !owner.machine.abort_native(job, input[8]) {
                reply.status = 4;
            }
        }
        14 => {
            #[derive(Deserialize)]
            #[serde(deny_unknown_fields)]
            struct PathRequest {
                job: u64,
                path: String,
                #[serde(default)]
                write: bool,
            }
            let request: PathRequest = match serde_json::from_slice(input) {
                Ok(request) => request,
                Err(error) => return Reply::error(error),
            };
            match owner.machine.native_path(request.job, &request.path, request.write) {
                Ok(path) => {
                    let Some(path) = path.to_str() else {
                        return Reply::error("Native path is not UTF-8");
                    };
                    reply.bytes = path.as_bytes().to_vec();
                    reply.stdout_len = reply.bytes.len();
                }
                Err(senko_runtime::Error::Cancelled) => reply.status = 4,
                Err(error) => return Reply::error(error),
            }
        }
        _ => return Reply::error("Unknown runtime action or invalid payload"),
    }
    reply
}
fn native_reply(owner: &mut Owner, session: u64, result: Result<NativeIo, senko_runtime::Error>) -> Reply {
    let mut reply = Reply { session, ..Default::default() };
    match result {
        Ok(NativeIo::Read(bytes)) => {
            reply.stdout_len = bytes.len();
            reply.bytes = bytes;
        }
        Ok(NativeIo::Written(count)) => reply.value = count as u64,
        Ok(NativeIo::Waiting) => reply.status = 1,
        Ok(NativeIo::Cancelled) => reply.status = 4,
        Ok(NativeIo::Errno(errno)) => {
            reply.status = 3;
            reply.code = (-errno) as u32;
            reply.bytes = format!("Native guest I/O failed: {errno}").into_bytes();
        }
        Err(error) => {
            owner.failed = true;
            reply.status = 3;
            reply.bytes.extend(error.to_string().bytes().take(4096));
        }
    }
    reply
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_inputs_and_stale_handles_are_rejected_without_leaks() {
        let invalid = unsafe { sr_call(1, 0, std::ptr::null(), 1) };
        assert_eq!(invalid.status, 3);
        let input = br#"{"rootfs":"/","args":[],"unexpected":true}"#;
        let reply = unsafe { sr_call(1, 0, input.as_ptr(), input.len()) };
        assert_eq!(reply.status, 3);
        assert_eq!(reply.session, 0);
        sr_release(reply.buffer);
        sr_release(reply.buffer);
        let reply = unsafe { sr_call(2, u64::MAX, std::ptr::null(), 0) };
        assert_eq!(reply.status, 3);
        sr_release(reply.buffer);
        sr_cancel(u64::MAX);
        assert_eq!(unsafe { sr_call(6, u64::MAX, std::ptr::null(), 0) }.status, 0);
    }
}
