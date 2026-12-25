//! Binder, Android's IPC, as the Linux binder driver presents it
//! (`/dev/binder`, `/dev/hwbinder`, `/dev/vndbinder`; protocol version 8,
//! 64-bit structures), so libbinder and servicemanager can run unmodified.
//! A native safe-Rust service (spec 7.2), ported from flare's
//! (github.com/grinkodbogdan, kernel/src/linux/binder.rs) to Sunbeam's
//! threaded processes: one lock over all Binder state, threads blocking
//! on a wait queue instead of flare's event loop.
//!
//! Each open of a binder device is a process's binder state. The process
//! `mmap`s a receive area it can only read; transactions sent to it are
//! copied there by the kernel and handed to one of its threads as
//! `BR_TRANSACTION`. Binder objects in a transaction are translated: a
//! local object becomes a handle in the receiver, a handle to the
//! receiver's own object becomes the object again, and file descriptors
//! are duplicated into the receiver.
//!
//! Not yet (as in flare): scatter-gather (`BC_TRANSACTION_SG`, HIDL),
//! strong/weak reference bookkeeping towards node owners
//! (`BR_INCREFS`/`BR_ACQUIRE`), thread-pool spawning hints, priority
//! inheritance.

use crate::fd::{KernelFilled, WeakFdTable, Mapping, OpenFile, Special, POLLIN, POLLOUT};
use crate::process::Thread;
use alloc::collections::VecDeque;
use sunbeam_kernel::map::Map;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::task::WaitQueue;
use sbf::vm::VmSpace;
use sunbeam_kernel::vfs::{self, errno::*, Dev, Inode};

const BINDER_WRITE_READ: usize = 0xc030_6201;
const BINDER_SET_MAX_THREADS: usize = 0x4004_6205;
const BINDER_SET_CONTEXT_MGR: usize = 0x4004_6207;
const BINDER_THREAD_EXIT: usize = 0x4004_6208;
const BINDER_VERSION: usize = 0xc004_6209;
const BINDER_SET_CONTEXT_MGR_EXT: usize = 0x4018_620d;
const BINDER_ENABLE_ONEWAY_SPAM_DETECTION: usize = 0x4004_6210;
const PROTOCOL_VERSION: i32 = 8;

const BC_TRANSACTION: u32 = 0x4040_6300;
const BC_REPLY: u32 = 0x4040_6301;
const BC_FREE_BUFFER: u32 = 0x4008_6303;
const BC_INCREFS: u32 = 0x4004_6304;
const BC_ACQUIRE: u32 = 0x4004_6305;
const BC_RELEASE: u32 = 0x4004_6306;
const BC_DECREFS: u32 = 0x4004_6307;
const BC_INCREFS_DONE: u32 = 0x4010_6308;
const BC_ACQUIRE_DONE: u32 = 0x4010_6309;
const BC_REGISTER_LOOPER: u32 = 0x630b;
const BC_ENTER_LOOPER: u32 = 0x630c;
const BC_EXIT_LOOPER: u32 = 0x630d;
const BC_REQUEST_DEATH_NOTIFICATION: u32 = 0x400c_630e;
const BC_CLEAR_DEATH_NOTIFICATION: u32 = 0x400c_630f;
const BC_DEAD_BINDER_DONE: u32 = 0x4008_6310;

const BR_TRANSACTION: u32 = 0x8040_7202;
const BR_REPLY: u32 = 0x8040_7203;
const BR_DEAD_REPLY: u32 = 0x7205;
const BR_TRANSACTION_COMPLETE: u32 = 0x7206;
const BR_NOOP: u32 = 0x720c;
const BR_DEAD_BINDER: u32 = 0x8008_720f;
const BR_CLEAR_DEATH_NOTIFICATION_DONE: u32 = 0x8008_7210;
const BR_FAILED_REPLY: u32 = 0x7211;

const TF_ONE_WAY: u32 = 0x01;
const TF_STATUS_CODE: u32 = 0x08;

const TYPE_BINDER: u32 = 0x7362_2a85;
const TYPE_WEAK_BINDER: u32 = 0x7762_2a85;
const TYPE_HANDLE: u32 = 0x7368_2a85;
const TYPE_WEAK_HANDLE: u32 = 0x7768_2a85;
const TYPE_FD: u32 = 0x6664_2a85;

/// Receive areas are mapped up front (the kernel writes them directly).
const MAX_AREA: usize = 1 << 20;

