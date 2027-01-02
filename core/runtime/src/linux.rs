#[path = "net.rs"]
mod net;
pub use net::NetworkPolicy;
#[path = "builtins.rs"]
pub(crate) mod builtins;
#[path = "native.rs"]
mod native;
#[path = "poll.rs"]
mod poll;
#[path = "procfs.rs"]
mod procfs;
use crate::{
    Access, Error, Machine,
    fs::{Contents, Rootfs},
    memory::{EXEC, PAGE, READ, WRITE},
};
pub(crate) use native::NativeState;
pub use native::{NativeCommand, NativeIo, NativeRequest};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, VecDeque},
    rc::{Rc, Weak},
};
#[derive(Clone)]
enum Kind {
    Input(Rc<RefCell<crate::Input>>),
    Terminal(Rc<RefCell<crate::Input>>),
    Output,
    Error,
    File(usize),
    Event(Rc<RefCell<poll::Event>>),
    Epoll(poll::Epoll),
    Socket(Rc<net::Socket>),
    PipeRead(Rc<RefCell<Pipe>>),
    PipeWrite(Rc<RefCell<Pipe>>),
    /// A pseudo-terminal end. The token is never read: it is held so the pty's weak
    /// reference to that end stays alive exactly as long as one of its descriptors does.
    PtyMaster(Rc<RefCell<Pty>>, #[allow(dead_code)] Rc<()>),
    PtySlave(Rc<RefCell<Pty>>, #[allow(dead_code)] Rc<()>),
}
/// A guest pseudo-terminal pair: master writes feed the slave's line discipline, slave
/// writes queue for the master. Either end hangs up when its last descriptor closes.
pub(crate) struct Pty {
    index: u32,
    input: crate::Input,
    output: VecDeque<u8>,
    locked: bool,
    master: Weak<()>,
    slaves: Weak<()>,
    slave_opened: bool,
}
impl Pty {
    /// Every slave closed after one was opened: master reads fail with EIO.
    fn master_hangup(&self) -> bool {
        self.slave_opened && self.slaves.upgrade().is_none()
    }
    /// No master left: slave reads end and writes fail.
    fn slave_hangup(&self) -> bool {
        self.master.upgrade().is_none()
    }
}
/// Which pseudo-terminal operation a task waits for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum PtyWait {
    MasterRead,
    MasterWrite,
    SlaveRead,
    SlaveWrite,
}
pub(crate) const PREEMPT_QUANTUM: u64 = 4096;

fn trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("SENKO_RUNTIME_TRACE").is_some())
}

fn fill_random(bytes: &mut [u8]) -> Result<(), Error> {
    use std::io::Read;
    static URANDOM: std::sync::OnceLock<std::sync::Mutex<std::fs::File>> = std::sync::OnceLock::new();
    let file = URANDOM.get_or_init(|| std::sync::Mutex::new(std::fs::File::open("/dev/urandom").expect("open /dev/urandom")));
    let mut guard = file.lock().unwrap_or_else(|e| e.into_inner());
    guard.read_exact(bytes).map_err(|e| Error::Io(e.to_string()))
}

const PTY_COUNT: usize = 64;
const PTY_INO: u64 = 0x7f00_0000;
#[derive(Clone)]
struct Open {
    /// Reads and writes so far; a new one re-arms edge-triggered epoll watches.
    activity: u64,
    _inode: Option<Rc<crate::fs::InodeLease>>,
    kind: Kind,
    offset: usize,
    flags: u64,
}
#[derive(Clone)]
struct Fd {
    open: Rc<RefCell<Open>>,
    cloexec: bool,
}
/// A flock(2) holder: its open file description and whether the lock is exclusive.
type Flock = (std::rc::Weak<RefCell<Open>>, bool);
#[derive(Default)]
struct Pipe {
    data: VecDeque<u8>,
    reader: Weak<RefCell<Open>>,
    writer: Weak<RefCell<Open>>,
}
#[derive(Clone)]
enum Block {
    Read(Rc<RefCell<Pipe>>),
    Write(Rc<RefCell<Pipe>>),
    Wait(i64, u64),
    Vfork(u64),
    Native(u64),
    Signal,
    Input(Rc<RefCell<crate::Input>>),
    Futex(u64, u32),
    Sleep,
    Socket(Rc<net::Socket>, u32),
    Event(Rc<RefCell<poll::Event>>, bool),
    Epoll(poll::Epoll),
    Poll(Vec<(Fd, u32)>),
    Pty(Rc<RefCell<Pty>>, PtyWait),
}
#[derive(Clone)]
pub(crate) struct Linux {
    pub(crate) fs: crate::SharedRootfs,
    fds: Rc<RefCell<BTreeMap<u64, Fd>>>,
    cwd: String,
    umask: Rc<RefCell<u32>>,
    brk: u64,
    brk_start: u64,
    mmap_next: u64,
    pub pid: u64,
    tgid: u64,
    pgid: u64,
    sid: u64,
    pub stopped: bool,
    stop_event: Option<u8>,
    continued: bool,
    nofile: Rc<RefCell<[u64; 2]>>,
    pub ppid: u64,
    pub exit: Option<u8>,
    blocked: Option<Block>,
    signals: Rc<RefCell<BTreeMap<u64, [u64; 4]>>>,
    signal_mask: u64,
    pending: BTreeMap<u64, [u32; 3]>,
    suspend_mask: Option<u64>,
    /// Bytes of the blocking socket send in progress already accepted by the host.
    partial_send: usize,
    /// Instructions run, settled when the task is switched out: by this thread group and thread,
    /// and the machine's count when this task last started running.
    group_steps: Rc<Cell<u64>>,
    task_steps: u64,
    resumed_at: u64,
    term_signal: u8,
    clear_tid: u64,
    altstack: (u64, u64),
    deadline: Option<std::time::Instant>,
    connecting: Option<u64>,
    /// The task name (comm) of prctl(PR_SET_NAME/PR_GET_NAME), inherited across fork and clone.
    name: [u8; 16],
    /// The running program's absolute path, which /proc/self/exe links to.
    exe: String,
    /// flock(2) holders per inode, shared by every process of this machine. A lock
    /// belongs to its open file description and ends when the last fd closes.
    flocks: Rc<RefCell<BTreeMap<usize, Vec<Flock>>>>,
    /// Pseudo-terminals by index, shared by every process of this machine.
    ptys: Rc<RefCell<Vec<Weak<RefCell<Pty>>>>>,
    /// The controlling pseudo-terminal, inherited across fork and cleared by setsid.
    ctty: Option<Rc<RefCell<Pty>>>,
    /// Ports this machine's own sockets are bound to, shared by every process (NetworkPolicy::External).
    bound: Rc<RefCell<Vec<BoundPort>>>,
}
/// The local address (v4-mapped written as IPv4) and type of a socket of this machine, while it lives.
type BoundPort = (std::net::SocketAddr, u64, Weak<net::Socket>);
impl Linux {
    #[cfg(test)]
    pub fn new(fs: Rootfs, brk: u64, input: Rc<RefCell<crate::Input>>) -> Self {
        Self::new_shared(crate::SharedRootfs::new(fs), brk, input)
    }
    pub(crate) fn with_exe(mut self, exe: String) -> Self {
        self.exe = exe;
        self
    }
    pub fn new_shared(fs: crate::SharedRootfs, brk: u64, input: Rc<RefCell<crate::Input>>) -> Self {
        let mut fds = BTreeMap::new();
        for (fd, kind) in [(0, Kind::Input(input)), (1, Kind::Output), (2, Kind::Error)] {
            fds.insert(
                fd,
                Fd {
                    open: Rc::new(RefCell::new(Open { activity: 0, _inode: None, kind, offset: 0, flags: if fd == 0 { 0 } else { 1 } })),
                    cloexec: false,
                },
            );
        }
        Self {
            fs,
            pid: 1,
            tgid: 1,
            pgid: 1,
            sid: 1,
            stopped: false,
            stop_event: None,
            continued: false,
            nofile: Rc::new(RefCell::new([1024; 2])),
            ppid: 0,
            exit: None,
            blocked: None,
            fds: Rc::new(RefCell::new(fds)),
            cwd: "/".into(),
            umask: Rc::new(RefCell::new(0o022)),
            brk,
            brk_start: brk,
            mmap_next: 0x20000000,
            signals: Rc::new(RefCell::new(BTreeMap::new())),
            signal_mask: 0,
            pending: BTreeMap::new(),
            suspend_mask: None,
            partial_send: 0,
            group_steps: Rc::new(Cell::new(0)),
            task_steps: 0,
            resumed_at: 0,
            term_signal: 0,
            clear_tid: 0,
            altstack: (0, 0),
            deadline: None,
            connecting: None,
            name: *b"senko-guest\0\0\0\0\0",
            exe: String::new(),
            flocks: Rc::new(RefCell::new(BTreeMap::new())),
            ptys: Rc::new(RefCell::new(Vec::new())),
            ctty: None,
            bound: Rc::new(RefCell::new(Vec::new())),
        }
    }
    /// The pty at `/dev/pts/N`; the path disappears with the master even while a
    /// controlling-terminal reference keeps the pair alive.
    fn pty(&self, index: u32) -> Option<Rc<RefCell<Pty>>> {
        self.ptys.borrow().get(index as usize).and_then(Weak::upgrade).filter(|p| !p.borrow().slave_hangup())
    }
    fn fd(&self, fd: u64) -> Result<Fd, i64> {
        self.fds.borrow().get(&fd).cloned().ok_or(-9)
    }
    fn next_fd(&self, start: u64) -> Result<u64, i64> {
        (start..self.nofile.borrow()[0]).find(|fd| !self.fds.borrow().contains_key(fd)).ok_or(-24)
    }
    fn base(&self, fs: &Rootfs, fd: u64, path: &str) -> Result<String, i64> {
        if path.starts_with('/') || fd == (-100i64) as u64 {
            Ok(self.cwd.clone())
        } else {
            match &self.fd(fd)?.open.borrow().kind {
                Kind::File(id) if matches!(fs.nodes[*id].contents, Contents::Dir) => fs.path(*id),
                _ => Err(-20),
            }
        }
    }
}
const O_PATH: u64 = 0x200000;
/// Linux's limits on a path and on one execve argument or environment string, with their NUL.
const PATH_MAX: u64 = 4096;
/// Writable mappings at least this large are granted against the whole memory limit, not what is free.
const ARENA_MIN: u64 = 64 << 20;
const ARG_MAX: u64 = 128 * 1024;
/// How much a process short of memory takes back at a time from other processes' unmodified file pages.
const RECLAIM_STEP: usize = 1 << 20;
/// Whether a path syscall acts on what a final symlink points to, not on the link: readlink, lstat,
/// unlink and rename, among others, must see the /proc/self/fd/N link itself.
fn follows_last_link(n: u64, a: &[u64; 6]) -> bool {
    match n {
        43 | 48 | 49 | 53 | 221 => true,
        37 => a[4] & 0x400 != 0,
        54 => a[4] & 0x100 == 0,
        56 => a[2] & 0x8000 == 0,
        79 | 88 => a[3] & 0x100 == 0,
        _ => false,
    }
}
/// /proc/self/fd/N is a live link to whatever the descriptor holds: follow it to that file's path.
/// /proc/self/exe links to the running program.
fn through_descriptor(l: &Linux, fs: &Rootfs, follow_last: bool, path: String) -> String {
    if path == "/proc/self/exe" && follow_last && !l.exe.is_empty() {
        return l.exe.clone();
    }
    let Some(rest) = path.strip_prefix("/proc/self/fd/") else {
        return path;
    };
    let (number, tail) = rest.split_once('/').unwrap_or((rest, ""));
    if tail.is_empty() && !follow_last {
        return path;
    }
    let Some(fd) = number.parse().ok().and_then(|fd| l.fd(fd).ok()) else {
        return path;
    };
    let Kind::File(id) = fd.open.borrow().kind else {
        return path;
    };
    let Ok(target) = fs.path(id) else {
        return path;
    };
    if tail.is_empty() { target } else { format!("{}/{tail}", target.trim_end_matches('/')) }
}
fn queue_signal(l: &mut Linux, signal: u64, sender: u32) {
    if signal == 0 {
        return;
    }
    if signal == 18 {
        if l.stopped {
            l.continued = true;
        }
        l.stopped = false;
        l.stop_event = None;
        for sig in 19..=22 {
            l.pending.remove(&sig);
        }
    } else if matches!(signal, 19..=22) {
        l.pending.remove(&18);
    }
    l.pending.entry(signal).or_insert([sender, 0, 0]);
}
fn wait_matches(parent: &Linux, child: &Linux, pid: i64) -> bool {
    child.ppid == parent.tgid
        && child.pid == child.tgid
        && if pid == -1 {
            true
        } else if pid == 0 {
            child.pgid == parent.pgid
        } else if pid < -1 {
            child.pgid == pid.unsigned_abs()
        } else {
            child.pid == pid as u64
        }
}
fn wait_status(child: &Linux, options: u64) -> Option<u64> {
    if let Some(code) = child.exit {
        Some(if child.term_signal != 0 { u64::from(child.term_signal) } else { u64::from(code) << 8 })
    } else if options & 2 != 0
        && let Some(signal) = child.stop_event
    {
        Some(u64::from(signal) << 8 | 0x7f)
    } else if options & 8 != 0 && child.continued {
        Some(0xffff)
    } else {
        None
    }
}
fn monotonic() -> std::time::Duration {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed()
}
fn prot(value: u64) -> u32 {
    (if value & 1 != 0 { READ } else { 0 }) | (if value & 2 != 0 { WRITE } else { 0 }) | (if value & 4 != 0 { EXEC } else { 0 })
}
fn round(value: u64) -> Option<u64> {
    value.checked_add(PAGE - 1).map(|v| v & !(PAGE - 1))
}
/// The N of `/dev/pts/N`, written as Linux prints it (no sign, no leading zero).
fn pts_index(path: &str) -> Option<u32> {
    let digits = path.strip_prefix("/dev/pts/")?;
    if digits.is_empty() || digits.len() > 1 && digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok().filter(|n| (*n as usize) < PTY_COUNT)
}
fn pty_identity(kind: &Kind) -> (u64, u32) {
    match kind {
        Kind::PtySlave(p, _) => (PTY_INO + u64::from(p.borrow().index), 0o20620),
        _ => (PTY_INO + PTY_COUNT as u64, 0o20666),
    }
}
/// Whether a pseudo-terminal operation can proceed: data, room, or a hangup that ends it.
fn pty_ready(p: &Pty, wait: PtyWait) -> bool {
    match wait {
        PtyWait::MasterRead => !p.output.is_empty() || p.master_hangup(),
        PtyWait::MasterWrite => p.input.data.len() < 65536,
        PtyWait::SlaveRead => p.input.readable() || p.slave_hangup(),
        PtyWait::SlaveWrite => p.output.len() < 65536 || p.slave_hangup(),
    }
}
/// Queue a signal for every thread group leader in a process group, active task included.
fn signal_group(l: &mut Linux, children: &mut [Guest], group: u64, signal: u64) {
    if group == 0 {
        return;
    }
    if l.pgid == group && l.pid == l.tgid {
        queue_signal(l, signal, 0);
    }
    for guest in children {
        if guest.linux.pgid == group && guest.linux.pid == guest.linux.tgid {
            queue_signal(&mut guest.linux, signal, 0);
        }
    }
}
impl Machine {
    pub(crate) fn attach_terminal(&mut self) {
        let open = Rc::new(RefCell::new(Open { activity: 0, _inode: None, kind: Kind::Terminal(self.input.clone()), offset: 0, flags: 2 }));
        for fd in 0..3 {
            self.linux.as_mut().unwrap().fds.borrow_mut().insert(fd, Fd { open: open.clone(), cloexec: false });
        }
    }
    /// Open a pseudo-terminal end for `/dev/ptmx`, `/dev/pts/N` or a process's controlling
    /// `/dev/tty`. `Ok(None)` means the path is not a pseudo-terminal.
    fn open_pty(&mut self, l: &mut Linux, path: &str, flags: u64) -> Result<Option<Kind>, i64> {
        if path == "/dev/ptmx" || path == "/dev/pts/ptmx" {
            let mut ptys = l.ptys.borrow_mut();
            let index = match ptys.iter().position(|p| p.upgrade().is_none_or(|p| p.borrow().slave_hangup())) {
                Some(index) => index,
                None if ptys.len() < PTY_COUNT => {
                    ptys.push(Weak::new());
                    ptys.len() - 1
                }
                None => return Err(-23),
            };
            let token = Rc::new(());
            let mut terminal = crate::terminal::Terminal::new(0, 0);
            terminal.session = 0;
            terminal.foreground = 0;
            let pty = Rc::new(RefCell::new(Pty {
                index: index as u32,
                input: crate::Input { data: VecDeque::new(), open: true, terminal: Some(terminal) },
                output: VecDeque::new(),
                locked: true,
                master: Rc::downgrade(&token),
                slaves: Weak::new(),
                slave_opened: false,
            }));
            ptys[index] = Rc::downgrade(&pty);
            return Ok(Some(Kind::PtyMaster(pty, token)));
        }
        let pty = if path == "/dev/tty" {
            match &l.ctty {
                Some(pty) => pty.clone(),
                // Without a controlling terminal Linux answers ENXIO; the host terminal is checked next.
                None if self.input.borrow().terminal.is_none() => return Err(-6),
                None => return Ok(None),
            }
        } else {
            match pts_index(path) {
                Some(index) => l.pty(index).ok_or(-2)?,
                None => return Ok(None),
            }
        };
        let token = {
            let mut p = pty.borrow_mut();
            if p.locked || p.slave_hangup() {
                return Err(-5);
            }
            p.slave_opened = true;
            match p.slaves.upgrade() {
                Some(token) => token,
                None => {
                    let token = Rc::new(());
                    p.slaves = Rc::downgrade(&token);
                    token
                }
            }
        };
        // A session leader without a controlling terminal acquires a free pty by opening it.
        if path != "/dev/tty" && flags & 0x100 == 0 && l.sid == l.tgid && l.ctty.is_none() {
            let mut p = pty.borrow_mut();
            let t = p.input.terminal.as_mut().unwrap();
            if t.session == 0 {
                t.session = l.sid;
                t.foreground = l.pgid;
                drop(p);
                l.ctty = Some(pty.clone());
            }
        }
        Ok(Some(Kind::PtySlave(pty, token)))
    }
    /// Terminal ioctls shared by the host terminal and pseudo-terminal slaves. `None`
    /// means the request is not a terminal request.
    fn terminal_ioctl(&mut self, l: &mut Linux, input: &mut crate::Input, request: u64, arg: u64) -> Result<Option<i64>, Error> {
        let t = input.terminal.as_ref().unwrap();
        let result = match request {
            0x5401 => {
                self.memory.write_bytes(arg, &t.settings)?;
                0
            }
            0x5402..=0x5404 => {
                let bytes = self.memory.bytes(arg, 36)?;
                match input.terminal_settings(bytes.try_into().unwrap(), request == 0x5404) {
                    Ok(()) => 0,
                    Err(e) => e,
                }
            }
            0x540f => {
                if t.session == 0 || l.sid != t.session {
                    -25
                } else {
                    self.memory.write(arg, 4, t.foreground)?;
                    0
                }
            }
            0x5410 => {
                let group = self.memory.read(arg, 4, Access::Read)?;
                if group == 0 || group > i32::MAX as u64 {
                    -22
                } else if t.session == 0 || l.sid != t.session {
                    -25
                } else if group != l.pgid && !self.children.iter().any(|g| g.linux.pgid == group && g.linux.sid == l.sid) {
                    -1
                } else {
                    input.terminal.as_mut().unwrap().foreground = group;
                    0
                }
            }
            0x5413 => {
                self.memory.write_bytes(arg, &t.size)?;
                0
            }
            0x5414 => {
                let bytes = self.memory.bytes(arg, 8)?;
                let t = input.terminal.as_mut().unwrap();
                let changed = t.size[..] != bytes[..];
                t.size = bytes.try_into().unwrap();
                if changed {
                    signal_group(l, &mut self.children, t.foreground, 28);
                }
                0
            }
            0x541b => {
                self.memory.write(arg, 4, input.data.len() as u64)?;
                0
            }
            0x5429 => {
                if t.session == 0 {
                    -25
                } else {
                    self.memory.write(arg, 4, t.session)?;
                    0
                }
            }
            _ => return Ok(None),
        };
        Ok(Some(result))
    }
    pub(crate) fn terminal_signal(&mut self, group: u64, signal: u64) {
        if let Some(l) = self.linux.as_mut()
            && l.pgid == group
            && l.pid == l.tgid
        {
            queue_signal(l, signal, 0);
        }
        for guest in &mut self.children {
            let l = &mut guest.linux;
            if l.pgid == group && l.pid == l.tgid {
                queue_signal(l, signal, 0);
            }
        }
    }
    /// Conservative mapped guest bytes, counting separate fork address spaces
    /// and counting a shared thread address space only once.
    pub fn memory_bytes(&self) -> usize {
        self.memory.allocated() + self.other_memory_bytes()
    }
    /// The mobile owner divides an aggregate budget between process trees.
    /// Existing mappings remain valid; a lower limit only drops unmodified file pages, which load again
    /// when touched, and affects future maps.
    pub fn set_memory_limit(&mut self, bytes: usize) -> Result<(), Error> {
        let excess = self.memory_bytes().saturating_sub(bytes);
        if excess > 0 {
            let released = self.memory.reclaim(excess);
            self.reclaim_children(excess - released.min(excess));
        }
        if bytes < self.memory_bytes() {
            return Err(Error::Limit("memory limit below existing mappings"));
        }
        self.limits.memory_bytes = bytes;
        self.memory.set_budget(bytes.saturating_sub(self.other_memory_bytes()));
        Ok(())
    }

    fn reclaim_children(&self, bytes: usize) -> usize {
        let mut released = 0;
        for guest in self.children.iter().filter(|guest| !guest.memory.same_space(&self.memory)) {
            if released >= bytes {
                break;
            }
            released += guest.memory.reclaim(bytes - released);
        }
        released
    }
    /// Lets the running process use room held by other processes' unmodified file pages; false when
    /// there is none.
    pub(crate) fn reclaim_elsewhere(&mut self) -> bool {
        if self.reclaim_children(RECLAIM_STEP) == 0 {
            return false;
        }
        self.memory.set_budget(self.limits.memory_bytes.saturating_sub(self.other_memory_bytes()));
        true
    }

