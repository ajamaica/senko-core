//! Host-authorized native commands. Exec replaces a guest process with a pending
//! host job; its inherited descriptors still use the guest pipes/files/terminal.
use super::*;

const SCRATCH: u64 = 0x1000;
const CHUNK: usize = 65536;

#[derive(Clone, Debug)]
pub struct NativeCommand {
    pub path: String,
    pub handler: String,
}
#[derive(Clone, Debug)]
pub struct NativeRequest {
    pub id: u64,
    pub pid: u64,
    /// Host-configured handler identifier. Never choose a handler using argv[0].
    pub handler: String,
    pub args: Vec<String>,
    pub env: Vec<String>,
    pub cwd: String,
}
#[derive(Debug, PartialEq, Eq)]
pub enum NativeIo {
    Read(Vec<u8>), // Empty means EOF.
    Written(usize),
    Waiting,
    Errno(i64),
    Cancelled,
}
pub(super) struct Job {
    pub request: NativeRequest,
    announced: bool,
    files: Option<crate::fs::Transfer>,
    /// Set for a built-in command: the runtime services it itself, so it is never
    /// announced to the host.
    builtin: Option<BuiltinJob>,
}
/// The cooperative state of a running built-in command.
struct BuiltinJob {
    run: Option<super::builtins::Builtin>,
    /// Output produced but not yet accepted by the guest's descriptor.
    output: std::collections::VecDeque<u8>,
    /// The descriptor `output` is written to (1 stdout, 2 stderr).
    output_fd: u64,
    /// True while standard input is still being drained into `run`.
    reading: bool,
    /// The exit code to report once all output is accepted.
    code: u8,
}
#[derive(Default)]
pub(crate) struct NativeState {
    pub(super) commands: BTreeMap<String, NativeCommand>,
    /// Resolved stub paths of the built-in commands registered at setup.
    pub(super) builtins: std::collections::BTreeSet<String>,
    pub(super) jobs: BTreeMap<u64, Job>,
    next: u64,
    directory: Option<std::path::PathBuf>,
}
impl NativeState {
    #[inline]
    pub(crate) fn has_jobs(&self) -> bool {
        !self.jobs.is_empty()
    }
}
impl Machine {
    pub fn configure_native_directory(&mut self, directory: &std::path::Path) -> Result<(), Error> {
        if self.steps != 0 || self.native.directory.is_some() {
            return Err(Error::Io("Native staging must be configured before execution".into()));
        }
        if !std::fs::symlink_metadata(directory).map_err(|error| Error::Io(error.to_string()))?.is_dir() {
            return Err(Error::Io("Native staging must be a trusted directory".into()));
        }
        self.native.directory = Some(std::fs::canonicalize(directory).map_err(|error| Error::Io(error.to_string()))?);
        Ok(())
    }
    /// Resolve a guest path for a trusted handler. Mounted paths retain their
    /// namespace and read-only checks; base files use private, conflict-checked staging.
    pub fn native_path(&mut self, id: u64, path: &str, write: bool) -> Result<std::path::PathBuf, Error> {
        if !self.native_pending(id) {
            return Err(Error::Cancelled);
        }
        if self.native_stopped(id) {
            return Err(Error::Io("Native command is stopped".into()));
        }
        let job = self.native.jobs.get_mut(&id).unwrap();
        let mut fs = self.linux.as_ref().unwrap().fs.borrow_mut();
        let path = fs
            .resolve(&job.request.cwd, path, true, write)
            .map_err(|errno| Error::Io(format!("Native path resolution failed: {errno}")))?;
        // A confined view's handler gets only what the guest itself could reach.
        let confined = if write { fs.ensure_confined_path_writable(&path) } else { fs.lookup("/", &path, true).map(|_| ()) };
        if let Err(errno @ (-13 | -30)) = confined {
            return Err(Error::Io(format!("Native path access failed: {errno}")));
        }
        if let Some(host) = fs.native_host_path(&path, write).map_err(|errno| Error::Io(format!("Native path access failed: {errno}")))? {
            return Ok(host);
        }
        if job.files.is_none() {
            let directory = self.native.directory.as_ref().ok_or(Error::UnsupportedElf("native staging directory was not configured"))?;
            job.files = Some(crate::fs::Transfer::new(directory)?);
        }
        fs.stage_native(job.files.as_mut().unwrap(), &path, write)
    }
    /// Discard unpublished staged changes after a handler or import failure.
    /// Host-mounted writes already happened and cannot be rolled back.
    pub fn abort_native(&mut self, id: u64, code: u8) -> bool {
        if code == 0 {
            return false;
        }
        if let Some(job) = self.native.jobs.get_mut(&id) {
            job.files = None;
        }
        self.complete_native(id, code)
    }
    /// Publish staged files and refresh mounts before exposing the process exit.
    /// A conflict or capacity error retains the pending job for repair/retry.
    pub fn finish_native(&mut self, id: u64, code: u8) -> Result<bool, Error> {
        if !self.native_pending(id) {
            return Ok(false);
        }
        if let Some(transfer) = self.native.jobs.get_mut(&id).unwrap().files.as_mut() {
            self.linux.as_ref().unwrap().fs.borrow_mut().commit_native(transfer)?;
        }
        let job = self.native.jobs.get_mut(&id).unwrap();
        job.files = None;
        // A built-in reads and writes through the guest's descriptors alone.
        if job.builtin.is_none() {
            self.refresh_mounts()?;
        }
        Ok(self.complete_native(id, code))
    }

