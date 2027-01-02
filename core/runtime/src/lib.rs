//! Experimental AArch64 Linux userspace interpreter. See README for its limited ISA/ABI.
//! Guest addresses always refer to owned byte arrays, never host pointers.
#![forbid(unsafe_code)]

mod cpu;
mod crypto;
mod elf;
mod files;
mod float;
mod fs;
mod linux;
mod memory;
mod terminal;
mod vector_float;
mod vector_integer;
pub use files::{FileAccess, FileInfo};
pub use fs::{Confinement, DirectoryMount, LegacyEntry, MountChange, Rootfs, folder_name};
pub use linux::NetworkPolicy;
pub use linux::{NativeCommand, NativeIo, NativeRequest};

use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::{cell::RefCell, collections::VecDeque, rc::Rc};

use cpu::Cpu;
use memory::Memory;

/// Hard host-side bounds, independent of guest cooperation.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub memory_bytes: usize,
    pub instructions: u64,
    pub output_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self { memory_bytes: 64 * 1024 * 1024, instructions: 1_000_000, output_bytes: 1024 * 1024 }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Execute,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    InvalidElf(&'static str),
    UnsupportedElf(&'static str),
    MemoryFault {
        address: u64,
        access: Access,
    },
    /// An access that must be aligned (exclusive or acquire/release) was not.
    Misaligned {
        address: u64,
    },
    UnsupportedInstruction {
        pc: u64,
        instruction: u32,
    },
    Limit(&'static str),
    Cancelled,
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidElf(reason) => write!(f, "invalid ELF: {reason}"),
            Self::UnsupportedElf(reason) => write!(f, "unsupported ELF: {reason}"),
            Self::MemoryFault { address, access } => write!(f, "guest {access:?} fault at {address:#x}"),
            Self::Misaligned { address } => write!(f, "guest alignment fault at {address:#x}"),
            Self::UnsupportedInstruction { pc, instruction } => write!(f, "unsupported instruction {instruction:#010x} at {pc:#x}"),
            Self::Limit(reason) => write!(f, "runtime limit: {reason}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::Cancelled => write!(f, "execution cancelled"),
        }
    }
}
impl std::error::Error for Error {}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: u8,
    pub instructions: u64,
    /// Linux probes receive -ENOSYS for unimplemented syscalls; expose them to tests.
    pub unsupported_syscalls: u64,
}

/// Result of a bounded, nonblocking execution slice for a host event loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunState {
    Ready,
    Waiting,
    Exited(Exit),
}
#[derive(Clone, Default)]
struct Input {
    data: VecDeque<u8>,
    open: bool,
    terminal: Option<terminal::Terminal>,
}

/// Shared filesystem on a single runtime worker. Independent sessions can share
/// installed packages and durable storage without copying or losing writes.
#[derive(Clone)]
pub struct SharedRootfs {
    inner: Rc<RefCell<Rootfs>>,
    namespace: Option<Rc<NamespaceLease>>,
}
struct NamespaceLease {
    filesystem: std::rc::Weak<RefCell<Rootfs>>,
    id: u64,
}
impl Drop for NamespaceLease {
    fn drop(&mut self) {
        if let Some(fs) = self.filesystem.upgrade() {
            fs.borrow_mut().release_namespace(self.id);
        }
    }
}
impl SharedRootfs {
    pub fn new(fs: Rootfs) -> Self {
        Self { inner: Rc::new(RefCell::new(fs)), namespace: None }
    }
    pub fn with_mounts(&self, mounts: &[DirectoryMount]) -> Result<Self, Error> {
        let id = self.inner.borrow_mut().create_namespace(mounts)?;
        Ok(Self { inner: self.inner.clone(), namespace: Some(Rc::new(NamespaceLease { filesystem: Rc::downgrade(&self.inner), id })) })
    }
    fn namespace_id(&self) -> u64 {
        self.namespace.as_ref().map_or(0, |namespace| namespace.id)
    }
    pub(crate) fn borrow(&self) -> std::cell::Ref<'_, Rootfs> {
        let namespace = self.namespace_id();
        if self.inner.borrow().active_namespace() != namespace {
            self.inner.borrow_mut().activate_namespace(namespace);
        }
        self.inner.borrow()
    }
    pub(crate) fn borrow_mut(&self) -> std::cell::RefMut<'_, Rootfs> {
        let mut fs = self.inner.borrow_mut();
        fs.activate_namespace(self.namespace_id());
        fs
    }
    pub fn prepare_mount_targets(&self, paths: &[String]) -> Result<(), Error> {
        self.borrow_mut().prepare_mount_targets(paths)
    }
    pub fn refresh_mounts(&self) -> Result<(), Error> {
        self.borrow_mut().refresh_mounts()
    }
    /// What changed in this view's mounted folders since it last asked (or since it got them):
    /// through this filesystem by any view, and on the host as of the last `refresh_mounts`.
    pub fn take_mount_changes(&self) -> Vec<MountChange> {
        self.borrow_mut().take_mount_changes()
    }
    pub fn checkpoint(&self) -> Result<(), Error> {
        self.borrow_mut().checkpoint()
    }
    /// Whether this filesystem's store directory is still the one it saved to. A host that removed
    /// or replaced the directory must get a newly opened filesystem, never this one.
    pub fn store_intact(&self) -> bool {
        self.inner.borrow().store_intact()
    }
    /// For a host that keeps the filesystem open between sessions: call once no session or file
    /// view uses it. Handles, loaded contents and copies of saved files are released; what is
    /// needed to start the next session without reading the store again stays.
    pub fn rest(&self) {
        self.inner.borrow_mut().rest();
    }
    /// Host-only: confine this view (see `Confinement`). The view must have its own namespace
    /// (`with_mounts`, mounts may be empty); a view is confined once and stays so.
    pub fn confine(&self, confinement: Confinement) -> Result<(), Error> {
        if self.namespace.is_none() {
            return Err(Error::UnsupportedElf("confinement needs a session view of its own, set once"));
        }
        self.borrow_mut().confine_namespace(confinement)
    }
}

