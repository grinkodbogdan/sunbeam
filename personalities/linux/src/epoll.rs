//! epoll: level-triggered, edge-triggered (EPOLLET) and one-shot.

use crate::fd::{Obj, OpenFile, Special, POLLIN, POLLOUT};
use crate::process::{Thread, EVENTS};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sunbeam_kernel::vfs::errno::*;

const EPOLLET: u32 = 1 << 31;
const EPOLLONESHOT: u32 = 1 << 30;
/// Reported whether asked for or not.
const ALWAYS: i16 = 0x18; // ERR, HUP

struct Interest {
    fd: u32,
    file: Weak<OpenFile>,
    events: u32,
    data: u64,
    /// Edge-triggered: what was ready at the last look, and the file's
    /// event counts then.
    seen: (i16, (u32, u32)),
}

#[derive(Default)]
pub struct Epoll(SpinLock<Vec<Interest>>);

pub struct EpollFile(pub Arc<Epoll>);

impl Special for EpollFile {
    fn ready(&self) -> i16 {
        let mut held = Vec::new();
        let l = self.0.0.lock();
        let any = l.iter().any(|i| i.events != 0 && i.file.upgrade().is_some_and(|f| {
            let r = f.ready() & (i.events as i16 | ALWAYS) != 0;
            held.push(f);
            r
        }));
        drop(l); // before `held`: closing a file may take other locks
        if any { POLLIN } else { 0 }
    }
    fn obj(&self) -> Obj {
        Obj::Epoll(self.0.clone())
    }
}

impl Epoll {
    /// epoll_ctl: 1 add, 2 delete, 3 modify.
    pub fn ctl(&self, op: usize, fd: u32, file: &Arc<OpenFile>, events: u32, data: u64) -> Result<(), Errno> {
        let mut l = self.0.lock();
        // a closed file leaves the set by itself, and its number is free
        l.retain(|i| i.file.strong_count() > 0);
        let me = Arc::downgrade(file);
        let at = l.iter().position(|i| i.fd == fd && i.file.ptr_eq(&me));
        match (op, at) {
            (1, None) => l.push(Interest { fd, file: me, events, data, seen: (0, (0, 0)) }),
            (1, Some(_)) => return Err(EEXIST),
            (2, Some(i)) => {
                l.remove(i);
            }
            (3, Some(i)) => l[i] = Interest { fd, file: me, events, data, seen: (0, (0, 0)) },
            (2 | 3, None) => return Err(ENOENT),
            _ => return Err(EINVAL),
        }
        drop(l);
        EVENTS.wake_all(); // someone may be waiting on the set already
        Ok(())
    }

    fn collect(&self, max: usize) -> Vec<(u32, u64)> {
        let (mut out, mut held) = (Vec::new(), Vec::new());
        let mut l = self.0.lock();
        for i in l.iter_mut().filter(|i| i.events != 0) {
            if out.len() == max {
                break;
            }
            let Some(f) = i.file.upgrade() else { continue };
            let now = f.ready() & (i.events as i16 | ALWAYS);
            let mut fresh = now;
            if i.events & EPOLLET != 0 {
                let (seen, before) = i.seen;
                let e = f.edges();
                fresh = now & !seen;
                if e.0 != before.0 {
                    fresh |= now & !POLLOUT;
                }
                if e.1 != before.1 {
                    fresh |= now & POLLOUT;
                }
                i.seen = (now, e);
            }
            held.push(f);
            if fresh == 0 {
                continue;
            }
            out.push((now as u16 as u32, i.data));
            if i.events & EPOLLONESHOT != 0 {
                i.events = 0; // until EPOLL_CTL_MOD
            }
        }
        drop(l);
        out
    }

    /// Waits for events until uptime `deadline`.
    pub fn wait(&self, t: &Thread, max: usize, deadline: u64) -> Result<Vec<(u32, u64)>, Errno> {
        let mut got = Vec::new();
        EVENTS.wait_until_deadline(
            || {
                if got.is_empty() {
                    got = self.collect(max);
                }
                !got.is_empty() || t.info.killed()
            },
            deadline,
        );
        if got.is_empty() && t.info.killed() { Err(EINTR) } else { Ok(got) }
    }
}
