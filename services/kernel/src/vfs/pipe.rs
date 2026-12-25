//! Pipes: a bounded byte queue between a read end and a write end.

use super::errno::*;
use super::Result;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use sbf::sync::SpinLock;
use sbf::task::WaitQueue;

/// Woken whenever a pipe becomes readable or writable, for a personality's
/// poll/select sleepers (so they wake at once instead of on their next
/// periodic check).
pub static POLL_WAKE: WaitQueue = WaitQueue::new();

#[inline]
fn poll_wake() {
    POLL_WAKE.wake_all();
}

/// As much as Linux where there is room (64-bit systems).
pub const CAPACITY: usize = if cfg!(target_pointer_width = "64") { 65536 } else { 4096 };

struct State {
    data: VecDeque<u8>,
    readers: usize,
    writers: usize,
    /// Times data arrived, and times it was taken (edge-triggered epoll).
    edges: (u32, u32),
}

pub struct Pipe {
    state: SpinLock<State>,
    readable: WaitQueue,
    writable: WaitQueue,
}

impl Pipe {
    /// A pipe with one reader and one writer reference.
    pub fn new() -> Arc<Pipe> {
        Arc::new(Pipe {
            state: SpinLock::new(State { data: VecDeque::new(), readers: 1, writers: 1, edges: (0, 0) }),
            readable: WaitQueue::new(),
            writable: WaitQueue::new(),
        })
    }

    pub fn add_reader(&self) {
        self.state.lock().readers += 1;
    }
    pub fn add_writer(&self) {
        self.state.lock().writers += 1;
    }
    pub fn drop_reader(&self) {
        let mut s = self.state.lock();
        s.readers -= 1;
        s.edges.1 += 1;
        drop(s);
        self.writable.wake_all();
        poll_wake();
    }
    pub fn drop_writer(&self) {
        let mut s = self.state.lock();
        s.writers -= 1;
        s.edges.0 += 1;
        drop(s);
        self.readable.wake_all();
        poll_wake();
    }

    /// Data waiting, or end of file.
    pub fn read_ready(&self) -> bool {
        let s = self.state.lock();
        !s.data.is_empty() || s.writers == 0
    }

    /// Counts of arrivals and removals, for edge-triggered waiting.
    pub fn edges(&self) -> (u32, u32) {
        self.state.lock().edges
    }

    /// (readers, writers) still open.
    pub fn ends(&self) -> (usize, usize) {
        let s = self.state.lock();
        (s.readers, s.writers)
    }

    pub fn write_ready(&self) -> bool {
        let s = self.state.lock();
        s.data.len() < CAPACITY || s.readers == 0
    }

    /// Blocks until data or EOF; `interrupted` aborts the wait (signals).
    pub fn read(&self, buf: &mut [u8], nonblock: bool, interrupted: &dyn Fn() -> bool) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            {
                let mut s = self.state.lock();
                if !s.data.is_empty() {
                    let n = buf.len().min(s.data.len());
                    let (a, b) = s.data.as_slices();
                    let k = n.min(a.len());
                    buf[..k].copy_from_slice(&a[..k]);
                    buf[k..n].copy_from_slice(&b[..n - k]);
                    s.data.drain(..n);
                    s.edges.1 += 1;
                    drop(s);
                    self.writable.wake_all();
                    poll_wake();
                    return Ok(n);
                }
                if s.writers == 0 {
                    return Ok(0);
                }
            }
            if nonblock {
                return Err(EAGAIN);
            }
            if interrupted() {
                return Err(EINTR);
            }
            self.readable.wait_until(|| self.read_ready() || interrupted());
        }
    }

    pub fn write(&self, data: &[u8], nonblock: bool, interrupted: &dyn Fn() -> bool) -> Result<usize> {
        let mut done = 0;
        while done < data.len() {
            {
                let mut s = self.state.lock();
                if s.readers == 0 {
                    return if done > 0 { Ok(done) } else { Err(EPIPE) };
                }
                let k = (data.len() - done).min(CAPACITY - s.data.len());
                s.data.extend(&data[done..done + k]);
                s.edges.0 += 1;
                done += k;
            }
            self.readable.wake_all();
            poll_wake();
            if done < data.len() {
                if nonblock {
                    return if done > 0 { Ok(done) } else { Err(EAGAIN) };
                }
                if interrupted() {
                    return if done > 0 { Ok(done) } else { Err(EINTR) };
                }
                self.writable.wait_until(|| self.write_ready() || interrupted());
            }
        }
        Ok(done)
    }
}