pub const BINDER_MAJOR: u16 = 10;
const DEVICES: [(&str, u16); 3] = [("binder", 60), ("hwbinder", 61), ("vndbinder", 62)];

type ProcId = u64;
type NodeId = u64;
/// A thread waiting for a reply: its binder state and tid.
type Caller = (ProcId, u32);

#[derive(Clone, Copy, Default)]
struct TxnData {
    target: u64,
    cookie: u64,
    code: u32,
    flags: u32,
    sender_pid: u32,
    data_size: u64,
    offsets_size: u64,
    buffer: u64,
    offsets: u64,
}

impl TxnData {
    fn to_bytes(self) -> [u8; 64] {
        let mut b = [0u8; 64];
        b[0..8].copy_from_slice(&self.target.to_le_bytes());
        b[8..16].copy_from_slice(&self.cookie.to_le_bytes());
        b[16..20].copy_from_slice(&self.code.to_le_bytes());
        b[20..24].copy_from_slice(&self.flags.to_le_bytes());
        b[24..28].copy_from_slice(&self.sender_pid.to_le_bytes());
        b[32..40].copy_from_slice(&self.data_size.to_le_bytes());
        b[40..48].copy_from_slice(&self.offsets_size.to_le_bytes());
        b[48..56].copy_from_slice(&self.buffer.to_le_bytes());
        b[56..64].copy_from_slice(&self.offsets.to_le_bytes());
        b
    }
}

enum Work {
    Transaction { tr: TxnData, reply_to: Option<Caller> },
    Reply(TxnData),
    Complete,
    DeadReply,
    FailedReply,
    DeadBinder(u64),
    ClearDeathDone(u64),
}

/// A binder object living in some process.
struct Node {
    ptr: u64,
    cookie: u64,
    owner: ProcId,
    /// Processes that asked to hear when this node dies, with their cookie.
    watchers: Vec<(ProcId, u64)>,
}

/// One open of a binder device (in practice: one per process).
struct Proc {
    device: &'static str,
    /// Not owning: the table holds this binder file (no cycle).
    fds: WeakFdTable,
    /// The receive area: (address space, base, size).
    area: Option<(Weak<SpinLock<VmSpace>>, usize, usize)>,
    allocs: Vec<(usize, usize)>,
    nodes: Map<u64, NodeId>,
    refs: Map<u32, NodeId>,
    next_handle: u32,
    todo: VecDeque<Work>,
    thread_todo: Map<u32, VecDeque<Work>>,
    /// For each thread: the callers it owes replies to (innermost last).
    stacks: Map<u32, Vec<Caller>>,
    /// Transactions queued on `todo` whose senders wait for a reply.
    waiting: Vec<Caller>,
}

impl Proc {
    fn alloc(&mut self, size: usize) -> Option<usize> {
        let (_, _, total) = self.area.as_ref()?;
        let size = size.max(8).div_ceil(8) * 8;
        let mut start = 0;
        for &(s, l) in &self.allocs {
            if start + size <= s {
                break;
            }
            start = s + l;
        }
        if start + size > *total {
            return None;
        }
        let i = self.allocs.iter().position(|&(s, _)| s > start).unwrap_or(self.allocs.len());
        self.allocs.insert(i, (start, size));
        Some(start)
    }

    fn free(&mut self, va: u64) {
        if let Some((_, base, _)) = self.area {
            let off = (va as usize).wrapping_sub(base);
            self.allocs.retain(|&(s, _)| s != off);
        }
    }

    fn readable(&self, tid: u32) -> bool {
        !self.todo.is_empty() || self.thread_todo.get(&tid).is_some_and(|q| !q.is_empty())
    }

    fn thread_q(&mut self, tid: u32) -> &mut VecDeque<Work> {
        self.thread_todo.get_or_insert_with(tid, Default::default)
    }
}

struct Binder {
    procs: Map<ProcId, Proc>,
    nodes: Map<NodeId, Node>,
    /// The context manager (handle 0) of each device.
    ctx: Map<&'static str, NodeId>,
    next_id: u64,
}

static BINDER: SpinLock<Binder> = SpinLock::new(Binder { procs: Map::new(), nodes: Map::new(), ctx: Map::new(), next_id: 1 });
static EVENTS: WaitQueue = WaitQueue::new();

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}
fn u64_at(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap_or([0; 8]))
}