    fn other_memory_bytes(&self) -> usize {
        if self.children.is_empty() {
            return 0;
        }
        let mut spaces: [&crate::memory::Memory; 32] = [&self.memory; 32];
        let mut count = 1usize;
        let mut total = 0;
        for guest in &self.children {
            if !spaces[..count].iter().any(|m| m.same_space(&guest.memory)) {
                total += guest.memory.allocated();
                if count < spaces.len() {
                    spaces[count] = &guest.memory;
                    count += 1;
                }
            }
        }
        total
    }
    pub(crate) fn linux_syscall(&mut self) -> Result<Option<u8>, Error> {
        if !self.children.is_empty() {
            let available = self.limits.memory_bytes.saturating_sub(self.other_memory_bytes());
            self.memory.set_budget(available);
            // A system call can't be restarted midway, so find it room before it runs.
            if available < self.memory.allocated().saturating_add(RECLAIM_STEP) {
                self.reclaim_elsewhere();
            }
        }
        let number = self.cpu.x[8];
        let a: [u64; 6] = [self.cpu.x[0], self.cpu.x[1], self.cpu.x[2], self.cpu.x[3], self.cpu.x[4], self.cpu.x[5]];
        let trace = trace_enabled();
        if trace && matches!(number, 56 | 78 | 79) {
            eprintln!("path {:?}", self.memory.cstring(a[1], PATH_MAX));
        }
        if matches!(number, 93 | 94) {
            return Ok(if number == 94 { self.exit_group(a[0] as u8, 0) } else { self.exit_process(a[0] as u8, 0) });
        }
        if number == 139 {
            self.signal_return()?;
            return Ok(None);
        }
        // Take the kernel out temporarily so guest memory and output can be borrowed independently.
        let mut linux = self.linux.take().expect("Linux process");
        linux.blocked = None;
        let result = self.dispatch(&mut linux, number, &a);
        let blocked = linux.blocked.is_some();
        self.linux = Some(linux);
        match result {
            Ok(value) if matches!(self.linux.as_ref().unwrap().blocked, Some(Block::Vfork(_) | Block::Native(_))) => {
                // vfork has completed in the parent, but its continuation waits
                // for child exec/exit. Do not rewind and create another child.
                self.cpu.x[0] = value as u64;
            }
            Ok(_) if blocked => {
                self.cpu.pc = self.cpu.pc.wrapping_sub(4);
            }
            Ok(value) => {
                self.linux.as_mut().unwrap().deadline = None;
                if value == -38 {
                    self.unsupported_syscalls += 1;
                }
                self.cpu.x[0] = value as u64;
            }
            Err(Error::MemoryFault { .. }) => self.cpu.x[0] = (-14i64) as u64,
            Err(error) => return Err(error),
        }
        if trace {
            eprintln!(
                "syscall {number}({:#x}, {:#x}, {:#x}, {:#x}, {:#x}, {:#x}) = {:#x}",
                a[0], a[1], a[2], a[3], a[4], a[5], self.cpu.x[0]
            );
        }
        Ok(None)
    }
    fn dispatch(&mut self, l: &mut Linux, n: u64, a: &[u64; 6]) -> Result<i64, Error> {
        macro_rules! errno {
            ($value:expr) => {
                match $value {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                }
            };
        }
        if matches!(n, 46 | 61..=71 | 202 | 206 | 207 | 211 | 212 | 222 | 242) {
            // An O_PATH descriptor names a file: it can't be read, written, listed or mapped.
            let descriptor = if n == 222 { (a[3] & 0x20 == 0).then_some(a[4]) } else { Some(a[0]) };
            if let Some(Ok(fd)) = descriptor.map(|fd| l.fd(fd)) {
                let mut open = fd.open.borrow_mut();
                if open.flags & O_PATH != 0 && matches!(n, 46 | 61..=71 | 222) {
                    return Ok(-9);
                }
                // Any use of a descriptor, successful or not, re-arms its edge-triggered epoll watches.
                if n != 222 {
                    open.activity += 1;
                }
            }
        }
        if n == 71
            && let Ok(fd) = l.fd(a[1])
        {
            fd.open.borrow_mut().activity += 1;
        }
        if matches!(n, 198..=212 | 242) {
            return self.network_call(l, n, a);
        }
        if matches!(n, 19..=22 | 72 | 73 | 441) {
            return self.poll_call(l, n, a);
        }
        let shared_fs = l.fs.clone();
        let mut fs = shared_fs.borrow_mut();
        macro_rules! string {
            ($at:expr) => {
                match self.memory.cstring($at, PATH_MAX) {
                    Err(Error::Limit("guest string")) => return Ok(-36),
                    path => through_descriptor(l, &fs, follows_last_link(n, a), path?),
                }
            };
        }
        match n {
            17 => {
                let bytes = format!("{}\0", l.cwd).into_bytes();
                if a[1] < bytes.len() as u64 {
                    return Ok(-34);
                }
                self.memory.write_bytes(a[0], &bytes)?;
                Ok(bytes.len() as i64)
            }
            23 => {
                let fd = errno!(l.fd(a[0]));
                let new = errno!(l.next_fd(0));
                l.fds.borrow_mut().insert(new, Fd { cloexec: false, ..fd });
                Ok(new as i64)
            }
            24 => {
                if a[0] == a[1] || a[2] & !0x80000 != 0 {
                    return Ok(-22);
                }
                if a[1] >= 1024 {
                    return Ok(-9);
                }
                let fd = errno!(l.fd(a[0]));
                l.fds.borrow_mut().insert(a[1], Fd { cloexec: a[2] & 0x80000 != 0, ..fd });
                Ok(a[1] as i64)
            }
            25 => {
                let fd = errno!(l.fd(a[0]));
                match a[1] {
                    0 | 1030 => {
                        let new = errno!(l.next_fd(a[2]));
                        l.fds.borrow_mut().insert(new, Fd { cloexec: a[1] == 1030, ..fd });
                        Ok(new as i64)
                    }
                    1 => Ok(i64::from(fd.cloexec)),
                    2 => {
                        l.fds.borrow_mut().get_mut(&a[0]).unwrap().cloexec = a[2] & 1 != 0;
                        Ok(0)
                    }
                    3 => Ok(fd.open.borrow().flags as i64),
                    4 => {
                        let old = fd.open.borrow().flags;
                        fd.open.borrow_mut().flags = (old & !0xc00) | (a[2] & 0xc00);
                        Ok(0)
                    }
                    // F_GETLK / F_OFD_GETLK: report no conflicting record lock (l_type = F_UNLCK).
                    5 | 36 => {
                        self.memory.write(a[2], 2, 2)?;
                        Ok(0)
                    }
                    // F_SETLK(W) / F_OFD_SETLK(W): granted without enforcement between guest
                    // processes; only flock(2) excludes holders.
                    6 | 7 | 37 | 38 => Ok(0),
                    _ => Ok(-22),
                }
            }
            29 => {
                let fd = errno!(l.fd(a[0]));
                let kind = fd.open.borrow().kind.clone();
                match &kind {
                    Kind::Terminal(input) => {
                        if a[1] == 0x540e {
                            return Ok(if l.sid == input.borrow().terminal.as_ref().unwrap().session { 0 } else { -1 });
                        }
                        let mut input = input.borrow_mut();
                        if let Some(result) = self.terminal_ioctl(l, &mut input, a[1], a[2])? {
                            return Ok(result);
                        }
                    }
                    Kind::PtySlave(pty, _) => {
                        match a[1] {
                            // TIOCSCTTY: a session leader without a terminal takes a pty no other session holds.
                            0x540e => {
                                let mut p = pty.borrow_mut();
                                let t = p.input.terminal.as_mut().unwrap();
                                if l.sid != l.tgid {
                                    return Ok(-1);
                                }
                                if t.session == l.sid {
                                    return Ok(0);
                                }
                                if l.ctty.is_some() || t.session != 0 && a[2] != 1 {
                                    return Ok(-1);
                                }
                                t.session = l.sid;
                                t.foreground = l.pgid;
                                drop(p);
                                l.ctty = Some(pty.clone());
                                return Ok(0);
                            }
                            // TIOCNOTTY: give up the controlling terminal.
                            0x5422 => {
                                if !l.ctty.as_ref().is_some_and(|c| Rc::ptr_eq(c, pty)) {
                                    return Ok(-25);
                                }
                                l.ctty = None;
                                return Ok(0);
                            }
                            _ => {}
                        }
                        let mut p = pty.borrow_mut();
                        if let Some(result) = self.terminal_ioctl(l, &mut p.input, a[1], a[2])? {
                            return Ok(result);
                        }
                    }
                    Kind::PtyMaster(pty, _) => {
                        let mut p = pty.borrow_mut();
                        match a[1] {
                            // TIOCGPTN
                            0x80045430 => {
                                self.memory.write(a[2], 4, u64::from(p.index))?;
                                return Ok(0);
                            }
                            // TIOCSPTLCK / TIOCGPTLCK
                            0x40045431 => {
                                p.locked = self.memory.read(a[2], 4, Access::Read)? != 0;
                                return Ok(0);
                            }
                            0x80045439 => {
                                self.memory.write(a[2], 4, u64::from(p.locked))?;
                                return Ok(0);
                            }
                            // TIOCSIG: raise a signal in the foreground group from the master side.
                            0x40045436 => {
                                let signal = a[2];
                                if signal == 0 || signal > 64 {
                                    return Ok(-22);
                                }
                                let group = p.input.terminal.as_ref().unwrap().foreground;
                                drop(p);
                                signal_group(l, &mut self.children, group, signal);
                                return Ok(0);
                            }
                            // TIOCPKT: packet mode is not implemented; leaving it off is fine.
                            0x5420 => return Ok(if self.memory.read(a[2], 4, Access::Read)? == 0 { 0 } else { -22 }),
                            0x541b => {
                                self.memory.write(a[2], 4, p.output.len() as u64)?;
                                return Ok(0);
                            }
                            0x540e | 0x5422 => return Ok(-25),
                            _ => {}
                        }
                        if let Some(result) = self.terminal_ioctl(l, &mut p.input, a[1], a[2])? {
                            return Ok(result);
                        }
                    }
                    _ => {}
                }
                match a[1] {
                    0x5421 => {
                        let value = self.memory.read(a[2], 4, Access::Read)?;
                        let mut open = fd.open.borrow_mut();
                        open.flags = (open.flags & !0x800) | if value != 0 { 0x800 } else { 0 };
                        Ok(0)
                    }
                    0x541b => {
                        let count = match &fd.open.borrow().kind {
                            Kind::PipeRead(p) => p.borrow().data.len() as u64,
                            Kind::Socket(s) => match rustix::io::ioctl_fionread(&s.fd) {
                                Ok(n) => n,
                                Err(_) => return Ok(-5),
                            },
                            _ => return Ok(-25),
                        };
                        self.memory.write(a[2], 4, count)?;
                        Ok(0)
                    }
                    _ => Ok(-25),
                }
            }
            32 => {
                // flock: LOCK_SH 1, LOCK_EX 2, LOCK_NB 4, LOCK_UN 8.
                let fd = errno!(l.fd(a[0]));
                let op = a[1] & !4;
                if !matches!(op, 1 | 2 | 8) {
                    return Ok(-22);
                }
                let Kind::File(id) = fd.open.borrow().kind else {
                    return Ok(0);
                };
                let mut flocks = l.flocks.borrow_mut();
                let holders = flocks.entry(id).or_default();
                holders.retain(|(open, _)| open.strong_count() > 0 && !std::ptr::eq(open.as_ptr(), Rc::as_ptr(&fd.open)));
                if op == 8 {
                    return Ok(0);
                }
                // Converting an existing lock drops it first, as Linux does.
                let exclusive = op == 2;
                if holders.iter().any(|(_, held)| exclusive || *held) {
                    if a[1] & 4 != 0 {
                        return Ok(-11);
                    }
                    // Wait in short sleeps; the syscall reruns until the lock is free.
                    l.deadline = std::time::Instant::now().checked_add(std::time::Duration::from_millis(10));
                    l.blocked = Some(Block::Sleep);
                    return Ok(0);
                }
                holders.push((Rc::downgrade(&fd.open), exclusive));
                Ok(0)
            }
            34 => {
                let path = string!(a[1]);
                let base = errno!(l.base(&fs, a[0], &path));
                errno!(fs.mkdir(&base, &path, a[2] as u32 & !*l.umask.borrow()));
                Ok(0)
            }
            35 => {
                if a[2] & !0x200 != 0 {
                    return Ok(-22);
                }
                let path = string!(a[1]);
                let base = errno!(l.base(&fs, a[0], &path));
                errno!(fs.unlink(&base, &path, a[2] & 0x200 != 0));
                Ok(0)
            }
            36 => {
                // A link's target is text to store, not a path to resolve now.
                let target = match self.memory.cstring(a[0], PATH_MAX) {
                    Err(Error::Limit("guest string")) => return Ok(-36),
                    target => target?,
                };
                let path = string!(a[2]);
                let base = errno!(l.base(&fs, a[1], &path));
                errno!(fs.symlink(&base, &target, &path));
                Ok(0)
            }
            37 | 38 | 276 => {
                let old = string!(a[1]);
                let new = string!(a[3]);
                let old_base = errno!(l.base(&fs, a[0], &old));
                let new_base = errno!(l.base(&fs, a[2], &new));
                if n == 37 {
                    if a[4] & !0x400 != 0 {
                        return Ok(-22);
                    }
                    errno!(fs.hardlink(&old_base, &old, &new_base, &new, a[4] & 0x400 != 0));
                } else {
                    if n == 276 && a[4] != 0 {
                        return Ok(-95);
                    }
                    let (from, to) = errno!(fs.rename(&old_base, &old, &new_base, &new));
                    let update = |cwd: &mut String| {
                        if *cwd == from || cwd.starts_with(&format!("{from}/")) {
                            *cwd = format!("{to}{}", &cwd[from.len()..]);
                        }
                    };
                    update(&mut l.cwd);
                    for guest in &mut self.children {
                        update(&mut guest.linux.cwd);
                    }
                }
                Ok(0)
            }
            45 => {
                let path = string!(a[0]);
                let base = errno!(l.base(&fs, (-100i64) as u64, &path));
                let id = errno!(fs.lookup(&base, &path, true));
                if (a[1] as i64) < 0 {
                    return Ok(-22);
                }
                errno!(fs.file_len(id)); // A directory is EISDIR, before its mount is asked.
                errno!(fs.truncate(id, a[1] as usize));
                Ok(0)
            }
            46 => {
                let fd = errno!(l.fd(a[0]));
                let open = fd.open.borrow();
                if open.flags & 3 == 0 {
                    return Ok(-22);
                }
                let Kind::File(id) = open.kind else {
                    return Ok(-22);
                };
                errno!(fs.truncate(id, a[1] as usize));
                Ok(0)
            }
            61 => {
                let fd = errno!(l.fd(a[0]));
                let mut open = fd.open.borrow_mut();
                let Kind::File(id) = open.kind else {
                    return Ok(-20);
                };
                let entries = errno!(fs.entries(id));
                let mut bytes = Vec::new();
                let mut next = open.offset;
                for (cookie, ino, name, kind) in entries.iter().filter(|entry| entry.0 > open.offset as u64) {
                    let len = (19 + name.len() + 1 + 7) & !7;
                    if bytes.len() + len > a[2].min(65536) as usize {
                        if bytes.is_empty() {
                            return Ok(-22);
                        }
                        break;
                    }
                    let at = bytes.len();
                    bytes.resize(at + len, 0);
                    bytes[at..at + 8].copy_from_slice(&ino.to_le_bytes());
                    next = *cookie as usize;
                    bytes[at + 8..at + 16].copy_from_slice(&(next as u64).to_le_bytes());
                    bytes[at + 16..at + 18].copy_from_slice(&(len as u16).to_le_bytes());
                    bytes[at + 18] = *kind;
                    bytes[at + 19..at + 19 + name.len()].copy_from_slice(name.as_bytes());
                }
                self.memory.write_bytes(a[1], &bytes)?;
                open.offset = next;
                Ok(bytes.len() as i64)
            }
            113 | 169 => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_err(|e| Error::Io(e.to_string()))?;
                if n == 113 && !matches!(a[0], 0 | 1 | 4 | 5 | 6 | 7) {
                    return Ok(-22);
                }
                let now = if n == 113 && matches!(a[0], 1 | 4 | 6 | 7) { monotonic() } else { now };
                let out = if n == 113 { a[1] } else { a[0] };
                if out != 0 {
                    self.memory.check(out, 16, Access::Write)?;
                    self.memory.write(out, 8, now.as_secs())?;
                    self.memory.write(out + 8, 8, if n == 113 { u64::from(now.subsec_nanos()) } else { u64::from(now.subsec_micros()) })?;
                }
                if n == 169 && a[1] != 0 {
                    self.memory.write_bytes(a[1], &[0; 8])?;
                }
                Ok(0)
            }
            43 | 44 => {
                // statfs, fstatfs: what df and installers ask before writing.
                let id = if n == 43 {
                    let path = string!(a[0]);
                    errno!(fs.lookup(&l.cwd, &path, true))
                } else {
                    let Kind::File(id) = errno!(l.fd(a[0])).open.borrow().kind else {
                        return Ok(-38);
                    };
                    id
                };
                let (total, free) = errno!(fs.space(id));
                let (names, most) = fs.entries_used();
                let mut data = [0u8; 120];
                for (at, value) in [
                    (0, 0x0102_1994), // f_type: TMPFS_MAGIC, a filesystem without a device
                    (8, 4096),
                    (16, total / 4096),
                    (24, free / 4096),
                    (32, free / 4096),
                    (40, most),
                    (48, most.saturating_sub(names)),
                    (64, 255), // f_namelen
                    (72, 4096),
                ] {
                    data[at..at + 8].copy_from_slice(&u64::to_le_bytes(value));
                }
                self.memory.write_bytes(a[1], &data)?;
                Ok(0)
            }
            48 => {
                let path = string!(a[1]);
                let base = errno!(l.base(&fs, a[0], &path));
                let id = errno!(fs.lookup(&base, &path, true));
                if a[2] & !7 != 0 {
                    return Ok(-22);
                }
                if a[2] & 1 != 0 && fs.nodes[id].mode & 0o111 == 0 {
                    return Ok(-13);
                }
                if a[2] & 2 != 0 {
                    errno!(fs.ensure_data_writable(id)); // W_OK: whether an open for writing would work.
                }
                Ok(0)
            }
            49 | 50 => {
                let (id, cwd) = if n == 49 {
                    let path = string!(a[0]);
                    let resolved = errno!(fs.resolve(&l.cwd, &path, true, false));
                    (errno!(fs.lookup("/", &resolved, true)), Some(resolved))
                } else {
                    let Kind::File(id) = errno!(l.fd(a[0])).open.borrow().kind else {
                        return Ok(-20);
                    };
                    (id, None)
                };
                if !matches!(fs.nodes[id].contents, Contents::Dir) {
                    return Ok(-20);
                }
                // fchdir: the same directory path openat resolves for this fd.
                l.cwd = match cwd {
                    Some(cwd) => cwd,
                    None => errno!(l.base(&fs, a[0], "")),
                };
                for guest in &mut self.children {
                    if guest.linux.tgid == l.tgid {
                        guest.linux.cwd = l.cwd.clone();
                    }
                }
                Ok(0)
            }
            52 | 53 => {
                let id = if n == 52 {
                    let fd = errno!(l.fd(a[0]));
                    let Kind::File(id) = fd.open.borrow().kind else {
                        return Ok(-95);
                    };
                    id
                } else {
                    let path = string!(a[1]);
                    let base = errno!(l.base(&fs, a[0], &path));
                    errno!(fs.lookup(&base, &path, true))
                };
                errno!(fs.ensure_writable(id));
                fs.changed(id);
                errno!(fs.host_chmod(id, if n == 52 { a[1] } else { a[2] } as u32));
                fs.nodes[id].ctime = crate::fs::now();
                fs.nodes[id].mode = (fs.nodes[id].mode & !0o7777) | (if n == 52 { a[1] } else { a[2] } as u32 & 0o7777);
                fs.settle(id);
                Ok(0)
            }
            54 | 55 => {
                let (id, uid, gid) = if n == 55 {
                    let fd = errno!(l.fd(a[0]));
                    let Kind::File(id) = fd.open.borrow().kind else {
                        return Ok(-95);
                    };
                    (id, a[1] as u32, a[2] as u32)
                } else {
                    if a[4] & !(0x100 | 0x1000) != 0 {
                        return Ok(-22);
                    }
                    let path = string!(a[1]);
                    let id = if path.is_empty() && a[4] & 0x1000 != 0 {
                        let fd = errno!(l.fd(a[0]));
                        let Kind::File(id) = fd.open.borrow().kind else {
                            return Ok(-95);
                        };
                        id
                    } else {
                        let base = errno!(l.base(&fs, a[0], &path));
                        errno!(fs.lookup(&base, &path, a[4] & 0x100 == 0))
                    };
                    (id, a[2] as u32, a[3] as u32)
                };
                errno!(fs.ensure_writable(id));
                errno!(fs.host_chown(id, uid, gid));
                let node = &mut fs.nodes[id];
                if uid != u32::MAX {
                    node.uid = uid;
                }
                if gid != u32::MAX {
                    node.gid = gid;
                }
                if matches!(node.contents, Contents::File(_)) {
                    node.mode &= !0o6000;
                }
                node.ctime = crate::fs::now();
                fs.changed(id);
                fs.settle(id);
                Ok(0)
            }
            88 => {
                if a[3] & !(0x100 | 0x1000) != 0 {
                    return Ok(-22);
                }
                let time = crate::fs::now();
                let mut times = [time, time];
                if a[2] != 0 {
                    for (i, pair) in times.iter_mut().enumerate() {
                        pair[0] = self.memory.read(a[2] + (i * 16) as u64, 8, Access::Read)?;
                        pair[1] = self.memory.read(a[2] + (i * 16 + 8) as u64, 8, Access::Read)?;
                        if pair[1] >= 1_000_000_000 && !matches!(pair[1], 1073741822 | 1073741823) {
                            return Ok(-22);
                        }
                    }
                    if times.iter().all(|t| t[1] == 1073741822) {
                        return Ok(0);
                    }
                }
                let path = if a[1] == 0 { String::new() } else { string!(a[1]) };
                let id = if a[1] == 0 || path.is_empty() && a[3] & 0x1000 != 0 {
                    let fd = errno!(l.fd(a[0]));
                    let Kind::File(id) = fd.open.borrow().kind else {
                        return Ok(-95);
                    };
                    id
                } else {
                    let base = errno!(l.base(&fs, a[0], &path));
                    errno!(fs.lookup(&base, &path, a[3] & 0x100 == 0))
                };
                errno!(fs.ensure_writable(id));
                let previous = [fs.nodes[id].atime, fs.nodes[id].mtime];
                let resolved = std::array::from_fn::<_, 2, _>(|index| match times[index][1] {
                    1073741822 => previous[index],
                    1073741823 => time,
                    _ => times[index],
                });
                errno!(fs.host_times(id, resolved[0], resolved[1]));
                let node = &mut fs.nodes[id];
                for (value, target) in times.into_iter().zip([&mut node.atime, &mut node.mtime]) {
                    match value[1] {
                        1073741822 => {}
                        1073741823 => *target = time,
                        _ => *target = value,
                    }
                }
                node.ctime = time;
                fs.changed(id);
                fs.settle(id);
                Ok(0)
            }
            56 => {
                let path = string!(a[1]);
                let base = errno!(l.base(&fs, a[0], &path));
                let new = errno!(l.next_fd(0));
                if let Some(kind) = errno!(self.open_pty(l, &path, a[2])) {
                    l.fds.borrow_mut().insert(
                        new,
                        Fd {
                            open: Rc::new(RefCell::new(Open { activity: 0, _inode: None, kind, offset: 0, flags: a[2] & !0x100 })),
                            cloexec: a[2] & 0x80000 != 0,
                        },
                    );
                    return Ok(new as i64);
                }
                if path == "/dev/tty" && self.input.borrow().terminal.is_some() {
                    if self.input.borrow().terminal.as_ref().unwrap().session != l.sid {
                        return Ok(-6);
                    }
                    l.fds.borrow_mut().insert(
                        new,
                        Fd {
                            open: Rc::new(RefCell::new(Open {
                                activity: 0,
                                _inode: None,
                                kind: Kind::Terminal(self.input.clone()),
                                offset: 0,
                                flags: a[2],
                            })),
                            cloexec: a[2] & 0x80000 != 0,
                        },
                    );
                    return Ok(new as i64);
                }
                let id = if a[2] & O_PATH != 0 {
                    errno!(fs.open_path(&base, &path, a[2]))
                } else {
                    errno!(fs.open(&base, &path, a[2], a[3] as u32 & !*l.umask.borrow())).0
                };
                if let Some(name) = fs.generated(id) {
                    let contents = self.proc_file(l, &fs, name);
                    fs.set_generated(id, contents);
                }
                l.fds.borrow_mut().insert(
                    new,
                    Fd {
                        open: Rc::new(RefCell::new(Open {
                            activity: 0,
                            _inode: Some(errno!(fs.pin(id, a[2] & O_PATH == 0 && a[2] & 3 != 0))),
                            kind: Kind::File(id),
                            offset: 0,
                            flags: if a[2] & O_PATH != 0 { O_PATH } else { a[2] },
                        })),
                        cloexec: a[2] & 0x80000 != 0,
                    },
                );
                Ok(new as i64)
            }
            57 => Ok(if l.fds.borrow_mut().remove(&a[0]).is_some() { 0 } else { -9 }),
            59 => {
                if a[1] & !(0x80000 | 0x800) != 0 {
                    return Ok(-22);
                }
                self.memory.check(a[0], 8, Access::Write)?;
                let read = errno!(l.next_fd(0));
                let write = errno!(l.next_fd(read + 1));
                let pipe = Rc::new(RefCell::new(Pipe::default()));
                let r = Rc::new(RefCell::new(Open {
                    activity: 0,
                    _inode: None,
                    kind: Kind::PipeRead(pipe.clone()),
                    offset: 0,
                    flags: a[1] & 0x800,
                }));
                let w = Rc::new(RefCell::new(Open {
                    activity: 0,
                    _inode: None,
                    kind: Kind::PipeWrite(pipe.clone()),
                    offset: 0,
                    flags: 1 | (a[1] & 0x800),
                }));
                pipe.borrow_mut().reader = Rc::downgrade(&r);
                pipe.borrow_mut().writer = Rc::downgrade(&w);
                l.fds.borrow_mut().insert(read, Fd { open: r, cloexec: a[1] & 0x80000 != 0 });
                l.fds.borrow_mut().insert(write, Fd { open: w, cloexec: a[1] & 0x80000 != 0 });
                self.memory.write(a[0], 4, read)?;
                self.memory.write(a[0] + 4, 4, write)?;
                Ok(0)
            }
            62 => {
                let fd = errno!(l.fd(a[0]));
                let mut open = fd.open.borrow_mut();
                let Kind::File(id) = open.kind else {
                    return Ok(-29);
                };
                if fs.nodes[id].device().is_some() {
                    return Ok(0);
                }
                let base = match a[2] {
                    0 => 0,
                    1 => open.offset as i64,
                    2 => errno!(fs.file_len(id)) as i64,
                    _ => return Ok(-22),
                };
                let Some(offset) = base.checked_add(a[1] as i64).filter(|v| *v >= 0) else {
                    return Ok(-22);
                };
                open.offset = offset as usize;
                Ok(offset)
            }
            63 => self.read_fd(l, &fs, a[0], a[1], a[2]),
            64 => self.write_fd(l, &mut fs, a[0], a[1], a[2]),
            65 | 66 => {
                if a[2] > 1024 {
                    return Ok(-22);
                }
                let mut total = 0;
                for i in 0..a[2] {
                    let base = a[1].checked_add(i * 16).ok_or(Error::MemoryFault { address: a[1], access: Access::Read })?;
                    let address = self.memory.read(base, 8, Access::Read)?;
                    let len = self.memory.read(base + 8, 8, Access::Read)?;
                    let result =
                        if n == 66 { self.write_fd(l, &mut fs, a[0], address, len) } else { self.read_fd(l, &fs, a[0], address, len) };
                    // A fault in a later buffer still reports the bytes already transferred.
                    let result = match result {
                        Err(Error::MemoryFault { .. }) if total > 0 => return Ok(total),
                        result => result?,
                    };
                    if l.blocked.is_some() && total > 0 {
                        l.blocked = None;
                        return Ok(total);
                    }
                    if result < 0 {
                        return Ok(if total > 0 { total } else { result });
                    }
                    total += result;
                    if result as u64 != len {
                        break;
                    }
                }
                Ok(total)
            }
            67 | 68 => self.positioned_io(l, &mut fs, n == 68, a[0], a[1], a[2], a[3]),
            69 | 70 => {
                // preadv/pwritev: consecutive positioned transfers, stopping at a short one.
                if a[2] > 1024 || a[3] > i64::MAX as u64 {
                    return Ok(-22);
                }
                let mut total = 0i64;
                for i in 0..a[2] {
                    let base = a[1].checked_add(i * 16).ok_or(Error::MemoryFault { address: a[1], access: Access::Read })?;
                    let address = self.memory.read(base, 8, Access::Read)?;
                    let len = self.memory.read(base + 8, 8, Access::Read)?;
                    let Some(offset) = a[3].checked_add(total as u64) else {
                        return Ok(-22);
                    };
                    // A fault in a later buffer still reports the bytes already transferred.
                    let result = match self.positioned_io(l, &mut fs, n == 70, a[0], address, len, offset) {
                        Err(Error::MemoryFault { .. }) if total > 0 => return Ok(total),
                        result => result?,
                    };
                    if result < 0 {
                        return Ok(if total > 0 { total } else { result });
                    }
                    total += result;
                    if result as u64 != len {
                        break;
                    }
                }
                Ok(total)
            }
            71 => {
                let input = errno!(l.fd(a[1]));
                let output = errno!(l.fd(a[0]));
                if Rc::ptr_eq(&input.open, &output.open) {
                    return Ok(-22);
                }
                let from = input.open.borrow();
                let to = output.open.borrow();
                if from.flags & 3 == 1 || to.flags & 3 == 0 {
                    return Ok(-9);
                }
                if to.flags & 0x400 != 0 {
                    return Ok(-22);
                }
                if !matches!(to.kind, Kind::File(_) | Kind::Output | Kind::Error | Kind::Terminal(_) | Kind::PipeWrite(_)) {
                    return Ok(-22);
                }
                let Kind::File(id) = from.kind else {
                    return Ok(-22);
                };
                let offset = if a[2] == 0 {
                    from.offset as u64
                } else {
                    self.memory.check(a[2], 8, Access::Write)?;
                    self.memory.read(a[2], 8, Access::Read)?
                };
                if offset > i64::MAX as u64 {
                    return Ok(-22);
                }
                let size = errno!(fs.file_len(id));
                let start = (offset as usize).min(size);
                let count = a[3].min(65536).min(self.limits.memory_bytes as u64) as usize;
                let mut bytes = vec![0; count.min(size - start)];
                errno!(fs.read_at(id, start, &mut bytes));
                drop(from);
                drop(to);
                if bytes.is_empty() {
                    return Ok(0);
                }
                let result = self.write_data(l, &mut fs, &output, bytes)?;
                if result > 0 {
                    let next = offset + result as u64;
                    if a[2] == 0 {
                        input.open.borrow_mut().offset = next as usize;
                    } else {
                        self.memory.write(a[2], 8, next)?;
                    }
                }
                Ok(result)
            }
            78 => {
                let path = string!(a[1]);
                if path == "/proc/self/exe" && !l.exe.is_empty() {
                    if fs.ensure_visible(&l.exe).is_err() {
                        return Ok(-13);
                    }
                    let count = l.exe.len().min(a[3] as usize);
                    self.memory.write_bytes(a[2], &l.exe.as_bytes()[..count])?;
                    return Ok(count as i64);
                }
                if let Some(fd) = path.strip_prefix("/proc/self/fd/").and_then(|s| s.parse::<u64>().ok())
                    && let Ok(fd) = l.fd(fd)
                {
                    let target = match &fd.open.borrow().kind {
                        Kind::Terminal(_) => Some("/dev/tty".to_owned()),
                        Kind::PtyMaster(_, _) => Some("/dev/ptmx".to_owned()),
                        Kind::PtySlave(p, _) => Some(format!("/dev/pts/{}", p.borrow().index)),
                        // A confined view never learns a hidden name through the descriptor.
                        Kind::File(id) => match fs.path(*id) {
                            Ok(path) if fs.ensure_visible(&path).is_err() => return Ok(-13),
                            path => path.ok(),
                        },
                        _ => None,
                    };
                    if let Some(target) = target {
                        let count = target.len().min(a[3] as usize);
                        self.memory.write_bytes(a[2], &target.as_bytes()[..count])?;
                        return Ok(count as i64);
                    }
                }
                let base = errno!(l.base(&fs, a[0], &path));
                let id = errno!(fs.lookup(&base, &path, false));
                let Contents::Symlink(target) = &fs.nodes[id].contents else {
                    return Ok(-22);
                };
                let count = target.len().min(a[3] as usize);
                self.memory.write_bytes(a[2], &target.as_bytes()[..count])?;
                Ok(count as i64)
            }
            79 | 80 => {
                // fstatat(fd, "", AT_EMPTY_PATH) is another spelling of fstat.
                let empty_path = n == 79 && a[3] & 0x1000 != 0 && self.memory.read(a[1], 1, Access::Read)? == 0;
                let (id, out) = if n == 80 || empty_path {
                    let fd = errno!(l.fd(a[0]));
                    let out = if n == 80 { a[1] } else { a[2] };
                    if matches!(fd.open.borrow().kind, Kind::Terminal(_)) {
                        self.stat(out, 0, 0o20600, 0, 1)?;
                        return Ok(0);
                    }
                    if let Kind::PtyMaster(_, _) | Kind::PtySlave(_, _) = &fd.open.borrow().kind {
                        let (ino, mode) = pty_identity(&fd.open.borrow().kind);
                        self.stat(out, ino, mode, 0, 1)?;
                        return Ok(0);
                    }
                    let Kind::File(id) = fd.open.borrow().kind else {
                        return self.stat_output(out);
                    };
                    (id, out)
                } else {
                    let path = string!(a[1]);
                    if path == "/dev/ptmx" || path == "/dev/pts/ptmx" {
                        self.stat(a[2], PTY_INO + PTY_COUNT as u64, 0o20666, 0, 1)?;
                        return Ok(0);
                    }
                    if let Some(index) = pts_index(&path) {
                        if l.pty(index).is_none() {
                            return Ok(-2);
                        }
                        self.stat(a[2], PTY_INO + u64::from(index), 0o20620, 0, 1)?;
                        return Ok(0);
                    }
                    if path == "/dev/tty"
                        && let Some(ctty) = &l.ctty
                    {
                        let index = ctty.borrow().index;
                        self.stat(a[2], PTY_INO + u64::from(index), 0o20620, 0, 1)?;
                        return Ok(0);
                    }
                    if path == "/dev/tty" && self.input.borrow().terminal.is_some() {
                        self.stat(a[2], 0, 0o20600, 0, 1)?;
                        return Ok(0);
                    }
                    let base = errno!(l.base(&fs, a[0], &path));
                    (errno!(fs.lookup(&base, &path, a[3] & 0x100 == 0)), a[2])
                };
                let node = &fs.nodes[id];
                let size = match &node.contents {
                    Contents::File(data) => data.len(),
                    Contents::Dir | Contents::Null | Contents::Special(_) => 0,
                    Contents::Symlink(target) => target.len(),
                };
                let passage = fs.confined_passage(id);
                let nlink = if passage { 2 } else { fs.nlink(id) };
                let rdev = match node.contents {
                    Contents::Special(rdev) => u64::from(rdev),
                    Contents::Null => 0x103,
                    _ => 0,
                };
                // A passage's times would tell when something hidden in it changed.
                let (atime, ctime, mtime) = if passage { ([0; 2], [0; 2], [0; 2]) } else { (node.atime, node.ctime, node.mtime) };
                let mut data = [0u8; 128];
                data[0..8].copy_from_slice(&1u64.to_le_bytes());
                data[8..16].copy_from_slice(&(id as u64 + 1).to_le_bytes());
                data[16..20].copy_from_slice(&node.mode.to_le_bytes());
                data[20..24].copy_from_slice(&nlink.to_le_bytes());
                data[24..28].copy_from_slice(&node.uid.to_le_bytes());
                data[28..32].copy_from_slice(&node.gid.to_le_bytes());
                data[32..40].copy_from_slice(&rdev.to_le_bytes());
                data[48..56].copy_from_slice(&(size as u64).to_le_bytes());
                data[56..60].copy_from_slice(&4096u32.to_le_bytes());
                data[64..72].copy_from_slice(&(size as u64).div_ceil(512).to_le_bytes());
                data[72..80].copy_from_slice(&atime[0].to_le_bytes());
                data[80..88].copy_from_slice(&atime[1].to_le_bytes());
                data[88..96].copy_from_slice(&mtime[0].to_le_bytes());
                data[96..104].copy_from_slice(&mtime[1].to_le_bytes());
                data[104..112].copy_from_slice(&ctime[0].to_le_bytes());
                data[112..120].copy_from_slice(&ctime[1].to_le_bytes());
                self.memory.write_bytes(out, &data)?;
                Ok(0)
            }
            81 | 82 | 83 | 267 => {
                if n != 81 {
                    let fd = errno!(l.fd(a[0]));
                    if !matches!(fd.open.borrow().kind, Kind::File(_)) {
                        return Ok(-22);
                    }
                }
                Ok(if fs.checkpoint().is_ok() { 0 } else { -5 })
            }
            96 => {
                l.clear_tid = a[0];
                Ok(l.pid as i64)
            }
            98 => {
                let op = a[1] & !128;
                if a[0] & 3 != 0 {
                    return Ok(-22);
                }
                let expected = self.memory.read(a[0], 4, Access::Read)? as u32;
                match op {
                    0 | 9 => {
                        let mask = if op == 9 { a[5] as u32 } else { u32::MAX };
                        if mask == 0 {
                            return Ok(-22);
                        }
                        if expected != a[2] as u32 {
                            return Ok(-11);
                        }
                        if a[3] != 0 && l.deadline.is_none() {
                            let secs = self.memory.read(a[3], 8, Access::Read)?;
                            let nanos = self.memory.read(a[3] + 8, 8, Access::Read)?;
                            if secs > i64::MAX as u64 || nanos >= 1_000_000_000 {
                                return Ok(-22);
                            }
                            let duration = std::time::Duration::new(secs, nanos as u32);
                            let duration = if op == 9 { duration.saturating_sub(monotonic()) } else { duration };
                            l.deadline = std::time::Instant::now().checked_add(duration);
                            if l.deadline.is_none() {
                                return Ok(-22);
                            }
                        }
                        if l.deadline.is_some_and(|t| std::time::Instant::now() >= t) {
                            return Ok(-110);
                        }
                        l.blocked = Some(Block::Futex(a[0], mask));
                        Ok(0)
                    }
                    3 | 4 => {
                        if a[4] & 3 != 0 || a[0] == a[4] {
                            return Ok(-22);
                        }
                        self.memory.check(a[4], 4, Access::Read)?;
                        if op == 4 && expected != a[5] as u32 {
                            return Ok(-11);
                        }
                        let mut count = self.wake_futex(a[0], u32::MAX, a[2] as u32);
                        let mut moved = 0;
                        for guest in &mut self.children {
                            if moved == a[3] as u32 {
                                break;
                            }
                            if self.memory.same_space(&guest.memory) && matches!(guest.linux.blocked,Some(Block::Futex(at,_)) if at==a[0]) {
                                if let Some(Block::Futex(at, _)) = &mut guest.linux.blocked {
                                    *at = a[4];
                                }
                                count += 1;
                                moved += 1;
                            }
                        }
                        Ok(count as i64)
                    }
                    1 | 10 => {
                        let mask = if op == 10 { a[5] as u32 } else { u32::MAX };
                        if mask == 0 {
                            return Ok(-22);
                        }
                        Ok(self.wake_futex(a[0], mask, a[2] as u32) as i64)
                    }
                    _ => Ok(-38),
                }
            }
            101 | 115 => {
                if n == 115 && (a[0] != 1 || a[1] & !1 != 0) {
                    return Ok(-95);
                }
                let pointer = if n == 101 { a[0] } else { a[2] };
                if l.deadline.is_none() {
                    let secs = self.memory.read(pointer, 8, Access::Read)?;
                    let nanos = self.memory.read(pointer + 8, 8, Access::Read)?;
                    if secs > i64::MAX as u64 || nanos >= 1_000_000_000 {
                        return Ok(-22);
                    }
                    let duration = std::time::Duration::new(secs, nanos as u32);
                    let duration = if n == 115 && a[1] == 1 { duration.saturating_sub(monotonic()) } else { duration };
                    l.deadline = std::time::Instant::now().checked_add(duration);
                    if l.deadline.is_none() {
                        return Ok(-22);
                    }
                }
                if l.deadline.is_some_and(|t| std::time::Instant::now() >= t) {
                    return Ok(0);
                }
                l.blocked = Some(Block::Sleep);
                Ok(0)
            }
            114 => {
                if !matches!(a[0], 0 | 1 | 4 | 5 | 6 | 7) {
                    return Ok(-22);
                }
                if a[1] != 0 {
                    self.memory.write_bytes(a[1], &[0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0])?;
                }
                Ok(0)
            }
            278 => {
                if a[2] & !7 != 0 {
                    return Ok(-22);
                }
                let count = a[1].min(256 * 1024) as usize;
                self.memory.check(a[0], count, Access::Write)?;
                let mut bytes = vec![0; count];
                fill_random(&mut bytes)?;
                self.memory.write_bytes(a[0], &bytes)?;
                Ok(count as i64)
            }
            132 => {
                let on_stack =
                    l.altstack.1 != 0 && self.cpu.sp() >= l.altstack.0 && self.cpu.sp() < l.altstack.0.saturating_add(l.altstack.1);
                let mut next = l.altstack;
                if a[0] != 0 {
                    if on_stack {
                        return Ok(-1);
                    }
                    let base = self.memory.read(a[0], 8, Access::Read)?;
                    let flags = self.memory.read(a[0] + 8, 4, Access::Read)?;
                    let size = self.memory.read(a[0] + 16, 8, Access::Read)?;
                    match flags {
                        2 => next = (0, 0),
                        0 if size < 5120 => return Ok(-12),
                        0 if base.checked_add(size).is_some() => next = (base, size),
                        _ => return Ok(-22),
                    }
                }
                if a[1] != 0 {
                    self.memory.check(a[1], 24, Access::Write)?;
                    self.memory.write(a[1], 8, l.altstack.0)?;
                    self.memory.write(a[1] + 8, 8, if l.altstack.1 == 0 { 2 } else { u64::from(on_stack) })?;
                    self.memory.write(a[1] + 16, 8, l.altstack.1)?;
                }
                l.altstack = next;
                Ok(0)
            }
            129..=131 => {
                let signal = if n == 131 { a[2] } else { a[1] };
                if signal > 64 {
                    return Ok(-22);
                }
                if signal >= 32 {
                    return Ok(-95);
                }
                let caller_group = l.pgid;
                let target = a[0] as i64;
                let matches = |other: &Linux| {
                    other.exit.is_none()
                        && match n {
                            130 => other.pid == a[0],
                            131 => other.tgid == a[0] && other.pid == a[1],
                            _ => {
                                other.pid == other.tgid
                                    && if target > 0 {
                                        other.tgid == target as u64
                                    } else if target == 0 {
                                        other.pgid == caller_group
                                    } else if target == -1 {
                                        other.tgid != 1
                                    } else {
                                        other.pgid == target.unsigned_abs()
                                    }
                            }
                        }
                };
                let mut groups = Vec::new();
                if matches(l) {
                    groups.push(l.tgid);
                }
                for guest in &self.children {
                    if matches(&guest.linux) {
                        groups.push(guest.linux.tgid);
                    }
                }
                if groups.is_empty() {
                    return Ok(-3);
                }
                let sender = l.tgid as u32;
                if matches(l) {
                    queue_signal(l, signal, sender);
                }
                for guest in &mut self.children {
                    if matches(&guest.linux) {
                        queue_signal(&mut guest.linux, signal, sender);
                    }
                }
                if signal == 18 {
                    // SIGCONT resumes the entire group even when blocked or ignored.
                    if groups.contains(&l.tgid) {
                        l.stopped = false;
                    }
                    for guest in &mut self.children {
                        if groups.contains(&guest.linux.tgid) {
                            guest.linux.stopped = false;
                        }
                    }
                }
                Ok(0)
            }
            154 => {
                let pid = if a[0] == 0 { l.tgid } else { a[0] };
                let group = if a[1] == 0 { pid } else { a[1] };
                if group > i32::MAX as u64 {
                    return Ok(-22);
                }
                let target = if pid == l.tgid {
                    &*l
                } else {
                    let Some(target) = self.children.iter().find(|g| g.linux.pid == pid && g.linux.ppid == l.tgid) else {
                        return Ok(-3);
                    };
                    &target.linux
                };
                if target.sid != l.sid
                    || target.pid == target.sid
                    || group != pid && group != l.pgid && !self.children.iter().any(|g| g.linux.pgid == group && g.linux.sid == l.sid)
                {
                    return Ok(-1);
                }
                if l.tgid == pid {
                    l.pgid = group;
                }
                for guest in &mut self.children {
                    if guest.linux.tgid == pid {
                        guest.linux.pgid = group;
                    }
                }
                Ok(0)
            }
            155 | 156 => {
                let target = if a[0] == 0 || a[0] == l.tgid {
                    &*l
                } else {
                    let Some(target) = self.children.iter().find(|g| g.linux.pid == a[0]) else {
                        return Ok(-3);
                    };
                    &target.linux
                };
                Ok(if n == 155 { target.pgid } else { target.sid } as i64)
            }
            157 => {
                if l.pgid == l.tgid || self.children.iter().any(|g| g.linux.pgid == l.tgid) {
                    return Ok(-1);
                }
                l.sid = l.tgid;
                l.pgid = l.tgid;
                l.ctty = None;
                for guest in &mut self.children {
                    if guest.linux.tgid == l.tgid {
                        guest.linux.sid = l.sid;
                        guest.linux.pgid = l.pgid;
                        guest.linux.ctty = None;
                    }
                }
                Ok(l.sid as i64)
            }
            133 => {
                if a[1] != 8 {
                    return Ok(-22);
                }
                let mask = self.memory.read(a[0], 8, Access::Read)? & !(1 << 8 | 1 << 18);
                l.suspend_mask = Some(l.signal_mask);
                l.signal_mask = mask;
                l.blocked = Some(Block::Signal);
                Ok(0)
            }
            134 => {
                if a[0] == 0 || a[0] > 64 || a[0] == 9 || a[0] == 19 || a[3] != 8 {
                    return Ok(-22);
                }
                let old = l.signals.borrow().get(&a[0]).copied().unwrap_or([0; 4]);
                let mut new = [0; 4];
                if a[1] != 0 {
                    for (i, v) in new.iter_mut().enumerate() {
                        *v = self.memory.read(a[1] + i as u64 * 8, 8, Access::Read)?;
                    }
                }
                // Linux stores sa_flags in an unsigned int; musl may sign-extend it.
                new[1] &= u64::from(u32::MAX);
                // Automatic child reaping requires separate support.
                if a[1] != 0 && new[1] & !(1 | 4 | 0x04000000 | 0x08000000 | 0x10000000 | 0x40000000 | 0x80000000) != 0 {
                    return Ok(-95);
                }
                if a[2] != 0 {
                    for (i, v) in old.iter().enumerate() {
                        self.memory.write(a[2] + i as u64 * 8, 8, *v)?;
                    }
                }
                if a[1] != 0 {
                    l.signals.borrow_mut().insert(a[0], new);
                }
                Ok(0)
            }
            135 => {
                if a[3] != 8 {
                    return Ok(-22);
                }
                let mut mask = l.signal_mask;
                if a[1] != 0 {
                    let set = self.memory.read(a[1], 8, Access::Read)?;
                    mask = match a[0] {
                        0 => mask | set,
                        1 => mask & !set,
                        2 => set,
                        _ => return Ok(-22),
                    };
                }
                if a[2] != 0 {
                    self.memory.write(a[2], 8, l.signal_mask)?;
                }
                l.signal_mask = mask & !(1 << 8 | 1 << 18);
                Ok(0)
            }
            163 | 261 => {
                if n == 261 && a[0] != 0 && a[0] != l.tgid {
                    return Ok(-3);
                }
                let resource = if n == 163 { a[0] } else { a[1] };
                let out = if n == 163 { a[1] } else { a[3] };
                let old = match resource {
                    7 => *l.nofile.borrow(),
                    3 => [1024 * 1024; 2],
                    6 => [32; 2],
                    0..=15 => [u64::MAX; 2],
                    _ => return Ok(-22),
                };
                let mut new = old;
                if n == 261 && a[2] != 0 {
                    new = [self.memory.read(a[2], 8, Access::Read)?, self.memory.read(a[2] + 8, 8, Access::Read)?];
                    if new[0] > new[1] {
                        return Ok(-22);
                    }
                    if resource != 7 && new != old {
                        return Ok(-95);
                    }
                    if resource == 7 && new[1] > 1024 {
                        return Ok(-1);
                    }
                }
                if out != 0 {
                    self.memory.check(out, 16, Access::Write)?;
                    self.memory.write(out, 8, old[0])?;
                    self.memory.write(out + 8, 8, old[1])?;
                }
                if resource == 7 {
                    *l.nofile.borrow_mut() = new;
                }
                Ok(0)
            }
            436 => {
                if a[0] > a[1] || a[2] & !4 != 0 {
                    return Ok(-22);
                }
                if a[2] & 4 != 0 {
                    for (fd, entry) in l.fds.borrow_mut().iter_mut() {
                        if *fd >= a[0] && *fd <= a[1] {
                            entry.cloexec = true;
                        }
                    }
                } else {
                    l.fds.borrow_mut().retain(|fd, _| *fd < a[0] || *fd > a[1]);
                }
                Ok(0)
            }
            90 => {
                // capget: report the preferred version for unknown ones, and no capabilities.
                let version = self.memory.read(a[0], 4, Access::Read)?;
                if !matches!(version, 0x19980330 | 0x20071026 | 0x20080522) {
                    self.memory.write(a[0], 4, 0x20080522)?;
                    return Ok(if a[1] == 0 { 0 } else { -22 });
                }
                if a[1] != 0 {
                    let words = if version == 0x19980330 { 1 } else { 2 };
                    self.memory.write_bytes(a[1], &vec![0; 12 * words])?;
                }
                Ok(0)
            }
            123 => {
                // sched_getaffinity: one CPU, as one interpreter worker runs the guest's threads.
                if a[1] < 8 || !a[1].is_multiple_of(8) {
                    return Ok(-22);
                }
                self.memory.write_bytes(a[2], &1u64.to_le_bytes())?;
                Ok(8)
            }
            167 => match a[0] {
                15 => {
                    let mut name = [0u8; 16];
                    for (i, slot) in name.iter_mut().take(15).enumerate() {
                        *slot = self.memory.read(a[1] + i as u64, 1, Access::Read)? as u8;
                        if *slot == 0 {
                            break;
                        }
                    }
                    l.name = name;
                    Ok(0)
                }
                16 => {
                    let name = l.name;
                    self.memory.write_bytes(a[1], &name)?;
                    Ok(0)
                }
                _ => Ok(-22),
            },
            179 => {
                // sysinfo: the memory budget is this machine's RAM; there is no swap.
                let mut info = [0u8; 112];
                info[0..8].copy_from_slice(&monotonic().as_secs().to_le_bytes());
                let total = self.limits.memory_bytes as u64;
                let free = total.saturating_sub(self.memory_bytes() as u64);
                info[32..40].copy_from_slice(&total.to_le_bytes());
                info[40..48].copy_from_slice(&free.to_le_bytes());
                info[80..82].copy_from_slice(&((self.children.len() + 1) as u16).to_le_bytes());
                info[104..108].copy_from_slice(&1u32.to_le_bytes());
                self.memory.write_bytes(a[0], &info)?;
                Ok(0)
            }
            124 => Ok(0),
            165 => {
                // Only instructions measure guest time, so report them at a nominal 100 MIPS as user
                // time. Waited-for children are not accumulated.
                let running = self.steps - l.resumed_at;
                let micros = match a[0] as i64 {
                    0 => (l.group_steps.get() + running) / 100,
                    1 => (l.task_steps + running) / 100,
                    -1 => 0,
                    _ => return Ok(-22),
                };
                let mut usage = [0u8; 144];
                usage[..8].copy_from_slice(&(micros / 1_000_000).to_le_bytes());
                usage[8..16].copy_from_slice(&(micros % 1_000_000).to_le_bytes());
                self.memory.write_bytes(a[1], &usage)?;
                Ok(0)
            }
            160 => {
                let mut bytes = [0u8; 390];
                for (i, s) in ["Linux", "senko", "6.1.0", "Senko Rust runtime", "aarch64", "(none)"].iter().enumerate() {
                    bytes[i * 65..i * 65 + s.len()].copy_from_slice(s.as_bytes());
                }
                self.memory.write_bytes(a[0], &bytes)?;
                Ok(0)
            }
            166 => Ok(i64::from(l.umask.replace(a[0] as u32 & 0o777))),
            172 => Ok(l.tgid as i64),
            178 => Ok(l.pid as i64),
            173 => Ok(l.ppid as i64),
            174..=177 => Ok(0),
            220 => {
                let thread = a[0] & 0x10000 != 0;
                let vfork = a[0] == 0x4111; // CLONE_VM | CLONE_VFORK | SIGCHLD
                let supported = 0x100 | 0x200 | 0x400 | 0x800 | 0x10000 | 0x40000 | 0x80000 | 0x100000 | 0x200000 | 0x400000 | 0x1000000;
                if if thread {
                    a[0] & !supported != 0 || a[0] & 0x10f00 != 0x10f00 || a[1] == 0
                } else {
                    (!vfork && a[0] != 17) || a[1] != 0
                } {
                    return Ok(-38);
                }
                if a[0] & 0x100000 != 0 {
                    self.memory.check(a[2], 4, Access::Write)?;
                }
                if a[0] & (0x200000 | 0x1000000) != 0 {
                    self.memory.check(a[4], 4, Access::Write)?;
                }
                if self.children.len() >= 31 {
                    return Ok(-11);
                }
                if !thread && !vfork {
                    let limit = self.limits.memory_bytes;
                    let excess = |m: &Machine| (m.memory_bytes() + m.memory.fork_allocated()).saturating_sub(limit);
                    // A dropped page saves its copy in the child too; one that isn't inherited needs a second pass.
                    while excess(self) > 0 && self.memory.reclaim(excess(self).div_ceil(2)) > 0 {}
                    self.reclaim_children(excess(self));
                    if excess(self) > 0 {
                        return Ok(-12);
                    }
                }
                let pid = self.next_pid;
                self.next_pid += 1;
                let mut child = l.clone();
                child.pid = pid;
                child.task_steps = 0;
                if !thread {
                    child.tgid = pid;
                    child.group_steps = Rc::new(Cell::new(0));
                    child.umask = Rc::new(RefCell::new(*l.umask.borrow()));
                    child.nofile = Rc::new(RefCell::new(*l.nofile.borrow()));
                    child.fds = Rc::new(RefCell::new(l.fds.borrow().clone()));
                    child.signals = Rc::new(RefCell::new(l.signals.borrow().clone()));
                    child.ppid = l.tgid;
                }
                child.clear_tid = if a[0] & 0x200000 != 0 { a[4] } else { 0 };
                child.deadline = None;
                child.blocked = None;
                child.pending.clear();
                child.stopped = false;
                child.stop_event = None;
                child.continued = false;
                child.suspend_mask = None;
                let mut cpu = self.cpu.clone();
                cpu.x[0] = 0;
                if thread {
                    cpu.set_sp(a[1]);
                    child.altstack = (0, 0);
                }
                if a[0] & 0x80000 != 0 {
                    cpu.thread_pointer = a[3];
                }
                if a[0] & 0x100000 != 0 {
                    self.memory.write(a[2], 4, pid)?;
                }
                if a[0] & 0x1000000 != 0 {
                    self.memory.write(a[4], 4, pid)?;
                }
                self.children.push(Guest {
                    cpu,
                    memory: if thread || vfork { self.memory.clone() } else { self.memory.fork() },
                    linux: child,
                });
                if vfork {
                    l.blocked = Some(Block::Vfork(pid));
                }
                Ok(pid as i64)
            }
            221 => {
                if self.children.iter().any(|g| g.linux.tgid == l.tgid && g.linux.exit.is_none()) {
                    return Ok(-95);
                }
                let path = string!(a[0]);
                let (args, env) = match (self.string_array(a[1]), self.string_array(a[2])) {
                    (Err(Error::Limit(_)), _) | (_, Err(Error::Limit(_))) => return Ok(-7),
                    (args, env) => (args?, env?),
                };
                let resolved = errno!(fs.resolve(&l.cwd, &path, true, false));
                // Like Linux, a successful exec names the task after the executed path's basename.
                let base = path.rsplit('/').next().unwrap_or_default().as_bytes();
                let mut name = [0u8; 16];
                name[..base.len().min(15)].copy_from_slice(&base[..base.len().min(15)]);
                if self.native.commands.contains_key(&resolved) || self.is_builtin(&resolved) {
                    let id = errno!(fs.lookup("/", &resolved, true));
                    if fs.nodes[id].mode & 0o111 == 0 {
                        return Ok(-13);
                    }
                    errno!(fs.file_len(id));
                    fs.checkpoint()?;
                    let result = if let Some(command) = self.native.commands.get(&resolved).cloned() {
                        // A host program writes into the mounted folders on its own: what it
                        // changes is told against all they hold when it starts.
                        if fs.hold_mounts_whole().is_err() {
                            return Ok(-5);
                        }
                        self.start_native(l, command, args, env)?
                    } else {
                        self.start_builtin(l, resolved, args, env)?
                    };
                    if result == 0 {
                        l.name = name;
                    }
                    return Ok(result);
                }
                // A program written through a spool loads whole: seal it into an object first.
                fs.seal_spools()?;
                let (program, args, exe) = errno!(fs.program(&l.cwd, &path, &args));
                let interpreter = match crate::elf::interpreter(&program) {
                    Ok(v) => v,
                    Err(_) => return Ok(-8),
                };
                let linker = match interpreter.as_ref() {
                    Some(path) => Some(errno!(fs.executable("/", path))),
                    None => None,
                };
                // Embedders supply a startup random seed. Exec derives a fresh block from the host source.
                let mut random = [0u8; 16];
                fill_random(&mut random)?;
                let retained = if self.children.iter().any(|g| self.memory.same_space(&g.memory)) { self.memory.allocated() } else { 0 };
                let budget = self.limits.memory_bytes.saturating_sub(self.other_memory_bytes() + retained);
                let (memory, entry, sp, brk) = match crate::elf::load_dynamic(&program, linker.as_ref(), &args, &env, budget, &random) {
                    Ok(v) => v,
                    Err(_) => return Ok(-8),
                };
                self.memory = memory;
                self.cpu = crate::cpu::Cpu::new(entry, sp);
                l.name = name;
                l.exe = exe;
                l.brk = brk;
                l.brk_start = brk;
                l.mmap_next = 0x20000000;
                l.clear_tid = 0;
                l.altstack = (0, 0);
                l.fds.borrow_mut().retain(|_, fd| !fd.cloexec);
                l.signals.borrow_mut().retain(|_, action| action[0] == 1);
                l.suspend_mask = None;
                self.release_vfork(l.pid);
                Ok(0)
            }
            260 => {
                let pid = a[0] as i64;
                if a[2] & !11 != 0 {
                    return Ok(-22);
                }
                if let Some(index) =
                    self.children.iter().position(|g| wait_matches(l, &g.linux, pid) && wait_status(&g.linux, a[2]).is_some())
                {
                    let child = &self.children[index].linux;
                    let pid = child.pid;
                    if a[1] != 0 {
                        self.memory.check(a[1], 4, Access::Write)?;
                    }
                    if a[3] != 0 {
                        self.memory.check(a[3], 144, Access::Write)?;
                    }
                    if a[1] != 0 {
                        self.memory.write(a[1], 4, wait_status(child, a[2]).unwrap())?;
                    }
                    if a[3] != 0 {
                        self.memory.write_bytes(a[3], &[0; 144])?;
                    }
                    if child.exit.is_some() {
                        self.children.remove(index);
                    } else if child.stop_event.is_some() && a[2] & 2 != 0 {
                        self.children[index].linux.stop_event = None;
                    } else {
                        self.children[index].linux.continued = false;
                    }
                    Ok(pid as i64)
                } else if !self.children.iter().any(|g| wait_matches(l, &g.linux, pid)) {
                    Ok(-10)
                } else if a[2] & 1 != 0 {
                    Ok(0)
                } else {
                    l.blocked = Some(Block::Wait(pid, a[2]));
                    Ok(0)
                }
            }
            214 => {
                let requested = a[0];
                if requested == 0 {
                    return Ok(l.brk as i64);
                }
                if requested < l.brk_start {
                    return Ok(l.brk as i64);
                }
                let Some(end) = round(requested) else {
                    return Ok(l.brk as i64);
                };
                let old = round(l.brk).unwrap();
                if end > old {
                    if self.memory.map_pages(old, end - old, READ | WRITE, false, true).is_err() {
                        return Ok(l.brk as i64);
                    }
                } else if end < old {
                    self.memory.unmap(end, old - end)?;
                }
                l.brk = requested;
                for guest in &mut self.children {
                    if guest.linux.tgid == l.tgid {
                        guest.linux.brk = requested;
                    }
                }
                Ok(requested as i64)
            }
            215 => {
                if !a[0].is_multiple_of(PAGE) || a[1] == 0 {
                    return Ok(-22);
                }
                if self.memory.unmap(a[0], a[1]).is_err() {
                    return Ok(-22);
                }
                Ok(0)
            }
            222 => {
                let Some(len) = round(a[1]).filter(|v| *v > 0) else {
                    return Ok(-22);
                };
                if !a[5].is_multiple_of(PAGE) || a[2] & !7 != 0 {
                    return Ok(-22);
                }
                let shared = a[3] & 3 == 1;
                // Also accepted: MAP_DENYWRITE/MAP_EXECUTABLE (ignored by Linux), and the MAP_LOCKED,
                // MAP_POPULATE, MAP_NONBLOCK and MAP_STACK hints.
                if a[3] & !(0x4033 | 0x800 | 0x1000 | 0x2000 | 0x8000 | 0x10000 | 0x20000 | 0x100000) != 0 || !(a[3] & 3 == 2 || shared) {
                    return Ok(-38);
                }
                let no_replace = a[3] & 0x100000 != 0;
                if no_replace && !self.memory.vacant(a[0], len) {
                    return Ok(-17);
                }
                let fixed = a[3] & 0x10 != 0 || no_replace;
                let address = if fixed {
                    if !a[0].is_multiple_of(PAGE) {
                        return Ok(-22);
                    }
                    a[0]
                } else if a[0] != 0 && a[0].is_multiple_of(PAGE) && self.memory.vacant(a[0], len) {
                    a[0]
                } else {
                    let mut at = l.mmap_next;
                    while !self.memory.vacant(at, len) {
                        at = match at.checked_add(PAGE) {
                            Some(v) if v.checked_add(len).is_some_and(|end| end <= crate::memory::ADDRESS_END) => v,
                            _ => return Ok(-12),
                        };
                    }
                    at
                };
                // Heuristic overcommit: refuse only an accountable mapping larger than the whole budget;
                // reservations (PROT_NONE, read-only or MAP_NORESERVE) are charged when touched.
                if a[2] & 2 != 0 && a[3] & 0x4000 == 0 && len > self.limits.memory_bytes as u64 {
                    return Ok(-12);
                }
                let shared_file = shared && a[3] & 0x20 == 0;
                if shared_file && a[2] & 2 != 0 {
                    return Ok(-95);
                }
                let mut file_pages = None;
                let mut origin = None;
                let initial = if a[3] & 0x20 != 0 {
                    Vec::new()
                } else {
                    let fd = errno!(l.fd(a[4]));
                    let open = fd.open.borrow();
                    if open.flags & 3 == 1 {
                        return Ok(-13);
                    }
                    let Kind::File(id) = open.kind else {
                        return Ok(-19);
                    };
                    if shared_file {
                        file_pages = Some(errno!(fs.map_readonly_file(id, a[5] as usize, len as usize)));
                        Vec::new()
                    } else if let Some(data) = (len >= crate::fs::DEMAND_PAGE_MIN as u64).then(|| fs.snapshot(id)).flatten() {
                        // A large private mapping loads its pages as they are touched, like a large
                        // program's segments, so mapping a file never costs its size up front.
                        let mut first = [0; 1];
                        errno!(data.read_at(a[5] as usize, &mut first));
                        if self.memory.map_file(address, len, prot(a[2]), Rc::new(data), a[5], fixed).is_err() {
                            return Ok(-12);
                        }
                        if !fixed {
                            l.mmap_next = address + len;
                        }
                        return Ok(address as i64);
                    } else {
                        // Copy only the mapped range; a stored object is read by range.
                        let size = errno!(fs.file_len(id));
                        let start = (a[5] as usize).min(size);
                        let mut data = vec![0; size.min(start.saturating_add(len as usize)) - start];
                        errno!(fs.read_at(id, start, &mut data));
                        origin = Some((id, a[5] as usize, errno!(fs.pin(id, false))));
                        data
                    }
                };
                let anonymous = a[3] & 0x20 != 0;
                // File contents are written through a temporarily writable mapping.
                let initial_flags = if anonymous { prot(a[2]) } else { prot(a[2]) | WRITE };
                // A mapping this large is an arena its program fills sparsely (Bun maps 256 MiB at
                // start): like Linux, grant it when it fits the whole limit, even with less free now.
                // A smaller one that doesn't fit what is free is refused, so an allocator sees ENOMEM.
                let charge = a[3] & 0x4000 == 0 && len < ARENA_MIN;
                if self.memory.map_pages(address, len, initial_flags, fixed, charge).is_err() {
                    return Ok(-12);
                }
                let filled = if let Some(pages) = file_pages {
                    // Remove loader write permission before attaching read-only file pages.
                    self.memory.protect(address, len, prot(a[2]))?;
                    self.memory.attach_file_pages(address, pages)
                } else {
                    let shared_pages = if shared { self.memory.share_pages(address, len) } else { Ok(()) };
                    shared_pages.and_then(|()| self.memory.write_bytes(address, &initial)).and_then(|()| {
                        let Some((id, offset, inode)) = origin else {
                            return Ok(());
                        };
                        self.memory.set_origin(address, len, id, offset, inode)?;
                        self.memory.protect(address, len, prot(a[2]))
                    })
                };
                if let Err(error) = filled {
                    self.memory.unmap(address, len)?;
                    return if matches!(error, Error::Limit(_)) { Ok(-12) } else { Err(error) };
                }
                if !fixed {
                    l.mmap_next = address + len;
                }
                Ok(address as i64)
            }
            233 => {
                if !a[0].is_multiple_of(PAGE) {
                    return Ok(-22);
                }
                // Access-pattern, huge-page and dump hints do not change this
                // interpreter's residency policy. Fork exclusion does change it.
                let inherit = match a[2] {
                    0..=3 | 14..=17 | 20..=21 => None,
                    4 | 8 => {
                        let refills = match self.memory.discard(a[0], a[1], a[2] == 8) {
                            Ok(refills) => refills,
                            Err(Error::UnsupportedElf(_)) => return Ok(-22),
                            Err(_) => return Ok(-12),
                        };
                        // Discarded private file pages read the file's current contents, zero past its end.
                        for refill in refills {
                            let mut bytes = [0u8; 4096];
                            let size = errno!(fs.file_len(refill.id));
                            let start = refill.offset.min(size);
                            let count = (size - start).min(bytes.len());
                            errno!(fs.read_at(refill.id, start, &mut bytes[..count]));
                            self.memory.refill(refill.address, &bytes);
                        }
                        return Ok(0);
                    }
                    10 => Some(false),
                    11 => Some(true),
                    9 | 12 | 13 | 18 | 19 | 22..=25 => return Ok(-95),
                    _ => return Ok(-22),
                };
                Ok(if self.memory.advise_inheritance(a[0], a[1], inherit).is_ok() { 0 } else { -12 })
            }
            226 => {
                if !a[0].is_multiple_of(PAGE) || a[2] & !7 != 0 {
                    return Ok(-22);
                }
                match self.memory.protect(a[0], a[1], prot(a[2])) {
                    Ok(()) => Ok(0),
                    Err(Error::UnsupportedElf(_)) => Ok(-13),
                    Err(_) => Ok(-12),
                }
            }
            _ => Ok(-38),
        }
    }
    fn stat(&mut self, out: u64, ino: u64, mode: u32, size: u64, nlink: u32) -> Result<(), Error> {
        let mut data = [0u8; 128];
        data[0..8].copy_from_slice(&1u64.to_le_bytes());
        data[8..16].copy_from_slice(&ino.to_le_bytes());
        data[16..20].copy_from_slice(&mode.to_le_bytes());
        data[20..24].copy_from_slice(&nlink.to_le_bytes());
        data[48..56].copy_from_slice(&size.to_le_bytes());
        data[56..60].copy_from_slice(&4096u32.to_le_bytes());
        data[64..72].copy_from_slice(&size.div_ceil(512).to_le_bytes());
        self.memory.write_bytes(out, &data)
    }
    fn stat_output(&mut self, out: u64) -> Result<i64, Error> {
        self.stat(out, 0, 0o010600, 0, 1)?;
        Ok(0)
    }
    fn read_device(&mut self, device: u32, address: u64, count: u64) -> Result<i64, Error> {
        if device == 0x103 {
            return Ok(0);
        }
        if !matches!(device, 0x105 | 0x107 | 0x108 | 0x109) {
            return Ok(-6);
        }
        const CHUNK: u64 = 64 * 1024;
        if matches!(device, 0x108 | 0x109) {
            // Random devices need a host buffer and may return a short read.
            let count = count.min(CHUNK) as usize;
            self.memory.check(address, count, Access::Write)?;
            let mut bytes = vec![0; count];
            fill_random(&mut bytes)?;
            self.memory.write_bytes(address, &bytes)?;
            return Ok(count as i64);
        }
        // Fill /dev/zero and /dev/full reads directly in guest memory. Continue
        // across chunks so dd gets full records, retaining progress on a later fault.
        let count = count.min(self.limits.memory_bytes as u64);
        let mut done = 0;
        while done < count {
            let len = (count - done).min(CHUNK);
            match self.memory.zero_bytes(address + done, len as usize) {
                Ok(()) => done += len,
                Err(Error::MemoryFault { .. }) if done > 0 => break,
                Err(error) => return Err(error),
            }
        }
        Ok(done as i64)
    }
    /// pread64/pwrite64 on a regular file or virtual device; the file offset is unchanged.
    #[allow(clippy::too_many_arguments)]
    fn positioned_io(
        &mut self,
        l: &mut Linux,
        fs: &mut Rootfs,
        write: bool,
        fd: u64,
        address: u64,
        len: u64,
        position: u64,
    ) -> Result<i64, Error> {
        macro_rules! errno {
            ($value:expr) => {
                match $value {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                }
            };
        }
        let fd = errno!(l.fd(fd));
        let open = fd.open.borrow();
        if (!write && open.flags & 3 == 1) || (write && open.flags & 3 == 0) {
            return Ok(-9);
        }
        if position > i64::MAX as u64 {
            return Ok(-22);
        }
        let Kind::File(id) = open.kind else {
            return Ok(-29);
        };
        if let Some(device) = fs.nodes[id].device() {
            return if write { Ok(if device == 0x107 { -28 } else { len as i64 }) } else { self.read_device(device, address, len) };
        }
        if !write {
            let size = errno!(fs.file_len(id));
            let start = (position as usize).min(size);
            let mut data = vec![0; (len as usize).min(size - start)];
            errno!(fs.read_at(id, start, &mut data));
            self.memory.write_bytes(address, &data)?;
            Ok(data.len() as i64)
        } else {
            if len > self.limits.memory_bytes as u64 {
                return Ok(-22);
            }
            let data = self.memory.bytes(address, len as usize)?;
            let offset = if open.flags & 0x400 != 0 { errno!(fs.file_len(id)) } else { position as usize };
            Ok(errno!(fs.write(id, offset, &data)) as i64)
        }
    }
    fn read_fd(&mut self, l: &mut Linux, fs: &Rootfs, fd: u64, address: u64, count: u64) -> Result<i64, Error> {
        let fd = match l.fd(fd) {
            Ok(fd) => fd,
            Err(e) => return Ok(e),
        };
        let mut open = fd.open.borrow_mut();
        if open.flags & 3 == 1 {
            return Ok(-9);
        }
        let background = match &open.kind {
            Kind::Terminal(input) => {
                let state = input.borrow();
                let t = state.terminal.as_ref().unwrap();
                l.sid == t.session && l.pgid != t.foreground
            }
            Kind::PtySlave(pty, _) => {
                let p = pty.borrow();
                let t = p.input.terminal.as_ref().unwrap();
                t.session != 0 && l.sid == t.session && l.pgid != t.foreground
            }
            _ => false,
        };
        if background {
            if l.signal_mask & (1 << 20) != 0 || l.signals.borrow().get(&21).is_some_and(|a| a[0] == 1) {
                return Ok(-5);
            }
            queue_signal(l, 21, 0);
            l.blocked = Some(Block::Signal);
            return Ok(0);
        }
        if let Kind::PtyMaster(pty, _) = &open.kind {
            let mut p = pty.borrow_mut();
            if count == 0 {
                return Ok(0);
            }
            if p.output.is_empty() {
                if p.master_hangup() {
                    return Ok(-5);
                }
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Pty(pty.clone(), PtyWait::MasterRead));
                return Ok(0);
            }
            let count = (count as usize).min(p.output.len());
            self.memory.check(address, count, Access::Write)?;
            let data: Vec<u8> = p.output.drain(..count).collect();
            self.memory.write_bytes(address, &data)?;
            return Ok(count as i64);
        }
        if let Kind::PtySlave(pty, _) = &open.kind {
            let mut p = pty.borrow_mut();
            if count == 0 {
                return Ok(0);
            }
            let size = match p.input.read_size(count as usize) {
                Some(size) => size,
                None if p.slave_hangup() => 0,
                None => {
                    if open.flags & 0x800 != 0 {
                        return Ok(-11);
                    }
                    l.blocked = Some(Block::Pty(pty.clone(), PtyWait::SlaveRead));
                    return Ok(0);
                }
            };
            self.memory.check(address, size, Access::Write)?;
            let bytes = p.input.consume(size);
            self.memory.write_bytes(address, &bytes)?;
            return Ok(size as i64);
        }
        if let Kind::Socket(socket) = &open.kind {
            let mut args = [0; 6];
            args[1] = address;
            args[2] = count;
            return self.socket_io(l, socket, open.flags, false, &args);
        }
        if let Kind::Event(event) = &open.kind {
            if count < 8 {
                return Ok(-22);
            }
            let mut e = event.borrow_mut();
            if e.value == 0 {
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Event(event.clone(), false));
                return Ok(0);
            }
            let value = if e.semaphore { 1 } else { e.value };
            self.memory.write(address, 8, value)?;
            e.value -= value;
            return Ok(8);
        }
        if let Kind::PipeRead(pipe) = &open.kind {
            let mut p = pipe.borrow_mut();
            if count == 0 {
                return Ok(0);
            }
            if p.data.is_empty() {
                if p.writer.upgrade().is_none() {
                    return Ok(0);
                }
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Read(pipe.clone()));
                return Ok(0);
            }
            let count = (count as usize).min(p.data.len());
            self.memory.check(address, count, Access::Write)?;
            let (front, back) = p.data.as_slices();
            let first = count.min(front.len());
            self.memory.write_bytes(address, &front[..first])?;
            if first < count {
                self.memory.write_bytes(address + first as u64, &back[..count - first])?;
            }
            p.data.drain(..count);
            return Ok(count as i64);
        }
        if let Kind::File(id) = open.kind
            && let Some(device) = fs.nodes[id].device()
        {
            return self.read_device(device, address, count);
        }
        match open.kind {
            Kind::Input(ref input) | Kind::Terminal(ref input) => {
                let mut state = input.borrow_mut();
                if count == 0 {
                    return Ok(0);
                }
                let Some(count) = state.read_size(count as usize) else {
                    if open.flags & 0x800 != 0 {
                        return Ok(-11);
                    }
                    l.blocked = Some(Block::Input(input.clone()));
                    return Ok(0);
                };
                self.memory.check(address, count, Access::Write)?;
                let bytes = state.consume(count);
                self.memory.write_bytes(address, &bytes)?;
                Ok(count as i64)
            }
            Kind::File(id) => {
                if let Some(slice) = match fs.file_slice(id) {
                    Ok(slice) => slice,
                    Err(e) => return Ok(e),
                } {
                    let start = open.offset.min(slice.len());
                    let n = (count as usize).min(slice.len() - start);
                    self.memory.write_bytes(address, &slice[start..start + n])?;
                    open.offset += n;
                    return Ok(n as i64);
                }
                let size = match fs.file_len(id) {
                    Ok(size) => size,
                    Err(e) => return Ok(e),
                };
                let start = open.offset.min(size);
                let mut data = vec![0; (count as usize).min(size - start)];
                if let Err(e) = fs.read_at(id, start, &mut data) {
                    return Ok(e);
                }
                self.memory.write_bytes(address, &data)?;
                open.offset += data.len();
                Ok(data.len() as i64)
            }
            _ => Ok(-9),
        }
    }
    fn write_fd(&mut self, l: &mut Linux, fs: &mut Rootfs, fd: u64, address: u64, count: u64) -> Result<i64, Error> {
        let fd = match l.fd(fd) {
            Ok(fd) => fd,
            Err(e) => return Ok(e),
        };
        let open = fd.open.borrow();
        if open.flags & 3 == 0 {
            return Ok(-9);
        }
        if count > self.limits.memory_bytes as u64 {
            return Ok(-22);
        }
        if let Kind::Socket(socket) = &open.kind {
            let mut args = [0; 6];
            args[1] = address;
            args[2] = count;
            return self.socket_io(l, socket, open.flags, true, &args);
        }
        if let Kind::Event(event) = &open.kind {
            if count != 8 {
                return Ok(-22);
            }
            let value = self.memory.read(address, 8, Access::Read)?;
            if value == u64::MAX {
                return Ok(-22);
            }
            let mut e = event.borrow_mut();
            if value > u64::MAX - 1 - e.value {
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Event(event.clone(), true));
                return Ok(0);
            }
            e.value += value;
            return Ok(8);
        }
        if let Kind::PipeWrite(pipe) = &open.kind {
            let req = count as usize;
            self.memory.check(address, req, Access::Read)?;
            let mut p = pipe.borrow_mut();
            if p.reader.upgrade().is_none() {
                queue_signal(l, 13, 0);
                return Ok(-32);
            }
            let room = 65536 - p.data.len();
            if room == 0 || (req <= 4096 && req > room) {
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Write(pipe.clone()));
                return Ok(0);
            }
            let n = req.min(room);
            self.memory.append_deque(address, n, &mut p.data)?;
            return Ok(n as i64);
        }
        let data = self.memory.bytes(address, count as usize)?;
        drop(open);
        self.write_data(l, fs, &fd, data)
    }
    fn write_data(&mut self, l: &mut Linux, fs: &mut Rootfs, fd: &Fd, data: Vec<u8>) -> Result<i64, Error> {
        let mut open = fd.open.borrow_mut();
        let count = data.len();
        if open.flags & 3 == 0 {
            return Ok(-9);
        }
        if let Kind::PtyMaster(pty, _) = &open.kind {
            let mut p = pty.borrow_mut();
            let (accepted, echo, signals) = p.input.feed(&data);
            if accepted == 0 && !data.is_empty() {
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Pty(pty.clone(), PtyWait::MasterWrite));
                return Ok(0);
            }
            p.output.extend(echo);
            let group = p.input.terminal.as_ref().unwrap().foreground;
            drop(p);
            for signal in signals {
                signal_group(l, &mut self.children, group, signal);
            }
            return Ok(accepted as i64);
        }
        if let Kind::PtySlave(pty, _) = &open.kind {
            let mut p = pty.borrow_mut();
            if p.slave_hangup() {
                return Ok(-5);
            }
            // Translate byte by byte so a partial write never splits a CR/LF pair.
            let translate = p.input.terminal.as_ref().unwrap().flags(4) & 5 == 5;
            let mut accepted = 0;
            for &byte in &data {
                let room = 65536 - p.output.len();
                let needed = if translate && byte == b'\n' { 2 } else { 1 };
                if needed > room {
                    break;
                }
                if needed == 2 {
                    p.output.push_back(b'\r');
                }
                p.output.push_back(byte);
                accepted += 1;
            }
            if accepted == 0 && !data.is_empty() {
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Pty(pty.clone(), PtyWait::SlaveWrite));
                return Ok(0);
            }
            return Ok(accepted as i64);
        }
        if let Kind::PipeWrite(pipe) = &open.kind {
            let mut p = pipe.borrow_mut();
            if p.reader.upgrade().is_none() {
                queue_signal(l, 13, 0);
                return Ok(-32);
            }
            let room = 65536 - p.data.len();
            if room == 0 || (data.len() <= 4096 && data.len() > room) {
                if open.flags & 0x800 != 0 {
                    return Ok(-11);
                }
                l.blocked = Some(Block::Write(pipe.clone()));
                return Ok(0);
            }
            let n = data.len().min(room);
            p.data.extend(&data[..n]);
            return Ok(n as i64);
        }
        if let Kind::File(id) = open.kind
            && let Some(device) = fs.nodes[id].device()
        {
            return Ok(if device == 0x107 { -28 } else { count as i64 });
        }
        match open.kind {
            Kind::Output | Kind::Error | Kind::Terminal(_) => {
                let data =
                    if let Kind::Terminal(input) = &open.kind { input.borrow().terminal.as_ref().unwrap().output(&data) } else { data };
                if data.len() > self.limits.output_bytes.saturating_sub(self.output_used) {
                    return Err(Error::Limit("output budget"));
                }
                let out = if matches!(open.kind, Kind::Output | Kind::Terminal(_)) { &mut self.stdout } else { &mut self.stderr };
                self.output_used += data.len();
                out.extend(data);
                Ok(count as i64)
            }
            Kind::File(id) => {
                if open.flags & 0x400 != 0 {
                    open.offset = match fs.file_len(id) {
                        Ok(size) => size,
                        Err(e) => return Ok(e),
                    };
                }
                match fs.write(id, open.offset, &data) {
                    Ok(n) => {
                        open.offset += n;
                        Ok(n as i64)
                    }
                    Err(e) => Ok(e),
                }
            }
            _ => Ok(-9),
        }
    }
}

