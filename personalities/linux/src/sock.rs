//! Sockets inside this machine: Unix domain (stream, datagram, seqpacket,
//! with file descriptor passing) and TCP and UDP over the loopback
//! address. There is no network interface in the kernel (the Wi-Fi
//! driver's stack lives in the driver host): other addresses are
//! unreachable.

use crate::fd::{Obj, OpenFile, Special, O_CLOEXEC, O_NONBLOCK, O_RDWR, POLLIN, POLLOUT};
use crate::process::{self, Thread, EVENTS, SIGPIPE};
use alloc::collections::VecDeque;
use sunbeam_kernel::map::Map;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::time::uptime_us;
use sunbeam_kernel::vfs::{self, errno::*, Inode};

type R = Result<isize, Errno>;

const AF_UNIX: u16 = 1;
const AF_INET: u16 = 2;
const STREAM: usize = 1;
const DGRAM: usize = 2;
const SEQPACKET: usize = 5;
const CAPACITY: usize = 128 << 10;
const MSG_PEEK: usize = 2;
const MSG_TRUNC: usize = 0x20;
const MSG_DONTWAIT: usize = 0x40;
const MSG_WAITALL: usize = 0x100;
const MSG_NOSIGNAL: usize = 0x4000;
const MSG_CMSG_CLOEXEC: usize = 0x4000_0000;
const HUP: i16 = 0x10;
const ERR: i16 = 8;
const RDHUP: i16 = 0x2000;

struct Msg {
    data: Vec<u8>,
    off: usize,
    files: Vec<Arc<OpenFile>>,
    /// The sender's address, as a sockaddr.
    from: Vec<u8>,
}

/// One direction of a connection, or a datagram socket's inbox.
#[derive(Default)]
struct Chan(SpinLock<ChanState>);

#[derive(Default)]
struct ChanState {
    msgs: VecDeque<Msg>,
    bytes: usize,
    /// No more will come.
    ended: bool,
    /// Nobody will read.
    closed: bool,
    edges: (u32, u32),
}

impl Chan {
    fn close(&self, ended: bool, closed: bool) {
        let gone = {
            let mut s = self.0.lock();
            s.ended |= ended;
            s.closed |= closed;
            s.edges.0 += 1;
            s.edges.1 += 1;
            if closed { core::mem::take(&mut s.msgs) } else { VecDeque::new() }
        };
        drop(gone); // may close passed files
        EVENTS.wake_all();
    }

    /// `whole`: a message goes in one piece.
    fn send(&self, t: &Thread, data: &[u8], mut files: Vec<Arc<OpenFile>>, from: &[u8], whole: bool, nonblock: bool) -> Result<usize, Errno> {
        if whole && data.len() > CAPACITY {
            return Err(EMSGSIZE);
        }
        if !whole && data.is_empty() {
            return Ok(0);
        }
        let mut done = 0;
        loop {
            {
                let mut s = self.0.lock();
                if s.closed {
                    return if done > 0 { Ok(done) } else { Err(EPIPE) };
                }
                let room = CAPACITY.saturating_sub(s.bytes);
                let k = if whole {
                    if room >= data.len() { data.len() } else { 0 }
                } else {
                    room.min(data.len() - done)
                };
                if k > 0 || data.is_empty() {
                    let m = Msg { data: data[done..done + k].to_vec(), off: 0, files: core::mem::take(&mut files), from: from.to_vec() };
                    s.msgs.push_back(m);
                    s.bytes += k;
                    s.edges.0 += 1;
                    done += k;
                }
            }
            EVENTS.wake_all();
            if done == data.len() {
                return Ok(done);
            }
            if nonblock || t.info.killed() {
                return if done > 0 { Ok(done) } else if nonblock { Err(EAGAIN) } else { Err(EINTR) };
            }
            let need = if whole { data.len() } else { 1 };
            EVENTS.wait_until(|| {
                let s = self.0.lock();
                s.closed || CAPACITY.saturating_sub(s.bytes) >= need || t.info.killed()
            });
        }
    }

