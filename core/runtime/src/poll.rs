//! Guest event counters and poll/epoll; no host descriptors.
use super::*;
#[derive(Default)]
pub(super) struct Event {
    pub value: u64,
    pub semaphore: bool,
}
pub(super) struct Watch {
    pub open: Weak<RefCell<Open>>,
    pub events: u32,
    pub data: u64,
    pub reported: u32,
    pub seen: u64,
    pub disabled: bool,
}
const EPOLLET: u32 = 1 << 31;
const EPOLLONESHOT: u32 = 1 << 30;
impl Watch {
    /// The events to deliver now. An edge-triggered watch stays quiet until readiness gains a
    /// bit or the descriptor is used again, which also covers data arriving after a drain.
    fn pending(&self, open: &Open) -> u32 {
        if self.disabled {
            return 0;
        }
        let ready = readiness(open) & (self.events | 8 | 16);
        if self.events & EPOLLET == 0 {
            return ready;
        }
        if ready & !(if open.activity == self.seen { self.reported } else { 0 }) != 0 { ready } else { 0 }
    }
}
pub(super) type Epoll = Rc<RefCell<BTreeMap<u64, Watch>>>;
pub(super) fn readiness(open: &Open) -> u32 {
    match &open.kind {
        Kind::File(_) => 1 | 4,
        Kind::Input(input) => u32::from(input.borrow().readable()),
        Kind::Terminal(input) => u32::from(input.borrow().readable()) | 4,
        Kind::Output | Kind::Error => 4,
        Kind::PipeRead(p) => {
            let p = p.borrow();
            u32::from(!p.data.is_empty()) | if p.writer.upgrade().is_none() { 16 } else { 0 }
        }
        Kind::PipeWrite(p) => {
            let p = p.borrow();
            if p.reader.upgrade().is_none() { 8 | 4 } else { u32::from(p.data.len() < 65536) * 4 }
        }
        Kind::Event(e) => {
            let e = e.borrow();
            u32::from(e.value != 0) | (u32::from(e.value < u64::MAX - 1) * 4)
        }
        Kind::Epoll(_) => 0,
        Kind::Socket(socket) => net::readiness(socket),
        Kind::PtyMaster(pty, _) => {
            let p = pty.borrow();
            let hangup = p.master_hangup();
            u32::from(!p.output.is_empty() || hangup) | (if hangup { 16 } else { 0 }) | (u32::from(p.input.data.len() < 65536) * 4)
        }
        Kind::PtySlave(pty, _) => {
            let p = pty.borrow();
            let hangup = p.slave_hangup();
            u32::from(p.input.readable() || hangup) | (if hangup { 16 } else { 0 }) | (u32::from(p.output.len() < 65536 || hangup) * 4)
        }
    }
}
pub(super) fn epoll_ready(epoll: &Epoll) -> bool {
    epoll.borrow().values().any(|w| w.open.upgrade().is_some_and(|o| w.pending(&o.borrow()) != 0))
}
impl Machine {
    pub(super) fn poll_call(&mut self, l: &mut Linux, n: u64, a: &[u64; 31]) -> Result<i64, Error> {
        macro_rules! errno {
            ($value:expr) => {
                match $value {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                }
            };
        }
        match n {
            19 | 20 => {
                let flags = if n == 19 { a[1] } else { a[0] };
                let allowed = if n == 19 { 0x80801 } else { 0x80000 };
                if flags & !allowed != 0 {
                    return Ok(-22);
                }
                let fd = errno!(l.next_fd(0));
                let kind = if n == 19 {
                    Kind::Event(Rc::new(RefCell::new(Event { value: u64::from(a[0] as u32), semaphore: flags & 1 != 0 })))
                } else {
                    Kind::Epoll(Rc::new(RefCell::new(BTreeMap::new())))
                };
                l.fds.borrow_mut().insert(
                    fd,
                    Fd {
                        open: Rc::new(RefCell::new(Open { activity: 0, _inode: None, kind, offset: 0, flags: 2 | (flags & 0x800) })),
                        cloexec: flags & 0x80000 != 0,
                    },
                );
                Ok(fd as i64)
            }
            21 => {
                let epfd = errno!(l.fd(a[0]));
                let Kind::Epoll(epoll) = &epfd.open.borrow().kind else {
                    return Ok(-22);
                };
                let target = errno!(l.fd(a[2]));
                if matches!(target.open.borrow().kind, Kind::Epoll(_)) {
                    return Ok(-95);
                }
                if matches!(target.open.borrow().kind, Kind::File(_)) {
                    return Ok(-1);
                }
                let mut watches = epoll.borrow_mut();
                watches.retain(|_, w| w.open.upgrade().is_some());
                let existing = watches.get(&a[2]).is_some_and(|w| w.open.ptr_eq(&Rc::downgrade(&target.open)));
                if a[1] == 1 && existing {
                    return Ok(-17);
                }
                if matches!(a[1], 2 | 3) && !existing {
                    return Ok(-2);
                }
                match a[1] {
                    1 | 3 => {
                        let events = self.memory.read(a[3], 4, Access::Read)? as u32;
                        let data = self.memory.read(a[3] + 8, 8, Access::Read)?;
                        if events & !(0x201f | 0x8000_0000 | 0x4000_0000) != 0 {
                            return Ok(-95);
                        }
                        let seen = target.open.borrow().activity;
                        watches.insert(a[2], Watch { open: Rc::downgrade(&target.open), events, data, reported: 0, seen, disabled: false });
                    }
                    2 => {
                        watches.remove(&a[2]);
                    }
                    _ => return Ok(-22),
                }
                Ok(0)
            }
            22 | 441 => {
                let fd = errno!(l.fd(a[0]));
                let Kind::Epoll(epoll) = &fd.open.borrow().kind else {
                    return Ok(-22);
                };
                if a[2] == 0 || a[2] > 1024 {
                    return Ok(-22);
                }
                if a[4] != 0 {
                    if a[5] != 8 {
                        return Ok(-22);
                    }
                    // As in sigsuspend: signal delivery restores the mask if this wait is interrupted,
                    // and a resumed wait comes back through here with the mask already applied.
                    if l.suspend_mask.is_none() {
                        let mask = self.memory.read(a[4], 8, Access::Read)? & !(1 << 8 | 1 << 18);
                        l.suspend_mask = Some(l.signal_mask);
                        l.signal_mask = mask;
                    }
                }
                let epoll = epoll.clone();
                let result = self.epoll_wait(l, n, a, &epoll);
                if a[4] != 0
                    && l.blocked.is_none()
                    && let Some(mask) = l.suspend_mask.take()
                {
                    l.signal_mask = mask;
                }
                result
            }
            73 => {
                if a[1] > 1024 {
                    return Ok(-22);
                }
                if a[3] != 0 {
                    return Ok(-95);
                }
                self.memory.check(a[0], a[1] as usize * 8, Access::Read)?;
                self.memory.check(a[0], a[1] as usize * 8, Access::Write)?;
                let mut ready = 0;
                let mut watched = Vec::new();
                for i in 0..a[1] {
                    let at = a[0] + i * 8;
                    let fd = self.memory.read(at, 4, Access::Read)? as u32 as i32;
                    let events = self.memory.read(at + 4, 2, Access::Read)? as u32;
                    let result = if fd < 0 {
                        0
                    } else if let Ok(fd) = l.fd(fd as u64) {
                        let flags = readiness(&fd.open.borrow()) & (events | 8 | 16);
                        watched.push((fd, events));
                        flags
                    } else {
                        32
                    };
                    self.memory.write(at + 6, 2, u64::from(result))?;
                    ready += i64::from(result != 0);
                }
                if ready != 0 {
                    return Ok(ready);
                }
                if l.deadline.is_none()
                    && let Some(duration) = errno!(self.poll_duration(a[2])?)
                {
                    if duration.is_zero() {
                        return Ok(0);
                    }
                    l.deadline = std::time::Instant::now().checked_add(duration);
                    if l.deadline.is_none() {
                        return Ok(-22);
                    }
                }
                if l.deadline.is_some_and(|t| std::time::Instant::now() >= t) {
                    return Ok(0);
                }
                l.blocked = Some(Block::Poll(watched));
                Ok(0)
            }
            72 => {
                // pselect6(nfds, readfds, writefds, exceptfds, timespec, {sigset, size}).
                // musl's select() passes a sigmask pair whose set is null.
                if a[0] > 1024 {
                    return Ok(-22);
                }
                if a[5] != 0 && self.memory.read(a[5], 8, Access::Read)? != 0 {
                    return Ok(-95);
                }
                let words = a[0].div_ceil(64) as usize;
                let sets = [a[1], a[2], a[3]];
                let mut wanted = [[0u64; 16]; 3];
                for (set, &at) in sets.iter().enumerate() {
                    if at != 0 {
                        self.memory.check(at, words * 8, Access::Write)?;
                        for (word, value) in wanted[set][..words].iter_mut().enumerate() {
                            *value = self.memory.read(at + word as u64 * 8, 8, Access::Read)?;
                        }
                    }
                }
                let mut found = [[0u64; 16]; 3];
                let mut ready = 0;
                let mut watched = Vec::new();
                for fd in 0..a[0] {
                    let (word, bit) = ((fd / 64) as usize, fd % 64);
                    let [read, write, except] = [0, 1, 2].map(|set| wanted[set][word] >> bit & 1 != 0);
                    if !(read || write || except) {
                        continue;
                    }
                    let Ok(open) = l.fd(fd) else {
                        return Ok(-9);
                    };
                    // POLLIN 1, POLLPRI 2, POLLOUT 4, POLLERR 8, POLLHUP 16, as Linux maps them.
                    let flags = readiness(&open.open.borrow());
                    for (set, wants, mask) in [(0, read, 1 | 8 | 16), (1, write, 4 | 8), (2, except, 2)] {
                        if wants && flags & mask != 0 {
                            found[set][word] |= 1 << bit;
                            ready += 1;
                        }
                    }
                    watched.push((open, u32::from(read) | u32::from(except) << 1 | u32::from(write) << 2));
                }
                let timed_out = ready == 0 && {
                    if l.deadline.is_none()
                        && let Some(duration) = errno!(self.poll_duration(a[4])?)
                    {
                        l.deadline = std::time::Instant::now().checked_add(duration);
                        if l.deadline.is_none() {
                            return Ok(-22);
                        }
                    }
                    l.deadline.is_some_and(|t| std::time::Instant::now() >= t)
                };
                if ready == 0 && !timed_out {
                    l.blocked = Some(Block::Poll(watched));
                    return Ok(0);
                }
                for (set, &at) in sets.iter().enumerate() {
                    if at != 0 {
                        for (word, value) in found[set][..words].iter().enumerate() {
                            self.memory.write(at + word as u64 * 8, 8, *value)?;
                        }
                    }
                }
                Ok(ready)
            }
            _ => unreachable!(),
        }
    }
    fn epoll_wait(&mut self, l: &mut Linux, n: u64, a: &[u64; 31], epoll: &Epoll) -> Result<i64, Error> {
        let mut bytes = Vec::new();
        let mut reported = Vec::new();
        for (key, watch) in epoll.borrow_mut().iter_mut() {
            let Some(open) = watch.open.upgrade() else {
                continue;
            };
            let open = open.borrow();
            let events = watch.pending(&open);
            if events == 0 {
                watch.reported &= readiness(&open);
                continue;
            }
            reported.push((*key, events, open.activity));
            bytes.extend_from_slice(&events.to_le_bytes());
            bytes.extend_from_slice(&[0; 4]);
            bytes.extend_from_slice(&watch.data.to_le_bytes());
            if bytes.len() / 16 == a[2] as usize {
                break;
            }
        }
        if !bytes.is_empty() {
            self.memory.write_bytes(a[1], &bytes)?;
            // Only now are the events delivered: a bad buffer must leave them pending.
            let mut watches = epoll.borrow_mut();
            for (key, events, activity) in reported {
                let watch = watches.get_mut(&key).expect("watch reported above");
                watch.reported = events;
                watch.seen = activity;
                watch.disabled = watch.events & EPOLLONESHOT != 0;
            }
            return Ok((bytes.len() / 16) as i64);
        }
        if l.deadline.is_none() {
            let duration = if n == 22 {
                let millis = a[3] as i32;
                if millis < 0 { None } else { Some(std::time::Duration::from_millis(millis as u64)) }
            } else {
                match self.poll_duration(a[3])? {
                    Ok(duration) => duration,
                    Err(error) => return Ok(error),
                }
            };
            if let Some(duration) = duration {
                if duration.is_zero() {
                    return Ok(0);
                }
                l.deadline = std::time::Instant::now().checked_add(duration);
                if l.deadline.is_none() {
                    return Ok(-22);
                }
            }
        }
        if l.deadline.is_some_and(|t| std::time::Instant::now() >= t) {
            return Ok(0);
        }
        l.blocked = Some(Block::Epoll(epoll.clone()));
        Ok(0)
    }
    fn poll_duration(&self, pointer: u64) -> Result<Result<Option<std::time::Duration>, i64>, Error> {
        if pointer == 0 {
            return Ok(Ok(None));
        }
        let secs = self.memory.read(pointer, 8, Access::Read)?;
        let nanos = self.memory.read(pointer + 8, 8, Access::Read)?;
        Ok(if secs > i64::MAX as u64 || nanos >= 1_000_000_000 { Err(-22) } else { Ok(Some(std::time::Duration::new(secs, nanos as u32))) })
    }
}
