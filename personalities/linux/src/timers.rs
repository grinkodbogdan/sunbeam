//! Kernel timers for Linux objects: timerfd, and the alarm clock behind
//! alarm() and setitimer(). One task, started with the first timer, sleeps
//! until the earliest one is due.

use crate::fd::{Obj, Special, POLLIN};
use crate::process::{self, Thread, EVENTS};
use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::task::{self, WaitQueue};
use sbf::time::uptime_us;
use sunbeam_kernel::vfs::errno::*;

const NEVER: u64 = u64::MAX;

trait Timed: Send + Sync {
    /// The time has come (or not quite): does what is due and returns when
    /// to call again.
    fn expire(&self, now: u64) -> u64;
}

static LIST: SpinLock<Vec<(u64, Weak<dyn Timed>)>> = SpinLock::new(Vec::new());
static CHANGED: WaitQueue = WaitQueue::new();
static STARTED: SpinLock<bool> = SpinLock::new(false);

fn earliest() -> u64 {
    LIST.lock().iter().map(|e| e.0).min().unwrap_or(NEVER)
}

/// Has `t` called at uptime `at` (replacing what it had asked for).
fn schedule(at: u64, t: Arc<dyn Timed>) {
    {
        let mut l = LIST.lock();
        let me = Arc::as_ptr(&t) as *const ();
        l.retain(|e| e.1.strong_count() > 0 && e.1.as_ptr() as *const () != me);
        if at != NEVER {
            l.push((at, Arc::downgrade(&t)));
        }
    }
    if !core::mem::replace(&mut *STARTED.lock(), true) {
        let _ = task::spawn("timers", run);
    }
    CHANGED.wake_all();
}

fn run() {
    loop {
        let now = uptime_us();
        let mut due = Vec::new();
        LIST.lock().retain(|e| {
            if e.0 <= now {
                due.push(e.1.clone());
            }
            e.0 > now
        });
        for t in due.iter().filter_map(|w| w.upgrade()) {
            let next = t.expire(now);
            if next != NEVER {
                schedule(next, t);
            }
        }
        let next = earliest();
        CHANGED.wait_until_deadline(|| earliest() < next, next);
    }
}

/// First expiry (0: disarmed), interval (0: once).
#[derive(Clone, Copy, Default)]
struct Setting {
    next: u64,
    interval: u64,
}

impl Setting {
    /// How often it has expired by `now`, moving on to the next expiry.
    fn advance(&mut self, now: u64) -> u64 {
        if self.next == 0 || now < self.next {
            return 0;
        }
        if self.interval == 0 {
            self.next = 0;
            return 1;
        }
        let n = 1 + (now - self.next) / self.interval;
        self.next += n * self.interval;
        n
    }

    fn at(&self) -> u64 {
        if self.next == 0 { NEVER } else { self.next }
    }

    fn left(&self) -> u64 {
        if self.next == 0 { 0 } else { self.next.saturating_sub(uptime_us()).max(1) }
    }
}

// ---- alarm(), setitimer(ITIMER_REAL)

pub struct Alarm {
    pid: u32,
    set: SpinLock<Setting>,
}

impl Timed for Alarm {
    fn expire(&self, now: u64) -> u64 {
        let (n, at) = {
            let mut s = self.set.lock();
            (s.advance(now), s.at())
        };
        if n > 0 {
            if let Some(p) = process::lookup(self.pid) {
                process::signal(&p, 14); // SIGALRM
            }
        }
        at
    }
}

/// Sets the calling process's alarm (`None`: only asks) and returns what
/// was left: (microseconds, interval).
pub fn alarm(t: &Thread, new: Option<(u64, u64)>) -> (u64, u64) {
    let a = t.info.alarm.lock().get_or_insert_with(|| Arc::new(Alarm { pid: t.info.pid, set: SpinLock::default() })).clone();
    let old = *a.set.lock();
    if let Some((us, interval)) = new {
        let s = Setting { next: if us == 0 { 0 } else { uptime_us() + us }, interval };
        *a.set.lock() = s;
        schedule(s.at(), a);
    }
    (old.left(), old.interval)
}

// ---- timerfd

#[derive(Default)]
pub struct TimerFd {
    st: SpinLock<(Setting, u64, u32)>, // setting, expirations not yet read, all so far
}

pub struct TimerFile(pub Arc<TimerFd>);

impl Timed for TimerFd {
    fn expire(&self, now: u64) -> u64 {
        let (n, at) = {
            let mut s = self.st.lock();
            let n = s.0.advance(now);
            s.1 += n;
            s.2 = s.2.wrapping_add(n as u32);
            (n, s.0.at())
        };
        if n > 0 {
            EVENTS.wake_all();
        }
        at
    }
}

impl TimerFd {
    /// Absolute uptime or 0 to disarm; returns (left, interval) of before.
    pub fn set(self: &Arc<Self>, next: u64, interval: u64) -> (u64, u64) {
        let old = {
            let mut s = self.st.lock();
            s.1 = 0;
            core::mem::replace(&mut s.0, Setting { next, interval })
        };
        schedule(if next == 0 { NEVER } else { next }, self.clone());
        (old.left(), old.interval)
    }

    pub fn get(&self) -> (u64, u64) {
        let s = self.st.lock().0;
        (s.left(), s.interval)
    }
}

impl Special for TimerFile {
    fn read(&self, t: &Thread, buf: &mut [u8], nonblock: bool) -> Result<usize, Errno> {
        if buf.len() < 8 {
            return Err(EINVAL);
        }
        loop {
            let n = core::mem::take(&mut self.0.st.lock().1);
            if n > 0 {
                buf[..8].copy_from_slice(&n.to_le_bytes());
                return Ok(8);
            }
            if nonblock {
                return Err(EAGAIN);
            }
            if t.info.killed() {
                return Err(EINTR);
            }
            // (signals wake EVENTS; the timer wakes both)
            EVENTS.wait_until(|| self.0.st.lock().1 > 0 || t.info.killed());
        }
    }
    fn ready(&self) -> i16 {
        if self.0.st.lock().1 > 0 { POLLIN } else { 0 }
    }
    fn edges(&self) -> (u32, u32) {
        (self.0.st.lock().2, 0)
    }
    fn obj(&self) -> Obj {
        Obj::Timer(self.0.clone())
    }
}