    /// Up to `max` bytes. Messages keep their boundaries if `whole`; a
    /// stream runs on, but not past passed files.
    fn recv(&self, t: &Thread, max: usize, whole: bool, flags: usize, nonblock: bool, deadline: u64) -> Result<Got, Errno> {
        let mut got = Got::default();
        loop {
            {
                let mut s = self.0.lock();
                if flags & MSG_PEEK != 0 {
                    if let Some(m) = s.msgs.front() {
                        let d = &m.data[m.off..];
                        got.data = d[..d.len().min(max)].to_vec();
                        got.from = m.from.clone();
                        got.truncated = whole && d.len() > max;
                        got.full = d.len();
                        return Ok(got);
                    }
                }
                let mut any = false;
                while let Some(m) = s.msgs.front_mut() {
                    if any && (whole || !m.files.is_empty()) || (!whole && got.data.len() == max) {
                        break;
                    }
                    any = true;
                    let left = m.data.len() - m.off;
                    let k = left.min(max - got.data.len());
                    got.data.extend_from_slice(&m.data[m.off..m.off + k]);
                    m.off += k;
                    got.files.append(&mut m.files);
                    got.full = left;
                    let end = whole || m.off == m.data.len();
                    let used = if whole { left } else { k };
                    if end {
                        got.truncated = whole && k < left;
                        if let Some(m) = s.msgs.pop_front() {
                            got.from = m.from;
                        }
                    }
                    s.bytes -= used;
                    s.edges.1 += 1;
                    if !got.files.is_empty() {
                        break;
                    }
                }
                if any && (whole || flags & MSG_WAITALL == 0 || got.data.len() == max) || max == 0 && !whole || s.ended || s.closed {
                    drop(s);
                    EVENTS.wake_all(); // there is room again
                    return Ok(got);
                }
            }
            let timeout = uptime_us() >= deadline;
            if nonblock || timeout || t.info.killed() {
                return if !got.data.is_empty() { Ok(got) } else if nonblock || timeout { Err(EAGAIN) } else { Err(EINTR) };
            }
            EVENTS.wait_until_deadline(
                || {
                    let s = self.0.lock();
                    !s.msgs.is_empty() || s.ended || s.closed || t.info.killed()
                },
                deadline,
            );
        }
    }
}

#[derive(Default)]
struct Got {
    data: Vec<u8>,
    files: Vec<Arc<OpenFile>>,
    from: Vec<u8>,
    truncated: bool,
    /// The whole message's length.
    full: usize,
}

#[derive(Clone)]
enum State {
    New,
    /// Connections nobody has accepted yet.
    Listening(Arc<SpinLock<(VecDeque<Arc<Socket>>, u32)>>),
    Connected { rx: Arc<Chan>, tx: Arc<Chan> },
    /// A datagram socket: its inbox, and where it is connected to.
    Datagram { rx: Arc<Chan>, to: Option<Vec<u8>> },
}

pub struct Socket {
    family: u16,
    kind: usize,
    state: SpinLock<State>,
    /// Addresses as sockaddr bytes.
    local: SpinLock<Vec<u8>>,
    peer: SpinLock<Vec<u8>>,
    peer_pid: SpinLock<u32>,
    pid: u32,
    rcv_timeout: SpinLock<u64>,
}

pub struct SockFile(pub Arc<Socket>);

/// Bound sockets by name (see `Socket::key`).
static NAMES: SpinLock<Map<Vec<u8>, Weak<Socket>>> = SpinLock::new(Map::new());

fn named(key: &[u8]) -> Option<Arc<Socket>> {
    NAMES.lock().get(key).and_then(|w| w.upgrade())
}

fn inet(port: u16) -> Vec<u8> {
    let p = port.to_be_bytes();
    vec![AF_INET as u8, 0, p[0], p[1], 127, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 0]
}

impl Socket {
    fn new(t: &Thread, family: u16, kind: usize, state: State) -> Arc<Socket> {
        Arc::new(Socket {
            family,
            kind,
            state: SpinLock::new(state),
            local: SpinLock::new(family.to_le_bytes().to_vec()),
            peer: SpinLock::new(Vec::new()),
            peer_pid: SpinLock::new(0),
            pid: t.info.pid,
            rcv_timeout: SpinLock::new(0),
        })
    }

    fn state(&self) -> State {
        self.state.lock().clone()
    }

    fn whole(&self) -> bool {
        self.kind != STREAM
    }