impl Binder {
    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn alive(&self, node: NodeId) -> bool {
        self.nodes.get(&node).is_some_and(|n| self.procs.contains_key(&n.owner))
    }

    fn context(&mut self, device: &str) -> Option<NodeId> {
        let n = *self.ctx.get(device)?;
        if !self.alive(n) {
            self.ctx.remove(device);
            return None;
        }
        Some(n)
    }

    fn handle_for(&mut self, target: ProcId, node: NodeId, ctx: Option<NodeId>) -> u32 {
        if ctx == Some(node) {
            return 0;
        }
        let p = self.procs.get_mut(&target).expect("target");
        if let Some((&h, _)) = p.refs.iter().find(|(_, n)| **n == node) {
            return h;
        }
        let h = p.next_handle;
        p.next_handle += 1;
        p.refs.insert(h, node);
        h
    }

    fn lookup(&mut self, me: ProcId, handle: u32) -> Option<NodeId> {
        let device = self.procs.get(&me)?.device;
        if handle == 0 { self.context(device) } else { self.procs.get(&me)?.refs.get(&handle).copied() }
    }

    /// The process is gone: its objects die, callers waiting on it get a
    /// dead reply.
    fn remove(&mut self, me: ProcId) {
        let Some(p) = self.procs.remove(&me) else { return };
        for (_, node) in p.nodes.iter() {
            if let Some(n) = self.nodes.get_mut(node) {
                for (w, cookie) in core::mem::take(&mut n.watchers) {
                    if let Some(wp) = self.procs.get_mut(&w) {
                        wp.todo.push_back(Work::DeadBinder(cookie));
                    }
                }
            }
        }
        let callers: Vec<Caller> = p.stacks.values().flatten().copied().chain(p.waiting.iter().copied()).collect();
        for (w, tid) in callers {
            if let Some(wp) = self.procs.get_mut(&w) {
                wp.thread_q(tid).push_back(Work::DeadReply);
            }
        }
        // Nodes stay (others may hold handles) but are dead: their owner
        // is gone. Forget the ones nobody references any more.
        let referenced: Vec<NodeId> = self.procs.values().flat_map(|q| q.refs.values().copied()).collect();
        self.nodes.retain(|id, n| n.owner != me || referenced.contains(id));
    }
}

/// /dev/binder, /dev/hwbinder, /dev/vndbinder.
pub fn populate() {
    let Ok(dev) = vfs::mkdir_p("/dev") else { return };
    for (name, minor) in DEVICES {
        let _ = dev.link(name, Inode::new_dev(Dev::Char(BINDER_MAJOR, minor)));
    }
}

pub fn is_binder(major: u16, minor: u16) -> bool {
    major == BINDER_MAJOR && DEVICES.iter().any(|d| d.1 == minor)
}

/// An open binder device.
pub struct BinderFile {
    id: ProcId,
}

impl Drop for BinderFile {
    fn drop(&mut self) {
        BINDER.lock().remove(self.id);
        EVENTS.wake_all();
        crate::process::EVENTS.wake_all(); // poll
    }
}

/// Opens a binder device for the calling thread's process.
pub fn open(t: &Thread, minor: u16) -> Result<Arc<dyn Special>, Errno> {
    let device = DEVICES.iter().find(|d| d.1 == minor).ok_or(ENXIO)?.0;
    let mut b = BINDER.lock();
    let id = b.id();
    b.procs.insert(
        id,
        Proc {
            device,
            fds: t.fds.downgrade(),
            area: None,
            allocs: Vec::new(),
            nodes: Map::new(),
            refs: Map::new(),
            next_handle: 1,
            todo: VecDeque::new(),
            thread_todo: Map::new(),
            stacks: Map::new(),
            waiting: Vec::new(),
        },
    );
    Ok(Arc::new(BinderFile { id }))
}

struct Area(ProcId);

impl KernelFilled for Area {
    fn mapped(&self, space: Weak<SpinLock<VmSpace>>, at: usize, len: usize) -> Result<(), Errno> {
        let mut b = BINDER.lock();
        let p = b.procs.get_mut(&self.0).ok_or(EBADF)?;
        if p.area.is_some() {
            return Err(EBUSY);
        }
        p.area = Some((space, at, len));
        Ok(())
    }
}

