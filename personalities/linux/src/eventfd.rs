//! eventfd: a 64-bit counter as a file (eventfd2). Used for notifications,
//! among them the VFIO interrupts a driver host waits for.

use crate::fd::{Special, POLLIN, POLLOUT};
use crate::process::Thread;
use alloc::sync::Arc;
use sbf::sync::SpinLock;
use sbf::task::WaitQueue;
use sunbeam_kernel::vfs::errno::*;

pub struct EventFd {
    count: SpinLock<u64>,
    semaphore: bool,
    waiters: WaitQueue,
}

impl EventFd {
    pub fn new(init: u64, semaphore: bool) -> Arc<EventFd> {
        Arc::new(EventFd { count: SpinLock::new(init), semaphore, waiters: WaitQueue::new() })
    }

    /// Adds to the counter (also from kernel tasks: interrupt forwarding).
    pub fn signal(&self, n: u64) {
        {
            let mut c = self.count.lock();
            *c = c.saturating_add(n).min(u64::MAX - 1);
        }
        self.waiters.wake_all();
        crate::process::EVENTS.wake_all(); // poll/select sleepers
    }
}

/// The file around an eventfd counter (so the counter itself can be
/// shared with whoever signals it).
pub struct EventFile(pub Arc<EventFd>);

/// The counter behind an eventfd file descriptor.
#[cfg_attr(target_pointer_width = "32", allow(dead_code))]
pub fn as_eventfd(s: &Arc<dyn Special>) -> Option<Arc<EventFd>> {
    s.eventfd()
}

impl Special for EventFile {
    fn read(&self, t: &Thread, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        self.0.read_count(t, buf, nonblock)
    }
    fn write(&self, t: &Thread, data: &[u8]) -> Result<usize, Errno> {
        self.0.write_count(t, data)
    }
    fn ready(&self) -> i16 {
        self.0.readiness()
    }
    fn eventfd(&self) -> Option<Arc<EventFd>> {
        Some(self.0.clone())
    }
}

impl EventFd {
    fn read_count(&self, t: &Thread, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        if buf.len() < 8 {
            return Err(EINVAL);
        }
        let info = t.info.clone();
        loop {
            {
                let mut c = self.count.lock();
                if *c > 0 {
                    let v = if self.semaphore { 1 } else { *c };
                    *c -= v;
                    buf[..8].copy_from_slice(&v.to_le_bytes());
                    return Ok(8);
                }
            }
            if nonblock {
                return Err(EAGAIN);
            }
            if info.killed() {
                return Err(EINTR);
            }
            self.waiters.wait_until(|| *self.count.lock() > 0 || info.killed());
        }
    }

    fn write_count(&self, _t: &Thread, data: &[u8]) -> Result<usize, Errno> {
        let v = u64::from_le_bytes(data.get(..8).ok_or(EINVAL)?.try_into().map_err(|_| EINVAL)?);
        if v == u64::MAX {
            return Err(EINVAL);
        }
        self.signal(v);
        Ok(8)
    }

    fn readiness(&self) -> i16 {
        POLLOUT | if *self.count.lock() > 0 { POLLIN } else { 0 }
    }
}