    /// The registry key of a sockaddr, the path if it names a file, and
    /// the address in full. `Err` if it is not an address here.
    fn key(&self, t: &Thread, addr: &[u8]) -> Result<(Vec<u8>, Option<String>), Errno> {
        if addr.len() < 2 || u16::from_le_bytes([addr[0], addr[1]]) != self.family {
            return Err(if addr.len() < 2 { EINVAL } else { EAFNOSUPPORT });
        }
        let kind = if self.kind == DGRAM { b'd' } else { b's' };
        if self.family == AF_INET {
            if addr.len() < 8 {
                return Err(EINVAL);
            }
            if addr[4] != 127 && addr[4..8] != [0; 4] {
                return Err(ENETUNREACH);
            }
            return Ok((vec![b'i', kind, addr[2], addr[3]], None));
        }
        let name = &addr[2..];
        if name.first().is_none_or(|&c| c == 0) {
            let mut k = vec![b'a', kind];
            k.extend_from_slice(name);
            return Ok((k, None));
        }
        let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
        let path = t.abs_path(core::str::from_utf8(&name[..end]).map_err(|_| EINVAL)?);
        let ino = vfs::lookup(&path, true).map_or(0, |n| n.ino());
        let mut k = vec![b'f', kind];
        k.extend_from_slice(&ino.to_le_bytes());
        Ok((k, Some(path)))
    }

    fn bind(self: &Arc<Self>, t: &Thread, addr: &[u8]) -> Result<(), Errno> {
        if self.local.lock().len() > 2 {
            return Err(EINVAL);
        }
        let mut addr = addr.to_vec();
        if self.family == AF_INET && addr.len() >= 8 && addr[2..4] == [0, 0] {
            let port = self.free_port(t)?;
            addr[2..4].copy_from_slice(&port.to_be_bytes());
        }
        let (mut key, path) = self.key(t, &addr).map_err(|e| if e == ENETUNREACH { EADDRNOTAVAIL } else { e })?;
        if let Some(p) = path {
            let (dir, name) = vfs::lookup_parent(&p)?;
            let node = Inode::new_socket(0o777 & !t.umask);
            key.truncate(2);
            key.extend_from_slice(&node.ino().to_le_bytes());
            dir.link(&name, node).map_err(|e| if e == EEXIST { EADDRINUSE } else { e })?;
        } else if named(&key).is_some() {
            return Err(EADDRINUSE);
        }
        let mut n = NAMES.lock();
        n.retain(|_, w| w.strong_count() > 0);
        n.insert(key, Arc::downgrade(self));
        *self.local.lock() = addr;
        Ok(())
    }

    fn free_port(&self, t: &Thread) -> Result<u16, Errno> {
        static NEXT: SpinLock<u16> = SpinLock::new(0);
        for _ in 0..28_000 {
            let port = {
                let mut n = NEXT.lock();
                *n = (*n + 1) % 28_000;
                32_768 + *n
            };
            if named(&self.key(t, &inet(port))?.0).is_none() {
                return Ok(port);
            }
        }
        Err(EADDRINUSE)
    }

    fn connect(self: &Arc<Self>, t: &Thread, addr: &[u8]) -> Result<(), Errno> {
        if let State::Datagram { rx, .. } = self.state() {
            let to = if addr.len() >= 2 && addr[..2] == [0, 0] { None } else { Some(addr.to_vec()) };
            if let Some(a) = &to {
                self.key(t, a)?;
            }
            *self.peer.lock() = to.clone().unwrap_or_default();
            *self.state.lock() = State::Datagram { rx, to };
            return Ok(());
        }
        match self.state() {
            State::New => {}
            State::Connected { .. } => return Err(EISCONN),
            _ => return Err(EINVAL),
        }
        let (key, path) = self.key(t, addr)?;
        if let Some(p) = path {
            vfs::lookup(&p, true)?;
        }
        let server = named(&key).ok_or(ECONNREFUSED)?;
        let State::Listening(q) = server.state() else { return Err(ECONNREFUSED) };
        if server.kind != self.kind {
            return Err(EPROTOTYPE);
        }
        if self.family == AF_INET && self.local.lock().len() <= 2 {
            let p = self.free_port(t)?;
            *self.local.lock() = inet(p);
        }
        let (up, down) = (Arc::new(Chan::default()), Arc::new(Chan::default()));
        let other = Socket::new(t, self.family, self.kind, State::Connected { rx: up.clone(), tx: down.clone() });
        *other.local.lock() = server.local.lock().clone();
        *other.peer.lock() = self.local.lock().clone();
        *other.peer_pid.lock() = t.info.pid;
        *self.peer.lock() = addr.to_vec();
        *self.peer_pid.lock() = server.pid;
        *self.state.lock() = State::Connected { rx: down, tx: up };
        {
            let mut q = q.lock();
            q.0.push_back(other);
            q.1 += 1;
        }
        EVENTS.wake_all();
        Ok(())
    }