pub(crate) struct Guest {
    pub cpu: crate::cpu::Cpu,
    pub memory: crate::memory::Memory,
    linux: Linux,
}
impl Machine {
    fn string_array(&self, address: u64) -> Result<Vec<String>, Error> {
        let mut result = Vec::new();
        if address == 0 {
            return Ok(result);
        }
        for i in 0..1024 {
            let pointer = self.memory.read(address.checked_add(i * 8).ok_or(Error::Limit("argv overflow"))?, 8, Access::Read)?;
            if pointer == 0 {
                return Ok(result);
            }
            result.push(self.memory.cstring(pointer, ARG_MAX)?);
        }
        Err(Error::Limit("argument count"))
    }
    fn ready(l: &Linux, children: &[Guest], active: Option<&Linux>) -> bool {
        if l.exit.is_some() {
            return false;
        }
        if l.stopped || matches!(l.blocked, Some(Block::Vfork(_))) {
            return l.pending.contains_key(&9);
        }
        if l.pending.keys().any(|signal| {
            l.signal_mask & (1 << (signal - 1)) == 0 && {
                let handler = l.signals.borrow().get(signal).map_or(0, |a| a[0]);
                handler != 1 && !(handler == 0 && matches!(signal, 17 | 18 | 23 | 28))
            }
        }) {
            return true;
        }
        match &l.blocked {
            None => true,
            Some(Block::Read(p)) => {
                let p = p.borrow();
                !p.data.is_empty() || p.writer.upgrade().is_none()
            }
            Some(Block::Write(p)) => {
                let p = p.borrow();
                p.data.len() < 65536 || p.reader.upgrade().is_none()
            }
            Some(Block::Socket(socket, events)) => net::readiness(socket) & (events | 8 | 16) != 0,
            Some(Block::Event(e, write)) => {
                if *write {
                    e.borrow().value < u64::MAX - 1
                } else {
                    e.borrow().value != 0
                }
            }
            Some(Block::Epoll(e)) => poll::epoll_ready(e) || l.deadline.is_some_and(|t| std::time::Instant::now() >= t),
            Some(Block::Poll(fds)) => {
                fds.iter().any(|(fd, events)| poll::readiness(&fd.open.borrow()) & (events | 8 | 16) != 0)
                    || l.deadline.is_some_and(|t| std::time::Instant::now() >= t)
            }
            Some(Block::Input(input)) => input.borrow().readable(),
            Some(Block::Pty(pty, wait)) => pty_ready(&pty.borrow(), *wait),
            Some(Block::Signal | Block::Vfork(_) | Block::Native(_)) => false,
            Some(Block::Futex(_, _) | Block::Sleep) => l.deadline.is_some_and(|t| std::time::Instant::now() >= t),
            Some(Block::Wait(pid, options)) => {
                let matches = |other: &Linux| wait_matches(l, other, *pid) && wait_status(other, *options).is_some();
                children.iter().any(|g| matches(&g.linux)) || active.is_some_and(matches)
            }
        }
    }
    fn external_wake(l: &Linux) -> bool {
        l.stopped
            || l.deadline.is_some()
            || match &l.blocked {
                Some(Block::Socket(_, _) | Block::Input(_) | Block::Native(_)) => true,
                Some(Block::Poll(fds)) => {
                    fds.iter().any(|(fd, _)| matches!(fd.open.borrow().kind, Kind::Socket(_) | Kind::Input(_) | Kind::Terminal(_)))
                }
                Some(Block::Epoll(epoll)) => epoll.borrow().values().any(|w| {
                    w.open.upgrade().is_some_and(|o| matches!(o.borrow().kind, Kind::Socket(_) | Kind::Input(_) | Kind::Terminal(_)))
                }),
                _ => false,
            }
    }
    pub(crate) fn schedule(&mut self) -> Result<bool, Error> {
        self.children.retain(|g| !(g.linux.exit.is_some() && g.linux.pid != g.linux.tgid));
        let Some(active) = self.linux.as_ref() else {
            return Ok(true);
        };
        if !active.stopped && active.blocked.is_none() && active.exit.is_none() && !self.steps.is_multiple_of(PREEMPT_QUANTUM) {
            return Ok(true);
        }
        if self.children.is_empty() && !active.stopped && active.blocked.is_none() && active.exit.is_none() {
            return Ok(true);
        }
        let next = self.children.iter().position(|g| Self::ready(&g.linux, &self.children, Some(active)));
        if let Some(index) = next {
            let mut guest = self.children.remove(index);
            guest.linux.resumed_at = self.steps;
            let mut old = Guest {
                cpu: std::mem::replace(&mut self.cpu, guest.cpu),
                memory: std::mem::replace(&mut self.memory, guest.memory),
                linux: self.linux.replace(guest.linux).unwrap(),
            };
            let ran = self.steps - old.linux.resumed_at;
            old.linux.task_steps += ran;
            old.linux.group_steps.set(old.linux.group_steps.get() + ran);
            self.children.push(old);
        } else if !Self::ready(active, &self.children, None) {
            if Self::external_wake(active) || self.children.iter().any(|g| Self::external_wake(&g.linux)) {
                return Ok(false);
            }
            return Err(Error::Limit("guest processes blocked without a supported wake source"));
        }
        let available = self.limits.memory_bytes - self.other_memory_bytes();
        self.memory.set_budget(available);
        Ok(true)
    }
}

