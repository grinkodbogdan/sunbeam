//! System calls of the 64-bit personalities beyond the core set in
//! `syscall.rs`: epoll, timers, sockets, mremap, file locks, scheduling
//! parameters.

use crate::epoll::{Epoll, EpollFile};
use crate::fd::*;
use crate::mm::page_up;
use crate::process::{Thread, EVENTS};
use crate::syscall::{uptime_of, with_mask};
use crate::timers::{self, TimerFd, TimerFile};
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::time::uptime_us;
use sbf::vm::PAGE_SIZE;
use sunbeam_kernel::vfs::{errno::*, FileData, Inode};

type R = Result<isize, Errno>;

/// `None`: not a call we know.
pub fn dispatch(t: &mut Thread, nr: usize, a: [usize; 6]) -> Option<R> {
    Some(match nr {
        25 => mremap(t, a[0], a[1], a[2], a[3], a[4]),
        36 | 38 => itimer(t, a[0], if nr == 38 { a[1] } else { 0 }, if nr == 38 { a[2] } else { a[1] }, nr == 38),
        37 => {
            let (left, _) = timers::alarm(t, Some((a[0] as u32 as u64 * 1_000_000, 0)));
            Ok(left.div_ceil(1_000_000) as isize)
        }
        41..=55 | 288 => crate::sock::dispatch(t, nr, a),
        73 => flock(t, a[0], a[1]),
        // sched_getparam: priority 0
        143 => t.write_u32(a[1], 0).map(|_| 0),
        140 => Ok(20),                                       // getpriority: nice 0
        146 => Ok(if matches!(a[0], 1 | 2) { 99 } else { 0 }), // sched_get_priority_max
        147 => Ok(matches!(a[0], 1 | 2) as isize),           // ... min
        118 | 120 => a[..3].iter().try_for_each(|&p| t.write_u32(p, 0)).map(|_| 0), // getres[ug]id: root
        // What needs no action here: scheduling hints (the scheduler is
        // fair), memory locking (nothing swaps), msync (mappings are
        // private), fadvise, membarrier (one CPU), sync_file_range, syncfs.
        26 | 141 | 142 | 144 | 145 | 149..=152 | 203 | 221 | 277 | 306 | 324 | 325 => Ok(0),
        280 => Ok(0), // utimensat: files carry no times
        309 => {
            // getcpu: 0, node 0
            a[..2].iter().filter(|&&p| p != 0).try_for_each(|&p| t.write_u32(p, 0)).map(|_| 0)
        }
        128 => sigtimedwait(t, a[0], a[1], a[2]),
        213 | 291 => {
            let f = OpenFile::special(Arc::new(EpollFile(Arc::new(Epoll::default()))), O_RDWR, String::from("anon_inode:[eventpoll]"));
            t.fds.alloc(f, 0, nr == 291 && a[0] as u32 & O_CLOEXEC != 0).map(|n| n as isize)
        }
        233 => epoll_ctl(t, a),
        232 | 281 | 441 => epoll_wait(t, nr, a),
        283 => {
            let f = OpenFile::special(Arc::new(TimerFile(Arc::new(TimerFd::default()))), O_RDWR | a[1] as u32 & O_NONBLOCK, String::from("anon_inode:[timerfd]"));
            t.fds.alloc(f, 0, a[1] as u32 & O_CLOEXEC != 0).map(|n| n as isize)
        }
        286 | 287 => timerfd(t, nr, a),
        285 => {
            // fallocate: only the plain mode, which makes the file larger
            t.fds.get(a[0]).and_then(|f| match &f.kind {
                Kind::Node(n) if a[1] == 0 => {
                    let end = (a[2] + a[3]) as u64;
                    if end > n.size() { n.truncate(end).map(|_| 0) } else { Ok(0) }
                }
                Kind::Node(_) => Err(EOPNOTSUPP),
                _ => Err(ENODEV),
            })
        }
        319 => {
            // memfd_create
            let name = t.read_cstr(a[0], 250).unwrap_or_default();
            let n = Inode::new_file(0o600, FileData::Ram(Vec::new()));
            let f = OpenFile::node(n, O_RDWR, alloc::format!("/memfd:{} (deleted)", name));
            t.fds.alloc(f, 0, a[1] & 1 != 0).map(|n| n as isize)
        }
        436 => {
            // close_range; bit 2: only mark close-on-exec
            for fd in a[0]..=a[1].min(MAX_FDS - 1) {
                let _ = if a[2] & 4 != 0 { t.fds.set_cloexec(fd, true) } else { t.fds.close(fd) };
            }
            Ok(0)
        }
        _ => return None,
    })
}