    fn accept(&self, t: &Thread, nonblock: bool) -> Result<Arc<Socket>, Errno> {
        let State::Listening(q) = self.state() else { return Err(EINVAL) };
        loop {
            if let Some(s) = q.lock().0.pop_front() {
                return Ok(s);
            }
            if nonblock {
                return Err(EAGAIN);
            }
            if t.info.killed() {
                return Err(EINTR);
            }
            EVENTS.wait_until(|| !q.lock().0.is_empty() || t.info.killed());
        }
    }

    fn send(&self, t: &Thread, data: &[u8], files: Vec<Arc<OpenFile>>, to: Option<&[u8]>, flags: usize, nonblock: bool) -> Result<usize, Errno> {
        let nonblock = nonblock || flags & MSG_DONTWAIT != 0;
        let from = self.local.lock().clone();
        let r = match self.state() {
            State::Connected { tx, .. } => tx.send(t, data, files, &from, self.whole(), nonblock),
            State::Datagram { to: dflt, .. } => {
                let a = to.map(|a| a.to_vec()).or(dflt).ok_or(EDESTADDRREQ)?;
                let s = named(&self.key(t, &a)?.0).ok_or(ECONNREFUSED)?;
                let State::Datagram { rx, .. } = s.state() else { return Err(EPROTOTYPE) };
                rx.send(t, data, files, &from, true, nonblock)
            }
            _ => Err(ENOTCONN),
        };
        if r == Err(EPIPE) && flags & MSG_NOSIGNAL == 0 {
            process::signal(&t.info, SIGPIPE);
        }
        r
    }

    fn recv(&self, t: &Thread, max: usize, flags: usize, nonblock: bool) -> Result<Got, Errno> {
        let rx = match self.state() {
            State::Connected { rx, .. } | State::Datagram { rx, .. } => rx,
            _ => return Err(ENOTCONN),
        };
        let limit = match *self.rcv_timeout.lock() {
            0 => u64::MAX,
            us => uptime_us() + us,
        };
        rx.recv(t, max, self.whole(), flags, nonblock || flags & MSG_DONTWAIT != 0, limit)
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        match core::mem::replace(&mut *self.state.lock(), State::New) {
            State::Connected { rx, tx } => {
                rx.close(false, true);
                tx.close(true, false);
            }
            State::Datagram { rx, .. } => rx.close(false, true),
            _ => {}
        }
    }
}

impl Special for SockFile {
    fn read(&self, t: &Thread, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        let g = self.0.recv(t, buf.len(), 0, nonblock)?;
        buf[..g.data.len()].copy_from_slice(&g.data);
        Ok(g.data.len())
    }
    fn send(&self, t: &Thread, data: &[u8], nonblock: bool) -> Result<usize, Errno> {
        // (file_write raises SIGPIPE)
        self.0.send(t, data, Vec::new(), None, MSG_NOSIGNAL, nonblock)
    }
    fn ready(&self) -> i16 {
        match self.0.state() {
            State::New => POLLOUT | HUP,
            State::Listening(q) => if q.lock().0.is_empty() { 0 } else { POLLIN },
            State::Datagram { rx, .. } => POLLOUT | if rx.0.lock().msgs.is_empty() { 0 } else { POLLIN },
            State::Connected { rx, tx } => {
                let mut r = 0;
                {
                    let s = rx.0.lock();
                    if !s.msgs.is_empty() || s.ended {
                        r |= POLLIN;
                    }
                    if s.ended {
                        r |= RDHUP;
                    }
                }
                let s = tx.0.lock();
                if s.closed {
                    r |= POLLOUT | if r & RDHUP != 0 { HUP } else { ERR };
                } else if s.bytes < CAPACITY {
                    r |= POLLOUT;
                }
                r
            }
        }
    }
    fn edges(&self) -> (u32, u32) {
        match self.0.state() {
            State::New => (0, 0),
            State::Listening(q) => (q.lock().1, 0),
            State::Datagram { rx, .. } => (rx.0.lock().edges.0, 0),
            State::Connected { rx, tx } => (rx.0.lock().edges.0, tx.0.lock().edges.1),
        }
    }
    fn obj(&self) -> Obj {
        Obj::Socket(self.0.clone())
    }
    fn ioctl(&self, t: &mut Thread, req: usize, arg: usize) -> R {
        if req != 0x541B {
            return Err(ENOTTY);
        }
        // FIONREAD
        let n = match self.0.state() {
            State::Connected { rx, .. } => rx.0.lock().bytes,
            State::Datagram { rx, .. } => rx.0.lock().msgs.front().map_or(0, |m| m.data.len()),
            _ => return Err(EINVAL),
        };
        t.write_u32(arg, n as u32).map(|_| 0)
    }
}

