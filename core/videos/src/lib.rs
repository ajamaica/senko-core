//! Senko Videos C ABI. Native callers own input memory; returned buffers must be
//! copied then released by handle. Calls are serial and input is capped at 16 MiB.
mod agent;
mod ask;
pub mod bundle;
mod export_media;
pub mod fields;
mod filmstrip;
mod frames;
mod gpu;
mod history;
pub mod hwdec;
mod integration;
mod overlays;
mod photo;
pub mod playback_cache;
pub mod player;
pub mod player_audio;
pub mod transfer;
pub mod workspace;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    panic::{AssertUnwindSafe, catch_unwind},
    sync::{LazyLock, Mutex},
};
use workspace::{Result, Workspace};

#[repr(C)]
pub struct SvResult {
    pub status: u32,
    pub reserved: u32,
    pub session: u64,
    pub revision: u64,
    pub buffer: u64,
    pub data: *const u8,
    pub len: usize,
}
struct Registry {
    next: u64,
    sessions: HashMap<u64, Workspace>,
    headless: std::collections::HashSet<u64>,
    buffers: HashMap<u64, Box<[u8]>>,
}
static REGISTRY: LazyLock<Mutex<Registry>> = LazyLock::new(|| {
    Mutex::new(Registry {
        next: 1,
        sessions: HashMap::new(),
        headless: std::collections::HashSet::new(),
        buffers: HashMap::new(),
    })
});
impl Registry {
    fn id(&mut self) -> Result<u64> {
        let id = self.next;
        self.next = self.next.checked_add(1).ok_or("Handle space exhausted.")?;
        Ok(id)
    }
    fn run(
        &mut self,
        action: u32,
        handle: u64,
        revision: u64,
        bytes: &[u8],
    ) -> Result<(u64, u64, Vec<u8>)> {
        let input: Value = if bytes.is_empty() {
            json!({})
        } else {
            serde_json::from_slice(bytes).map_err(|e| e.to_string())?
        };
        if action == 16 {
            let request = agent::parse(&input)?;
            let output = match request.operation.as_str() {
                "help" | "--help" | "-h" => json!({"help":agent::HELP}),
                "list" => agent::list(&request.root)?,
                _ => {
                    request.check_version()?;
                    if let Some(id) = self
                        .sessions
                        .iter()
                        .find_map(|(id, s)| (s.root() == request.root).then_some(*id))
                    {
                        if request.operation == "close" {
                            if !self.headless.remove(&id) {
                                return Err("This project belongs to the native editor. Use Projects to close it.".into());
                            }
                            if let Some(workspace) = self.sessions.remove(&id) {
                                workspace.cancel();
                            }
                            return Ok((
                                0,
                                0,
                                serde_json::to_vec(&json!({"closed":true}))
                                    .map_err(|e| e.to_string())?,
                            ));
                        }
                        let workspace = self.sessions.get_mut(&id).ok_or("Project closed.")?;
                        let output = request.dispatch(workspace)?;
                        if request.operation == "jobs"
                            && self.headless.contains(&id)
                            && workspace
                                .jobs()
                                .as_array()
                                .is_some_and(|jobs| jobs.iter().all(|j| j["finished"] == true))
                        {
                            self.sessions.remove(&id);
                            self.headless.remove(&id);
                        }
                        output
                    } else {
                        if request.operation == "close" {
                            return Ok((
                                0,
                                0,
                                serde_json::to_vec(&json!({"closed":true}))
                                    .map_err(|e| e.to_string())?,
                            ));
                        }
                        if request.operation == "export" && self.sessions.len() >= 4 {
                            return Err("Close another video project first.".into());
                        }
                        let export_id = if request.operation == "export" {
                            Some(self.id()?)
                        } else {
                            None
                        };
                        if request.operation == "create" {
                            std::fs::create_dir(&request.root).map_err(|e| e.to_string())?;
                        }
                        let mut workspace = match Workspace::open(
                            &request.root,
                            (request.operation == "create").then_some(&request.params),
                        ) {
                            Ok(workspace) => workspace,
                            Err(error) => {
                                if request.operation == "create" {
                                    let _ = std::fs::remove_dir_all(&request.root);
                                }
                                return Err(error);
                            }
                        };
                        let output = request.dispatch(&mut workspace)?;
                        if let Some(id) = export_id {
                            self.sessions.insert(id, workspace);
                            self.headless.insert(id);
                        }
                        output
                    }
                }
            };
            return Ok((
                0,
                0,
                serde_json::to_vec(&output).map_err(|e| e.to_string())?,
            ));
        }
        if action == 1 || action == 2 || action == 15 {
            let root = input["root"]
                .as_str()
                .ok_or("Project directory is required.")?;
            if let Ok(root) = std::path::Path::new(root).canonicalize()
                && let Some(id) = self
                    .sessions
                    .iter()
                    .find_map(|(id, s)| (s.root() == root).then_some(*id))
            {
                if action == 2 && self.headless.contains(&id) {
                    let workspace = self.sessions.get_mut(&id).ok_or("Project closed.")?;
                    let revision = workspace.revision();
                    let output =
                        serde_json::to_vec(&workspace.inspect()?).map_err(|e| e.to_string())?;
                    if output.len() > workspace::MAX_JSON {
                        return Err("Project inspection exceeds 16 MiB.".into());
                    }
                    self.headless.remove(&id);
                    return Ok((id, revision, output));
                }
                return Err("This project is open in another window.".into());
            }
            if self.sessions.len() >= 4 {
                return Err("Close another video project first.".into());
            }
            let mut session = if action == 15 {
                bundle::import_with_transfer(
                    std::path::Path::new(root),
                    input["transfer"].as_u64().unwrap_or(0),
                )?
            } else {
                Workspace::open(
                    std::path::Path::new(root),
                    if action == 1 {
                        Some(&input["params"])
                    } else {
                        None
                    },
                )?
            };
            let output = serde_json::to_vec(&session.inspect()?).map_err(|e| e.to_string())?;
            if output.len() > workspace::MAX_JSON {
                return Err("Project inspection exceeds 16 MiB.".into());
            }
            let id = self.id()?;
            self.sessions.insert(id, session);
            return Ok((id, 1, output));
        }
        if action == 10 {
            self.headless.remove(&handle);
            self.sessions
                .remove(&handle)
                .ok_or("This video project is already closed.")?;
            player_audio::forget_session(handle);
            return Ok((0, 0, Vec::new()));
        }
        if action == 11 {
            self.buffers
                .remove(&handle)
                .ok_or("This buffer was already released.")?;
            return Ok((0, 0, Vec::new()));
        }
        let session = self
            .sessions
            .get_mut(&handle)
            .ok_or("This video project is closed.")?;
        let output = match action {
            3 => session.inspect()?,
            4 => session.commands(),
            5 => session.execute(
                revision,
                input["id"].as_str().ok_or("Choose a command.")?,
                input.get("params").cloned().unwrap_or_else(|| json!({})),
            )?,
            6 => {
                return Ok((
                    handle,
                    session.revision(),
                    session.preview_with_gpu(
                        input["frame"].as_i64().unwrap_or(0),
                        input["size"].as_u64().unwrap_or(640).min(640) as u32,
                        input["gpu"].as_bool().unwrap_or(false),
                    )?,
                ));
            }
            7 => session.import(
                revision,
                input["name"].as_str().ok_or("Choose a media file.")?,
            )?,
            8 => session.export(&input)?,
            9 => {
                session.poll_jobs()?;
                session.jobs()
            }
            12 => {
                session.cancel();
                json!({})
            }
            13 => {
                session.save()?;
                session.inspect()?
            }
            14 => {
                json!({"file":bundle::package_with_transfer(session, input["transfer"].as_u64().unwrap_or(0))?})
            }
            17 => session.host(revision, &input)?,
            18 | 19 => {
                return Ok((
                    handle,
                    session.revision(),
                    if action == 18 {
                        session.raw_frame(&input)?
                    } else {
                        session.raw_audio(&input)?
                    },
                ));
            }
            20 => {
                return Ok((handle, session.revision(), session.angle_preview(&input)?));
            }
            21 => player_audio::start(session, handle, revision, &input)?,
            _ => return Err("Unknown video operation.".into()),
        };
        Ok((
            handle,
            session.revision(),
            serde_json::to_vec(&output).map_err(|e| e.to_string())?,
        ))
    }
}
fn empty(status: u32) -> SvResult {
    SvResult {
        status,
        reserved: 0,
        session: 0,
        revision: 0,
        buffer: 0,
        data: std::ptr::null(),
        len: 0,
    }
}