/// Grows, shrinks or moves a mapping; the pages themselves move, nothing
/// is copied.
fn mremap(t: &mut Thread, old: usize, old_len: usize, new_len: usize, flags: usize, new_at: usize) -> R {
    const MAYMOVE: usize = 1;
    const FIXED: usize = 2;
    let (old_len, new_len) = (page_up(old_len), page_up(new_len));
    if old % PAGE_SIZE != 0 || old_len == 0 || new_len == 0 || flags & !3 != 0 || flags & 3 == FIXED {
        return Err(EINVAL);
    }
    let mut mm = t.mm.lock();
    let mut vm = t.space.lock();
    let v = *mm.find(old).ok_or(EFAULT)?;
    if old + old_len > v.end {
        return Err(EFAULT);
    }
    if flags & FIXED == 0 {
        if new_len <= old_len {
            vm.unmap(old + new_len, old_len - new_len);
            mm.remove(old + new_len, old + old_len);
            return Ok(old as isize);
        }
        // room right behind it?
        if vm.shared_id(old).is_none() && old + old_len == v.end && !mm.overlaps(v.end, old + new_len) && old + new_len <= crate::mm::MMAP_TOP {
            mm.remove(v.start, v.end);
            mm.add(v.start, old + new_len, v.perm);
            return Ok(old as isize);
        }
        if flags & MAYMOVE == 0 {
            return Err(ENOMEM);
        }
    }
    let at = mm.place(new_at, new_len, flags & FIXED != 0)?;
    if flags & FIXED != 0 {
        if at < old + old_len && old < at + new_len {
            return Err(EINVAL);
        }
        vm.unmap(at, new_len);
        mm.remove(at, at + new_len);
    }
    let keep = old_len.min(new_len);
    vm.move_pages(old, at, keep).map_err(|_| ENOMEM)?;
    vm.unmap(old, old_len);
    mm.remove(old, old + old_len);
    mm.add(at, at + new_len, v.perm);
    Ok(at as isize)
}

/// struct timeval / timespec pairs: (interval, value), in microseconds.
fn read_spec(t: &mut Thread, p: usize, per_us: u64) -> Result<(u64, u64), Errno> {
    let mut v = [0u64; 4];
    for (i, x) in v.iter_mut().enumerate() {
        *x = t.read_u64(p + i * 8)?;
    }
    if v[1] >= 1_000_000 * per_us || v[3] >= 1_000_000 * per_us {
        return Err(EINVAL);
    }
    let us = |s: u64, f: u64| s.saturating_mul(1_000_000).saturating_add(f.div_ceil(per_us));
    Ok((us(v[0], v[1]), us(v[2], v[3])))
}

fn write_spec(t: &mut Thread, p: usize, (left, interval): (u64, u64), per_us: u64) -> Result<(), Errno> {
    for (i, us) in [interval, left].into_iter().enumerate() {
        t.write_u64(p + i * 16, us / 1_000_000)?;
        t.write_u64(p + i * 16 + 8, us % 1_000_000 * per_us)?;
    }
    Ok(())
}

fn itimer(t: &mut Thread, which: usize, new: usize, old: usize, set: bool) -> R {
    if which != 0 {
        return Err(EINVAL); // CPU-time timers: not counted
    }
    let setting = if new != 0 {
        let (interval, value) = read_spec(t, new, 1)?;
        Some((value, interval))
    } else if set {
        Some((0, 0))
    } else {
        None
    };
    let was = timers::alarm(t, setting);
    if old != 0 {
        write_spec(t, old, was, 1)?;
    }
    Ok(0)
}

fn timerfd(t: &mut Thread, nr: usize, a: [usize; 6]) -> R {
    let Obj::Timer(tf) = t.fds.get(a[0])?.obj() else { return Err(EINVAL) };
    if nr == 287 {
        return write_spec(t, a[1], tf.get(), 1000).map(|_| 0);
    }
    let (interval, value) = read_spec(t, a[2], 1000)?;
    let next = match value {
        0 => 0,
        // TFD_TIMER_ABSTIME: a time after 2001 is on the wall clock
        v if a[1] & 1 != 0 => if v > 1_000_000_000_000_000 { uptime_of(v).max(1) } else { v },
        v => uptime_us() + v,
    };
    let was = tf.set(next, interval);
    if a[3] != 0 {
        write_spec(t, a[3], was, 1000)?;
    }
    Ok(0)
}

// struct epoll_event is packed on x86-64 only.
const EV_SIZE: usize = if cfg!(target_arch = "x86_64") { 12 } else { 16 };
const EV_DATA: usize = EV_SIZE - 8;

