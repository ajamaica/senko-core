//! Host socket access through safe rustix APIs. Guest sockaddr layouts are translated.
use super::*;
use rustix::{
    event::{PollFd, PollFlags, Timespec},
    io::Errno,
    net as host,
};
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NetworkPolicy {
    #[default]
    Disabled,
    Loopback,
    Host,
    /// The host's network without the device itself (a Code project's shell): no connection
    /// or datagram to a loopback, unspecified, "this network", broadcast or link-local address
    /// (in any spelling, v4-mapped included), so the app's own local servers (a debug server,
    /// OAuth callbacks) stay out of reach. Two exceptions. A live socket of this machine of the
    /// same type and address family, bound to exactly that address or to the family's
    /// unspecified address on that port, is the guest's own server and stays reachable, so a
    /// project's test server works; holding the port number by another protocol or address
    /// opens nothing. Port 53 on a resolver the host wrote into the guest's `/etc/resolv.conf`
    /// (read-only to a confined shell) stays reachable, for DNS. SO_REUSEADDR/SO_REUSEPORT are
    /// accepted and not applied, so the guest can't bind a port the host already holds.
    /// Addresses of the device's other interfaces (its LAN address) are not recognized.
    External,
}
/// `addr` with a v4-mapped or v4-compatible IPv6 address written as IPv4 (what it reaches).
fn canonical(addr: SocketAddr) -> SocketAddr {
    match addr {
        SocketAddr::V6(v6) => match v6.ip().to_ipv4_mapped() {
            Some(v4) => SocketAddr::new(std::net::IpAddr::V4(v4), v6.port()),
            None => addr,
        },
        SocketAddr::V4(_) => addr,
    }
}
/// The nameservers in the guest's `/etc/resolv.conf`, which the host writes.
fn resolvers(l: &Linux) -> Vec<std::net::IpAddr> {
    let mut fs = l.fs.borrow_mut();
    let Ok(id) = fs.lookup("/", "/etc/resolv.conf", true) else {
        return Vec::new();
    };
    let Ok(bytes) = fs.file(id) else {
        return Vec::new();
    };
    String::from_utf8_lossy(&bytes[..bytes.len().min(65536)])
        .lines()
        .filter_map(|line| line.trim().strip_prefix("nameserver"))
        .filter_map(|rest| rest.trim().split('%').next()?.parse().ok())
        .map(|ip: std::net::IpAddr| canonical(SocketAddr::new(ip, 53)).ip())
        .collect()
}
/// An address that reaches the device itself, under any spelling the host accepts.
fn host_local(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(v4) => {
            v4.is_loopback() || v4.is_unspecified() || v4.is_link_local() || v4.is_broadcast() || v4.octets()[0] == 0
        }
        std::net::IpAddr::V6(v6) => {
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.segments()[0] & 0xffc0 == 0xfe80
                || v6.to_ipv4().is_some_and(|v4| host_local(std::net::IpAddr::V4(v4)))
        }
    }
}
pub(super) struct Socket {
    pub fd: rustix::fd::OwnedFd,
    pub domain: u64,
    pub kind: u64,
    /// Set once the guest connects this socket to a name service port, so later
    /// sends without an address are still checked by [`refused_lookup`].
    pub names: std::cell::Cell<bool>,
}
/// The device pairing service. A guest that reaches it on the phone itself can
/// install apps and drive developer services, so no guest may connect there.
const PAIRING_PORT: u16 = 62078;
/// Apple ID sign-in and developer signing hosts. Guests may not look these up:
/// they are only needed to sign apps for install outside the App Store.
const SIGNING_HOSTS: [&str; 3] = ["gsa.apple.com", "developerservices2.apple.com", "idmsa.apple.com"];
/// Service labels a guest would browse for to find the device pairing service.
const PAIRING_SERVICES: [&str; 4] = ["_remotepairing", "_remotepairing-manual-pairing", "_apple-mobdev2", "_apple-pairable"];
fn name_service(port: u16) -> bool {
    port == 53 || port == 5353
}
fn refused_name(name: &str) -> bool {
    SIGNING_HOSTS.iter().any(|host| name == *host || name.strip_suffix(host).is_some_and(|rest| rest.ends_with('.')))
        || name.split('.').any(|label| PAIRING_SERVICES.contains(&label))
}
/// True when `message` is a DNS or mDNS query that asks about a refused name.
/// `stream` messages carry a two-byte length first. Anything that does not parse
/// as a plain query is left alone.
fn refused_lookup(message: &[u8], stream: bool) -> bool {
    let message = if stream { message.get(2..).unwrap_or(&[]) } else { message };
    if message.len() < 12 || message[2] & 0x80 != 0 {
        return false;
    }
    let questions = u16::from_be_bytes([message[4], message[5]]).min(8);
    let mut at = 12;
    for _ in 0..questions {
        let mut name = String::new();
        loop {
            let Some(&len) = message.get(at) else { return false };
            at += 1;
            if len == 0 {
                break;
            }
            let Some(label) = message.get(at..at + len as usize).filter(|_| len < 64) else { return false };
            if !name.is_empty() {
                name.push('.');
            }
            name.extend(label.iter().map(|b| b.to_ascii_lowercase() as char));
            at += len as usize;
        }
        if refused_name(&name) {
            return true;
        }
        at += 4;
    }
    false
}
fn configure(fd: &rustix::fd::OwnedFd) -> Result<(), Errno> {
    rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
    rustix::io::ioctl_fionbio(fd, true)?;
    #[cfg(target_vendor = "apple")]
    host::sockopt::set_socket_nosigpipe(fd, true)?;
    Ok(())
}
fn error(e: Errno) -> i64 {
    -(match e {
        Errno::AGAIN => 11,
        Errno::INPROGRESS => 115,
        Errno::ALREADY => 114,
        Errno::ISCONN => 106,
        Errno::NOTCONN => 107,
        Errno::CONNREFUSED => 111,
        Errno::CONNRESET => 104,
        Errno::CONNABORTED => 103,
        Errno::ADDRINUSE => 98,
        Errno::ADDRNOTAVAIL => 99,
        Errno::NETUNREACH => 101,
        Errno::HOSTUNREACH => 113,
        Errno::TIMEDOUT => 110,
        Errno::INVAL => 22,
        Errno::ACCESS => 13,
        Errno::PERM => 1,
        Errno::PIPE => 32,
        Errno::NOMEM => 12,
        Errno::NOBUFS => 105,
        Errno::INTR => 4,
        Errno::MSGSIZE => 90,
        Errno::AFNOSUPPORT => 97,
        Errno::PROTONOSUPPORT => 93,
        Errno::NOPROTOOPT => 92,
        Errno::OPNOTSUPP => 95,
        Errno::DESTADDRREQ => 89,
        Errno::MFILE => 24,
        Errno::NFILE => 23,
        _ => 5,
    })
}
pub(super) fn readiness(socket: &Socket) -> u32 {
    let mut fds = [PollFd::new(&socket.fd, PollFlags::IN | PollFlags::OUT)];
    if rustix::event::poll(&mut fds, Some(&Timespec::default())).is_err() {
        return 8;
    }
    let flags = fds[0].revents();
    u32::from(flags.contains(PollFlags::IN))
        | (u32::from(flags.contains(PollFlags::OUT)) * 4)
        | (u32::from(flags.contains(PollFlags::ERR)) * 8)
        | (u32::from(flags.contains(PollFlags::HUP)) * 16)
}
impl Machine {
    fn address(&self, at: u64, len: u64) -> Result<Result<SocketAddr, i64>, Error> {
        if len < 2 {
            return Ok(Err(-22));
        }
        let family = self.memory.read(at, 2, Access::Read)?;
        let size = match family {
            2 => 16,
            10 => 28,
            _ => return Ok(Err(-97)),
        };
        if len < size {
            return Ok(Err(-22));
        }
        let b = self.memory.bytes(at, size as usize)?;
        let port = u16::from_be_bytes([b[2], b[3]]);
        Ok(Ok(if family == 2 {
            SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(b[4], b[5], b[6], b[7]), port))
        } else {
            SocketAddr::V6(SocketAddrV6::new(
                Ipv6Addr::from(<[u8; 16]>::try_from(&b[8..24]).unwrap()),
                port,
                u32::from_be_bytes(b[4..8].try_into().unwrap()),
                u32::from_le_bytes(b[24..28].try_into().unwrap()),
            ))
        }))
    }
    /// `bind`: the local address a socket takes; otherwise a destination of `socket`.
    fn permitted(&self, l: &Linux, socket: &Socket, addr: &SocketAddr, bind: bool) -> bool {
        if addr.port() == PAIRING_PORT {
            return false;
        }
        match self.network {
            NetworkPolicy::Disabled => false,
            NetworkPolicy::Host => true,
            NetworkPolicy::Loopback => addr.ip().is_loopback(),
            NetworkPolicy::External => {
                let target = canonical(*addr);
                bind || !host_local(target.ip())
                    || target.port() == 53 && resolvers(l).contains(&target.ip())
                    || l.bound.borrow().iter().any(|(own, kind, held)| {
                        held.strong_count() > 0
                            && *kind == socket.kind
                            && own.port() == target.port()
                            && own.is_ipv4() == target.is_ipv4()
                            && (own.ip() == target.ip() || own.ip().is_unspecified())
                    })
            }
        }
    }
    /// Under `External`, remember the address `socket` is bound to (after bind or listen).
    fn record_bound(&self, l: &Linux, socket: &Rc<Socket>) {
        if self.network != NetworkPolicy::External {
            return;
        }
        let Ok(Some(local)) = host::getsockname(&socket.fd).map(|addr| SocketAddr::try_from(addr).ok()) else {
            return;
        };
        let local = canonical(local);
        let mut bound = l.bound.borrow_mut();
        bound.retain(|(_, _, held)| held.strong_count() > 0);
        if !bound.iter().any(|(known, _, held)| *known == local && std::ptr::eq(held.as_ptr(), Rc::as_ptr(socket))) {
            bound.push((local, socket.kind, Rc::downgrade(socket)));
        }
    }
    fn write_address(&mut self, at: u64, length: u64, addr: &host::SocketAddrAny) -> Result<(), Error> {
        if at == 0 {
            return Ok(());
        }
        let capacity = self.memory.read(length, 4, Access::Read)? as usize;
        self.memory.check(length, 4, Access::Write)?;
        if addr.address_family() == host::AddressFamily::UNIX {
            self.memory.write_bytes(at, &1u16.to_le_bytes()[..capacity.min(2)])?;
            self.memory.write(length, 4, 2)?;
            return Ok(());
        }
        let mut bytes = Vec::new();
        match SocketAddr::try_from(addr.clone()).map_err(|_| Error::UnsupportedElf("host returned unsupported socket address"))? {
            SocketAddr::V4(a) => {
                bytes.extend_from_slice(&2u16.to_le_bytes());
                bytes.extend_from_slice(&a.port().to_be_bytes());
                bytes.extend_from_slice(&a.ip().octets());
                bytes.resize(16, 0);
            }
            SocketAddr::V6(a) => {
                bytes.extend_from_slice(&10u16.to_le_bytes());
                bytes.extend_from_slice(&a.port().to_be_bytes());
                bytes.extend_from_slice(&a.flowinfo().to_be_bytes());
                bytes.extend_from_slice(&a.ip().octets());
                bytes.extend_from_slice(&a.scope_id().to_le_bytes());
            }
        }
        self.memory.write_bytes(at, &bytes[..capacity.min(bytes.len())])?;
        self.memory.write(length, 4, bytes.len() as u64)
    }
    pub(super) fn network_call(&mut self, l: &mut Linux, n: u64, a: &[u64; 6]) -> Result<i64, Error> {
        macro_rules! errno {
            ($value:expr) => {
                match $value {
                    Ok(v) => v,
                    Err(e) => return Ok(e),
                }
            };
        }
        macro_rules! host {
            ($value:expr) => {
                match $value {
                    Ok(v) => v,
                    Err(e) => return Ok(error(e)),
                }
            };
        }
        if n == 199 {
            // Anonymous local IPC never exposes host UNIX paths or requires networking.
            if a[0] != 1 || a[1] & !0x80801 != 0 || a[1] & 1 == 0 || a[2] != 0 {
                return Ok(-95);
            }
            self.memory.check(a[3], 8, Access::Write)?;
            let first = errno!(l.next_fd(0));
            let second = errno!(l.next_fd(first + 1));
            let (left, right) =
                host!(host::socketpair(host::AddressFamily::UNIX, host::SocketType::STREAM, host::SocketFlags::empty(), None));
            host!(configure(&left));
            host!(configure(&right));
            for (fd, socket) in [(first, left), (second, right)] {
                l.fds.borrow_mut().insert(
                    fd,
                    Fd {
                        open: Rc::new(RefCell::new(Open {
                            activity: 0,
                            _inode: None,
                            kind: Kind::Socket(Rc::new(Socket { fd: socket, domain: 1, kind: 1, names: Default::default() })),
                            offset: 0,
                            flags: 2 | (a[1] & 0x800),
                        })),
                        cloexec: a[1] & 0x80000 != 0,
                    },
                );
            }
            self.memory.write(a[3], 4, first)?;
            self.memory.write(a[3] + 4, 4, second)?;
            return Ok(0);
        }
        if n == 198 {
            if self.network == NetworkPolicy::Disabled {
                return Ok(-13);
            }
            let domain = match a[0] {
                2 => host::AddressFamily::INET,
                10 => host::AddressFamily::INET6,
                _ => return Ok(-97),
            };
            if a[1] & !0x8080f != 0 {
                return Ok(-22);
            }
            let kind = a[1] & 15;
            let ty = match kind {
                1 => host::SocketType::STREAM,
                2 => host::SocketType::DGRAM,
                _ => return Ok(-94),
            };
            let protocol = match a[2] {
                0 => None,
                6 if kind == 1 => Some(host::ipproto::TCP),
                17 if kind == 2 => Some(host::ipproto::UDP),
                _ => return Ok(-93),
            };
            let fd = errno!(l.next_fd(0));
            let socket = host!(host::socket(domain, ty, protocol));
            host!(configure(&socket));
            l.fds.borrow_mut().insert(
                fd,
                Fd {
                    open: Rc::new(RefCell::new(Open {
                        activity: 0,
                        _inode: None,
                        kind: Kind::Socket(Rc::new(Socket { fd: socket, domain: a[0], kind, names: Default::default() })),
                        offset: 0,
                        flags: 2 | (a[1] & 0x800),
                    })),
                    cloexec: a[1] & 0x80000 != 0,
                },
            );
            return Ok(fd as i64);
        }
        let fd = errno!(l.fd(a[0]));
        let open = fd.open.borrow();
        let Kind::Socket(socket) = &open.kind else {
            return Ok(-88);
        };
        match n {
            200 | 203 => {
                let address = errno!(self.address(a[1], a[2])?);
                if !self.permitted(l, socket, &address, n == 200) {
                    return Ok(-13);
                }
                if n == 200 {
                    host!(host::bind(&socket.fd, &address));
                    self.record_bound(l, socket);
                } else {
                    socket.names.set(name_service(address.port()));
                    match host::connect(&socket.fd, &address) {
                        Ok(()) => {}
                        Err(Errno::ISCONN) if l.connecting == Some(a[0]) => {}
                        Err(Errno::INPROGRESS | Errno::ALREADY) if open.flags & 0x800 == 0 => {
                            l.connecting = Some(a[0]);
                            l.blocked = Some(Block::Socket(socket.clone(), 4));
                            return Ok(0);
                        }
                        Err(e) => return Ok(error(e)),
                    }
                    l.connecting = None;
                }
                Ok(0)
            }
            201 => {
                host!(host::listen(&socket.fd, (a[1] as i32).clamp(0, 128)));
                self.record_bound(l, socket); // listen() binds an unbound socket to a free port.
                Ok(0)
            }
            202 | 242 => {
                let flags = if n == 242 { a[3] } else { 0 };
                if flags & !0x80800 != 0 {
                    return Ok(-22);
                }
                let new = errno!(l.next_fd(0));
                if a[1] != 0 {
                    let len = self.memory.read(a[2], 4, Access::Read)?;
                    self.memory.check(a[2], 4, Access::Write)?;
                    self.memory.check(a[1], len.min(28) as usize, Access::Write)?;
                }
                let (accepted, address) = match host::acceptfrom(&socket.fd) {
                    Ok(v) => v,
                    Err(Errno::AGAIN) if open.flags & 0x800 == 0 => {
                        l.blocked = Some(Block::Socket(socket.clone(), 1));
                        return Ok(0);
                    }
                    Err(e) => return Ok(error(e)),
                };
                host!(configure(&accepted));
                if let Some(address) = address {
                    self.write_address(a[1], a[2], &address)?;
                }
                l.fds.borrow_mut().insert(
                    new,
                    Fd {
                        open: Rc::new(RefCell::new(Open {
                            activity: 0,
                            _inode: None,
                            kind: Kind::Socket(Rc::new(Socket {
                                fd: accepted,
                                domain: socket.domain,
                                kind: socket.kind,
                                names: Default::default(),
                            })),
                            offset: 0,
                            flags: 2 | (flags & 0x800),
                        })),
                        cloexec: flags & 0x80000 != 0,
                    },
                );
                Ok(new as i64)
            }
            204 | 205 => {
                let addr = if n == 204 {
                    host!(host::getsockname(&socket.fd))
                } else {
                    let Some(addr) = host!(host::getpeername(&socket.fd)) else {
                        return Ok(-107);
                    };
                    addr
                };
                self.write_address(a[1], a[2], &addr)?;
                Ok(0)
            }
            206 | 207 => self.socket_io(l, socket, open.flags, n == 206, a),
            211 | 212 => self.socket_msg(l, socket, open.flags, n == 211, a),
            208 => {
                if a[4] < 4 {
                    return Ok(-22);
                }
                let number = self.memory.read(a[3], 4, Access::Read)? as u32 as i32;
                let value = number != 0;
                let positive = || u32::try_from(number).ok().filter(|v| *v > 0);
                match (a[1], a[2]) {
                    (1, 2 | 15) if self.network == NetworkPolicy::External => {}
                    (1, 2) => host!(host::sockopt::set_socket_reuseaddr(&socket.fd, value)),
                    (1, 6) => host!(host::sockopt::set_socket_broadcast(&socket.fd, value)),
                    (1, 7) | (1, 8) => {
                        let Ok(size) = usize::try_from(number) else {
                            return Ok(-22);
                        };
                        if a[2] == 7 {
                            host!(host::sockopt::set_socket_send_buffer_size(&socket.fd, size))
                        } else {
                            host!(host::sockopt::set_socket_recv_buffer_size(&socket.fd, size))
                        }
                    }
                    (1, 9) => host!(host::sockopt::set_socket_keepalive(&socket.fd, value)),
                    (1, 15) => host!(host::sockopt::set_socket_reuseport(&socket.fd, value)),
                    (6, 1) => host!(host::sockopt::set_tcp_nodelay(&socket.fd, value)),
                    (6, 4) | (6, 5) => {
                        let Some(seconds) = positive() else {
                            return Ok(-22);
                        };
                        let interval = std::time::Duration::from_secs(u64::from(seconds));
                        if a[2] == 4 {
                            host!(host::sockopt::set_tcp_keepidle(&socket.fd, interval))
                        } else {
                            host!(host::sockopt::set_tcp_keepintvl(&socket.fd, interval))
                        }
                    }
                    (6, 6) => {
                        let Some(count) = positive() else {
                            return Ok(-22);
                        };
                        host!(host::sockopt::set_tcp_keepcnt(&socket.fd, count))
                    }
                    (41, 26) => host!(host::sockopt::set_ipv6_v6only(&socket.fd, value)),
                    _ => return Ok(-92),
                };
                Ok(0)
            }
            209 => {
                let count = self.memory.read(a[4], 4, Access::Read)?.min(4) as usize;
                self.memory.check(a[4], 4, Access::Write)?;
                self.memory.check(a[3], count, Access::Write)?;
                let value = match (a[1], a[2]) {
                    (1, 2) => u32::from(host!(host::sockopt::socket_reuseaddr(&socket.fd))),
                    (1, 3) => socket.kind as u32,
                    (1, 4) => host!(host::sockopt::socket_error(&socket.fd)).err().map_or(0, |e| (-error(e)) as u32),
                    (1, 7) => host!(host::sockopt::socket_send_buffer_size(&socket.fd)).min(i32::MAX as usize) as u32,
                    (1, 8) => host!(host::sockopt::socket_recv_buffer_size(&socket.fd)).min(i32::MAX as usize) as u32,
                    (1, 9) => u32::from(host!(host::sockopt::socket_keepalive(&socket.fd))),
                    (6, 1) => u32::from(host!(host::sockopt::tcp_nodelay(&socket.fd))),
                    (41, 26) => u32::from(host!(host::sockopt::ipv6_v6only(&socket.fd))),
                    _ => return Ok(-92),
                };
                self.memory.write_bytes(a[3], &value.to_le_bytes()[..count])?;
                self.memory.write(a[4], 4, count as u64)?;
                Ok(0)
            }
            210 => {
                let how = match a[1] {
                    0 => host::Shutdown::Read,
                    1 => host::Shutdown::Write,
                    2 => host::Shutdown::Both,
                    _ => return Ok(-22),
                };
                host!(host::shutdown(&socket.fd, how));
                Ok(0)
            }
            _ => Ok(-38),
        }
    }
    pub(super) fn socket_io(&mut self, l: &mut Linux, socket: &Rc<Socket>, flags: u64, write: bool, a: &[u64; 6]) -> Result<i64, Error> {
        if a[2] > self.limits.memory_bytes as u64 {
            return Ok(-22);
        }
        if a[3] & !(0x40 | 0x4000) != 0 {
            return Ok(-95);
        }
        let blocking = flags & 0x800 == 0 && a[3] & 0x40 == 0;
        let done = if write { l.partial_send.min(a[2] as usize) } else { 0 };
        let result = if write {
            let data = self.memory.bytes(a[1] + done as u64, a[2] as usize - done)?;
            #[cfg(target_vendor = "apple")]
            let send = host::SendFlags::empty();
            #[cfg(not(target_vendor = "apple"))]
            let send = host::SendFlags::NOSIGNAL;
            if a[4] != 0 {
                let address = match self.address(a[4], a[5])? {
                    Ok(a) => a,
                    Err(e) => return Ok(e),
                };
                if !self.permitted(l, socket, &address, false) || (name_service(address.port()) && refused_lookup(&data, socket.kind == 1))
                {
                    return Ok(-13);
                }
                host::sendto(&socket.fd, &data, send, &address)
            } else {
                if socket.names.get() && refused_lookup(&data, socket.kind == 1) {
                    return Ok(-13);
                }
                host::send(&socket.fd, &data, send)
            }
        } else {
            self.memory.check(a[1], a[2] as usize, Access::Write)?;
            if a[4] != 0 {
                let len = self.memory.read(a[5], 4, Access::Read)?;
                self.memory.check(a[5], 4, Access::Write)?;
                self.memory.check(a[4], len.min(28) as usize, Access::Write)?;
            }
            let mut data = vec![0; a[2] as usize];
            match host::recvfrom(&socket.fd, data.as_mut_slice(), host::RecvFlags::empty()) {
                Ok((count, _, addr)) => {
                    self.memory.write_bytes(a[1], &data[..count])?;
                    if let Some(addr) = addr {
                        self.write_address(a[4], a[5], &addr)?;
                    }
                    Ok(count)
                }
                Err(e) => Err(e),
            }
        };
        if write {
            return Ok(Self::finish_send(l, socket, blocking, a[2] as usize, done, result));
        }
        match result {
            Ok(n) => Ok(n as i64),
            Err(Errno::AGAIN) if blocking => {
                l.blocked = Some(Block::Socket(socket.clone(), 1));
                Ok(0)
            }
            Err(e) => Ok(error(e)),
        }
    }
    /// A blocking stream send returns only once all of its bytes are queued, however small the
    /// host's buffer, so callers can rely on it: the rest is sent when the socket is writable.
    fn finish_send(l: &mut Linux, socket: &Rc<Socket>, blocking: bool, len: usize, done: usize, result: Result<usize, Errno>) -> i64 {
        match result {
            Ok(n) if blocking && socket.kind == 1 && done + n < len => {
                l.partial_send = done + n;
                l.blocked = Some(Block::Socket(socket.clone(), 4));
                0
            }
            Ok(n) => {
                l.partial_send = 0;
                (done + n) as i64
            }
            Err(Errno::AGAIN) if blocking => {
                l.blocked = Some(Block::Socket(socket.clone(), 4));
                0
            }
            Err(_) if done > 0 => {
                l.partial_send = 0;
                done as i64
            }
            Err(e) => error(e),
        }
    }
    /// sendmsg/recvmsg over a guest msghdr (name, namelen, iov, iovlen, control,
    /// controllen, flags). musl's resolver reads DNS replies this way. Ancillary data
    /// is never delivered: recvmsg reports an empty control buffer, sendmsg refuses one.
    fn socket_msg(&mut self, l: &mut Linux, socket: &Rc<Socket>, flags: u64, write: bool, a: &[u64; 6]) -> Result<i64, Error> {
        let msg = a[1];
        if a[2] & !(0x40 | 0x4000) != 0 {
            return Ok(-95);
        }
        let name = self.memory.read(msg, 8, Access::Read)?;
        let iov = self.memory.read(msg + 16, 8, Access::Read)?;
        let iovlen = self.memory.read(msg + 24, 8, Access::Read)?;
        let controllen = self.memory.read(msg + 40, 8, Access::Read)?;
        if iovlen > 1024 {
            return Ok(-22);
        }
        let mut parts = Vec::with_capacity(iovlen as usize);
        let mut total = 0u64;
        for i in 0..iovlen {
            let base = self.memory.read(iov + i * 16, 8, Access::Read)?;
            let len = self.memory.read(iov + i * 16 + 8, 8, Access::Read)?;
            total = total.saturating_add(len);
            parts.push((base, len as usize));
        }
        if total > self.limits.memory_bytes as u64 {
            return Ok(-22);
        }
        let blocking = flags & 0x800 == 0 && a[2] & 0x40 == 0;
        let done = if write { l.partial_send.min(total as usize) } else { 0 };
        let result = if write {
            if controllen != 0 {
                return Ok(-95);
            }
            let mut data = Vec::with_capacity(total as usize);
            for (base, len) in &parts {
                data.extend(self.memory.bytes(*base, *len)?);
            }
            #[cfg(target_vendor = "apple")]
            let send = host::SendFlags::empty();
            #[cfg(not(target_vendor = "apple"))]
            let send = host::SendFlags::NOSIGNAL;
            if name != 0 {
                let namelen = self.memory.read(msg + 8, 4, Access::Read)?;
                let address = match self.address(name, namelen)? {
                    Ok(a) => a,
                    Err(e) => return Ok(e),
                };
                if !self.permitted(l, socket, &address, false) || (name_service(address.port()) && refused_lookup(&data, socket.kind == 1))
                {
                    return Ok(-13);
                }
                host::sendto(&socket.fd, &data[done..], send, &address)
            } else {
                if socket.names.get() && refused_lookup(&data, socket.kind == 1) {
                    return Ok(-13);
                }
                host::send(&socket.fd, &data[done..], send)
            }
        } else {
            for (base, len) in &parts {
                self.memory.check(*base, *len, Access::Write)?;
            }
            self.memory.check(msg + 8, 4, Access::Write)?;
            self.memory.check(msg + 40, 12, Access::Write)?;
            let mut data = vec![0; total as usize];
            match host::recvfrom(&socket.fd, data.as_mut_slice(), host::RecvFlags::empty()) {
                Ok((count, _, addr)) => {
                    let mut at = 0;
                    for (base, len) in &parts {
                        let n = (*len).min(count - at);
                        self.memory.write_bytes(*base, &data[at..at + n])?;
                        at += n;
                    }
                    match addr {
                        Some(addr) if name != 0 => self.write_address(name, msg + 8, &addr)?,
                        _ => self.memory.write(msg + 8, 4, 0)?,
                    }
                    self.memory.write(msg + 40, 8, 0)?;
                    self.memory.write(msg + 48, 4, 0)?;
                    Ok(count)
                }
                Err(e) => Err(e),
            }
        };
        if write {
            return Ok(Self::finish_send(l, socket, blocking, total as usize, done, result));
        }
        match result {
            Ok(n) => Ok(n as i64),
            Err(Errno::AGAIN) if blocking => {
                l.blocked = Some(Block::Socket(socket.clone(), 1));
                Ok(0)
            }
            Err(e) => Ok(error(e)),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::{refused_lookup, refused_name};
    fn query(names: &[&str]) -> Vec<u8> {
        let mut m = vec![0x12, 0x34, 1, 0, 0, names.len() as u8, 0, 0, 0, 0, 0, 0];
        for name in names {
            for label in name.split('.') {
                m.push(label.len() as u8);
                m.extend_from_slice(label.as_bytes());
            }
            m.extend_from_slice(&[0, 0, 1, 0, 1]);
        }
        m
    }
    #[test]
    fn signing_hosts_and_pairing_services_are_refused_by_name() {
        for name in ["gsa.apple.com", "a.gsa.apple.com", "developerservices2.apple.com", "idmsa.apple.com"] {
            assert!(refused_name(name), "{name}");
        }
        for name in ["_remotepairing._tcp.local", "_apple-mobdev2._tcp.local", "phone._remotepairing._tcp.local"] {
            assert!(refused_name(name), "{name}");
        }
        for name in ["apple.com", "developer.apple.com", "notgsa.apple.com", "gsa.apple.com.example.org", "pypi.org", "_ssh._tcp.local"] {
            assert!(!refused_name(name), "{name}");
        }
    }
    #[test]
    fn lookups_are_read_from_plain_and_stream_queries_only() {
        assert!(refused_lookup(&query(&["GSA.Apple.com"]), false));
        assert!(refused_lookup(&query(&["pypi.org", "developerservices2.apple.com"]), false));
        assert!(!refused_lookup(&query(&["pypi.org"]), false));
        let mut stream = vec![0, 0];
        stream.extend(query(&["gsa.apple.com"]));
        assert!(refused_lookup(&stream, true));
        assert!(!refused_lookup(&stream, false));
        // Replies, short messages and cut-off names are not queries to judge.
        let mut reply = query(&["gsa.apple.com"]);
        reply[2] |= 0x80;
        assert!(!refused_lookup(&reply, false));
        assert!(!refused_lookup(&[0; 5], false));
        let cut = query(&["gsa.apple.com"]);
        assert!(!refused_lookup(&cut[..18], false));
    }
}