impl Special for BinderFile {
    fn mmap(&self, off: u64, len: usize) -> Result<Mapping, Errno> {
        if off != 0 || len > MAX_AREA {
            return Err(EINVAL);
        }
        Ok(Mapping::KernelFilled(Arc::new(Area(self.id))))
    }

    fn ready(&self) -> i16 {
        let tid = sbf::task::current().as_u32();
        let b = BINDER.lock();
        let r = b.procs.get(&self.id).is_some_and(|p| !p.todo.is_empty() || p.thread_todo.values().any(|q| !q.is_empty()));
        let _ = tid;
        POLLOUT | if r { POLLIN } else { 0 }
    }

    fn ioctl(&self, t: &mut Thread, req: usize, arg: usize) -> Result<isize, Errno> {
        match req {
            BINDER_VERSION => t.write_mem(arg, &PROTOCOL_VERSION.to_le_bytes()).map(|_| 0),
            BINDER_SET_MAX_THREADS | BINDER_THREAD_EXIT | BINDER_ENABLE_ONEWAY_SPAM_DETECTION => Ok(0),
            BINDER_SET_CONTEXT_MGR | BINDER_SET_CONTEXT_MGR_EXT => {
                let (ptr, cookie) = if req == BINDER_SET_CONTEXT_MGR_EXT {
                    let o = t.read_mem(arg, 24)?;
                    (u64_at(&o, 8), u64_at(&o, 16))
                } else {
                    (0, 0)
                };
                let mut b = BINDER.lock();
                let device = b.procs.get(&self.id).ok_or(EBADF)?.device;
                if b.context(device).is_some() {
                    return Err(EBUSY);
                }
                let nid = b.id();
                b.nodes.insert(nid, Node { ptr, cookie, owner: self.id, watchers: Vec::new() });
                b.procs.get_mut(&self.id).ok_or(EBADF)?.nodes.insert(ptr, nid);
                b.ctx.insert(device, nid);
                Ok(0)
            }
            BINDER_WRITE_READ => {
                let nonblock = false;
                self.write_read(t, nonblock, arg)
            }
            _ => Err(EINVAL),
        }
    }
}