// Linux AArch64 rt_sigframe: siginfo (128), ucontext/mcontext, FPSIMD record.
pub(crate) const SIGRETURN: u64 = 0x0000_7fff_0000_0000;
const SIGNAL_FRAME: usize = 4704;
impl Machine {
    fn wake_futex(&mut self, address: u64, mask: u32, limit: u32) -> u32 {
        let mut count = 0;
        for guest in &mut self.children {
            if count == limit {
                break;
            }
            if self.memory.same_space(&guest.memory)
                && matches!(guest.linux.blocked,Some(Block::Futex(at,bits)) if at==address && bits&mask!=0)
            {
                guest.linux.blocked = None;
                guest.linux.deadline = None;
                guest.cpu.x[0] = 0;
                guest.cpu.pc = guest.cpu.pc.wrapping_add(4);
                count += 1;
            }
        }
        count
    }
    fn exit_group(&mut self, code: u8, signal: u8) -> Option<u8> {
        let group = self.linux.as_ref().unwrap().tgid;
        if self.linux.as_ref().unwrap().pid != group
            && let Some(index) = self.children.iter().position(|g| g.linux.pid == group)
        {
            let leader = self.children.remove(index);
            self.cpu = leader.cpu;
            self.memory = leader.memory;
            self.linux = Some(leader.linux);
        }
        self.children.retain(|g| g.linux.tgid != group);
        self.exit_process(code, signal)
    }
    fn release_vfork(&mut self, child: u64) {
        for guest in &mut self.children {
            if matches!(guest.linux.blocked, Some(Block::Vfork(pid)) if pid == child) {
                guest.linux.blocked = None;
            }
        }
    }
    fn exit_process(&mut self, code: u8, signal: u8) -> Option<u8> {
        let exiting = self.linux.as_ref().unwrap().pid;
        self.native.jobs.retain(|_, job| job.request.pid != exiting);
        self.release_vfork(self.linux.as_ref().unwrap().pid);
        let clear = self.linux.as_ref().unwrap().clear_tid;
        if clear != 0 {
            let _ = self.memory.write(clear, 4, 0);
            self.wake_futex(clear, u32::MAX, 1);
        }
        let l = self.linux.as_mut().unwrap();
        l.exit = Some(code);
        l.term_signal = signal;
        l.fds = Rc::new(RefCell::new(BTreeMap::new()));
        l.blocked = None;
        self.memory = crate::memory::Memory::new(self.limits.memory_bytes);
        let group = l.tgid;
        if self.children.iter().any(|g| g.linux.tgid == group && g.linux.exit.is_none()) {
            return None;
        }
        if l.pid != group {
            return self.exit_group(code, signal);
        }
        if group == 1 {
            self.children.clear();
            self.native.jobs.clear();
            return Some(code);
        }
        let pid = l.pid;
        let ppid = l.ppid;
        if let Some(parent) = self.children.iter_mut().find(|g| g.linux.pid == ppid && g.linux.exit.is_none()) {
            parent.linux.pending.entry(17).or_insert([
                pid as u32,
                if signal == 0 { 1 } else { 2 },
                if signal == 0 { u32::from(code) } else { u32::from(signal) },
            ]);
        }
        for child in &mut self.children {
            if child.linux.ppid == pid {
                child.linux.ppid = 1;
            }
        }
        None
    }
    /// Linux raises SIGILL at an undefined instruction and SIGSEGV at a faulting access, with the
    /// instruction re-executed when the handler returns. Feature probes (OpenSSL's armcap) and
    /// runtimes (V8) handle these; without an unblocked handler the exact diagnostic is kept, as
    /// Linux would terminate the process.
    pub(crate) fn raise_fault(&mut self, error: &Error) -> bool {
        let (signal, code, address) = match *error {
            Error::UnsupportedInstruction { pc, .. } => (4, 1, pc), // ILL_ILLOPC
            Error::MemoryFault { address, .. } => {
                let unmapped = self.memory.vacant(address & !(PAGE - 1), PAGE);
                (11, if unmapped { 1 } else { 2 }, address) // SEGV_MAPERR or SEGV_ACCERR
            }
            Error::Misaligned { address } => (7, 1, address), // SIGBUS, BUS_ADRALN
            _ => return false,
        };
        let Some(l) = self.linux.as_mut() else {
            return false;
        };
        if l.signal_mask & (1 << (signal - 1)) != 0 || l.signals.borrow().get(&signal).is_none_or(|a| a[0] <= 1) {
            return false;
        }
        l.pending.insert(signal, [address as u32, code, (address >> 32) as u32]);
        true
    }
    pub(crate) fn deliver_signal(&mut self) -> Result<Option<u8>, Error> {
        let Some(l) = self.linux.as_mut() else {
            return Ok(None);
        };
        let Some(signal) = l
            .pending
            .keys()
            .copied()
            .find(|s| ((!l.stopped && !matches!(l.blocked, Some(Block::Vfork(_)))) || *s == 9) && l.signal_mask & (1 << (s - 1)) == 0)
        else {
            return Ok(None);
        };
        let info = l.pending.remove(&signal).unwrap();
        let action = l.signals.borrow().get(&signal).copied().unwrap_or([0; 4]);
        if action[0] == 1 || action[0] == 0 && matches!(signal, 17 | 18 | 23 | 28) {
            return Ok(None);
        }
        if action[0] == 0 && matches!(signal, 19..=22) {
            let group = l.tgid;
            let parent = l.ppid;
            l.stopped = true;
            l.stop_event = Some(signal as u8);
            l.continued = false;
            for guest in &mut self.children {
                if guest.linux.tgid == group {
                    guest.linux.stopped = true;
                    guest.linux.stop_event = Some(signal as u8);
                    guest.linux.continued = false;
                }
                if guest.linux.pid == parent && guest.linux.signals.borrow().get(&17).is_none_or(|a| a[1] & 1 == 0) {
                    guest.linux.pending.entry(17).or_insert([group as u32, 5, signal as u32]);
                }
            }
            return Ok(None);
        }
        if action[0] == 0 {
            return Ok(self.exit_group(128 + signal as u8, signal as u8));
        }
        self.memory.check(action[0], 4, Access::Execute)?;
        let old_mask = l.suspend_mask.take().unwrap_or(l.signal_mask);
        // An interrupted send reports what it has sent, like Linux, whether or not it could restart:
        // repeating it would resend those bytes, and the handler may send on its own.
        let sent = std::mem::take(&mut l.partial_send);
        if let Some(blocked) = l.blocked.take()
            && (sent > 0 || matches!(blocked, Block::Signal) || action[1] & 0x10000000 == 0)
        {
            self.cpu.pc = self.cpu.pc.wrapping_add(4);
            self.cpu.x[0] = if sent > 0 { sent as u64 } else { (-4i64) as u64 };
        }
        let on_alt = l.altstack.1 != 0 && self.cpu.sp() >= l.altstack.0 && self.cpu.sp() < l.altstack.0.saturating_add(l.altstack.1);
        let top = if action[1] & 0x08000000 != 0 && l.altstack.1 != 0 && !on_alt {
            l.altstack.0.checked_add(l.altstack.1).ok_or(Error::Limit("signal stack"))?
        } else {
            self.cpu.sp()
        };
        let sp = top.checked_sub(SIGNAL_FRAME as u64).ok_or(Error::Limit("signal stack"))? & !15;
        let mut frame = [0u8; SIGNAL_FRAME];
        frame[0..4].copy_from_slice(&(signal as u32).to_le_bytes());
        frame[8..12].copy_from_slice(&info[1].to_le_bytes());
        if matches!(signal, 4 | 7 | 8 | 11) {
            // Synchronous faults carry a 64-bit si_addr, and SIGSEGV/SIGBUS also sigcontext.fault_address.
            let address = u64::from(info[0]) | (u64::from(info[2]) << 32);
            frame[16..24].copy_from_slice(&address.to_le_bytes());
            if matches!(signal, 7 | 11) {
                frame[304..312].copy_from_slice(&address.to_le_bytes());
            }
        } else {
            frame[16..20].copy_from_slice(&info[0].to_le_bytes());
            frame[24..28].copy_from_slice(&info[2].to_le_bytes());
        }
        frame[144..152].copy_from_slice(&l.altstack.0.to_le_bytes());
        frame[152..156].copy_from_slice(&(if l.altstack.1 == 0 { 2u32 } else { u32::from(on_alt) }).to_le_bytes());
        frame[160..168].copy_from_slice(&l.altstack.1.to_le_bytes());
        frame[168..176].copy_from_slice(&old_mask.to_le_bytes());
        for (i, value) in self.cpu.x[..31].iter().enumerate() {
            frame[312 + i * 8..320 + i * 8].copy_from_slice(&value.to_le_bytes());
        }
        frame[560..568].copy_from_slice(&self.cpu.sp().to_le_bytes());
        frame[568..576].copy_from_slice(&self.cpu.pc.to_le_bytes());
        frame[576..584].copy_from_slice(&self.cpu.pstate().to_le_bytes());
        frame[592..596].copy_from_slice(&0x46508001u32.to_le_bytes());
        frame[596..600].copy_from_slice(&528u32.to_le_bytes());
        frame[600..604].copy_from_slice(&self.cpu.fpsr.to_le_bytes());
        frame[604..608].copy_from_slice(&self.cpu.fpcr.to_le_bytes());
        for (i, value) in self.cpu.vectors.iter().enumerate() {
            frame[608 + i * 16..624 + i * 16].copy_from_slice(&value.to_le_bytes());
        }
        frame[4688..4696].copy_from_slice(&self.cpu.x[29].to_le_bytes());
        frame[4696..4704].copy_from_slice(&self.cpu.x[30].to_le_bytes());
        self.memory.write_bytes(sp, &frame)?;
        l.signal_mask |= action[3];
        if action[1] & 0x40000000 == 0 {
            l.signal_mask |= 1 << (signal - 1);
        }
        l.signal_mask &= !(1 << 8 | 1 << 18);
        if action[1] & 0x80000000 != 0 {
            l.signals.borrow_mut().remove(&signal);
        }
        self.cpu.set_sp(sp);
        self.cpu.pc = action[0];
        self.cpu.x[0] = signal;
        self.cpu.x[1] = sp;
        self.cpu.x[2] = sp + 128;
        self.cpu.x[29] = sp + 4688;
        self.cpu.x[30] = if action[1] & 0x04000000 != 0 { action[2] } else { SIGRETURN };
        Ok(None)
    }
    fn signal_return(&mut self) -> Result<(), Error> {
        let sp = self.cpu.sp();
        // Like Linux, only the frame must be aligned; the saved SP is restored as it was.
        if sp & 15 != 0 {
            return Err(Error::UnsupportedElf("unaligned signal frame"));
        }
        let bytes = self.memory.bytes(sp, SIGNAL_FRAME)?;
        let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap());
        let dword = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
        if dword(592) != 0x46508001 || dword(596) != 528 || word(1120) != 0 || word(576) & !0xf0000000 != 0 || word(568) & 3 != 0 {
            return Err(Error::UnsupportedElf("unsupported signal context"));
        }
        let mut cpu = self.cpu.clone();
        for (i, value) in cpu.x[..31].iter_mut().enumerate() {
            *value = word(312 + i * 8);
        }
        cpu.set_sp(word(560));
        cpu.pc = word(568);
        cpu.set_pstate(word(576));
        cpu.fpsr = dword(600);
        cpu.fpcr = dword(604);
        for (i, value) in cpu.vectors.iter_mut().enumerate() {
            *value = u128::from_le_bytes(bytes[608 + i * 16..624 + i * 16].try_into().unwrap());
        }
        let stack_flags = dword(152);
        if !matches!(stack_flags, 0..=2) || stack_flags != 2 && (word(160) < 5120 || word(144).checked_add(word(160)).is_none()) {
            return Err(Error::UnsupportedElf("unsupported alternate signal stack context"));
        }
        self.linux.as_mut().unwrap().altstack = if stack_flags == 2 { (0, 0) } else { (word(144), word(160)) };
        self.cpu = cpu;
        self.linux.as_mut().unwrap().signal_mask = word(168) & !(1 << 8 | 1 << 18);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Limits, cpu::Cpu, memory::Memory};
    fn machine() -> Machine {
        let limits = Limits::default();
        let mut memory = Memory::new(limits.memory_bytes);
        memory.map(0x1000, 0x20000, READ | WRITE, &[]).unwrap();
        let input = Rc::new(RefCell::new(crate::Input::default()));
        Machine {
            native: NativeState::default(),
            input: input.clone(),
            output_used: 0,
            cpu: Cpu::new(0x1000, 0x20000),
            memory,
            limits,
            stdout: Vec::new(),
            stderr: Vec::new(),
            steps: 0,
            budget_start: 0,
            unsupported_syscalls: 0,
            network: NetworkPolicy::Disabled,
            exited: None,
            linux: Some(Linux::new(Rootfs::fixture(), 0x30000, input)),
            children: Vec::new(),
            next_pid: 2,
        }
    }
    #[test]
    fn host_memory_windows_preserve_existing_pages_and_bound_future_maps() {
        let mut m = machine();
        m.memory.write(0x1000, 8, 0x1234).unwrap();
        let used = m.memory_bytes();
        assert!(m.set_memory_limit(used - 1).is_err());
        m.set_memory_limit(used).unwrap();
        assert_eq!(call(&mut m, 222, &[0, 4096, 3, 0x22, u64::MAX, 0]), -12);
        assert_eq!(m.memory.read(0x1000, 8, crate::Access::Read).unwrap(), 0x1234);
        m.set_memory_limit(used + 4096).unwrap();
        let page = call(&mut m, 222, &[0, 4096, 3, 0x22, u64::MAX, 0]);
        assert!(page > 0);
        // A mapping is charged when its page first holds data.
        assert_eq!(m.memory_bytes(), used);
        m.memory.write(page as u64, 8, 1).unwrap();
        assert_eq!(m.memory_bytes(), used + 4096);
    }

    #[test]
    fn edge_triggered_epoll_waits_for_a_new_edge_or_use_of_the_descriptor() {
        let mut m = machine();
        let epoll = call(&mut m, 20, &[0]) as u64;
        let event = call(&mut m, 19, &[1, 0]) as u64;
        m.memory.write(0x2000, 4, 1 | 1 << 31).unwrap();
        m.memory.write(0x2008, 8, 42).unwrap();
        assert_eq!(call(&mut m, 21, &[epoll, 1, event, 0x2000]), 0);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 1);
        assert_eq!(m.memory.read(0x3008, 8, crate::Access::Read).unwrap(), 42);
        // Still readable, but nothing has happened since it was reported.
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 0);
        m.memory.write(0x2100, 8, 1).unwrap();
        assert_eq!(call(&mut m, 64, &[event, 0x2100, 8]), 8);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 1);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 0);
    }
    #[test]
    fn one_shot_epoll_stays_disabled_until_modified() {
        let mut m = machine();
        let epoll = call(&mut m, 20, &[0]) as u64;
        let event = call(&mut m, 19, &[1, 0]) as u64;
        m.memory.write(0x2000, 4, 1 | 1 << 30).unwrap();
        assert_eq!(call(&mut m, 21, &[epoll, 1, event, 0x2000]), 0);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 1);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 0);
        assert_eq!(call(&mut m, 21, &[epoll, 3, event, 0x2000]), 0);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 1);
    }
    #[test]
    fn epoll_pwait_applies_its_signal_mask_only_for_the_wait() {
        let mut m = machine();
        m.memory.protect(0x1000, 4096, READ | WRITE | EXEC).unwrap();
        m.cpu.pc = 0x1004;
        let epoll = call(&mut m, 20, &[0]) as u64;
        m.linux.as_mut().unwrap().signal_mask = 1 << 9;
        m.memory.write(0x2000, 8, 1 << 3).unwrap();
        // A wait that returns at once restores the caller's mask.
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0x2000, 8]), 0);
        assert_eq!(m.linux.as_ref().unwrap().signal_mask, 1 << 9);
        assert_eq!(m.linux.as_ref().unwrap().suspend_mask, None);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0x2000, 4]), -22);
        // A blocking one holds the temporary mask, so signal 10 can interrupt it.
        call(&mut m, 22, &[epoll, 0x3000, 8, u64::MAX, 0x2000, 8]);
        let l = m.linux.as_mut().unwrap();
        assert!(l.blocked.is_some());
        assert_eq!(l.signal_mask, 1 << 3);
        l.signals.borrow_mut().insert(10, [0x1000, 4, 0, 0]);
        l.pending.insert(10, [1, 0, 0]);
        m.deliver_signal().unwrap();
        let l = m.linux.as_ref().unwrap();
        assert!(l.blocked.is_none());
        assert_eq!(l.suspend_mask, None);
    }
    #[test]
    fn blocking_socket_sends_finish_however_small_the_host_buffer() {
        const LEN: u64 = 4 << 20;
        let mut m = machine();
        let source = call(&mut m, 222, &[0, LEN, 3, 0x22, u64::MAX, 0]) as u64;
        for page in (0..LEN).step_by(4096) {
            m.memory.write(source + page, 4, page / 4096).unwrap();
        }
        assert_eq!(call(&mut m, 199, &[1, 1, 0, 0x2000]), 0);
        let left = m.memory.read(0x2000, 4, crate::Access::Read).unwrap();
        let right = m.memory.read(0x2004, 4, crate::Access::Read).unwrap();
        // The host accepts only part of this: the guest stays blocked in the one call.
        let result = call(&mut m, 64, &[left, source, LEN]);
        let linux = m.linux.as_mut().unwrap();
        assert!(linux.blocked.is_some());
        assert!(linux.partial_send > 0 && (linux.partial_send as u64) < LEN);
        let target = 0x3000;
        let mut received = 0u64;
        let mut sent = result;
        while received < LEN {
            m.linux.as_mut().unwrap().blocked = None;
            let count = call(&mut m, 207, &[right, target, 0x8000, 0x40, 0, 0]);
            if count == -11 {
                sent = call(&mut m, 64, &[left, source, LEN]);
                continue;
            }
            assert!(count > 0);
            // Bytes arrive in order and from the right place, across every retry.
            for at in (received..received + count as u64).filter(|at| at.is_multiple_of(4096)) {
                assert_eq!(m.memory.read(target + (at - received), 4, crate::Access::Read).unwrap(), at / 4096);
            }
            received += count as u64;
        }
        assert_eq!(sent as u64, LEN);
        assert_eq!(m.linux.as_ref().unwrap().partial_send, 0);
    }
    #[test]
    fn truncate_changes_a_file_named_by_path() {
        let mut m = machine();
        string(&mut m, 0x2000, "/etc/value");
        let fd = call(&mut m, 56, &[(-100i64) as u64, 0x2000, 0x242, 0o644]) as u64;
        string(&mut m, 0x2100, "abcdef");
        assert_eq!(call(&mut m, 64, &[fd, 0x2100, 6]), 6);
        assert_eq!(call(&mut m, 45, &[0x2000, 3]), 0);
        // Growing fills with zeros, and an open descriptor sees both changes.
        assert_eq!(call(&mut m, 45, &[0x2000, 5]), 0);
        assert_eq!(call(&mut m, 67, &[fd, 0x3000, 16, 0]), 5);
        assert_eq!(m.memory.bytes(0x3000, 5).unwrap(), b"abc\0\0");
        assert_eq!(call(&mut m, 45, &[0x2000, u64::MAX]), -22);
        string(&mut m, 0x2200, "/etc");
        assert_eq!(call(&mut m, 45, &[0x2200, 0]), -21);
        string(&mut m, 0x2300, "/etc/missing");
        assert_eq!(call(&mut m, 45, &[0x2300, 0]), -2);
    }
    #[test]
    fn o_path_descriptors_name_files_without_opening_them() {
        const FLAGS: u64 = O_PATH | 0x80000 | 0x20000;
        let mut m = machine();
        string(&mut m, 0x2000, "/etc");
        let dir = call(&mut m, 56, &[(-100i64) as u64, 0x2000, FLAGS, 0]) as u64;
        // I/O is refused, identity and relative lookups work.
        assert_eq!(call(&mut m, 63, &[dir, 0x3000, 8]), -9);
        assert_eq!(call(&mut m, 61, &[dir, 0x3000, 4096]), -9);
        assert_eq!(call(&mut m, 80, &[dir, 0x3000]), 0);
        let inode = m.memory.read(0x3008, 8, crate::Access::Read).unwrap();
        string(&mut m, 0x2100, "");
        assert_eq!(call(&mut m, 79, &[dir, 0x2100, 0x3100, 0x1000]), 0);
        assert_eq!(m.memory.read(0x3108, 8, crate::Access::Read).unwrap(), inode);
        string(&mut m, 0x2200, &format!("/proc/self/fd/{dir}"));
        assert_eq!(call(&mut m, 78, &[(-100i64) as u64, 0x2200, 0x3200, 64]), 4);
        assert_eq!(m.memory.bytes(0x3200, 4).unwrap(), b"/etc");
        string(&mut m, 0x2300, "value");
        let file = call(&mut m, 56, &[dir, 0x2300, FLAGS, 0]) as u64;
        assert_eq!(call(&mut m, 222, &[0, 4096, 1, 2, file, 0]), -9);
        // Paths through the descriptor's /proc link reach the file it holds.
        string(&mut m, 0x2600, &format!("/proc/self/fd/{dir}/made"));
        assert_eq!(call(&mut m, 34, &[(-100i64) as u64, 0x2600, 0o755]), 0);
        string(&mut m, 0x2700, "/etc/made");
        assert_eq!(call(&mut m, 79, &[(-100i64) as u64, 0x2700, 0x3300, 0]), 0);
        assert_eq!(call(&mut m, 79, &[(-100i64) as u64, 0x2200, 0x3300, 0]), 0);
        assert_eq!(m.memory.read(0x3308, 8, crate::Access::Read).unwrap(), inode);
        // Calls that follow links reach the file behind a bare descriptor path.
        string(&mut m, 0x2a00, &format!("/proc/self/fd/{file}"));
        assert_eq!(call(&mut m, 53, &[(-100i64) as u64, 0x2a00, 0o640]), 0);
        string(&mut m, 0x2b00, "/etc/value");
        assert_eq!(call(&mut m, 79, &[(-100i64) as u64, 0x2b00, 0x3500, 0]), 0);
        assert_eq!(m.memory.read(0x3510, 4, crate::Access::Read).unwrap() & 0o777, 0o640);
        // Operations on the link itself leave the real file alone, and link targets stay literal.
        let link = format!("/proc/self/fd/{dir}");
        string(&mut m, 0x2800, &link);
        assert_ne!(call(&mut m, 35, &[(-100i64) as u64, 0x2800, 0x200]), 0);
        assert_eq!(call(&mut m, 79, &[(-100i64) as u64, 0x2700, 0x3300, 0]), 0);
        assert_ne!(call(&mut m, 79, &[(-100i64) as u64, 0x2800, 0x3300, 0x100]), 0);
        string(&mut m, 0x2900, "/tmp/keeps-text");
        assert_eq!(call(&mut m, 36, &[0x2800, (-100i64) as u64, 0x2900]), 0);
        assert_eq!(call(&mut m, 78, &[(-100i64) as u64, 0x2900, 0x3400, 64]), link.len() as i64);
        assert_eq!(m.memory.bytes(0x3400, link.len()).unwrap(), link.as_bytes());
        // O_DIRECTORY still applies, and a missing path still fails.
        string(&mut m, 0x2400, "/etc/value");
        assert_eq!(call(&mut m, 56, &[(-100i64) as u64, 0x2400, FLAGS | 0x4000, 0]), -20);
        string(&mut m, 0x2500, "/etc/missing");
        assert_eq!(call(&mut m, 56, &[(-100i64) as u64, 0x2500, FLAGS, 0]), -2);
    }
    #[test]
    fn long_strings_are_errors_and_execve_takes_linux_sized_arguments() {
        let mut m = machine();
        // A path past PATH_MAX is a guest error, not the end of the machine.
        m.memory.write_bytes(0x4000, &[b'a'; 5000]).unwrap();
        m.memory.write(0x4000 + 5000, 1, 0).unwrap();
        assert_eq!(call(&mut m, 56, &[(-100i64) as u64, 0x4000, 0, 0]), -36);
        // The same string is a fine argument: exec gets far enough to find no such program.
        string(&mut m, 0x2000, "/missing");
        m.memory.write(0x2100, 8, 0x4000).unwrap();
        m.memory.write(0x2108, 8, 0).unwrap();
        assert_eq!(call(&mut m, 221, &[0x2000, 0x2100, 0]), -2);
        // Over the limit, it is E2BIG.
        let long = call(&mut m, 222, &[0, 256 * 1024, 3, 0x22, u64::MAX, 0]) as u64;
        m.memory.write_bytes(long, &[b'a'; 200 * 1024]).unwrap();
        m.memory.write(0x2100, 8, long).unwrap();
        assert_eq!(call(&mut m, 221, &[0x2000, 0x2100, 0]), -7);
    }
    #[test]
    fn signals_end_a_partial_send_with_its_count_even_with_sa_restart() {
        let mut m = machine();
        m.memory.protect(0x1000, 4096, READ | WRITE | EXEC).unwrap();
        m.cpu.pc = 0x1004;
        assert_eq!(call(&mut m, 199, &[1, 1, 0, 0x2000]), 0);
        let left = m.memory.read(0x2000, 4, crate::Access::Read).unwrap();
        let source = call(&mut m, 222, &[0, 4 << 20, 3, 0x22, u64::MAX, 0]) as u64;
        m.memory.write(source, 1, 1).unwrap();
        call(&mut m, 64, &[left, source, 4 << 20]);
        let l = m.linux.as_mut().unwrap();
        let sent = l.partial_send as u64;
        assert!(sent > 0 && l.blocked.is_some());
        l.signals.borrow_mut().insert(10, [0x1000, 0x10000000, 0, 0]);
        l.pending.insert(10, [1, 0, 0]);
        m.deliver_signal().unwrap();
        let l = m.linux.as_ref().unwrap();
        assert_eq!(l.partial_send, 0);
        assert!(l.blocked.is_none());
        // The handler runs with the send finished: x0 in its frame's mcontext is the count.
        assert_eq!(m.memory.read(m.cpu.sp() + 312, 8, crate::Access::Read).unwrap(), sent);
    }
    #[test]
    fn failed_epoll_copies_leave_events_pending() {
        let mut m = machine();
        let epoll = call(&mut m, 20, &[0]) as u64;
        let event = call(&mut m, 19, &[1, 0]) as u64;
        m.memory.write(0x2000, 4, 1 | 1 << 30 | 1 << 31).unwrap();
        assert_eq!(call(&mut m, 21, &[epoll, 1, event, 0x2000]), 0);
        assert_eq!(call(&mut m, 22, &[epoll, 0x7000_0000, 8, 0, 0, 0]), -14);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 1);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 0);
    }
    #[test]
    fn positioned_and_sendfile_io_re_arm_edge_triggered_watches() {
        let mut m = machine();
        assert_eq!(call(&mut m, 59, &[0x2100, 0]), 0);
        let read = m.memory.read(0x2100, 4, crate::Access::Read).unwrap();
        let write = m.memory.read(0x2104, 4, crate::Access::Read).unwrap();
        string(&mut m, 0x2200, "/etc/value");
        let file = call(&mut m, 56, &[(-100i64) as u64, 0x2200, 0, 0]) as u64;
        let epoll = call(&mut m, 20, &[0]) as u64;
        m.memory.write(0x2000, 4, 4 | 1 << 31).unwrap();
        assert_eq!(call(&mut m, 21, &[epoll, 1, write, 0x2000]), 0);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 1);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 0);
        assert!(call(&mut m, 71, &[write, file, 0, 2]) > 0);
        assert_eq!(call(&mut m, 22, &[epoll, 0x3000, 8, 0, 0, 0]), 1);
        assert!(read > 2);
    }
    #[test]
    fn getrusage_counts_each_process_and_thread_separately() {
        let mut m = machine();
        m.steps = 1_024_000;
        assert!(call(&mut m, 220, &[17, 0, 0, 0, 0]) > 0);
        // The parent's work so far is its own; once scheduled, the child counts from zero.
        m.schedule_child_for_test();
        m.steps += 512_000;
        assert_eq!(call(&mut m, 165, &[0, 0x2000]), 0);
        assert_eq!(m.memory.read(0x2008, 8, crate::Access::Read).unwrap(), 5_120);
        m.schedule_child_for_test();
        assert_eq!(call(&mut m, 165, &[0, 0x2000]), 0);
        assert_eq!(m.memory.read(0x2008, 8, crate::Access::Read).unwrap(), 10_240);
    }
    #[test]
    fn getrusage_reports_instructions_as_user_time_and_rejects_unknown_targets() {
        let mut m = machine();
        m.steps = 250_000_000;
        assert_eq!(call(&mut m, 165, &[0, 0x2000]), 0);
        assert_eq!(m.memory.read(0x2000, 8, crate::Access::Read).unwrap(), 2);
        assert_eq!(m.memory.read(0x2008, 8, crate::Access::Read).unwrap(), 500_000);
        assert_eq!(call(&mut m, 165, &[u64::MAX, 0x2000]), 0);
        assert_eq!(m.memory.read(0x2000, 8, crate::Access::Read).unwrap(), 0);
        assert_eq!(call(&mut m, 165, &[2, 0x2000]), -22);
    }

    impl Machine {
        /// Forces a switch to the other task, as a preemption point would.
        fn schedule_child_for_test(&mut self) {
            self.steps = self.steps.next_multiple_of(PREEMPT_QUANTUM);
            self.schedule().unwrap();
        }
    }
    fn call(m: &mut Machine, n: u64, args: &[u64]) -> i64 {
        m.cpu.x[..args.len()].copy_from_slice(args);
        m.cpu.x[8] = n;
        m.linux_syscall().unwrap();
        m.cpu.x[0] as i64
    }
    fn string(m: &mut Machine, at: u64, value: &str) {
        m.memory.write_bytes(at, format!("{value}\0").as_bytes()).unwrap();
    }
    #[test]
    fn native_file_failures_can_abort_without_publishing_or_leaking_staging() {
        let mut m = machine();
        let directory = std::env::temp_dir().join(format!("senko-native-abort-{}", std::process::id()));
        std::fs::create_dir(&directory).unwrap();
        m.configure_native_directory(&directory).unwrap();
        m.register_native_commands(&[NativeCommand { path: "/tmp/native".into(), handler: "test".into() }]).unwrap();
        string(&mut m, 0x2000, "/tmp/native");
        string(&mut m, 0x3000, "worker");
        assert_eq!(call(&mut m, 167, &[15, 0x3000]), 0);
        assert_eq!(call(&mut m, 221, &[0x2000, 0, 0]), 0);
        // Exec names the task after the executed program, replacing PR_SET_NAME's value.
        assert_eq!(m.linux.as_ref().unwrap().name, *b"native\0\0\0\0\0\0\0\0\0\0");
        let job = m.take_native_request().unwrap();
        let path = m.native_path(job.id, "/tmp/new", true).unwrap();
        std::fs::write(&path, vec![1; 5000]).unwrap();
        assert!(m.finish_native(job.id, 0).is_err());
        assert!(m.native_pending(job.id));
        assert!(path.exists());
        assert!(m.abort_native(job.id, 125));
        assert_eq!(m.exited.unwrap().code, 125);
        assert!(!path.exists());
        assert!(m.linux.as_ref().unwrap().fs.borrow_mut().lookup("/", "/tmp/new", true).is_err());
        assert!(matches!(m.native_path(job.id, "/etc/value", false), Err(Error::Cancelled)));
        assert!(!m.finish_native(job.id, 0).unwrap());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 0);
        std::fs::remove_dir(directory).unwrap();
    }
    #[test]
    fn native_exec_keeps_host_handler_identity_streams_stdin_and_ignores_late_results() {
        let mut m = machine();
        m.register_native_commands(&[NativeCommand { path: "/tmp/native".into(), handler: "trusted-handler".into() }]).unwrap();
        m.open_stdin();
        string(&mut m, 0x2000, "/tmp/native");
        string(&mut m, 0x2200, "forged-handler");
        string(&mut m, 0x2300, "SENKO_SESSION_ID=forged");
        m.memory.write(0x2800, 8, 0x2200).unwrap();
        m.memory.write(0x2808, 8, 0).unwrap();
        m.memory.write(0x2900, 8, 0x2300).unwrap();
        m.memory.write(0x2908, 8, 0).unwrap();
        assert_eq!(call(&mut m, 221, &[0x2000, 0x2800, 0x2900]), 0);
        let job = m.take_native_request().unwrap();
        assert_eq!(job.handler, "trusted-handler");
        assert_eq!(job.args, ["forged-handler"]);
        assert_eq!(job.env, ["SENKO_SESSION_ID=forged"]);
        assert!(m.take_native_request().is_none());
        assert_eq!(m.native_read(job.id, 64).unwrap(), NativeIo::Waiting);
        m.write_stdin(b"input").unwrap();
        assert_eq!(m.native_read(job.id, 64).unwrap(), NativeIo::Read(b"input".to_vec()));
        m.close_stdin();
        assert_eq!(m.native_read(job.id, 64).unwrap(), NativeIo::Read(Vec::new()));
        assert_eq!(m.native_write(job.id, 1, b"output").unwrap(), NativeIo::Written(6));
        assert_eq!(m.native_write(job.id, 2, b"diagnostic").unwrap(), NativeIo::Written(10));
        assert_eq!(m.take_stdout(), b"output");
        assert_eq!(m.take_stderr(), b"diagnostic");
        assert!(m.complete_native(job.id, 7));
        assert_eq!(m.exited.unwrap().code, 7);
        assert!(!m.complete_native(job.id, 0));
        assert_eq!(m.native_write(job.id, 1, b"late").unwrap(), NativeIo::Cancelled);
        assert!(m.take_stdout().is_empty());
    }
    #[test]
    fn native_exec_releases_vfork_parent_and_wait_reports_native_status() {
        let mut m = machine();
        m.register_native_commands(&[NativeCommand { path: "/tmp/native".into(), handler: "test".into() }]).unwrap();
        string(&mut m, 0x2000, "/tmp/native");
        assert_eq!(call(&mut m, 220, &[0x4111, 0]), 2);
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 2);
        assert_eq!(call(&mut m, 221, &[0x2000, 0, 0]), 0);
        assert!(m.children[0].linux.blocked.is_none());
        assert!(!m.memory.same_space(&m.children[0].memory));
        let job = m.take_native_request().unwrap();
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 1);
        assert_eq!(call(&mut m, 260, &[2, 0x3000, 1, 0]), 0);
        assert!(m.complete_native(job.id, 23));
        assert!(m.exited.is_none());
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 1);
        assert_eq!(call(&mut m, 260, &[2, 0x3000, 0, 0]), 2);
        assert_eq!(m.memory.read(0x3000, 4, Access::Read).unwrap(), 23 << 8);
    }
    #[test]
    fn native_pipe_close_delivers_sigpipe_and_cancels_host_work() {
        let mut m = machine();
        m.register_native_commands(&[NativeCommand { path: "/tmp/native".into(), handler: "test".into() }]).unwrap();
        assert_eq!(call(&mut m, 59, &[0x3000, 0]), 0);
        let reader = m.memory.read(0x3000, 4, Access::Read).unwrap();
        let writer = m.memory.read(0x3004, 4, Access::Read).unwrap();
        assert_eq!(call(&mut m, 24, &[writer, 1, 0]), 1);
        assert_eq!(call(&mut m, 57, &[reader]), 0);
        assert_eq!(call(&mut m, 57, &[writer]), 0);
        string(&mut m, 0x2000, "/tmp/native");
        assert_eq!(call(&mut m, 221, &[0x2000, 0, 0]), 0);
        let job = m.take_native_request().unwrap();
        assert_eq!(m.native_write(job.id, 1, b"closed pipe").unwrap(), NativeIo::Cancelled);
        assert_eq!(m.exited.unwrap().code, 141);
        assert!(!m.complete_native(job.id, 0));
    }
    #[test]
    fn native_jobs_honor_cloexec_stop_continue_and_terminal_kill() {
        let mut m = machine();
        m.enable_terminal(80, 24).unwrap();
        m.register_native_commands(&[NativeCommand { path: "/tmp/native".into(), handler: "test".into() }]).unwrap();
        assert_eq!(call(&mut m, 25, &[2, 2, 1]), 0); // FD_CLOEXEC on stderr only.
        string(&mut m, 0x2000, "/tmp/native");
        assert_eq!(call(&mut m, 221, &[0x2000, 0, 0]), 0);
        let job = m.take_native_request().unwrap();
        assert_eq!(m.native_write(job.id, 2, b"closed").unwrap(), NativeIo::Errno(-9));
        let cancel = std::sync::atomic::AtomicBool::new(false);
        m.terminal_signal(1, 19);
        assert_eq!(m.run_slice(&cancel, 100).unwrap(), crate::RunState::Waiting);
        assert_eq!(m.native_write(job.id, 1, b"paused").unwrap(), NativeIo::Waiting);
        m.terminal_signal(1, 18);
        assert_eq!(m.native_write(job.id, 1, b"resumed").unwrap(), NativeIo::Written(7));
        m.terminal_signal(1, 2);
        let crate::RunState::Exited(exit) = m.run_slice(&cancel, 100).unwrap() else {
            panic!("native process did not exit");
        };
        assert_eq!(exit.code, 130);
        assert!(!m.native_pending(job.id));
        assert!(!m.complete_native(job.id, 0));
    }
    #[test]
    fn virtual_devices_report_linux_numbers_and_never_open_guest_host_paths() {
        let mut m = machine();
        for device in [0x103, 0x105, 0x107, 0x108, 0x109] {
            {
                let mut fs = m.linux.as_ref().unwrap().fs.borrow_mut();
                let id = fs.lookup("/", "/etc/value", true).unwrap();
                fs.nodes[id].contents = Contents::Special(device);
                fs.nodes[id].mode = 0o20666;
            }
            string(&mut m, 0x2000, "/etc/value");
            let fd = call(&mut m, 56, &[(-100i64) as u64, 0x2000, 2, 0]) as u64;
            assert_eq!(call(&mut m, 80, &[fd, 0x3000]), 0);
            assert_eq!(m.memory.read(0x3020, 8, Access::Read).unwrap(), u64::from(device));
            let size = if device == 0x103 { 0 } else { 8 };
            assert_eq!(call(&mut m, 63, &[fd, 0x4000, 8]), size);
            if matches!(device, 0x105 | 0x107) {
                assert_eq!(m.memory.read(0x4000, 8, Access::Read).unwrap(), 0);
            }
            assert_eq!(call(&mut m, 67, &[fd, 0x4000, 8, 99]), size);
            assert_eq!(call(&mut m, 64, &[fd, 0x4000, 8]), if device == 0x107 { -28 } else { 8 });
            assert_eq!(call(&mut m, 62, &[fd, 123, 0]), 0);
            assert_eq!(call(&mut m, 63, &[fd, 0x5000, u64::MAX]), if device == 0x103 { 0 } else { 65536 });
            assert_eq!(call(&mut m, 57, &[fd]), 0);
        }
    }
    #[test]
    fn zero_devices_fill_large_unaligned_buffers_without_overwriting_the_edges() {
        let mut m = machine();
        let start = 0x4001;
        let len = 65536 + 17;
        for device in [0x105, 0x107] {
            m.memory.write_bytes(start - 1, &vec![0xaa; len + 2]).unwrap();
            assert_eq!(m.read_device(device, start, len as u64), Ok(len as i64));
            let bytes = m.memory.bytes(start - 1, len + 2).unwrap();
            assert_eq!(bytes[0], 0xaa);
            assert!(bytes[1..=len].iter().all(|&b| b == 0));
            assert_eq!(bytes[len + 1], 0xaa);
        }
    }
    #[test]
    fn flock_excludes_other_open_files_until_the_holder_closes() {
        let mut m = machine();
        string(&mut m, 0x2000, "/etc/value");
        let first = call(&mut m, 56, &[(-100i64) as u64, 0x2000, 2, 0]) as u64;
        let second = call(&mut m, 56, &[(-100i64) as u64, 0x2000, 2, 0]) as u64;
        assert_eq!(call(&mut m, 32, &[first, 2 | 4]), 0);
        // A dup shares the open file, and with it the lock.
        let dup = call(&mut m, 23, &[first]) as u64;
        assert_eq!(call(&mut m, 32, &[dup, 2 | 4]), 0);
        assert_eq!(call(&mut m, 32, &[second, 2 | 4]), -11);
        assert_eq!(call(&mut m, 32, &[second, 1 | 4]), -11);
        call(&mut m, 32, &[second, 2]);
        assert!(matches!(m.linux.as_ref().unwrap().blocked, Some(Block::Sleep)));
        assert_eq!(call(&mut m, 32, &[first, 8]), 0);
        assert_eq!(call(&mut m, 32, &[second, 1 | 4]), 0);
        assert_eq!(call(&mut m, 32, &[first, 1 | 4]), 0);
        assert_eq!(call(&mut m, 32, &[first, 2 | 4]), -11);
        assert_eq!(call(&mut m, 32, &[second, 8]), 0);
        // Closing every fd of the open file releases its lock.
        assert_eq!(call(&mut m, 32, &[first, 2 | 4]), 0);
        assert_eq!(call(&mut m, 57, &[first]), 0);
        assert_eq!(call(&mut m, 32, &[second, 2 | 4]), -11);
        assert_eq!(call(&mut m, 57, &[dup]), 0);
        assert_eq!(call(&mut m, 32, &[second, 2 | 4]), 0);
        assert_eq!(call(&mut m, 32, &[second, 16]), -22);
        // Record locks report no conflict and are granted.
        m.memory.write(0x3000, 2, 1).unwrap();
        assert_eq!(call(&mut m, 25, &[second, 5, 0x3000]), 0);
        assert_eq!(m.memory.read(0x3000, 2, Access::Read).unwrap(), 2);
        assert_eq!(call(&mut m, 25, &[second, 6, 0x3000]), 0);
    }
    #[test]
    fn pselect_reports_ready_sets_and_clears_them_on_timeout() {
        let mut m = machine();
        assert_eq!(call(&mut m, 59, &[0x2000, 0]), 0);
        let read = m.memory.read(0x2000, 4, Access::Read).unwrap();
        let write = m.memory.read(0x2004, 4, Access::Read).unwrap();
        let bit = |fd: u64| 1u64 << fd;
        // Zero timeout, nothing to read yet: the read set comes back empty.
        m.memory.write_bytes(0x3000, &[0; 16]).unwrap();
        m.memory.write(0x3100, 8, bit(read)).unwrap();
        m.memory.write(0x3200, 8, bit(write)).unwrap();
        m.memory.write_bytes(0x3300, &[0; 16]).unwrap();
        assert_eq!(call(&mut m, 72, &[read + 1, 0x3100, 0, 0, 0x3000, 0]), 0);
        assert_eq!(m.memory.read(0x3100, 8, Access::Read).unwrap(), 0);
        // musl passes a sigmask pair with a null set.
        m.memory.write(0x3100, 8, bit(read)).unwrap();
        assert_eq!(call(&mut m, 72, &[write + 1, 0x3100, 0x3200, 0, 0x3000, 0x3300]), 1);
        assert_eq!(m.memory.read(0x3100, 8, Access::Read).unwrap(), 0);
        assert_eq!(m.memory.read(0x3200, 8, Access::Read).unwrap(), bit(write));
        m.memory.write_bytes(0x4000, b"x").unwrap();
        assert_eq!(call(&mut m, 64, &[write, 0x4000, 1]), 1);
        m.memory.write(0x3100, 8, bit(read)).unwrap();
        assert_eq!(call(&mut m, 72, &[read + 1, 0x3100, 0, 0, 0, 0]), 1);
        assert_eq!(m.memory.read(0x3100, 8, Access::Read).unwrap(), bit(read));
        // An unopened fd in a set is EBADF; a real signal mask is not supported.
        m.memory.write(0x3100, 8, bit(40)).unwrap();
        assert_eq!(call(&mut m, 72, &[41, 0x3100, 0, 0, 0x3000, 0]), -9);
        m.memory.write(0x3300, 8, 0x3400).unwrap();
        m.memory.write(0x3100, 8, bit(read)).unwrap();
        assert_eq!(call(&mut m, 72, &[read + 1, 0x3100, 0, 0, 0x3000, 0x3300]), -95);
    }
    #[test]
    fn fchdir_moves_to_an_open_directory_and_rejects_files() {
        let mut m = machine();
        string(&mut m, 0x2000, "/etc");
        let dir = call(&mut m, 56, &[(-100i64) as u64, 0x2000, 0x4000, 0]) as u64;
        string(&mut m, 0x2100, "/etc/value");
        let file = call(&mut m, 56, &[(-100i64) as u64, 0x2100, 0, 0]) as u64;
        assert_eq!(call(&mut m, 50, &[file]), -20);
        assert_eq!(call(&mut m, 50, &[99]), -9);
        assert_eq!(call(&mut m, 50, &[dir]), 0);
        assert_eq!(m.linux.as_ref().unwrap().cwd, "/etc");
    }
    #[test]
    fn dev_gains_every_implemented_device_once() {
        let mut m = machine();
        {
            let mut fs = m.linux.as_ref().unwrap().fs.borrow_mut();
            if fs.lookup("/", "/dev", true).is_err() {
                fs.mkdir("/", "/dev", 0o755).unwrap();
            }
            fs.ensure_devices().unwrap();
            let count = fs.names.len();
            fs.ensure_devices().unwrap();
            assert_eq!(fs.names.len(), count);
        }
        for (path, expected) in [("/dev/zero", 0x105), ("/dev/full", 0x107), ("/dev/random", 0x108), ("/dev/urandom", 0x109)] {
            string(&mut m, 0x2000, path);
            let fd = call(&mut m, 56, &[(-100i64) as u64, 0x2000, 0, 0]) as u64;
            assert_eq!(call(&mut m, 80, &[fd, 0x3000]), 0);
            assert_eq!(m.memory.read(0x3020, 8, Access::Read).unwrap(), expected);
            assert_eq!(call(&mut m, 63, &[fd, 0x4000, 16]), 16);
            assert_eq!(call(&mut m, 57, &[fd]), 0);
        }
    }
    #[test]
    fn madvise_dontfork_excludes_only_selected_pages_and_dofork_restores_inheritance() {
        let mut m = machine();
        let address = call(&mut m, 222, &[0, 4096, 3, 0x22, u64::MAX, 0]) as u64;
        m.memory.write(address, 8, 123).unwrap();
        assert_eq!(call(&mut m, 233, &[address, 4096, 10]), 0);
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        assert!(m.children[0].memory.read(address, 8, Access::Read).is_err());
        assert_eq!(m.memory.read(address, 8, Access::Read), Ok(123));
        assert_eq!(call(&mut m, 233, &[address, 4096, 11]), 0);
        assert_eq!(call(&mut m, 220, &[17, 0]), 3);
        assert_eq!(m.children[1].memory.read(address, 8, Access::Read), Ok(123));
        assert_eq!(call(&mut m, 233, &[address + 1, 4096, 10]), -22);
        assert_eq!(call(&mut m, 233, &[address, 8192, 10]), -12);
        assert_eq!(call(&mut m, 233, &[address, 4096, 18]), -95);
    }
    #[test]
    fn preadv_and_pwritev_use_their_offset_without_moving_the_file_offset() {
        let mut m = machine();
        string(&mut m, 0x1000, "/etc/vector");
        let fd = call(&mut m, 56, &[(-100i64) as u64, 0x1000, 0x42, 0o644]) as u64;
        m.memory.write_bytes(0x2000, b"headerpayload").unwrap();
        for (i, (address, len)) in [(0x2000u64, 6u64), (0x2006, 7)].into_iter().enumerate() {
            m.memory.write(0x3000 + i as u64 * 16, 8, address).unwrap();
            m.memory.write(0x3008 + i as u64 * 16, 8, len).unwrap();
        }
        assert_eq!(call(&mut m, 70, &[fd, 0x3000, 2, 4]), 13);
        assert_eq!(call(&mut m, 62, &[fd, 0, 1]), 0);
        for (i, (address, len)) in [(0x4000u64, 3u64), (0x4003, 20)].into_iter().enumerate() {
            m.memory.write(0x5000 + i as u64 * 16, 8, address).unwrap();
            m.memory.write(0x5008 + i as u64 * 16, 8, len).unwrap();
        }
        assert_eq!(call(&mut m, 69, &[fd, 0x5000, 2, 1]), 16);
        assert_eq!(m.memory.bytes(0x4000, 16).unwrap(), b"\0\0\0headerpayload");
        assert_eq!(call(&mut m, 69, &[fd, 0x5000, 1025, 0]), -22);
        // A fault in a later buffer reports the bytes already transferred; in the first, EFAULT.
        m.memory.write(0x5010, 8, 0xdead_0000).unwrap();
        assert_eq!(call(&mut m, 69, &[fd, 0x5000, 2, 0]), 3);
        assert_eq!(call(&mut m, 70, &[fd, 0x5010, 1, 0]), -14);
    }
    #[test]
    fn process_information_calls_report_this_machine() {
        let mut m = machine();
        assert_eq!(call(&mut m, 179, &[0x2000]), 0);
        assert_eq!(m.memory.read(0x2020, 8, Access::Read), Ok(m.limits.memory_bytes as u64));
        assert!(m.memory.read(0x2028, 8, Access::Read).unwrap() <= m.limits.memory_bytes as u64);
        assert_eq!(m.memory.read(0x2068, 4, Access::Read), Ok(1));
        assert_eq!(call(&mut m, 123, &[0, 128, 0x3000]), 8);
        assert_eq!(m.memory.read(0x3000, 8, Access::Read), Ok(1));
        assert_eq!(call(&mut m, 123, &[0, 4, 0x3000]), -22);
        string(&mut m, 0x4000, "worker-thread-name-too-long");
        assert_eq!(call(&mut m, 167, &[15, 0x4000]), 0);
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        assert_eq!(call(&mut m, 167, &[16, 0x5000]), 0);
        assert_eq!(m.memory.bytes(0x5000, 16).unwrap(), b"worker-thread-n\0");
        assert_eq!(m.children[0].linux.name, *b"worker-thread-n\0");
        m.memory.write_bytes(0x6000, &[0; 8]).unwrap();
        assert_eq!(call(&mut m, 90, &[0x6000, 0]), 0);
        assert_eq!(m.memory.read(0x6000, 4, Access::Read), Ok(0x20080522));
        m.memory.write_bytes(0x7000, &[0xff; 24]).unwrap();
        assert_eq!(call(&mut m, 90, &[0x6000, 0x7000]), 0);
        assert_eq!(m.memory.bytes(0x7000, 24).unwrap(), [0; 24]);
    }
    #[test]
    fn mmap_accepts_linux_hint_flags_and_honours_fixed_noreplace() {
        let mut m = machine();
        let stack = call(&mut m, 222, &[0, 0x4000, 3, 0x20022 | 0x8000, u64::MAX, 0]);
        assert!(stack > 0);
        assert_eq!(call(&mut m, 222, &[stack as u64, 4096, 3, 0x100022, u64::MAX, 0]), -17);
        let free = stack as u64 + 0x10000;
        assert_eq!(call(&mut m, 222, &[free, 4096, 3, 0x100022, u64::MAX, 0]), free as i64);
        assert_eq!(call(&mut m, 222, &[0, 4096, 3, 0x200022, u64::MAX, 0]), -38);
        // A writable reservation larger than the budget needs MAP_NORESERVE; its pages are charged on use.
        let used = m.memory_bytes();
        m.set_memory_limit(used + 64 * 4096).unwrap();
        assert_eq!(call(&mut m, 222, &[0, 128 << 20, 3, 0x22, u64::MAX, 0]), -12);
        let reserved = call(&mut m, 222, &[0, 128 << 20, 3, 0x4022, u64::MAX, 0]);
        assert!(reserved > 0);
        m.memory.write(reserved as u64 + (100 << 20), 8, 1).unwrap();
        assert_eq!(m.memory_bytes(), used + 4096);
    }
    #[test]
    fn a_large_private_file_mapping_loads_its_pages_on_touch() {
        let mut m = machine();
        let size = crate::fs::DEMAND_PAGE_MIN + 3 * 4096;
        let data: Vec<u8> = (0..size).map(|i| (i / 4096) as u8).collect();
        {
            let l = m.linux.as_ref().unwrap();
            let mut fs = l.fs.borrow_mut();
            fs.set_budget(2 * size);
            let (id, _) = fs.open("/", "/tmp/big", 0x41, 0o644).unwrap();
            fs.write(id, 0, &data).unwrap();
        }
        string(&mut m, 0x1000, "/tmp/big");
        let fd = call(&mut m, 56, &[(-100i64) as u64, 0x1000, 0, 0]) as u64;
        let used = m.memory_bytes();
        // Read-only, private, one page into the file: nothing is charged until a page is read.
        let length = crate::fs::DEMAND_PAGE_MIN as u64 + 4096;
        let at = call(&mut m, 222, &[0, length, 1, 2, fd, 4096]) as u64;
        assert!((at as i64) > 0);
        assert_eq!(m.memory_bytes(), used);
        assert_eq!(m.memory.read(at + 5 * 4096, 1, Access::Read), Ok(6));
        assert_eq!(m.memory_bytes(), used + 4096);
        // The same range mapped again over it, as MAP_FIXED, replaces the first mapping.
        assert_eq!(call(&mut m, 222, &[at, length, 5, 0x12, fd, 4096]) as u64, at);
        assert_eq!(m.memory_bytes(), used);
        assert_eq!(m.memory.read(at + 7 * 4096, 1, Access::Execute), Ok(8));
        assert!(m.memory.write(at, 1, 1).is_err());
        assert_eq!(call(&mut m, 215, &[at, length]), 0);
        assert_eq!(m.memory_bytes(), used);
    }
    fn map_test_file(m: &mut Machine, pages: u64) {
        let data = Rc::new(crate::fs::Data::from(vec![7u8; (pages * 4096) as usize]));
        m.memory.map_file(0x4000_0000, pages * 4096, READ, data, 0, false).unwrap();
        for page in 0..pages {
            assert_eq!(m.memory.read(0x4000_0000 + page * 4096, 1, Access::Read), Ok(7));
        }
    }
    #[test]
    fn a_lower_memory_limit_drops_unmodified_file_pages_first() {
        let mut m = machine();
        m.memory.write(0x1000, 8, 1).unwrap();
        map_test_file(&mut m, 64);
        assert_eq!(m.memory_bytes(), 65 * 4096);
        // Another session took part of the shared pool: this one shrinks and keeps working.
        m.set_memory_limit(8 * 4096).unwrap();
        assert!(m.memory_bytes() <= 8 * 4096);
        for page in 0..64 {
            assert_eq!(m.memory.read(0x4000_0000 + page * 4096, 1, Access::Read), Ok(7));
        }
        assert_eq!(m.memory.read(0x1000, 8, Access::Read), Ok(1));
        assert!(m.set_memory_limit(0).is_err());
    }
    #[test]
    fn fork_and_the_other_process_use_the_room_of_unmodified_file_pages() {
        let mut m = machine();
        m.memory.write(0x1000, 8, 1).unwrap();
        map_test_file(&mut m, 64);
        m.set_memory_limit(66 * 4096).unwrap();
        assert!(call(&mut m, 220, &[17, 0, 0, 0, 0]) > 0);
        assert!(m.memory_bytes() <= 66 * 4096);
        for page in 0..64 {
            call(&mut m, 172, &[]); // Any system call shares the limit out again.
            m.memory.read(0x4000_0000 + page * 4096, 1, Access::Read).unwrap_or_else(|_| {
                assert!(m.reclaim_elsewhere());
                m.memory.read(0x4000_0000 + page * 4096, 1, Access::Read).unwrap()
            });
            assert!(m.memory_bytes() <= 66 * 4096);
        }
    }
    #[test]
    fn an_arena_within_the_whole_limit_is_granted_when_less_is_free() {
        let mut m = machine();
        m.memory.write(0x1000, 8, 1).unwrap();
        let used = m.memory_bytes();
        assert_eq!(used, 4096);
        m.set_memory_limit(96 << 20).unwrap();
        // The whole limit, with a page already in use: granted, and charged only when written.
        let at = call(&mut m, 222, &[0, 96 << 20, 3, 0x22, u64::MAX, 0]);
        assert!(at > 0);
        assert_eq!(m.memory_bytes(), used);
        m.memory.write(at as u64 + (50 << 20), 8, 1).unwrap();
        assert_eq!(m.memory_bytes(), used + 4096);
        // Beyond the whole limit it is refused, and so is a small mapping that doesn't fit what is free.
        assert_eq!(call(&mut m, 222, &[0, (96 << 20) + 4096, 3, 0x22, u64::MAX, 0]), -12);
        m.set_memory_limit(used + 4096 + 64 * 4096).unwrap();
        assert_eq!(call(&mut m, 222, &[0, 65 * 4096, 3, 0x22, u64::MAX, 0]), -12);
        assert!(call(&mut m, 222, &[0, 64 * 4096, 3, 0x22, u64::MAX, 0]) > 0);
    }
    #[test]
    fn proc_self_exe_links_to_the_running_program() {
        let mut m = machine();
        string(&mut m, 0x1000, "/proc/self/exe");
        assert_eq!(call(&mut m, 78, &[(-100i64) as u64, 0x1000, 0x2000, 64]), -2);
        m.linux.as_mut().unwrap().exe = "/etc/value".into();
        assert_eq!(call(&mut m, 78, &[(-100i64) as u64, 0x1000, 0x2000, 64]), 10);
        assert_eq!(m.memory.bytes(0x2000, 10).unwrap(), b"/etc/value");
        let fd = call(&mut m, 56, &[(-100i64) as u64, 0x1000, 0, 0]);
        assert!(fd >= 0);
        string(&mut m, 0x3000, "/etc/value");
        let direct = call(&mut m, 56, &[(-100i64) as u64, 0x3000, 0, 0]);
        assert_eq!(call(&mut m, 80, &[fd as u64, 0x4000]), 0);
        assert_eq!(call(&mut m, 80, &[direct as u64, 0x5000]), 0);
        assert_eq!(m.memory.bytes(0x4000, 16).unwrap(), m.memory.bytes(0x5000, 16).unwrap());
    }
    #[test]
    fn madvise_dontneed_restores_mapped_contents_and_keeps_shared_and_forked_pages() {
        let mut m = machine();
        let private = call(&mut m, 222, &[0, 8192, 3, 0x22, u64::MAX, 0]) as u64;
        let shared = call(&mut m, 222, &[0, 4096, 3, 0x21, u64::MAX, 0]) as u64;
        m.memory.write(private, 8, 123).unwrap();
        m.memory.write(shared, 8, 456).unwrap();
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        assert_eq!(call(&mut m, 233, &[private, 8192, 4]), 0);
        assert_eq!(call(&mut m, 233, &[shared, 4096, 4]), 0);
        assert_eq!(m.memory.read(private, 8, Access::Read), Ok(0));
        assert_eq!(m.memory.read(shared, 8, Access::Read), Ok(456));
        assert_eq!(m.children[0].memory.read(private, 8, Access::Read), Ok(123));
        m.memory.write(private, 8, 7).unwrap();
        assert_eq!(call(&mut m, 233, &[private, 4096, 8]), 0);
        assert_eq!(m.memory.read(private, 8, Access::Read), Ok(0));
        assert_eq!(call(&mut m, 233, &[shared, 4096, 8]), -22);
        assert_eq!(call(&mut m, 233, &[shared, 2 * 4096, 4]), -12);

        string(&mut m, 0x1000, "/etc/value");
        let fd = call(&mut m, 56, &[(-100i64) as u64, 0x1000, 0, 0]) as u64;
        let file = call(&mut m, 222, &[0, 4096, 3, 2, fd, 0]) as u64;
        m.memory.write(file, 1, u64::from(b'z')).unwrap();
        assert_eq!(call(&mut m, 233, &[file, 4096, 8]), -22);
        assert_eq!(call(&mut m, 233, &[file, 4096, 4]), 0);
        assert_eq!(m.memory.bytes(file, 4).unwrap(), b"abc\0");
        // A discarded private page reads the file's current contents, not those at mmap time.
        let writer = call(&mut m, 56, &[(-100i64) as u64, 0x1000, 2, 0]) as u64;
        m.memory.write(0x2000, 1, u64::from(b'X')).unwrap();
        assert_eq!(call(&mut m, 68, &[writer, 0x2000, 1, 1]), 1);
        assert_eq!(m.memory.bytes(file, 4).unwrap(), b"abc\0");
        assert_eq!(call(&mut m, 233, &[file, 4096, 4]), 0);
        assert_eq!(m.memory.bytes(file, 4).unwrap(), b"aXc\0");
    }
    #[test]
    fn readonly_shared_file_maps_track_writes_truncation_and_fork() {
        let mut m = machine();
        string(&mut m, 0x1000, "/etc/value");
        assert_eq!(call(&mut m, 56, &[(-100i64) as u64, 0x1000, 2, 0]), 3);
        let first = call(&mut m, 222, &[0, 4096, 1, 1, 3, 0]) as u64;
        let second = call(&mut m, 222, &[0, 8192, 1, 1, 3, 0]) as u64;
        assert_eq!(m.memory.bytes(first, 4).unwrap(), b"abc\0");
        assert!(m.memory.read(second + 4096, 1, Access::Read).is_err());
        assert_eq!(call(&mut m, 226, &[first, 4096, 3]), -13);
        assert!(m.memory.write(first, 1, 0).is_err());
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        string(&mut m, 0x1100, "xyz");
        assert_eq!(call(&mut m, 68, &[3, 0x1100, 3, 0]), 3);
        assert_eq!(m.memory.bytes(first, 3).unwrap(), b"xyz");
        assert_eq!(m.memory.bytes(second, 3).unwrap(), b"xyz");
        assert_eq!(m.children[0].memory.bytes(first, 3).unwrap(), b"xyz");
        assert_eq!(call(&mut m, 46, &[3, 0]), 0);
        assert!(m.memory.read(first, 1, Access::Read).is_err());
        assert!(m.children[0].memory.read(first, 1, Access::Read).is_err());
        assert_eq!(call(&mut m, 68, &[3, 0x1100, 3, 0]), 3);
        assert_eq!(m.memory.bytes(first, 4).unwrap(), b"xyz\0");
        assert_eq!(call(&mut m, 35, &[(-100i64) as u64, 0x1000, 0]), 0);
        assert_eq!(call(&mut m, 57, &[3]), 0);
        assert_eq!(m.memory.bytes(first, 3).unwrap(), b"xyz");
    }
    #[test]
    fn vfork_blocks_parent_shares_memory_and_defers_handlers_until_child_exit() {
        let mut m = machine();
        let pc = m.cpu.pc;
        assert_eq!(call(&mut m, 220, &[0x4111, 0]), 2);
        assert_eq!(m.cpu.pc, pc);
        assert!(m.memory.same_space(&m.children[0].memory));
        let parent = m.linux.as_mut().unwrap();
        parent.signals.borrow_mut().insert(10, [0x2000, 0, 0, 0]);
        parent.pending.insert(10, [0, 0, 0]);
        assert!(!Machine::ready(parent, &m.children, None));
        m.deliver_signal().unwrap();
        assert!(m.linux.as_ref().unwrap().pending.contains_key(&10));
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 2);
        m.memory.write(0x1800, 8, 42).unwrap();
        string(&mut m, 0x1000, "/missing");
        assert_eq!(call(&mut m, 221, &[0x1000, 0, 0]), -2);
        assert!(matches!(m.children[0].linux.blocked, Some(Block::Vfork(2))));
        m.exit_process(0, 0);
        assert!(m.children[0].linux.blocked.is_none());
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 1);
        assert_eq!(m.memory.read(0x1800, 8, Access::Read), Ok(42));
        assert_eq!(m.cpu.x[0], 2);
    }
    #[test]
    fn sendfile_updates_only_successful_offsets_and_rejects_bad_output() {
        let mut m = machine();
        string(&mut m, 0x1000, "/etc/value");
        string(&mut m, 0x1100, "/tmp/copy");
        let cwd = (-100i64) as u64;
        assert_eq!(call(&mut m, 56, &[cwd, 0x1000, 0, 0]), 3);
        assert_eq!(call(&mut m, 56, &[cwd, 0x1100, 0x42, 0o600]), 4);
        m.memory.write(0x1200, 8, 0).unwrap();
        assert_eq!(call(&mut m, 71, &[4, 3, 0x1200, 2]), 2);
        assert_eq!(m.memory.read(0x1200, 8, Access::Read), Ok(2));
        assert_eq!(call(&mut m, 62, &[3, 0, 1]), 0);
        assert_eq!(call(&mut m, 71, &[4, 3, u64::MAX, 1]), -14);
        assert_eq!(call(&mut m, 62, &[4, 0, 1]), 2);
        assert_eq!(call(&mut m, 71, &[4, 3, 0, 65536]), 3);
        assert_eq!(call(&mut m, 62, &[3, 0, 1]), 3);
        assert_eq!(call(&mut m, 67, &[4, 0x1300, 5, 0]), 5);
        assert_eq!(m.memory.bytes(0x1300, 5).unwrap(), b"ababc");
        assert_eq!(call(&mut m, 71, &[3, 3, 0, 1]), -22);
    }
    #[test]
    fn ownership_timestamps_and_sync_validate_inputs_before_mutation() {
        let mut m = machine();
        string(&mut m, 0x1000, "/etc/value");
        let at_cwd = (-100i64) as u64;
        assert_eq!(call(&mut m, 166, &[0o077]), 0o022);
        string(&mut m, 0x1600, "/tmp/private");
        assert_eq!(call(&mut m, 56, &[at_cwd, 0x1600, 0x42, 0o666]), 3);
        assert_eq!(call(&mut m, 79, &[at_cwd, 0x1600, 0x1200, 0]), 0);
        assert_eq!(m.memory.read(0x1210, 4, Access::Read).unwrap() & 0o777, 0o600);
        assert_eq!(call(&mut m, 57, &[3]), 0);
        assert_eq!(call(&mut m, 54, &[at_cwd, 0x1000, 123, 456, 0]), 0);
        assert_eq!(call(&mut m, 79, &[at_cwd, 0x1000, 0x1200, 0]), 0);
        assert_eq!(m.memory.read(0x1218, 4, Access::Read), Ok(123));
        assert_eq!(m.memory.read(0x121c, 4, Access::Read), Ok(456));
        assert_eq!(call(&mut m, 54, &[at_cwd, 0x1000, 999, 999, 1]), -22);
        for (offset, value) in [(0, 111), (8, 222), (16, 333), (24, 444)] {
            m.memory.write(0x1400 + offset, 8, value).unwrap();
        }
        assert_eq!(call(&mut m, 88, &[at_cwd, 0x1000, 0x1400, 0]), 0);
        assert_eq!(call(&mut m, 79, &[at_cwd, 0x1000, 0x1200, 0]), 0);
        assert_eq!(m.memory.read(0x1248, 8, Access::Read), Ok(111));
        assert_eq!(m.memory.read(0x1258, 8, Access::Read), Ok(333));
        m.memory.write(0x1418, 8, 1_000_000_000).unwrap();
        assert_eq!(call(&mut m, 88, &[at_cwd, 0x1000, 0x1400, 0]), -22);
        assert_eq!(call(&mut m, 56, &[at_cwd, 0x1000, 0, 0]), 3);
        for syscall in [82, 83, 267] {
            assert_eq!(call(&mut m, syscall, &[3]), 0);
            assert_eq!(call(&mut m, syscall, &[99]), -9);
        }
        assert_eq!(call(&mut m, 81, &[]), 0);
    }
    #[test]
    fn positioned_io_preserves_offsets_and_socketpair_needs_no_network_capability() {
        let mut m = machine();
        string(&mut m, 0x1000, "/tmp/positioned");
        assert_eq!(call(&mut m, 56, &[(-100i64) as u64, 0x1000, 0x42, 0o600]), 3);
        string(&mut m, 0x1100, "abcdef");
        assert_eq!(call(&mut m, 64, &[3, 0x1100, 6]), 6);
        assert_eq!(call(&mut m, 67, &[3, 0x1200, 2, 1]), 2);
        assert_eq!(m.memory.bytes(0x1200, 2).unwrap(), b"bc");
        assert_eq!(call(&mut m, 68, &[3, u64::MAX, 0, 500]), 0);
        assert_eq!(call(&mut m, 67, &[3, 0x1200, 10, 0]), 6);
        assert_eq!(call(&mut m, 68, &[3, 0x1100, 2, 2]), 2);
        assert_eq!(call(&mut m, 62, &[3, 0, 1]), 6);
        assert_eq!(call(&mut m, 67, &[3, 0x1200, 6, 0]), 6);
        assert_eq!(m.memory.bytes(0x1200, 6).unwrap(), b"ababef");
        assert_eq!(call(&mut m, 199, &[1, 1, 0, u64::MAX]), -14);
        assert_eq!(call(&mut m, 199, &[1, 1, 0, 0x1300]), 0);
        let first = m.memory.read(0x1300, 4, Access::Read).unwrap();
        let second = m.memory.read(0x1304, 4, Access::Read).unwrap();
        assert_eq!(call(&mut m, 64, &[first, 0x1100, 6]), 6);
        assert_eq!(call(&mut m, 63, &[second, 0x1400, 6]), 6);
        assert_eq!(m.memory.bytes(0x1400, 6).unwrap(), b"abcdef");
    }
    #[test]
    fn terminal_resize_targets_foreground_group_and_new_sessions_lose_control() {
        let mut m = machine();
        m.enable_terminal(80, 24).unwrap();
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        assert_eq!(call(&mut m, 154, &[2, 2]), 0);
        m.memory.write(0x2000, 4, 2).unwrap();
        assert_eq!(call(&mut m, 29, &[0, 0x5410, 0x2000]), 0);
        m.resize_terminal(132, 40).unwrap();
        assert!(m.children[0].linux.pending.contains_key(&28));
        assert!(!m.linux.as_ref().unwrap().pending.contains_key(&28));
        assert_eq!(call(&mut m, 29, &[0, 0x5413, 0x2100]), 0);
        assert_eq!(m.memory.read(0x2100, 2, Access::Read), Ok(40));
        assert_eq!(m.memory.read(0x2102, 2, Access::Read), Ok(132));
        assert_eq!(call(&mut m, 154, &[2, 1]), 0);
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 2);
        assert_eq!(call(&mut m, 157, &[]), 2);
        assert_eq!(call(&mut m, 29, &[0, 0x540f, 0x2100]), -25);
        string(&mut m, 0x2000, "/dev/tty");
        assert_eq!(call(&mut m, 56, &[(-100i64) as u64, 0x2000, 2]), -6);
    }
    #[test]
    fn stop_continue_wait_status_and_futex_requeue() {
        let mut m = machine();
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        assert_eq!(call(&mut m, 154, &[2, 2]), 0);
        assert_eq!(call(&mut m, 155, &[2]), 2);
        assert_eq!(call(&mut m, 129, &[(-2i64) as u64, 19]), 0);
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 2);
        m.deliver_signal().unwrap();
        assert!(m.linux.as_ref().unwrap().stopped);
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 1);
        assert_eq!(call(&mut m, 260, &[2, 0x2100, 2, 0]), 2);
        assert_eq!(m.memory.read(0x2100, 4, Access::Read), Ok(19 << 8 | 0x7f));
        assert_eq!(call(&mut m, 129, &[2, 18]), 0);
        assert!(!m.children[0].linux.stopped);
        assert_eq!(call(&mut m, 260, &[2, 0x2100, 8, 0]), 2);
        assert_eq!(m.memory.read(0x2100, 4, Access::Read), Ok(0xffff));
        assert_eq!(call(&mut m, 220, &[0x7d0f00, 0x18000, 0x2200, 0x15000, 0x2300]), 3);
        m.children[1].linux.blocked = Some(Block::Futex(0x2400, u32::MAX));
        assert_eq!(call(&mut m, 98, &[0x2400, 132, 0, 1, 0x2500, 1]), -11);
        assert!(matches!(m.children[1].linux.blocked, Some(Block::Futex(0x2400, _))));
        assert_eq!(call(&mut m, 98, &[0x2400, 132, 0, 1, 0x2500, 0]), 1);
        assert_eq!(call(&mut m, 98, &[0x2400, 129, 1]), 0);
        assert_eq!(call(&mut m, 98, &[0x2500, 129, 1]), 1);
    }
    #[test]
    fn shared_mappings_and_threads_observe_writes_but_fork_private_pages_do_not() {
        let mut m = machine();
        let shared = call(&mut m, 222, &[0, 4096, 3, 0x21, u64::MAX, 0]) as u64;
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        m.memory.write(shared, 4, 42).unwrap();
        m.memory.write(0x2000, 4, 99).unwrap();
        assert_eq!(m.children[0].memory.read(shared, 4, Access::Read), Ok(42));
        assert_eq!(m.children[0].memory.read(0x2000, 4, Access::Read), Ok(0));
        // A thread shares the address space, so only the forked child's own pages are other memory.
        let original = m.children[0].memory.allocated();
        assert_eq!(call(&mut m, 220, &[0x7d0f00, 0x18000, 0x2100, 0x15000, 0x2200]), 3);
        assert_eq!(m.children[1].cpu.sp(), 0x18000);
        assert_eq!(m.children[1].cpu.thread_pointer, 0x15000);
        assert_eq!(m.memory.read(0x2100, 4, Access::Read), Ok(3));
        assert_eq!(m.children[1].memory.read(0x2000, 4, Access::Read), Ok(99));
        assert_eq!(m.other_memory_bytes(), original);
        call(&mut m, 57, &[1]);
        assert!(m.children[0].linux.fd(1).is_ok());
        assert!(m.children[1].linux.fd(1).is_err());
        m.children[1].linux.blocked = Some(Block::Futex(0x2200, u32::MAX));
        m.children[1].cpu.pc = 0x1000;
        assert_eq!(call(&mut m, 98, &[0x2200, 129, 1]), 1);
        assert_eq!(m.children[1].cpu.pc, 0x1004);
        assert_eq!(m.children[1].cpu.x[0], 0);
        assert!(m.children[1].linux.blocked.is_none());
    }
    #[test]
    fn futex_mismatch_timeout_and_bad_pointers_are_atomic() {
        let mut m = machine();
        m.memory.write(0x2000, 4, 7).unwrap();
        assert_eq!(call(&mut m, 98, &[0x2000, 128, 8]), -11);
        assert_eq!(call(&mut m, 98, &[0x2001, 128, 7]), -22);
        assert_eq!(call(&mut m, 98, &[0x2000, 128, 7, 0x2100]), -110);
        assert!(m.linux.as_ref().unwrap().blocked.is_none());
        assert_eq!(call(&mut m, 220, &[0x7d0f00, 0x18000, u64::MAX, 0x15000, 0x2200]), -14);
        assert!(m.children.is_empty());
    }
    #[test]
    fn eventfd_and_epoll_validate_memory_and_wake_on_counter_changes() {
        let mut m = machine();
        assert_eq!(call(&mut m, 19, &[0, 0x800]), 3);
        assert_eq!(call(&mut m, 20, &[0]), 4);
        m.memory.write(0x2000, 4, 1).unwrap();
        m.memory.write(0x2008, 8, 0x12345678).unwrap();
        assert_eq!(call(&mut m, 21, &[4, 1, 3, 0x2000]), 0);
        assert_eq!(call(&mut m, 22, &[4, 0x2100, 1, 0, 0]), 0);
        assert_eq!(call(&mut m, 63, &[3, 0x2200, 8]), -11);
        m.memory.write(0x2200, 8, 2).unwrap();
        assert_eq!(call(&mut m, 64, &[3, 0x2200, 8]), 8);
        assert_eq!(call(&mut m, 22, &[4, u64::MAX, 1, 0, 0]), -14);
        assert_eq!(call(&mut m, 22, &[4, 0x2100, 1, 0, 0]), 1);
        assert_eq!(m.memory.read(0x2108, 8, Access::Read), Ok(0x12345678));
        assert_eq!(call(&mut m, 63, &[3, u64::MAX, 8]), -14);
        assert_eq!(call(&mut m, 63, &[3, 0x2200, 8]), 8);
        assert_eq!(m.memory.read(0x2200, 8, Access::Read), Ok(2));
        assert_eq!(call(&mut m, 22, &[4, 0x2100, 1, 0, 0]), 0);
    }
    #[test]
    fn alternate_signal_stack_restores_saved_context_and_rejects_changes_on_stack() {
        let mut m = machine();
        m.memory.protect(0x1000, 4096, READ | WRITE | EXEC).unwrap();
        m.cpu.pc = 0x1004;
        m.memory.write(0x2000, 8, 0x10000).unwrap();
        m.memory.write(0x2010, 8, 8192).unwrap();
        assert_eq!(call(&mut m, 132, &[0x2000, 0]), 0);
        m.linux.as_mut().unwrap().signals.borrow_mut().insert(10, [0x1000, 0x08000004, 0, 0]);
        m.linux.as_mut().unwrap().pending.insert(10, [1, 0, 0]);
        m.deliver_signal().unwrap();
        assert!(m.cpu.sp() >= 0x10000 && m.cpu.sp() < 0x12000);
        let sp = m.cpu.sp();
        assert_eq!(call(&mut m, 132, &[0x2000, 0]), -1);
        m.cpu.set_sp(sp);
        m.signal_return().unwrap();
        assert_eq!(m.cpu.sp(), 0x20000);
        assert_eq!(m.linux.as_ref().unwrap().altstack, (0x10000, 8192));
    }
    #[test]
    fn streamed_input_wakes_reads_and_output_draining_does_not_reset_limits() {
        let mut m = machine();
        m.open_stdin();
        assert_eq!(call(&mut m, 63, &[0, 0x2000, 4]), 0);
        assert!(!m.schedule().unwrap());
        assert_eq!(m.write_stdin(b"hello").unwrap(), 5);
        assert!(m.schedule().unwrap());
        assert_eq!(call(&mut m, 63, &[0, u64::MAX, 4]), -14);
        assert_eq!(call(&mut m, 63, &[0, 0x2000, 4]), 4);
        m.limits.output_bytes = 5;
        assert_eq!(call(&mut m, 64, &[1, 0x2000, 4]), 4);
        assert_eq!(m.take_stdout(), b"hell");
        assert_eq!(call(&mut m, 64, &[1, 0x2000, 1]), 1);
        assert_eq!(m.take_stdout(), b"h");
        m.cpu.x[..3].copy_from_slice(&[1, 0x2000, 1]);
        m.cpu.x[8] = 64;
        assert_eq!(m.linux_syscall(), Err(Error::Limit("output budget")));
        m.close_stdin();
        assert_eq!(call(&mut m, 63, &[0, 0x2000, 4]), 1);
        assert_eq!(call(&mut m, 63, &[0, 0x2000, 4]), 0);
    }
    #[test]
    fn networking_requires_capability_and_guest_socket_addresses_stay_typed() {
        let mut m = machine();
        assert_eq!(call(&mut m, 198, &[2, 1, 0]), -13);
        m.set_network_policy(NetworkPolicy::Loopback).unwrap();
        assert_eq!(call(&mut m, 198, &[1, 1, 0]), -97);
        assert_eq!(call(&mut m, 198, &[2, 1, 0]), 3);
        m.memory.write(0x2000, 2, 2).unwrap();
        assert_eq!(call(&mut m, 200, &[3, 0x2000, 16]), -13); // 0.0.0.0 is not loopback.
        m.memory.write_bytes(0x2004, &[127, 0, 0, 1]).unwrap();
        // The device pairing port is refused on every address, loopback included.
        m.memory.write_bytes(0x2002, &62078u16.to_be_bytes()).unwrap();
        assert_eq!(call(&mut m, 203, &[3, 0x2000, 16]), -13);
        assert_eq!(call(&mut m, 200, &[3, 0x2000, 16]), -13);
        m.memory.write_bytes(0x2002, &[0, 0]).unwrap();
        assert_eq!(call(&mut m, 200, &[3, 0x2000, 16]), 0);
        m.memory.write(0x2100, 4, 16).unwrap();
        assert_eq!(call(&mut m, 204, &[3, 0x2200, 0x2100]), 0);
        assert_eq!(m.memory.bytes(0x2204, 4).unwrap(), [127, 0, 0, 1]);
        assert_ne!(m.memory.read(0x2202, 2, Access::Read), Ok(0));
        // TCP keep-alive timing (as libuv sets it), buffer sizes and boolean options reach the host socket.
        assert_eq!(call(&mut m, 57, &[3]), 0);
        assert_eq!(call(&mut m, 198, &[2, 1, 0]), 3);
        for (level, name, value) in [(1, 9, 1), (6, 4, 30), (6, 5, 5), (6, 6, 3), (6, 1, 1), (1, 7, 65536)] {
            m.memory.write(0x2300, 4, value).unwrap();
            assert_eq!(call(&mut m, 208, &[3, level, name, 0x2300, 4]), 0, "{level}/{name}");
        }
        m.memory.write(0x2300, 4, 0).unwrap();
        assert_eq!(call(&mut m, 208, &[3, 6, 4, 0x2300, 4]), -22);
        assert_eq!(call(&mut m, 208, &[3, 6, 99, 0x2300, 4]), -92);
        for (level, name) in [(1, 9), (6, 1)] {
            m.memory.write(0x2304, 4, 4).unwrap();
            assert_eq!(call(&mut m, 209, &[3, level, name, 0x2300, 0x2304]), 0);
            assert_eq!(m.memory.read(0x2300, 4, Access::Read), Ok(1));
        }
        m.memory.write(0x2304, 4, 4).unwrap();
        assert_eq!(call(&mut m, 209, &[3, 1, 7, 0x2300, 0x2304]), 0);
        assert!(m.memory.read(0x2300, 4, Access::Read).unwrap() > 0);
        assert_eq!(call(&mut m, 57, &[3]), 0);
    }
    #[test]
    fn openat_directory_fd_dup_and_shared_offsets() {
        let mut m = machine();
        string(&mut m, 0x1000, "/etc");
        let dir = call(&mut m, 56, &[(-100i64) as u64, 0x1000, 0x4000, 0]);
        assert_eq!(dir, 3);
        string(&mut m, 0x1100, "value");
        let fd = call(&mut m, 56, &[dir as u64, 0x1100, 0x20000, 0]);
        assert_eq!(fd, 4);
        let dup = call(&mut m, 23, &[fd as u64]);
        assert_eq!(dup, 5);
        assert_eq!(call(&mut m, 63, &[fd as u64, 0x1200, 1]), 1);
        assert_eq!(call(&mut m, 63, &[dup as u64, 0x1201, 2]), 2);
        assert_eq!(m.memory.bytes(0x1200, 3).unwrap(), b"abc");
        assert_eq!(call(&mut m, 64, &[fd as u64, 0x1200, 1]), -9);
        assert_eq!(call(&mut m, 62, &[dup as u64, 0, 0]), 0);
        assert_eq!(call(&mut m, 63, &[fd as u64, u64::MAX, 1]), -14);
        assert_eq!(call(&mut m, 63, &[fd as u64, 0x1300, 3]), 3); // EFAULT did not advance the offset.
    }
    #[test]
    fn pipe_blocks_then_wakes_and_dup_keeps_writer_alive() {
        let mut m = machine();
        assert_eq!(call(&mut m, 59, &[0x1000, 0]), 0);
        assert_eq!(m.memory.read(0x1000, 4, Access::Read), Ok(3));
        assert_eq!(m.memory.read(0x1004, 4, Access::Read), Ok(4));
        call(&mut m, 63, &[3, 0x2000, 3]);
        assert!(matches!(m.linux.as_ref().unwrap().blocked, Some(Block::Read(_))));
        m.memory.write_bytes(0x3000, b"abc").unwrap();
        assert_eq!(call(&mut m, 64, &[4, 0x3000, 3]), 3);
        assert_eq!(call(&mut m, 23, &[4]), 5);
        assert_eq!(call(&mut m, 57, &[4]), 0);
        assert_eq!(call(&mut m, 63, &[3, 0x2000, 3]), 3);
        assert_eq!(m.memory.bytes(0x2000, 3).unwrap(), b"abc");
        call(&mut m, 63, &[3, 0x2000, 1]);
        assert!(m.linux.as_ref().unwrap().blocked.is_some());
        assert_eq!(call(&mut m, 57, &[5]), 0);
        assert_eq!(call(&mut m, 63, &[3, 0x2000, 1]), 0);
        assert!(m.linux.as_ref().unwrap().blocked.is_none());
    }
    #[test]
    fn partial_writev_does_not_replay_already_written_data() {
        let mut m = machine();
        call(&mut m, 59, &[0x1000, 0]);
        assert_eq!(call(&mut m, 64, &[4, 0x2000, 65535]), 65535);
        m.memory.write_bytes(0x2000, b"xy").unwrap();
        for (i, value) in [0x2000, 1, 0x2001, 1].iter().enumerate() {
            m.memory.write(0x1100 + i as u64 * 8, 8, *value).unwrap();
        }
        assert_eq!(call(&mut m, 66, &[4, 0x1100, 2]), 1);
        assert!(m.linux.as_ref().unwrap().blocked.is_none());
        let fd = m.linux.as_ref().unwrap().fd(4).unwrap();
        let Kind::PipeWrite(pipe) = &fd.open.borrow().kind else { panic!() };
        assert_eq!(pipe.borrow().data.len(), 65536);
        assert_eq!(pipe.borrow().data.back(), Some(&b'x'));
    }
    #[test]
    fn undefined_instruction_raises_sigill_only_for_an_unblocked_handler() {
        let mut m = machine();
        m.memory.protect(0x1000, 4096, READ | WRITE | EXEC).unwrap();
        assert!(!m.raise_fault(&Error::UnsupportedInstruction { pc: 0x1008, instruction: 0 }));
        let l = m.linux.as_mut().unwrap();
        l.signals.borrow_mut().insert(4, [0x1000, 4, 0, 0]);
        l.signal_mask = 1 << 3;
        assert!(!m.raise_fault(&Error::UnsupportedInstruction { pc: 0x1008, instruction: 0 }));
        m.linux.as_mut().unwrap().signal_mask = 0;
        // A failed step leaves the PC at the undefined instruction.
        m.cpu.pc = 0x1008;
        assert!(m.raise_fault(&Error::UnsupportedInstruction { pc: 0x1008, instruction: 0 }));
        m.deliver_signal().unwrap();
        let sp = m.cpu.sp();
        assert_eq!((m.cpu.pc, m.cpu.x[0]), (0x1000, 4));
        assert_eq!(m.memory.read(sp + 8, 4, crate::Access::Read).unwrap(), 1);
        assert_eq!(m.memory.read(sp + 16, 4, crate::Access::Read).unwrap(), 0x1008);
        m.signal_return().unwrap();
        assert_eq!(m.cpu.pc, 0x1008);
    }
    #[test]
    fn guest_faults_raise_sigsegv_with_the_full_address_and_cause() {
        let mut m = machine();
        m.memory.protect(0x1000, 4096, READ | WRITE | EXEC).unwrap();
        let fault = |address| Error::MemoryFault { address, access: crate::Access::Read };
        assert!(!m.raise_fault(&fault(0x1234_5678_9000)));
        m.linux.as_mut().unwrap().signals.borrow_mut().insert(11, [0x1000, 4, 0, 0]);
        for (address, code) in [(0x1234_5678_9abc, 1), (0x2000, 2)] {
            if code == 2 {
                m.memory.protect(0x2000, 4096, 0).unwrap();
            }
            m.cpu.pc = 0x1008;
            assert!(m.raise_fault(&fault(address)));
            m.deliver_signal().unwrap();
            let sp = m.cpu.sp();
            assert_eq!((m.cpu.pc, m.cpu.x[0]), (0x1000, 11));
            assert_eq!(m.memory.read(sp + 8, 4, crate::Access::Read).unwrap(), code);
            assert_eq!(m.memory.read(sp + 16, 8, crate::Access::Read).unwrap(), address);
            assert_eq!(m.memory.read(sp + 304, 8, crate::Access::Read).unwrap(), address);
            m.signal_return().unwrap();
            assert_eq!(m.cpu.pc, 0x1008);
        }
        m.linux.as_mut().unwrap().signal_mask = 1 << 10;
        assert!(!m.raise_fault(&fault(0x2000)));
    }
    #[test]
    fn signal_mask_suspend_and_frame_restore_guest_modified_registers() {
        let mut m = machine();
        m.memory.protect(0x1000, 4096, READ | WRITE | EXEC).unwrap();
        m.cpu.pc = 0x1004;
        m.cpu.x[19] = 7;
        m.cpu.vectors[3] = 123;
        m.cpu.fpcr = 0xc00000;
        m.cpu.fpsr = 16;
        let l = m.linux.as_mut().unwrap();
        l.signals.borrow_mut().insert(10, [0x1000, 4, 0, 0]);
        l.signal_mask = 1 << 9;
        l.pending.insert(10, [1, 0, 0]);
        m.deliver_signal().unwrap();
        assert_eq!(m.cpu.x[19], 7);
        assert!(m.linux.as_ref().unwrap().pending.contains_key(&10));
        m.memory.write(0x2000, 8, 0).unwrap();
        call(&mut m, 133, &[0x2000, 8]);
        assert!(m.linux.as_ref().unwrap().blocked.is_some());
        m.deliver_signal().unwrap();
        let sp = m.cpu.sp();
        assert_eq!(m.cpu.x[0], 10);
        assert_eq!(m.cpu.x[2], sp + 128);
        assert_eq!(m.cpu.x[30], SIGRETURN);
        m.memory.write(sp + 464, 8, 42).unwrap();
        m.cpu.vectors[3] = 0;
        m.cpu.fpcr = 0;
        m.cpu.fpsr = 0;
        m.signal_return().unwrap();
        assert_eq!(m.cpu.x[19], 42);
        assert_eq!(m.cpu.x[0], (-4i64) as u64);
        assert_eq!(m.cpu.pc, 0x1004);
        assert_eq!(m.cpu.vectors[3], 123);
        assert_eq!(m.cpu.fpcr, 0xc00000);
        assert_eq!(m.cpu.fpsr, 16);
        assert_eq!(m.linux.as_ref().unwrap().signal_mask, 1 << 9);
    }
    #[test]
    fn invalid_sigreturn_frame_and_unsupported_action_fail_explicitly() {
        let mut m = machine();
        let old = m.cpu.x;
        assert!(m.signal_return().is_err());
        assert_eq!(m.cpu.x, old);
        for (i, value) in [0x1000, 2, 0, 0].iter().enumerate() {
            m.memory.write(0x2000 + i as u64 * 8, 8, *value).unwrap();
        }
        assert_eq!(call(&mut m, 134, &[10, 0x2000, 0, 8]), -95);
        assert!(!m.linux.as_ref().unwrap().signals.borrow().contains_key(&10));
        assert_eq!(call(&mut m, 129, &[900, 0]), -3);
        assert_eq!(call(&mut m, 129, &[1, 32]), -95);
    }
    #[test]
    fn getdents_does_not_skip_entries_after_unlink() {
        let mut m = machine();
        string(&mut m, 0x1000, "/tmp");
        let fd = call(&mut m, 56, &[(-100i64) as u64, 0x1000, 0x4000, 0]);
        assert_eq!(fd, 3);
        assert_eq!(call(&mut m, 61, &[3, 0x2000, 48]), 48); // dot and dotdot
        assert_eq!(call(&mut m, 61, &[3, u64::MAX, 32]), -14);
        assert_eq!(call(&mut m, 61, &[3, 0x2000, 32]), 32);
        assert_eq!(m.memory.cstring(0x2013, PATH_MAX).unwrap(), "absolute");
        string(&mut m, 0x1000, "/tmp/absolute");
        assert_eq!(call(&mut m, 35, &[(-100i64) as u64, 0x1000, 0]), 0);
        assert_eq!(call(&mut m, 61, &[3, 0x2000, 32]), 32);
        assert_eq!(m.memory.cstring(0x2013, PATH_MAX).unwrap(), "relative");
    }
    #[test]
    fn process_and_mapping_limits_and_unknown_syscalls_are_explicit() {
        let mut m = machine();
        assert_eq!(call(&mut m, 220, &[0x111, 0]), -38);
        assert_eq!(call(&mut m, 222, &[0, 4096, 3, 0x1, u64::MAX, 0]), -95); // Writable file-backed MAP_SHARED remains unsupported.
        assert_eq!(call(&mut m, 222, &[0, u64::MAX, 3, 0x22, u64::MAX, 0]), -22);
        assert_eq!(call(&mut m, 222, &[0, 128 * 1024 * 1024, 3, 0x22, u64::MAX, 0]), -12);
        assert_eq!(call(&mut m, 9000, &[]), -38);
        assert_eq!(m.unsupported_syscalls, 2);
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        let allocated = m.memory.allocated();
        m.limits.memory_bytes = allocated * 2;
        assert_eq!(call(&mut m, 222, &[0, 4096, 3, 0x22, u64::MAX, 0]), -12);
    }

    const AT_FDCWD: u64 = (-100i64) as u64;
    #[test]
    fn pseudo_terminal_pair_translates_echoes_signals_and_hangs_up() {
        let mut m = machine();
        string(&mut m, 0x2000, "/dev/ptmx");
        let master = call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x102]) as u64;
        assert!(master >= 3);
        // TIOCGPTN names the slave; it opens only once TIOCSPTLCK unlocks it.
        assert_eq!(call(&mut m, 29, &[master, 0x80045430, 0x2100]), 0);
        assert_eq!(m.memory.read(0x2100, 4, Access::Read), Ok(0));
        string(&mut m, 0x2200, "/dev/pts/0");
        assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2200, 2]), -5);
        m.memory.write(0x2300, 4, 0).unwrap();
        assert_eq!(call(&mut m, 29, &[master, 0x40045431, 0x2300]), 0);
        let slave = call(&mut m, 56, &[AT_FDCWD, 0x2200, 2]) as u64;
        assert!(slave > master);
        // Both ends are terminals with the same settings and window size.
        assert_eq!(call(&mut m, 29, &[master, 0x5401, 0x2400]), 0);
        assert_eq!(call(&mut m, 29, &[slave, 0x5401, 0x2500]), 0);
        assert_eq!(m.memory.bytes(0x2400, 36).unwrap(), m.memory.bytes(0x2500, 36).unwrap());
        m.memory.write_bytes(0x2600, &[40, 0, 132, 0, 0, 0, 0, 0]).unwrap();
        assert_eq!(call(&mut m, 29, &[master, 0x5414, 0x2600]), 0);
        assert_eq!(call(&mut m, 29, &[slave, 0x5413, 0x2700]), 0);
        assert_eq!(m.memory.read(0x2702, 2, Access::Read), Ok(132));
        // Slave output reaches the master with ONLCR applied.
        m.memory.write_bytes(0x3000, b"hi\n").unwrap();
        assert_eq!(call(&mut m, 64, &[slave, 0x3000, 3]), 3);
        assert_eq!(call(&mut m, 63, &[master, 0x3100, 16]), 4);
        assert_eq!(m.memory.bytes(0x3100, 4).unwrap(), b"hi\r\n");
        // Master input is a canonical line: the slave reads it and the master sees the echo.
        m.memory.write_bytes(0x3200, b"ok\n").unwrap();
        assert_eq!(call(&mut m, 64, &[master, 0x3200, 3]), 3);
        assert_eq!(call(&mut m, 63, &[slave, 0x3300, 16]), 3);
        assert_eq!(m.memory.bytes(0x3300, 3).unwrap(), b"ok\n");
        assert_eq!(call(&mut m, 63, &[master, 0x3100, 16]), 4);
        assert_eq!(m.memory.bytes(0x3100, 4).unwrap(), b"ok\r\n");
        // A partial line blocks the slave; nothing blocks on an empty master in nonblocking mode.
        m.memory.write_bytes(0x3200, b"par").unwrap();
        assert_eq!(call(&mut m, 64, &[master, 0x3200, 3]), 3);
        assert_eq!(call(&mut m, 63, &[master, 0x3100, 16]), 3);
        call(&mut m, 63, &[slave, 0x3300, 16]);
        assert!(matches!(m.linux.as_ref().unwrap().blocked, Some(Block::Pty(_, _))));
        m.memory.write(0x3400, 4, 1).unwrap();
        assert_eq!(call(&mut m, 29, &[master, 0x5421, 0x3400]), 0);
        assert_eq!(call(&mut m, 63, &[master, 0x3100, 16]), -11);
        // The session leader takes the pty as its controlling terminal; ^C then reaches it.
        assert_eq!(call(&mut m, 29, &[slave, 0x540e, 0]), 0);
        string(&mut m, 0x3500, "/dev/tty");
        let tty = call(&mut m, 56, &[AT_FDCWD, 0x3500, 2]) as u64;
        assert!(tty > slave);
        m.memory.write_bytes(0x3200, b"\x03").unwrap();
        assert_eq!(call(&mut m, 64, &[master, 0x3200, 1]), 1);
        assert!(m.linux.as_ref().unwrap().pending.contains_key(&2));
        m.linux.as_mut().unwrap().pending.clear();
        assert_eq!(call(&mut m, 63, &[master, 0x3100, 16]), 4);
        assert_eq!(m.memory.bytes(0x3100, 4).unwrap(), b"^C\r\n");
        // Names and identity: readlink through /proc/self/fd, and stat agrees with fstat (musl ttyname).
        string(&mut m, 0x3600, "/proc/self/fd/0");
        let path = format!("/proc/self/fd/{slave}");
        string(&mut m, 0x3600, &path);
        let count = call(&mut m, 78, &[AT_FDCWD, 0x3600, 0x3700, 64]);
        assert_eq!(m.memory.bytes(0x3700, count as usize).unwrap(), b"/dev/pts/0");
        assert_eq!(call(&mut m, 80, &[slave, 0x3800]), 0);
        assert_eq!(call(&mut m, 79, &[AT_FDCWD, 0x2200, 0x3900, 0]), 0);
        assert_eq!(m.memory.bytes(0x3800, 24).unwrap(), m.memory.bytes(0x3900, 24).unwrap());
        assert_eq!(m.memory.read(0x3810, 4, Access::Read), Ok(0o20620));
        // Closing every slave hangs up the master; closing the master ends the slave.
        assert_eq!(call(&mut m, 57, &[slave]), 0);
        assert_eq!(call(&mut m, 57, &[tty]), 0);
        assert_eq!(call(&mut m, 63, &[master, 0x3100, 16]), -5);
        let slave = call(&mut m, 56, &[AT_FDCWD, 0x2200, 2]) as u64;
        assert_eq!(call(&mut m, 57, &[master]), 0);
        assert_eq!(call(&mut m, 63, &[slave, 0x3300, 16]), 0);
        assert_eq!(call(&mut m, 64, &[slave, 0x3000, 3]), -5);
        assert_eq!(call(&mut m, 57, &[slave]), 0);
        // The slot is free again and a stale path no longer resolves.
        assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2200, 2]), -2);
        let again = call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x102]) as u64;
        assert_eq!(call(&mut m, 29, &[again, 0x80045430, 0x2100]), 0);
        assert_eq!(m.memory.read(0x2100, 4, Access::Read), Ok(0));
    }
    #[test]
    fn pseudo_terminal_controlling_rules_follow_sessions() {
        let mut m = machine();
        string(&mut m, 0x2000, "/dev/ptmx");
        let master = call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x102]) as u64;
        m.memory.write(0x2300, 4, 0).unwrap();
        assert_eq!(call(&mut m, 29, &[master, 0x40045431, 0x2300]), 0);
        string(&mut m, 0x2200, "/dev/pts/0");
        // O_NOCTTY leaves the pty detached: no foreground group yet.
        let detached = call(&mut m, 56, &[AT_FDCWD, 0x2200, 0x102]) as u64;
        assert_eq!(call(&mut m, 29, &[detached, 0x540f, 0x2400]), -25);
        // A child in a new session acquires it just by opening the slave.
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 2);
        assert_eq!(call(&mut m, 157, &[]), 2);
        let slave = call(&mut m, 56, &[AT_FDCWD, 0x2200, 2]) as u64;
        assert_eq!(call(&mut m, 29, &[slave, 0x540f, 0x2400]), 0);
        assert_eq!(m.memory.read(0x2400, 4, Access::Read), Ok(2));
        assert_eq!(call(&mut m, 29, &[slave, 0x5429, 0x2400]), 0);
        assert_eq!(m.memory.read(0x2400, 4, Access::Read), Ok(2));
        // A background process group of that session is stopped by SIGTTIN when it reads.
        let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
        m.children[0].linux.blocked = Some(Block::Sleep);
        m.children[0].linux.deadline = Some(far);
        assert_eq!(call(&mut m, 220, &[17, 0]), 3);
        m.linux.as_mut().unwrap().blocked = Some(Block::Sleep);
        m.linux.as_mut().unwrap().deadline = Some(far);
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 3);
        assert_eq!(call(&mut m, 154, &[0, 0]), 0);
        call(&mut m, 63, &[slave, 0x2600, 8]);
        assert!(m.linux.as_ref().unwrap().pending.contains_key(&21));
        assert!(matches!(m.linux.as_ref().unwrap().blocked, Some(Block::Signal)));
        // The parent, in session 1, cannot steal it, has no controlling terminal, and its
        // reads from the slave simply wait for input.
        m.linux.as_mut().unwrap().pending.clear();
        m.children[0].linux.blocked = None;
        m.children[0].linux.deadline = None;
        m.schedule().unwrap();
        assert_eq!(m.linux.as_ref().unwrap().pid, 1);
        assert_eq!(call(&mut m, 29, &[detached, 0x540e, 0]), -1);
        string(&mut m, 0x2500, "/dev/tty");
        assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2500, 2]), -6);
        call(&mut m, 63, &[detached, 0x2600, 8]);
        assert!(matches!(m.linux.as_ref().unwrap().blocked, Some(Block::Pty(_, PtyWait::SlaveRead))));
    }

    /// A machine over a confined view: /var/senko/proj and /home/code writable, /root and
    /// /var/senko hidden, the rest read-only. `confined: false` is the same files, unconfined.
    fn confined_machine(confined: bool) -> Machine {
        let mut m = machine();
        let base = m.linux.as_ref().unwrap().fs.clone();
        {
            let mut fs = base.borrow_mut();
            for dir in ["/root", "/var", "/var/senko", "/var/senko/proj", "/var/senko/skills", "/home", "/home/code", "/dev"] {
                fs.mkdir("/", dir, 0o755).unwrap();
            }
            for (path, text) in [("/root/.bashrc", "secret"), ("/var/senko/skills/SKILL.md", "skill")] {
                let (id, _) = fs.open("/", path, 0x41, 0o755).unwrap();
                fs.write(id, 0, text.as_bytes()).unwrap();
            }
            fs.ensure_devices().unwrap();
        }
        if confined {
            let view = base.with_mounts(&[]).unwrap();
            let own = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
            view.confine(
                crate::Confinement::new(&own(&["/var/senko/proj", "/home/code", "/tmp"]), &[], &own(&["/root", "/var/senko"])).unwrap(),
            )
            .unwrap();
            m.linux.as_mut().unwrap().fs = view;
        }
        m
    }
    #[test]
    fn confined_syscalls_refuse_writes_and_hidden_reads_by_every_path_form() {
        let mut m = confined_machine(true);
        let (rofs, acces) = (-30, -13);
        for (path, flags, expected) in [
            ("/etc/new", 0x41, rofs),
            ("/etc/value", 1, rofs),
            ("/etc/value", 0x201, rofs),
            ("/root/.bashrc", 0, acces),
            ("/root/.bashrc", 1, acces),
            ("/var/senko/skills/SKILL.md", 0x241, acces),
            ("/var/senko/proj/../skills/SKILL.md", 0, acces),
            ("/var/minis/skills/SKILL.md", 0, -2),
        ] {
            string(&mut m, 0x2000, path);
            assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2000, flags, 0o644]), expected, "open {path} {flags:#x}");
        }
        // Relative to a directory descriptor, through /proc/self/fd, and from the cwd.
        string(&mut m, 0x2000, "/var/senko/proj");
        let project = call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x4000, 0]) as u64;
        string(&mut m, 0x2100, "../../../root/.bashrc");
        assert_eq!(call(&mut m, 56, &[project, 0x2100, 0, 0]), acces);
        string(&mut m, 0x2100, &format!("/proc/self/fd/{project}/../skills/SKILL.md"));
        assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2100, 0, 0]), acces);
        string(&mut m, 0x2100, "made");
        let made = call(&mut m, 56, &[project, 0x2100, 0x41, 0o644]);
        assert!(made >= 0);
        string(&mut m, 0x2200, "/root");
        assert_eq!(call(&mut m, 49, &[0x2200]), acces);
        assert_eq!(call(&mut m, 49, &[0x2000]), 0);
        string(&mut m, 0x2200, "../../../root/.bashrc");
        assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2200, 0, 0]), acces);
        // mkdir, unlink, symlink, link, rename, chmod, chown, utimes and access.
        for (n, args, path) in [
            (34, vec![AT_FDCWD, 0x2300, 0o755], "/etc/dir"),
            (35, vec![AT_FDCWD, 0x2300, 0], "/etc/value"),
            (53, vec![AT_FDCWD, 0x2300, 0o777], "/etc/value"),
            (54, vec![AT_FDCWD, 0x2300, 0, 0, 0], "/etc/value"),
            (88, vec![AT_FDCWD, 0x2300, 0, 0], "/etc/value"),
            (48, vec![AT_FDCWD, 0x2300, 2], "/etc/value"),
            (53, vec![AT_FDCWD, 0x2300, 0o777], "/dev/null"),
        ] {
            string(&mut m, 0x2300, path);
            assert_eq!(call(&mut m, n, &args), rofs, "syscall {n} {path}");
        }
        string(&mut m, 0x2300, "/dev/null");
        assert_eq!(call(&mut m, 48, &[AT_FDCWD, 0x2300, 2]), 0, "[ -w /dev/null ]");
        let null = call(&mut m, 56, &[AT_FDCWD, 0x2300, 1, 0]) as u64;
        assert_eq!(call(&mut m, 64, &[null, 0x2300, 4]), 4);
        string(&mut m, 0x2300, "/var/senko/proj/made");
        string(&mut m, 0x2400, "/etc/made");
        assert_eq!(call(&mut m, 36, &[0x2300, AT_FDCWD, 0x2400]), rofs);
        assert_eq!(call(&mut m, 37, &[AT_FDCWD, 0x2300, AT_FDCWD, 0x2400, 0]), rofs);
        assert_eq!(call(&mut m, 38, &[AT_FDCWD, 0x2300, AT_FDCWD, 0x2400]), rofs);
        string(&mut m, 0x2400, "/etc/value");
        string(&mut m, 0x2500, "/var/senko/proj/value");
        assert_eq!(call(&mut m, 38, &[AT_FDCWD, 0x2400, AT_FDCWD, 0x2500]), rofs);
        assert_eq!(call(&mut m, 37, &[AT_FDCWD, 0x2400, AT_FDCWD, 0x2500, 0]), rofs);
        // Listing: the project yes, the hidden folder that leads to it no.
        assert!(call(&mut m, 61, &[project, 0x4000, 4096]) > 0);
        string(&mut m, 0x2300, "/var/senko");
        let passage = call(&mut m, 56, &[AT_FDCWD, 0x2300, 0x4000, 0]) as u64;
        assert_eq!(call(&mut m, 61, &[passage, 0x4000, 4096]), acces);
        let fs = m.linux.as_ref().unwrap().fs.borrow();
        assert_eq!(fs.nodes[fs.names["/etc/value"]].mode & 0o777, 0o644);
        assert!(!fs.names.contains_key("/etc/made") && !fs.names.contains_key("/etc/dir"));
    }
    #[test]
    fn confinement_follows_children_and_exec() {
        let mut m = confined_machine(true);
        assert_eq!(call(&mut m, 220, &[17, 0]), 2);
        m.schedule_child_for_test();
        assert_eq!(m.linux.as_ref().unwrap().pid, 2);
        string(&mut m, 0x2000, "/etc/child");
        assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x41, 0o644]), -30);
        string(&mut m, 0x2000, "/root/.bashrc");
        assert_eq!(call(&mut m, 56, &[AT_FDCWD, 0x2000, 0, 0]), -13);
        assert_eq!(call(&mut m, 221, &[0x2000, 0, 0]), -13);
        string(&mut m, 0x2000, "/home/code/child");
        assert!(call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x41, 0o644]) >= 0);
    }
    #[test]
    fn confined_stat_and_readlink_leak_nothing_hidden() {
        let mut m = confined_machine(true);
        // A passage: stat works, without the count or times of what is in it.
        string(&mut m, 0x2000, "/var/senko");
        assert_eq!(call(&mut m, 79, &[AT_FDCWD, 0x2000, 0x3000, 0]), 0);
        assert_eq!(m.memory.read(0x3014, 4, Access::Read).unwrap(), 2, "nlink");
        assert_eq!(m.memory.read(0x3058, 8, Access::Read).unwrap(), 0, "mtime");
        string(&mut m, 0x2000, "/var/senko/proj");
        assert_eq!(call(&mut m, 79, &[AT_FDCWD, 0x2000, 0x3000, 0]), 0);
        assert_ne!(m.memory.read(0x3058, 8, Access::Read).unwrap(), 0, "a visible folder keeps its times");
        // An open project file an ordinary session also links into /root: its descriptor names nothing hidden.
        string(&mut m, 0x2000, "/var/senko/proj/open");
        let fd = call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x41, 0o644]) as u64;
        {
            let mut fs = m.linux.as_ref().unwrap().fs.inner.borrow_mut();
            fs.activate_namespace(0); // As an ordinary session.
            fs.hardlink("/", "/var/senko/proj/open", "/", "/root/open", false).unwrap();
        }
        string(&mut m, 0x2000, &format!("/proc/self/fd/{fd}"));
        assert_eq!(call(&mut m, 78, &[AT_FDCWD, 0x2000, 0x3000, 256]), -13);
        let mut plain = confined_machine(false);
        string(&mut plain, 0x2000, "/var/senko");
        assert_eq!(call(&mut plain, 79, &[AT_FDCWD, 0x2000, 0x3000, 0]), 0);
        assert!(plain.memory.read(0x3014, 4, Access::Read).unwrap() > 2, "unconfined nlink unchanged");
    }
    #[test]
    fn unconfined_machine_keeps_every_operation() {
        let mut m = confined_machine(false);
        string(&mut m, 0x2000, "/root/.bashrc");
        assert!(call(&mut m, 56, &[AT_FDCWD, 0x2000, 1, 0]) >= 0);
        string(&mut m, 0x2000, "/etc/new");
        assert!(call(&mut m, 56, &[AT_FDCWD, 0x2000, 0x41, 0o644]) >= 0);
        string(&mut m, 0x2000, "/etc/value");
        assert_eq!(call(&mut m, 53, &[AT_FDCWD, 0x2000, 0o600]), 0);
        string(&mut m, 0x2100, "/var/senko");
        let folder = call(&mut m, 56, &[AT_FDCWD, 0x2100, 0x4000, 0]) as u64;
        assert!(call(&mut m, 61, &[folder, 0x4000, 4096]) > 0);
    }

    fn sockaddr(m: &mut Machine, at: u64, ip: [u8; 4], port: u16) {
        let mut bytes = vec![2, 0];
        bytes.extend(port.to_be_bytes());
        bytes.extend(ip);
        bytes.resize(16, 0);
        m.memory.write_bytes(at, &bytes).unwrap();
    }
    fn mapped_to(_port: u16) -> [u8; 16] {
        let mut mapped = [0; 16];
        mapped[10..].copy_from_slice(&[0xff, 0xff, 127, 0, 0, 1]);
        mapped
    }
    #[test]
    fn external_network_keeps_the_device_itself_out_of_reach() {
        let host = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = host.local_addr().unwrap().port();
        let connect = |m: &mut Machine, ip: [u8; 4], port: u16| {
            let fd = call(m, 198, &[2, 1 | 0x800, 0]) as u64;
            sockaddr(m, 0x2000, ip, port);
            call(m, 203, &[fd, 0x2000, 16])
        };
        // The app's own server on loopback, under every spelling of "this device".
        let mut m = machine();
        m.network = NetworkPolicy::External;
        for ip in [[127, 0, 0, 1], [127, 1, 2, 3], [0, 0, 0, 0], [169, 254, 1, 1]] {
            assert_eq!(connect(&mut m, ip, port), -13, "{ip:?}");
        }
        let udp = call(&mut m, 198, &[2, 2 | 0x800, 0]) as u64;
        sockaddr(&mut m, 0x2000, [127, 0, 0, 1], port);
        assert_eq!(call(&mut m, 206, &[udp, 0x2000, 1, 0, 0x2000, 16]), -13);
        // Port 53 only on a resolver the host named in /etc/resolv.conf.
        sockaddr(&mut m, 0x2000, [127, 0, 0, 1], 53);
        assert_eq!(call(&mut m, 206, &[udp, 0x2000, 1, 0, 0x2000, 16]), -13, "no resolver named yet");
        {
            let mut fs = m.linux.as_ref().unwrap().fs.borrow_mut();
            let (id, _) = fs.open("/", "/etc/resolv.conf", 0x241, 0o644).unwrap();
            fs.write(id, 0, b"# host\nnameserver 127.0.0.1\nnameserver fe80::1%en0\n").unwrap();
        }
        assert_eq!(call(&mut m, 206, &[udp, 0x2000, 1, 0, 0x2000, 16]), 1, "the device's own resolver");
        sockaddr(&mut m, 0x2000, [127, 0, 0, 2], 53);
        assert_eq!(call(&mut m, 206, &[udp, 0x2000, 1, 0, 0x2000, 16]), -13, "port 53 elsewhere on the device");
        // Holding the host's port number by another protocol or address opens nothing (review C1).
        let squat = call(&mut m, 198, &[2, 2 | 0x800, 0]) as u64;
        sockaddr(&mut m, 0x2000, [0, 0, 0, 0], port);
        assert_eq!(call(&mut m, 200, &[squat, 0x2000, 16]), 0, "UDP 0.0.0.0:<host port> binds beside the TCP listener");
        assert_eq!(connect(&mut m, [127, 0, 0, 1], port), -13, "UDP squat");
        let six_squat = call(&mut m, 198, &[10, 1 | 0x800, 0]) as u64;
        let mut loop6 = vec![10, 0];
        loop6.extend(port.to_be_bytes());
        loop6.extend([0; 4]);
        loop6.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1]);
        loop6.extend([0; 4]);
        m.memory.write_bytes(0x2100, &loop6).unwrap();
        let bound6 = call(&mut m, 200, &[six_squat, 0x2100, 28]);
        println!("TCP [::1]:<host port> bind = {bound6}");
        assert_eq!(connect(&mut m, [127, 0, 0, 1], port), -13, "TCP [::1] squat");
        let other = call(&mut m, 198, &[2, 1 | 0x800, 0]) as u64;
        sockaddr(&mut m, 0x2000, [127, 0, 0, 2], port);
        println!("TCP 127.0.0.2:<host port> bind = {}", call(&mut m, 200, &[other, 0x2000, 16]));
        assert_eq!(connect(&mut m, [127, 0, 0, 1], port), -13, "TCP 127.0.0.2 squat");
        let connect6 = |m: &mut Machine, ip: [u8; 16], port: u16| {
            let fd = call(m, 198, &[10, 1 | 0x800, 0]) as u64;
            let mut bytes = vec![10, 0];
            bytes.extend(port.to_be_bytes());
            bytes.extend([0; 4]);
            bytes.extend(ip);
            bytes.extend([0; 4]);
            m.memory.write_bytes(0x2100, &bytes).unwrap();
            call(m, 203, &[fd, 0x2100, 28])
        };
        let mut mapped = [0; 16];
        mapped[10..].copy_from_slice(&[0xff, 0xff, 127, 0, 0, 1]);
        let mut loopback6 = [0; 16];
        loopback6[15] = 1;
        assert_eq!(connect6(&mut m, mapped, port), -13, "::ffff:127.0.0.1 with squats held");
        assert_eq!(connect6(&mut m, [0; 16], port), -13, "::");
        let mut v6 = vec![10, 0];
        v6.extend(port.to_be_bytes());
        v6.extend([0; 4]);
        v6.extend([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 127, 0, 0, 1]);
        v6.extend([0; 4]);
        m.memory.write_bytes(0x2100, &v6).unwrap();
        let six = call(&mut m, 198, &[10, 1 | 0x800, 0]) as u64;
        assert_eq!(call(&mut m, 203, &[six, 0x2100, 28]), -13, "::ffff:127.0.0.1");
        // SO_REUSEADDR is accepted but not applied: binding the host's port stays refused.
        let server = call(&mut m, 198, &[2, 1 | 0x800, 0]) as u64;
        m.memory.write(0x2200, 4, 1).unwrap();
        assert_eq!(call(&mut m, 208, &[server, 1, 2, 0x2200, 4]), 0);
        sockaddr(&mut m, 0x2000, [127, 0, 0, 1], port);
        assert!(call(&mut m, 200, &[server, 0x2000, 16]) < 0);
        // The guest's own server on loopback stays reachable while its socket lives.
        sockaddr(&mut m, 0x2000, [127, 0, 0, 1], 0);
        assert_eq!(call(&mut m, 200, &[server, 0x2000, 16]), 0);
        assert_eq!(call(&mut m, 201, &[server, 4]), 0);
        m.memory.write(0x2300, 4, 16).unwrap();
        assert_eq!(call(&mut m, 204, &[server, 0x2400, 0x2300]), 0);
        let own = u16::from_be_bytes([
            m.memory.read(0x2402, 1, Access::Read).unwrap() as u8,
            m.memory.read(0x2403, 1, Access::Read).unwrap() as u8,
        ]);
        assert!(matches!(connect(&mut m, [127, 0, 0, 1], own), 0 | -115));
        // Its own server, but by another type or family: not the same socket's.
        let datagram = call(&mut m, 198, &[2, 2 | 0x800, 0]) as u64;
        sockaddr(&mut m, 0x2000, [127, 0, 0, 1], own);
        assert_eq!(call(&mut m, 203, &[datagram, 0x2000, 16]), -13, "UDP to its own TCP port");
        assert_eq!(connect6(&mut m, loopback6, own), -13, "[::1] to its own IPv4 server");
        // A wildcard listener of its own answers on loopback.
        let wild = call(&mut m, 198, &[2, 1 | 0x800, 0]) as u64;
        sockaddr(&mut m, 0x2000, [0, 0, 0, 0], 0);
        assert_eq!(call(&mut m, 200, &[wild, 0x2000, 16]), 0);
        assert_eq!(call(&mut m, 201, &[wild, 4]), 0);
        m.memory.write(0x2300, 4, 16).unwrap();
        assert_eq!(call(&mut m, 204, &[wild, 0x2400, 0x2300]), 0);
        let any = u16::from_be_bytes([
            m.memory.read(0x2402, 1, Access::Read).unwrap() as u8,
            m.memory.read(0x2403, 1, Access::Read).unwrap() as u8,
        ]);
        assert!(matches!(connect(&mut m, [127, 0, 0, 1], any), 0 | -115), "its own 0.0.0.0 listener");
        assert!(matches!(connect6(&mut m, mapped_to(any), any), 0 | -115), "::ffff:127.0.0.1 to its own listener");
        assert_eq!(call(&mut m, 57, &[server]), 0);
        assert_eq!(connect(&mut m, [127, 0, 0, 1], own), -13, "closed: no longer its own");
        // Positive control: the ordinary host policy reaches the same server.
        let mut ordinary = machine();
        ordinary.network = NetworkPolicy::Host;
        assert!(matches!(connect(&mut ordinary, [127, 0, 0, 1], port), 0 | -115));
    }
}