    /// Install host-selected commands before execution. The host must dispatch
    /// with its own session identity and permission checks; argv/env are untrusted.
    pub fn register_native_commands(&mut self, commands: &[NativeCommand]) -> Result<(), Error> {
        if self.steps != 0 || !self.native.commands.is_empty() || commands.len() > 128 {
            return Err(Error::UnsupportedElf("native commands must be configured once before execution"));
        }
        for command in commands {
            if command.handler.is_empty() || command.handler.len() > 128 || command.handler.contains('\0') {
                return Err(Error::UnsupportedElf("invalid native handler"));
            }
        }
        let linux = self.linux.as_ref().ok_or(Error::UnsupportedElf("native commands require a guest filesystem"))?;
        let mut fs = linux.fs.borrow_mut();
        let mut registered = BTreeMap::new();
        for command in commands {
            let path = fs.native_stub(&command.path).map_err(|errno| Error::Io(format!("Native command registration failed: {errno}")))?;
            if registered.insert(path, command.clone()).is_some() {
                return Err(Error::UnsupportedElf("duplicate native command path"));
            }
        }
        self.native.commands = registered;
        Ok(())
    }
    pub(super) fn start_native(
        &mut self,
        linux: &mut Linux,
        command: NativeCommand,
        mut args: Vec<String>,
        env: Vec<String>,
    ) -> Result<i64, Error> {
        if args.is_empty() {
            args.push(command.path);
        }
        if args.iter().chain(&env).map(|s| s.len() + 1).sum::<usize>() + linux.cwd.len() > CHUNK {
            return Ok(-7);
        }
        if self.native.jobs.len() >= 32 {
            return Ok(-11);
        }
        let Some(id) = self.native.next.checked_add(1) else {
            return Ok(-11);
        };
        let retained = if self.children.iter().any(|guest| self.memory.same_space(&guest.memory)) { self.memory.allocated() } else { 0 };
        let budget = self.limits.memory_bytes.saturating_sub(self.other_memory_bytes() + retained);
        let mut memory = crate::memory::Memory::new(budget);
        if memory.map(SCRATCH, CHUNK as u64, READ | WRITE, &[]).is_err() {
            return Ok(-12);
        }
        self.memory = memory;
        self.cpu = crate::cpu::Cpu::new(0, SCRATCH + CHUNK as u64);
        linux.brk = SCRATCH + CHUNK as u64;
        linux.brk_start = linux.brk;
        linux.mmap_next = 0x20000000;
        linux.clear_tid = 0;
        linux.altstack = (0, 0);
        linux.deadline = None;
        linux.fds.borrow_mut().retain(|_, fd| !fd.cloexec);
        linux.signals.borrow_mut().retain(|_, action| action[0] == 1);
        linux.suspend_mask = None;
        linux.blocked = Some(Block::Native(id));
        self.release_vfork(linux.pid);
        self.native.next = id;
        self.native.jobs.insert(
            id,
            Job {
                request: NativeRequest { id, pid: linux.pid, handler: command.handler, args, env, cwd: linux.cwd.clone() },
                announced: false,
                files: None,
                builtin: None,
            },
        );
        Ok(0)
    }
    /// Take each request once. Continue stepping the machine while native jobs run.
    pub fn take_native_request(&mut self) -> Option<NativeRequest> {
        let id = self.native.jobs.iter().find_map(|(id, job)| {
            let runnable = self
                .linux
                .as_ref()
                .filter(|l| l.pid == job.request.pid)
                .or_else(|| self.children.iter().find(|g| g.linux.pid == job.request.pid).map(|g| &g.linux))
                .is_some_and(|l| !l.stopped && l.exit.is_none());
            (!job.announced && job.builtin.is_none() && runnable).then_some(*id)
        })?;
        let job = self.native.jobs.get_mut(&id).unwrap();
        job.announced = true;
        Some(job.request.clone())
    }
    pub fn native_pending(&self, id: u64) -> bool {
        self.native.jobs.contains_key(&id) && self.exited.is_none()
    }
    pub fn native_stopped(&self, id: u64) -> bool {
        let Some(job) = self.native.jobs.get(&id) else {
            return false;
        };
        self.linux
            .as_ref()
            .filter(|linux| linux.pid == job.request.pid)
            .or_else(|| self.children.iter().find(|guest| guest.linux.pid == job.request.pid).map(|guest| &guest.linux))
            .is_some_and(|linux| linux.stopped)
    }
    fn select_native(&mut self, id: u64) -> bool {
        if !self.native_pending(id) {
            return false;
        }
        let matches = |linux: &Linux| matches!(linux.blocked, Some(Block::Native(job)) if job == id) && linux.exit.is_none();
        if self.linux.as_ref().is_some_and(matches) {
            return true;
        }
        let Some(index) = self.children.iter().position(|guest| matches(&guest.linux)) else {
            return false;
        };
        let guest = self.children.remove(index);
        let old = Guest {
            cpu: std::mem::replace(&mut self.cpu, guest.cpu),
            memory: std::mem::replace(&mut self.memory, guest.memory),
            linux: self.linux.replace(guest.linux).unwrap(),
        };
        self.children.push(old);
        true
    }
    /// Read native stdin through the inherited guest descriptor. Waiting is
    /// nonblocking; retry after stepping runnable guests or receiving host input.
    pub fn native_read(&mut self, id: u64, maximum: usize) -> Result<NativeIo, Error> {
        if maximum == 0 || maximum > CHUNK {
            return Err(Error::Limit("native read chunk"));
        }
        if !self.select_native(id) {
            return Ok(NativeIo::Cancelled);
        }
        if self.linux.as_ref().unwrap().stopped {
            return Ok(NativeIo::Waiting);
        }
        let mut linux = self.linux.take().unwrap();
        let filesystem = linux.fs.clone();
        linux.blocked = None;
        let result = self.read_fd(&mut linux, &filesystem.borrow(), 0, SCRATCH, maximum as u64);
        let blocked = linux.blocked.is_some();
        linux.blocked = Some(Block::Native(id));
        self.linux = Some(linux);
        match result? {
            -11 => Ok(NativeIo::Waiting),
            result if result < 0 => Ok(NativeIo::Errno(result)),
            _ if blocked => Ok(NativeIo::Waiting),
            count => Ok(NativeIo::Read(self.memory.bytes(SCRATCH, count as usize)?)),
        }
    }
    /// Write to guest stdout/stderr, preserving redirection and pipe backpressure.
    /// Retain bytes after the returned count and retry them before completing.
    pub fn native_write(&mut self, id: u64, descriptor: u64, bytes: &[u8]) -> Result<NativeIo, Error> {
        if bytes.len() > CHUNK {
            return Err(Error::Limit("native write chunk"));
        }
        if !matches!(descriptor, 1 | 2) {
            return Ok(NativeIo::Errno(-9));
        }
        if !self.select_native(id) {
            return Ok(NativeIo::Cancelled);
        }
        if self.linux.as_ref().unwrap().stopped {
            return Ok(NativeIo::Waiting);
        }
        self.memory.write_bytes(SCRATCH, bytes)?;
        let mut linux = self.linux.take().unwrap();
        let filesystem = linux.fs.clone();
        linux.blocked = None;
        let result = self.write_fd(&mut linux, &mut filesystem.borrow_mut(), descriptor, SCRATCH, bytes.len() as u64);
        let blocked = linux.blocked.is_some();
        linux.blocked = Some(Block::Native(id));
        self.linux = Some(linux);
        let result = result?;
        if result == -32 {
            if let Some(code) = self.deliver_signal()? {
                self.exited = Some(crate::Exit { code, instructions: self.steps, unsupported_syscalls: self.unsupported_syscalls });
            }
            if !self.native_pending(id) {
                return Ok(NativeIo::Cancelled);
            }
        }
        match result {
            -11 => Ok(NativeIo::Waiting),
            result if result < 0 => Ok(NativeIo::Errno(result)),
            _ if blocked => Ok(NativeIo::Waiting),
            count => Ok(NativeIo::Written(count as usize)),
        }
    }
    /// Install the built-in command stubs into the guest filesystem once at setup, so
    /// `exec` of their paths starts a runtime-serviced job. Idempotent across a reopened
    /// store; the per-machine set records which resolved paths are built-ins.
    pub(crate) fn register_builtins(&mut self) -> Result<(), Error> {
        let linux = self.linux.as_ref().ok_or(Error::UnsupportedElf("built-ins require a guest filesystem"))?;
        let mut fs = linux.fs.borrow_mut();
        let mut resolved = std::collections::BTreeSet::new();
        for path in super::builtins::COMMANDS {
            let stub = fs.native_stub(path).map_err(|errno| Error::Io(format!("built-in registration failed: {errno}")))?;
            resolved.insert(stub);
        }
        drop(fs);
        self.native.builtins = resolved;
        Ok(())
    }
    /// True when `resolved` is a registered built-in path.
    pub(super) fn is_builtin(&self, resolved: &str) -> bool {
        self.native.builtins.contains(resolved)
    }
    /// Start a built-in at exec: set up the suspended job like a native command, then
    /// attach its cooperative state. A usage error still replaces the process and exits
    /// non-zero after writing its message to stderr.
    pub(super) fn start_builtin(&mut self, linux: &mut Linux, resolved: String, args: Vec<String>, env: Vec<String>) -> Result<i64, Error> {
        let driver = match super::builtins::Builtin::new(&resolved, &args) {
            Ok(run) => BuiltinJob { run: Some(run), output: std::collections::VecDeque::new(), output_fd: 1, reading: true, code: 0 },
            Err((code, message)) => BuiltinJob { run: None, output: message.into_bytes().into(), output_fd: 2, reading: false, code },
        };
        let result = self.start_native(linux, NativeCommand { path: resolved, handler: String::new() }, args, env)?;
        if result != 0 {
            return Ok(result);
        }
        let id = self.native.next;
        self.native.jobs.get_mut(&id).expect("native job just started").builtin = Some(driver);
        Ok(0)
    }
    /// Drive every runnable built-in one step. Returns whether any made progress, so the
    /// run loop keeps going instead of reporting Waiting. A progress step also advances
    /// the instruction counter so a built-in is bounded by the instruction budget and
    /// stays cancellable.
    pub(crate) fn drive_builtins(&mut self) -> Result<bool, Error> {
        if self.native.jobs.values().all(|job| job.builtin.is_none()) {
            return Ok(false);
        }
        let ids: Vec<u64> = self.native.jobs.iter().filter(|(_, job)| job.builtin.is_some()).map(|(id, _)| *id).collect();
        let mut progressed = false;
        for id in ids {
            if self.step_builtin(id)? {
                progressed = true;
                self.steps += 1;
            }
            if self.exited.is_some() {
                break;
            }
        }
        Ok(progressed)
    }
    /// One nonblocking step of a built-in: drain stdin into it, or write its output and
    /// finish. Returns whether it made progress.
    fn step_builtin(&mut self, id: u64) -> Result<bool, Error> {
        let Some(reading) = self.native.jobs.get(&id).and_then(|job| job.builtin.as_ref()).map(|b| b.reading) else {
            return Ok(false);
        };
        if reading {
            match self.native_read(id, CHUNK)? {
                NativeIo::Read(bytes) if bytes.is_empty() => self.finish_reading(id),
                NativeIo::Read(bytes) => {
                    if let Some(run) = self.builtin_mut(id).and_then(|b| b.run.as_mut()) {
                        run.update(&bytes);
                    }
                    Ok(true)
                }
                // A read error ends input; the command still reports what it has.
                NativeIo::Errno(_) => self.finish_reading(id),
                NativeIo::Waiting | NativeIo::Written(_) => Ok(false),
                NativeIo::Cancelled => Ok(true),
            }
        } else {
            self.write_builtin(id)
        }
    }
    /// Standard input reached EOF: produce the command's output and switch to writing.
    fn finish_reading(&mut self, id: u64) -> Result<bool, Error> {
        if let Some(builtin) = self.builtin_mut(id) {
            builtin.reading = false;
            if let Some(run) = builtin.run.take() {
                builtin.output = run.finish().into();
            }
        }
        self.write_builtin(id)
    }
    /// Flush pending output to the guest descriptor; finish the job once it is empty.
    fn write_builtin(&mut self, id: u64) -> Result<bool, Error> {
        let Some((fd, chunk)) = self.builtin_mut(id).map(|b| (b.output_fd, b.output.iter().copied().take(CHUNK).collect::<Vec<u8>>()))
        else {
            return Ok(false);
        };
        if chunk.is_empty() {
            let code = self.builtin_mut(id).map(|b| b.code).unwrap_or(0);
            return self.finish_native(id, code);
        }
        match self.native_write(id, fd, &chunk)? {
            NativeIo::Written(count) => {
                if let Some(builtin) = self.builtin_mut(id) {
                    builtin.output.drain(..count);
                }
                Ok(true)
            }
            // The reader is gone (SIGPIPE already delivered) or the descriptor closed.
            NativeIo::Errno(_) => self.finish_native(id, 1),
            NativeIo::Waiting | NativeIo::Read(_) => Ok(false),
            NativeIo::Cancelled => Ok(true),
        }
    }
    fn builtin_mut(&mut self, id: u64) -> Option<&mut BuiltinJob> {
        self.native.jobs.get_mut(&id).and_then(|job| job.builtin.as_mut())
    }

    /// Complete only after all output is accepted. Returns false for a job whose
    /// guest was already killed or closed; late host results cannot revive it.
    pub(super) fn complete_native(&mut self, id: u64, code: u8) -> bool {
        if !self.select_native(id) {
            return false;
        }
        self.native.jobs.remove(&id);
        if let Some(code) = self.exit_process(code, 0) {
            self.exited = Some(crate::Exit { code, instructions: self.steps, unsupported_syscalls: self.unsupported_syscalls });
        }
        true
    }
}