impl BinderFile {
    fn write_read(&self, t: &mut Thread, nonblock: bool, arg: usize) -> Result<isize, Errno> {
        let hdr = t.read_mem(arg, 48)?;
        let (wsize, mut wcons, wbuf) = (u64_at(&hdr, 0), u64_at(&hdr, 8), u64_at(&hdr, 16));
        let (rsize, mut rcons, rbuf) = (u64_at(&hdr, 24), u64_at(&hdr, 32), u64_at(&hdr, 40));
        let tid = t.tid;
        // Commands are processed once: write_consumed is stored before any wait.
        if wcons < wsize {
            let cmds = t.read_mem((wbuf + wcons) as usize, (wsize - wcons).min(1 << 20) as usize)?;
            let mut off = 0usize;
            while off + 4 <= cmds.len() {
                let cmd = u32_at(&cmds, off);
                let size = ((cmd >> 16) & 0x3fff) as usize;
                if off + 4 + size > cmds.len() {
                    break;
                }
                let payload = cmds[off + 4..off + 4 + size].to_vec();
                off += 4 + size;
                if let Err(e) = self.command(t, tid, cmd, &payload) {
                    wcons += off as u64;
                    t.write_u64(arg + 8, wcons)?;
                    return Err(e);
                }
            }
            wcons += off as u64;
            t.write_u64(arg + 8, wcons)?;
            EVENTS.wake_all();
        crate::process::EVENTS.wake_all(); // poll
        }
        if rsize == 0 || rcons >= rsize {
            return Ok(0);
        }
        // Read: thread work first, then process work; block until some.
        let room = (rsize - rcons) as usize;
        let info = t.info.clone();
        let id = self.id;
        let mut out: Vec<u8> = Vec::new();
        if rcons == 0 {
            out.extend_from_slice(&BR_NOOP.to_le_bytes());
        }
        let base_len = out.len();
        loop {
            {
                let mut b = BINDER.lock();
                let Some(bp) = b.procs.get_mut(&id) else { return Err(EBADF) };
                loop {
                    let next_len = |w: &Work| match w {
                        Work::Transaction { .. } | Work::Reply(_) => 68,
                        Work::DeadBinder(_) | Work::ClearDeathDone(_) => 12,
                        _ => 4,
                    };
                    let fits = |q: &VecDeque<Work>, used: usize| q.front().is_some_and(|w| used + next_len(w) <= room);
                    let work = if bp.thread_todo.get(&tid).is_some_and(|q| fits(q, out.len())) {
                        bp.thread_todo.get_mut(&tid).and_then(|q| q.pop_front())
                    } else if fits(&bp.todo, out.len()) {
                        bp.todo.pop_front()
                    } else {
                        None
                    };
                    let Some(work) = work else { break };
                    match work {
                        Work::Transaction { tr, reply_to } => {
                            out.extend_from_slice(&BR_TRANSACTION.to_le_bytes());
                            out.extend_from_slice(&tr.to_bytes());
                            if let Some(rt) = reply_to {
                                bp.waiting.retain(|w| *w != rt);
                                bp.stacks.get_or_insert_with(tid, Default::default).push(rt);
                            }
                            break; // one transaction per read, like the driver
                        }
                        Work::Reply(tr) => {
                            out.extend_from_slice(&BR_REPLY.to_le_bytes());
                            out.extend_from_slice(&tr.to_bytes());
                            break;
                        }
                        Work::Complete => out.extend_from_slice(&BR_TRANSACTION_COMPLETE.to_le_bytes()),
                        Work::DeadReply => {
                            out.extend_from_slice(&BR_DEAD_REPLY.to_le_bytes());
                            break;
                        }
                        Work::FailedReply => {
                            out.extend_from_slice(&BR_FAILED_REPLY.to_le_bytes());
                            break;
                        }
                        Work::DeadBinder(cookie) => {
                            out.extend_from_slice(&BR_DEAD_BINDER.to_le_bytes());
                            out.extend_from_slice(&cookie.to_le_bytes());
                        }
                        Work::ClearDeathDone(cookie) => {
                            out.extend_from_slice(&BR_CLEAR_DEATH_NOTIFICATION_DONE.to_le_bytes());
                            out.extend_from_slice(&cookie.to_le_bytes());
                        }
                    }
                }
            }
            if out.len() > base_len || nonblock {
                break;
            }
            if info.killed() {
                return Err(EINTR);
            }
            EVENTS.wait_until(|| info.killed() || BINDER.lock().procs.get(&id).is_none_or(|p| p.readable(tid)));
        }
        t.write_mem((rbuf + rcons) as usize, &out)?;
        rcons += out.len() as u64;
        t.write_u64(arg + 32, rcons)?;
        if out.len() == base_len { Err(EAGAIN) } else { Ok(0) }
    }

    fn command(&self, t: &mut Thread, tid: u32, cmd: u32, p: &[u8]) -> Result<(), Errno> {
        match cmd {
            BC_TRANSACTION | BC_REPLY => self.transact(t, tid, cmd == BC_REPLY, p),
            BC_FREE_BUFFER => {
                if let Some(bp) = BINDER.lock().procs.get_mut(&self.id) {
                    bp.free(u64_at(p, 0));
                }
                Ok(())
            }
            BC_INCREFS | BC_ACQUIRE | BC_RELEASE | BC_DECREFS | BC_INCREFS_DONE | BC_ACQUIRE_DONE | BC_REGISTER_LOOPER
            | BC_ENTER_LOOPER | BC_EXIT_LOOPER | BC_DEAD_BINDER_DONE => Ok(()),
            BC_REQUEST_DEATH_NOTIFICATION | BC_CLEAR_DEATH_NOTIFICATION => {
                let (handle, cookie) = (u32_at(p, 0), u64_at(p, 4));
                let mut b = BINDER.lock();
                let node = b.lookup(self.id, handle);
                let alive = node.is_some_and(|n| b.alive(n));
                let me = self.id;
                match node {
                    Some(n) if cmd == BC_CLEAR_DEATH_NOTIFICATION => {
                        if let Some(nn) = b.nodes.get_mut(&n) {
                            nn.watchers.retain(|&(w, ck)| !(w == me && ck == cookie));
                        }
                        if let Some(bp) = b.procs.get_mut(&me) {
                            bp.thread_q(tid).push_back(Work::ClearDeathDone(cookie));
                        }
                    }
                    Some(n) if alive => {
                        if let Some(nn) = b.nodes.get_mut(&n) {
                            nn.watchers.push((me, cookie));
                        }
                    }
                    _ => {
                        if cmd == BC_REQUEST_DEATH_NOTIFICATION {
                            if let Some(bp) = b.procs.get_mut(&me) {
                                bp.todo.push_back(Work::DeadBinder(cookie));
                            }
                        }
                    }
                }
                Ok(())
            }
            _ => {
                sbf::kprintln!("[linux] binder: unsupported command {:#x}", cmd);
                Err(EINVAL)
            }
        }
    }