fn epoll_ctl(t: &mut Thread, a: [usize; 6]) -> R {
    let Obj::Epoll(ep) = t.fds.get(a[0])?.obj() else { return Err(EINVAL) };
    let f = t.fds.get(a[2])?;
    if let Obj::Epoll(e) = f.obj() {
        if Arc::ptr_eq(&e, &ep) {
            return Err(EINVAL);
        }
    }
    if matches!(&f.kind, Kind::Node(n) if n.dev().is_none()) {
        return Err(EPERM); // ordinary files are always ready
    }
    let (mut events, mut data) = (0, 0);
    if a[1] != 2 {
        let b = t.read_mem(a[3], EV_SIZE)?;
        events = u32::from_le_bytes([b[0], b[1], b[2], b[3]]) | 0x18; // ERR, HUP always
        data = b[EV_DATA..].iter().rev().fold(0u64, |v, &x| v << 8 | x as u64);
    }
    ep.ctl(a[1], a[2] as u32, &f, events, data).map(|_| 0)
}

fn epoll_wait(t: &mut Thread, nr: usize, a: [usize; 6]) -> R {
    let Obj::Epoll(ep) = t.fds.get(a[0])?.obj() else { return Err(EINVAL) };
    let max = a[2] as i32;
    if max <= 0 {
        return Err(EINVAL);
    }
    let deadline = if nr == 441 {
        if a[3] == 0 {
            u64::MAX
        } else {
            let (s, ns) = (t.read_u64(a[3])?, t.read_u64(a[3] + 8)?);
            uptime_us().saturating_add(s.saturating_mul(1_000_000)).saturating_add(ns.div_ceil(1000))
        }
    } else {
        crate::syscall::deadline(a[3] as i32 as i64)
    };
    let mask = if nr == 232 { 0 } else { a[4] };
    let got = with_mask(t, mask, |t| ep.wait(t, (max as usize).min(1024), deadline))?;
    let mut out = Vec::with_capacity(got.len() * EV_SIZE);
    for (ev, data) in &got {
        out.extend_from_slice(&ev.to_le_bytes());
        out.resize(out.len() + EV_DATA - 4, 0);
        out.extend_from_slice(&data.to_le_bytes());
    }
    t.write_mem(a[1], &out)?;
    Ok(got.len() as isize)
}

/// Waits for one of the (blocked) signals in the set and takes it.
fn sigtimedwait(t: &mut Thread, setp: usize, infop: usize, tsp: usize) -> R {
    let set = t.read_u64(setp)?;
    let deadline = if tsp == 0 {
        u64::MAX
    } else {
        let (s, ns) = (t.read_u64(tsp)?, t.read_u64(tsp + 8)?);
        uptime_us().saturating_add(s.saturating_mul(1_000_000)).saturating_add(ns.div_ceil(1000))
    };
    let info = t.info.clone();
    let mut sig = 0;
    info.interrupted.wait_until_deadline(
        || {
            let p = info.waiting() & set;
            if p != 0 && sig == 0 {
                sig = p.trailing_zeros() + 1;
                info.take_signal(1 << (sig - 1));
            }
            sig != 0 || info.killed()
        },
        deadline,
    );
    if sig == 0 {
        return Err(if info.killed() { EINTR } else { EAGAIN });
    }
    if infop != 0 {
        let mut b = [0u8; 128];
        b[..4].copy_from_slice(&sig.to_le_bytes());
        t.write_mem(infop, &b)?;
    }
    Ok(sig as isize)
}

/// Whole-file locks, held by open files.
struct Lock {
    ino: u64,
    owner: Weak<OpenFile>,
    exclusive: bool,
}
static LOCKS: SpinLock<Vec<Lock>> = SpinLock::new(Vec::new());

fn flock(t: &mut Thread, fd: usize, op: usize) -> R {
    let f = t.fds.get(fd)?;
    let Kind::Node(n) = &f.kind else { return Err(EINVAL) };
    let (ino, me) = (n.ino(), Arc::downgrade(&f));
    let exclusive = match op & !4 {
        1 => false,
        2 => true,
        8 => {
            LOCKS.lock().retain(|l| !l.owner.ptr_eq(&me));
            EVENTS.wake_all();
            return Ok(0);
        }
        _ => return Err(EINVAL),
    };
    let take = || {
        let mut l = LOCKS.lock();
        // a closed file's locks are gone with it
        l.retain(|l| l.owner.strong_count() > 0);
        if l.iter().any(|l| l.ino == ino && !l.owner.ptr_eq(&me) && (l.exclusive || exclusive)) {
            return false;
        }
        l.retain(|l| !(l.ino == ino && l.owner.ptr_eq(&me)));
        l.push(Lock { ino, owner: me.clone(), exclusive });
        true
    };
    loop {
        if take() {
            return Ok(0);
        }
        if op & 4 != 0 {
            return Err(EAGAIN);
        }
        if t.info.killed() {
            return Err(EINTR);
        }
        // (closing the holder's file wakes nobody: look now and then)
        EVENTS.wait_once_deadline(uptime_us() + 20_000);
    }
}