/// # Safety
/// Nonempty input must point to `len` readable, immutable bytes for the call.
/// Returned data remains valid until its buffer handle is released (action 11).
/// Input/output buffers may not be modified or released concurrently with reads.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sv_call(
    action: u32,
    handle: u64,
    revision: u64,
    data: *const u8,
    len: usize,
) -> SvResult {
    if len > workspace::MAX_JSON || (len > 0 && data.is_null()) {
        return empty(1);
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: the caller guarantees a readable allocation of len bytes; the
        // null and length checks above run before forming a borrowed slice.
        let input = if len == 0 {
            &[]
        } else {
            unsafe { std::slice::from_raw_parts(data, len) }
        };
        let mut registry = match REGISTRY.lock() {
            Ok(r) => r,
            Err(e) if action == 10 || action == 11 || action == 12 => e.into_inner(),
            Err(_) => return empty(3),
        };
        if !matches!(action, 10..=12)
            && (registry.buffers.len() >= 64
                // Reserve one maximum-sized reply before performing any mutation.
                || registry.buffers.values().map(|b| b.len()).sum::<usize>() > 32 << 20)
        {
            return empty(2);
        }
        let (status, session, revision, bytes) = match registry.run(action, handle, revision, input)
        {
            Ok((s, r, b)) => (0, s, r, b),
            Err(e) => (1, 0, 0, e.into_bytes()),
        };
        if bytes.is_empty() {
            return SvResult {
                session,
                revision,
                ..empty(status)
            };
        }
        if bytes.len()
            > if action == 18 {
                frames::MAX_VIDEO_BLOCK
            } else {
                16 << 20
            }
        {
            return empty(2);
        }
        let buffer = match registry.id() {
            Ok(id) => id,
            Err(_) => return empty(2),
        };
        let bytes = bytes.into_boxed_slice();
        let data = bytes.as_ptr();
        let len = bytes.len();
        registry.buffers.insert(buffer, bytes);
        SvResult {
            status,
            reserved: 0,
            session,
            revision,
            buffer,
            data,
            len,
        }
    }));
    result.unwrap_or_else(|_| empty(3))
}