    /// BC_TRANSACTION / BC_REPLY: copy the payload into the receiver's
    /// area, translate the objects in it and queue it.
    fn transact(&self, t: &mut Thread, tid: u32, reply: bool, p: &[u8]) -> Result<(), Errno> {
        if p.len() < 64 {
            return Err(EINVAL);
        }
        let handle = u32_at(p, 0);
        let code = u32_at(p, 16);
        let flags = u32_at(p, 20);
        let (data_size, offsets_size) = (u64_at(p, 32), u64_at(p, 40));
        let (data_ptr, offsets_ptr) = (u64_at(p, 48), u64_at(p, 56));
        // User memory first: reading it takes the address-space locks.
        let mut data = t.read_mem(data_ptr as usize, data_size.min(1 << 20) as usize)?;
        let offsets = t.read_mem(offsets_ptr as usize, offsets_size.min(1 << 16) as usize)?;
        // Files to pass, looked up before the Binder lock is taken.
        let mut files: Vec<(usize, Arc<OpenFile>)> = Vec::new();
        for chunk in offsets.chunks_exact(8) {
            let off = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8])) as usize;
            if off + 24 <= data.len() && u32_at(&data, off) == TYPE_FD {
                files.push((off, t.fds.get(u32_at(&data, off + 8) as usize)?));
            }
        }
        let me = self.id;
        let sender_pid = t.info.pid;
        let mut b = BINDER.lock();
        let fail = |b: &mut Binder, w: Work| {
            if let Some(bp) = b.procs.get_mut(&me) {
                let q = bp.thread_q(tid);
                q.push_back(Work::Complete);
                q.push_back(w);
            }
        };
        let device = b.procs.get(&me).ok_or(EBADF)?.device;
        let ctx = b.context(device);

        // Who receives it.
        let (target, node, reply_to): (ProcId, Option<NodeId>, Option<Caller>) = if reply {
            let Some((w, caller_tid)) = b.procs.get_mut(&me).and_then(|bp| bp.stacks.get_mut(&tid)).and_then(|s| s.pop()) else {
                return Err(EINVAL);
            };
            if !b.procs.contains_key(&w) {
                b.procs.get_mut(&me).ok_or(EBADF)?.thread_q(tid).push_back(Work::Complete);
                return Ok(());
            }
            (w, None, Some((w, caller_tid)))
        } else {
            let Some(node) = b.lookup(me, handle) else {
                fail(&mut b, Work::DeadReply);
                return Ok(());
            };
            let owner = b.nodes.get(&node).map(|n| n.owner).filter(|o| b.procs.contains_key(o));
            let Some(owner) = owner else {
                fail(&mut b, Work::DeadReply);
                return Ok(());
            };
            (owner, Some(node), None)
        };
        let same = target == me;

        // Translate objects.
        let mut fd_slots: Vec<(usize, Arc<OpenFile>)> = Vec::new();
        for chunk in offsets.chunks_exact(8) {
            let off = u64::from_le_bytes(chunk.try_into().unwrap_or([0; 8])) as usize;
            if off + 24 > data.len() {
                return Err(EINVAL);
            }
            let ty = u32_at(&data, off);
            match ty {
                TYPE_BINDER | TYPE_WEAK_BINDER => {
                    let (ptr, cookie) = (u64_at(&data, off + 8), u64_at(&data, off + 16));
                    let existing = b.procs.get(&me).and_then(|bp| bp.nodes.get(&ptr).copied());
                    let nid = match existing {
                        Some(n) => n,
                        None => {
                            let n = b.id();
                            b.nodes.insert(n, Node { ptr, cookie, owner: me, watchers: Vec::new() });
                            b.procs.get_mut(&me).ok_or(EBADF)?.nodes.insert(ptr, n);
                            n
                        }
                    };
                    if !same {
                        let h = b.handle_for(target, nid, ctx);
                        let ty2 = if ty == TYPE_BINDER { TYPE_HANDLE } else { TYPE_WEAK_HANDLE };
                        data[off..off + 4].copy_from_slice(&ty2.to_le_bytes());
                        data[off + 8..off + 16].copy_from_slice(&(h as u64).to_le_bytes());
                        data[off + 16..off + 24].copy_from_slice(&0u64.to_le_bytes());
                    }
                }
                TYPE_HANDLE | TYPE_WEAK_HANDLE => {
                    let h = u32_at(&data, off + 8);
                    let Some(nid) = b.lookup(me, h) else {
                        fail(&mut b, Work::FailedReply);
                        return Ok(());
                    };
                    let (owner, ptr, cookie) = b.nodes.get(&nid).map(|n| (n.owner, n.ptr, n.cookie)).ok_or(EINVAL)?;
                    if owner == target {
                        let ty2 = if ty == TYPE_HANDLE { TYPE_BINDER } else { TYPE_WEAK_BINDER };
                        data[off..off + 4].copy_from_slice(&ty2.to_le_bytes());
                        data[off + 8..off + 16].copy_from_slice(&ptr.to_le_bytes());
                        data[off + 16..off + 24].copy_from_slice(&cookie.to_le_bytes());
                    } else if !same {
                        let nh = b.handle_for(target, nid, ctx);
                        data[off + 8..off + 16].copy_from_slice(&(nh as u64).to_le_bytes());
                    }
                }
                TYPE_FD => {
                    if let Some((_, f)) = files.iter().find(|(o, _)| *o == off) {
                        fd_slots.push((off, f.clone()));
                    }
                }
                _ => {
                    sbf::kprintln!("[linux] binder: unsupported object type {:#x}", ty);
                    fail(&mut b, Work::FailedReply);
                    return Ok(());
                }
            }
        }
        // Duplicate the files into the receiver.
        let target_fds = b.procs.get(&target).ok_or(EBADF)?.fds.upgrade();
        if target_fds.is_none() && !fd_slots.is_empty() {
            fail(&mut b, Work::DeadReply);
            return Ok(());
        }
        for (off, f) in fd_slots {
            let nfd = target_fds.as_ref().ok_or(EBADF)?.alloc(f, 0, false)?;
            data[off + 8..off + 12].copy_from_slice(&(nfd as u32).to_le_bytes());
        }

        // Copy into the receiver's area.
        let dlen = data.len().div_ceil(8) * 8;
        let total = dlen + offsets.len();
        let tp = b.procs.get_mut(&target).ok_or(EBADF)?;
        let Some(at) = tp.alloc(total) else {
            sbf::kprintln!("[linux] binder: receiver has no room ({} bytes)", total);
            fail(&mut b, Work::FailedReply);
            return Ok(());
        };
        let (space, base, _) = tp.area.clone().ok_or(EINVAL)?;
        let Some(space) = space.upgrade() else {
            fail(&mut b, Work::DeadReply);
            return Ok(());
        };
        {
            let mut vm = space.lock();
            vm.write_kernel(base + at, &data).map_err(|_| EFAULT)?;
            vm.write_kernel(base + at + dlen, &offsets).map_err(|_| EFAULT)?;
        }
        let (target_ptr, cookie) = node.and_then(|n| b.nodes.get(&n)).map(|n| (n.ptr, n.cookie)).unwrap_or((0, 0));
        let tr = TxnData {
            target: target_ptr,
            cookie,
            code,
            flags: flags & (TF_ONE_WAY | TF_STATUS_CODE),
            sender_pid,
            data_size: data.len() as u64,
            offsets_size: offsets.len() as u64,
            buffer: (base + at) as u64,
            offsets: (base + at + dlen) as u64,
        };
        let tp = b.procs.get_mut(&target).ok_or(EBADF)?;
        if let Some((_, caller_tid)) = reply_to {
            tp.thread_q(caller_tid).push_back(Work::Reply(tr));
        } else if flags & TF_ONE_WAY != 0 {
            tp.todo.push_back(Work::Transaction { tr, reply_to: None });
        } else {
            let rt = (me, tid);
            tp.waiting.push(rt);
            tp.todo.push_back(Work::Transaction { tr, reply_to: Some(rt) });
        }
        if let Some(bp) = b.procs.get_mut(&me) {
            bp.thread_q(tid).push_back(Work::Complete);
        }
        drop(b);
        EVENTS.wake_all();
        crate::process::EVENTS.wake_all(); // poll
        Ok(())
    }
}

/// Wakes Binder readers so they notice signals and group exit.
pub fn interrupt() {
    EVENTS.wake_all();
}