/// A bounded guest process tree with isolated filesystem state and interpreted execution.
pub struct Machine {
    native: linux::NativeState,
    network: NetworkPolicy,
    input: Rc<RefCell<Input>>,
    output_used: usize,
    cpu: Cpu,
    memory: Memory,
    limits: Limits,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
    steps: u64,
    budget_start: u64,
    unsupported_syscalls: u64,
    exited: Option<Exit>,
    linux: Option<linux::Linux>,
    children: Vec<linux::Guest>,
    next_pid: u64,
}

impl Machine {
    pub fn load(elf: &[u8], limits: Limits) -> Result<Self, Error> {
        let (memory, entry, sp) = elf::load(elf, limits.memory_bytes)?;
        Ok(Self {
            native: linux::NativeState::default(),
            network: NetworkPolicy::Disabled,
            input: Rc::default(),
            output_used: 0,
            cpu: Cpu::new(entry, sp),
            memory,
            limits,
            stdout: Vec::new(),
            stderr: Vec::new(),
            steps: 0,
            budget_start: 0,
            unsupported_syscalls: 0,
            exited: None,
            linux: None,
            children: Vec::new(),
            next_pid: 2,
        })
    }

    /// Start an ARM64 Linux executable from an isolated rootfs snapshot.
    pub fn from_rootfs(
        rootfs: Rootfs,
        path: &str,
        args: &[String],
        env: &[String],
        random: [u8; 16],
        limits: Limits,
    ) -> Result<Self, Error> {
        Self::from_shared_rootfs(SharedRootfs::new(rootfs), path, args, env, random, limits)
    }
    pub fn from_shared_rootfs(
        filesystem: SharedRootfs,
        path: &str,
        args: &[String],
        env: &[String],
        random: [u8; 16],
        limits: Limits,
    ) -> Result<Self, Error> {
        let mut rootfs = filesystem.borrow_mut();
        let (program, args, exe) =
            rootfs.program("/", path, args).map_err(|_| Error::UnsupportedElf("guest executable not found or not executable"))?;
        let interpreter = elf::interpreter(&program)?;
        let linker = interpreter
            .as_ref()
            .map(|path| rootfs.executable("/", path).map_err(|_| Error::UnsupportedElf("ELF interpreter not found")))
            .transpose()?;
        let (memory, entry, sp, brk) = elf::load_dynamic(&program, linker.as_ref(), &args, env, limits.memory_bytes, &random)?;
        drop(rootfs);
        let input = Rc::new(RefCell::new(Input::default()));
        let mut machine = Self {
            native: linux::NativeState::default(),
            network: NetworkPolicy::Disabled,
            input: input.clone(),
            output_used: 0,
            cpu: Cpu::new(entry, sp),
            memory,
            limits,
            stdout: Vec::new(),
            stderr: Vec::new(),
            steps: 0,
            budget_start: 0,
            unsupported_syscalls: 0,
            exited: None,
            children: Vec::new(),
            next_pid: 2,
            linux: Some(linux::Linux::new_shared(filesystem, brk, input).with_exe(exe)),
        };
        machine.register_builtins()?;
        machine.register_proc_files();
        Ok(machine)
    }
    /// Commit prior filesystem changes, including after cancellation or failure.
    pub fn refresh_mounts(&mut self) -> Result<(), Error> {
        self.linux.as_ref().ok_or(Error::UnsupportedElf("no guest filesystem"))?.fs.refresh_mounts()
    }
    /// What changed in this session's mounted folders since the last call (or since the session
    /// began): see `SharedRootfs::take_mount_changes`. Nothing on the host is looked at.
    pub fn mount_changes(&mut self) -> Result<Vec<MountChange>, Error> {
        Ok(self.linux.as_ref().ok_or(Error::UnsupportedElf("no guest filesystem"))?.fs.take_mount_changes())
    }
    pub fn checkpoint(&mut self) -> Result<(), Error> {
        if let Some(linux) = &self.linux {
            linux.fs.borrow_mut().checkpoint()?;
        }
        Ok(())
    }
    /// Confine the guest filesystem before execution (host-only; see `Confinement`). Every
    /// process of this machine, children included, keeps it; nothing the guest does drops it.
    pub fn confine(&mut self, confinement: Confinement) -> Result<(), Error> {
        if self.steps != 0 {
            return Err(Error::UnsupportedElf("confinement must be set before execution"));
        }
        self.linux.as_ref().ok_or(Error::UnsupportedElf("no guest filesystem"))?.fs.confine(confinement)
    }
    /// Explicit host networking capability; default is disabled.
    pub fn set_network_policy(&mut self, policy: NetworkPolicy) -> Result<(), Error> {
        if self.steps != 0 {
            return Err(Error::UnsupportedElf("network policy must be set before execution"));
        }
        self.network = policy;
        Ok(())
    }
    /// Enable resumable stdin. The default stdin is EOF for batch invocations.
    pub fn open_stdin(&mut self) {
        self.input.borrow_mut().open = true;
    }
    /// Accept up to the bounded queue's remaining capacity; the host retries the rest.
    pub fn write_stdin(&mut self, bytes: &[u8]) -> Result<usize, Error> {
        if !self.input.borrow().open || self.exited.is_some() {
            return Err(Error::Io("guest stdin is closed".into()));
        }
        let mut input = self.input.borrow().clone();
        let (count, echo, signals) = input.feed(bytes);
        if echo.len() > self.limits.output_bytes.saturating_sub(self.output_used) {
            return Err(Error::Limit("output budget"));
        }
        self.output_used += echo.len();
        self.stdout.extend(echo);
        let group = input.terminal.as_ref().map_or(0, |t| t.foreground);
        *self.input.borrow_mut() = input;
        for signal in signals {
            self.terminal_signal(group, signal);
        }
        Ok(count)
    }
    pub fn close_stdin(&mut self) {
        self.input.borrow_mut().close();
    }
    /// Start another host-authorized execution window. Undrained output still
    /// consumes the new window. Guest code cannot renew its own limits; hosts
    /// must retain cancellation/timeouts and bounded output consumers.
    pub fn renew_budget(&mut self) {
        self.budget_start = self.steps;
        self.output_used = self.stdout.len() + self.stderr.len();
    }
    /// Drain output without resetting the current output budget.
    pub fn take_stdout(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.stdout)
    }
    pub fn take_stderr(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.stderr)
    }
    pub fn stdout(&self) -> &[u8] {
        &self.stdout
    }
    pub fn stderr(&self) -> &[u8] {
        &self.stderr
    }

    /// Cancellation is checked before each instruction; calling again after exit is idempotent.
    pub fn run(&mut self, cancelled: &AtomicBool) -> Result<Exit, Error> {
        loop {
            match self.run_slice(cancelled, 250_000)? {
                RunState::Exited(exit) => return Ok(exit),
                RunState::Waiting => std::thread::sleep(std::time::Duration::from_millis(1)),
                RunState::Ready => {}
            }
        }
    }
    /// Run at most `quantum` instructions. Waiting returns immediately to the caller.
    pub fn run_slice(&mut self, cancelled: &AtomicBool, quantum: u64) -> Result<RunState, Error> {
        if let Some(exit) = self.exited {
            return Ok(RunState::Exited(exit));
        }
        let until = self.steps.saturating_add(quantum);
        loop {
            if cancelled.load(Ordering::Relaxed) {
                return Err(Error::Cancelled);
            }
            if self.steps >= until {
                return Ok(RunState::Ready);
            }
            if self.steps.saturating_sub(self.budget_start) >= self.limits.instructions {
                return Err(Error::Limit("instruction budget"));
            }
            let drove = if self.native.has_jobs() { self.drive_builtins()? } else { false };
            if let Some(exit) = self.exited {
                return Ok(RunState::Exited(exit));
            }
            if !self.schedule()? {
                if drove {
                    continue;
                }
                return Ok(RunState::Waiting);
            }
            if let Some(code) = self.deliver_signal()? {
                let exit = Exit { code, instructions: self.steps, unsupported_syscalls: self.unsupported_syscalls };
                self.exited = Some(exit);
                return Ok(RunState::Exited(exit));
            }
            if self.linux.as_ref().is_some_and(|l| l.exit.is_some() || l.stopped) {
                continue;
            }
            // Between system calls nothing changes scheduling, signal masks or pending
            // signals, so run a burst of instructions and do that bookkeeping again only
            // after a system call, at the next preemption point (when other tasks exist),
            // at the end of the slice, or when the instruction budget runs out.
            let slice_left = until - self.steps;
            let preempt = if self.children.is_empty() && !self.native.has_jobs() {
                slice_left
            } else {
                linux::PREEMPT_QUANTUM - self.steps % linux::PREEMPT_QUANTUM
            };
            let budget = self.limits.instructions.saturating_sub(self.steps.saturating_sub(self.budget_start));
            let burst = preempt.min(slice_left).min(budget).max(1);
            let (ran, step) = self.cpu.run(&mut self.memory, burst);
            self.steps += ran;
            let step = match step {
                Err(error) if self.raise_fault(&error) => continue,
                // The instruction changed nothing: run it again with room from other processes.
                Err(Error::Limit("memory budget")) if self.reclaim_elsewhere() => continue,
                step => step,
            };
            if step.inspect_err(|_| {
                if std::env::var_os("SENKO_RUNTIME_TRACE").is_some() {
                    eprintln!("cpu pc={:#x} sp={:#x} x={:x?}", self.cpu.pc, self.cpu.sp(), &self.cpu.x[..31]);
                }
            })? && let Some(code) = self.syscall()?
            {
                let exit = Exit { code, instructions: self.steps, unsupported_syscalls: self.unsupported_syscalls };
                self.exited = Some(exit);
                return Ok(RunState::Exited(exit));
            }
        }
    }

    fn syscall(&mut self) -> Result<Option<u8>, Error> {
        if self.linux.is_some() {
            return self.linux_syscall();
        }
        // Linux asm-generic syscall numbers; x8 is the number, x0..x5 are arguments.
        match self.cpu.x[8] {
            93 | 94 => return Ok(Some(self.cpu.x[0] as u8)), // exit / exit_group
            64 => {
                // write
                let fd = self.cpu.x[0];
                if fd != 1 && fd != 2 {
                    self.cpu.x[0] = (-9_i64) as u64; // EBADF
                    return Ok(None);
                }
                let remaining = self.limits.output_bytes.saturating_sub(self.output_used);
                let len = usize::try_from(self.cpu.x[2]).map_err(|_| Error::Limit("output budget"))?;
                if len > remaining {
                    return Err(Error::Limit("output budget"));
                }
                let address = self.cpu.x[1];
                if self.memory.check(address, len, Access::Read).is_err() {
                    self.cpu.x[0] = (-14_i64) as u64; // EFAULT
                    return Ok(None);
                }
                let output = if fd == 1 { &mut self.stdout } else { &mut self.stderr };
                output.try_reserve(len).map_err(|_| Error::Limit("host allocation"))?;
                self.memory.append(address, len, output)?;
                self.output_used += len;
                self.cpu.x[0] = len as u64;
            }
            _ => {
                self.unsupported_syscalls += 1;
                self.cpu.x[0] = (-38_i64) as u64; // ENOSYS; never report fake success.
            }
        }
        Ok(None)
    }
}