// ---------------------------------------------------------------- calls

fn get(t: &Thread, fd: usize) -> Result<(Arc<OpenFile>, Arc<Socket>), Errno> {
    let f = t.fds.get(fd)?;
    match f.obj() {
        Obj::Socket(s) => Ok((f, s)),
        _ => Err(ENOTSOCK),
    }
}

fn install(t: &Thread, s: Arc<Socket>, flags: usize) -> R {
    let f = OpenFile::special(Arc::new(SockFile(s)), O_RDWR | flags as u32 & O_NONBLOCK, String::from("socket:"));
    t.fds.alloc(f, 0, flags as u32 & O_CLOEXEC != 0).map(|fd| fd as isize)
}

fn read_addr(t: &mut Thread, p: usize, len: usize) -> Result<Vec<u8>, Errno> {
    if len as u32 as usize > 128 {
        return Err(EINVAL);
    }
    t.read_mem(p, len as u32 as usize)
}

/// Writes a sockaddr and its length (`lenp` holds the room there is).
fn write_addr(t: &mut Thread, p: usize, lenp: usize, a: &[u8]) -> Result<(), Errno> {
    if p == 0 || lenp == 0 {
        return Ok(());
    }
    let room = u32_at(&t.read_mem(lenp, 4)?, 0) as usize;
    t.write_mem(p, &a[..a.len().min(room)])?;
    t.write_u32(lenp, a.len() as u32)
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> usize {
    (u32_at(b, o) as u64 | (u32_at(b, o + 4) as u64) << 32) as usize
}

fn socket(t: &mut Thread, family: usize, kind: usize) -> R {
    let k = kind & 0xF;
    let state = match (family as u16, k) {
        (AF_UNIX, STREAM | SEQPACKET) | (AF_INET, STREAM) => State::New,
        (AF_UNIX | AF_INET, DGRAM) => State::Datagram { rx: Arc::new(Chan::default()), to: None },
        (AF_UNIX | AF_INET, _) => return Err(EPROTONOSUPPORT),
        _ => return Err(EAFNOSUPPORT),
    };
    let s = Socket::new(t, family as u16, k, state);
    install(t, s, kind)
}

fn socketpair(t: &mut Thread, family: usize, kind: usize, out: usize) -> R {
    let k = kind & 0xF;
    if family as u16 != AF_UNIX || !matches!(k, STREAM | DGRAM | SEQPACKET) {
        return Err(EOPNOTSUPP);
    }
    let (a, b) = (Arc::new(Chan::default()), Arc::new(Chan::default()));
    let one = Socket::new(t, AF_UNIX, k, State::Connected { rx: a.clone(), tx: b.clone() });
    let two = Socket::new(t, AF_UNIX, k, State::Connected { rx: b, tx: a });
    for s in [&one, &two] {
        *s.peer.lock() = AF_UNIX.to_le_bytes().to_vec();
        *s.peer_pid.lock() = t.info.pid;
    }
    let x = install(t, one, kind)?;
    let y = install(t, two, kind).inspect_err(|_| {
        let _ = t.fds.close(x as usize);
    })?;
    t.write_u64(out, x as u32 as u64 | (y as u64) << 32).map(|_| 0)
}

fn sendmsg(t: &mut Thread, fd: usize, msg: usize, flags: usize) -> R {
    let (f, s) = get(t, fd)?;
    let h = t.read_mem(msg, 56)?;
    let to = match (u64_at(&h, 0), u32_at(&h, 8)) {
        (0, _) | (_, 0) => None,
        (p, n) => Some(read_addr(t, p, n as usize)?),
    };
    let mut data = Vec::new();
    for (base, len) in crate::syscall::iovecs(t, u64_at(&h, 16), u64_at(&h, 24))? {
        data.extend_from_slice(&t.read_mem(base, len)?);
    }
    let mut files = Vec::new();
    let clen = u64_at(&h, 40).min(4096);
    if u64_at(&h, 32) != 0 && clen >= 16 {
        let c = t.read_mem(u64_at(&h, 32), clen)?;
        let mut o = 0;
        while o + 16 <= c.len() {
            let len = u64_at(&c, o);
            if len < 16 || o + len > c.len() {
                return Err(EINVAL);
            }
            if (u32_at(&c, o + 8), u32_at(&c, o + 12)) == (1, 1) {
                // SOL_SOCKET, SCM_RIGHTS
                for fd in c[o + 16..o + len].chunks_exact(4) {
                    files.push(t.fds.get(u32_at(fd, 0) as usize)?);
                }
            }
            o += (len + 7) & !7;
        }
    }
    s.send(t, &data, files, to.as_deref(), flags, f.nonblock()).map(|n| n as isize)
}

fn recvmsg(t: &mut Thread, fd: usize, msg: usize, flags: usize) -> R {
    let (f, s) = get(t, fd)?;
    let h = t.read_mem(msg, 56)?;
    let vecs = crate::syscall::iovecs(t, u64_at(&h, 16), u64_at(&h, 24))?;
    let max = vecs.iter().map(|v| v.1).sum::<usize>().min(1 << 20);
    let g = s.recv(t, max, flags, f.nonblock())?;
    let mut done = 0;
    for (base, len) in vecs {
        let k = len.min(g.data.len() - done);
        t.write_mem(base, &g.data[done..done + k])?;
        done += k;
    }
    if u64_at(&h, 0) != 0 {
        let room = u32_at(&h, 8) as usize;
        t.write_mem(u64_at(&h, 0), &g.from[..g.from.len().min(room)])?;
        t.write_u32(msg + 8, g.from.len() as u32)?;
    }
    let mut out = if g.truncated { MSG_TRUNC as u32 } else { 0 };
    let (ctl, room) = (u64_at(&h, 32), u64_at(&h, 40));
    let fit = if ctl == 0 { 0 } else { room.saturating_sub(16) / 4 };
    let mut used = 0;
    if fit < g.files.len() {
        out |= 8; // MSG_CTRUNC
    }
    if fit > 0 && !g.files.is_empty() {
        let mut c = vec![0u8; 16];
        for f in g.files.into_iter().take(fit) {
            let n = t.fds.alloc(f, 0, flags & MSG_CMSG_CLOEXEC != 0)?;
            c.extend_from_slice(&(n as u32).to_le_bytes());
        }
        let len = c.len() as u64;
        c[..8].copy_from_slice(&len.to_le_bytes());
        c[8] = 1;
        c[12] = 1;
        used = ((c.len() + 7) & !7).min(room);
        t.write_mem(ctl, &c)?;
    }
    t.write_u64(msg + 40, used as u64)?;
    t.write_u32(msg + 48, out)?;
    Ok(if flags & MSG_TRUNC != 0 && s.whole() { g.full } else { done } as isize)
}

fn getsockopt(t: &mut Thread, fd: usize, level: usize, opt: usize, val: usize, lenp: usize) -> R {
    let (_, s) = get(t, fd)?;
    let mut b = [0u8; 16];
    let mut len = 4;
    if level == 1 {
        let v = match opt {
            3 => s.kind as u32,                                               // SO_TYPE
            7 | 8 => CAPACITY as u32,                                         // SO_SNDBUF, SO_RCVBUF
            30 => matches!(s.state(), State::Listening(_)) as u32,            // SO_ACCEPTCONN
            38 => if s.family == AF_INET { if s.kind == STREAM { 6 } else { 17 } } else { 0 }, // SO_PROTOCOL
            39 => s.family as u32,                                            // SO_DOMAIN
            17 => {
                len = 12; // SO_PEERCRED: pid, uid, gid
                *s.peer_pid.lock()
            }
            20 => {
                len = 16; // SO_RCVTIMEO
                let us = *s.rcv_timeout.lock();
                b[8..16].copy_from_slice(&(us % 1_000_000).to_le_bytes());
                (us / 1_000_000) as u32
            }
            _ => 0, // SO_ERROR among them: none pending
        };
        b[..4].copy_from_slice(&v.to_le_bytes());
    }
    let room = u32_at(&t.read_mem(lenp, 4)?, 0) as usize;
    let n = len.min(room);
    t.write_mem(val, &b[..n])?;
    t.write_u32(lenp, n as u32).map(|_| 0)
}

/// The socket calls, by their x86-64 numbers.
pub fn dispatch(t: &mut Thread, nr: usize, a: [usize; 6]) -> R {
    match nr {
        41 => socket(t, a[0], a[1]),
        53 => socketpair(t, a[0], a[1], a[3]),
        42 | 49 => {
            let s = get(t, a[0])?.1;
            let addr = read_addr(t, a[1], a[2])?;
            if nr == 42 { s.connect(t, &addr) } else { s.bind(t, &addr) }.map(|_| 0)
        }
        50 => {
            let s = get(t, a[0])?.1;
            if s.kind == DGRAM {
                return Err(EOPNOTSUPP);
            }
            if s.family == AF_INET && s.local.lock().len() <= 2 {
                s.bind(t, &inet(0))?;
            }
            let mut st = s.state.lock();
            match *st {
                State::New => *st = State::Listening(Arc::default()),
                State::Listening(_) => {}
                _ => return Err(EINVAL),
            }
            Ok(0)
        }
        43 | 288 => {
            let (f, s) = get(t, a[0])?;
            let n = s.accept(t, f.nonblock())?;
            let peer = n.peer.lock().clone();
            write_addr(t, a[1], a[2], &peer)?;
            install(t, n, if nr == 288 { a[3] } else { 0 })
        }
        44 => {
            let (f, s) = get(t, a[0])?;
            let data = t.read_mem(a[1], a[2].min(1 << 20))?;
            let to = if a[4] != 0 && a[5] != 0 { Some(read_addr(t, a[4], a[5])?) } else { None };
            s.send(t, &data, Vec::new(), to.as_deref(), a[3], f.nonblock()).map(|n| n as isize)
        }
        45 => {
            let (f, s) = get(t, a[0])?;
            let g = s.recv(t, a[2].min(1 << 20), a[3], f.nonblock())?;
            t.write_mem(a[1], &g.data)?;
            write_addr(t, a[4], a[5], &g.from)?;
            Ok(if a[3] & MSG_TRUNC != 0 && s.whole() { g.full } else { g.data.len() } as isize)
        }
        46 => sendmsg(t, a[0], a[1], a[2]),
        47 => recvmsg(t, a[0], a[1], a[2]),
        48 => {
            let s = get(t, a[0])?.1;
            let State::Connected { rx, tx } = s.state() else { return Err(ENOTCONN) };
            if a[1] != 1 {
                rx.close(true, true);
            }
            if a[1] != 0 {
                tx.close(true, false);
            }
            Ok(0)
        }
        51 | 52 => {
            let s = get(t, a[0])?.1;
            let n = if nr == 51 { s.local.lock().clone() } else { s.peer.lock().clone() };
            if n.is_empty() {
                return Err(ENOTCONN);
            }
            write_addr(t, a[1], a[2], &n).map(|_| 0)
        }
        54 => {
            let s = get(t, a[0])?.1;
            if (a[1], a[2]) == (1, 20) && a[4] >= 16 {
                let v = t.read_mem(a[3], 16)?;
                *s.rcv_timeout.lock() = (u64_at(&v, 0) * 1_000_000 + u64_at(&v, 8)) as u64;
            }
            Ok(0) // the others change nothing between processes of one machine
        }
        _ => getsockopt(t, a[0], a[1], a[2], a[3], a[4]),
    }
}
