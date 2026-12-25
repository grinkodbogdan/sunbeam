//! Signal delivery (x86-64 Linux ABI).
//!
//! A signal with a user handler is delivered by pushing an rt_sigframe on
//! the user stack (return address = the sa_restorer glibc/musl supply,
//! a ucontext with the interrupted registers, siginfo and FPU state) and
//! starting the handler; rt_sigreturn restores the saved context.

use crate::process::{Thread, ProcInfo, EVENTS};
use crate::tty;
use sunbeam_kernel::vfs::errno::*;

pub const NSIG: usize = 65;
pub const SIGKILL: u32 = 9;
pub const SIGCHLD: u32 = 17;
pub const SIGSTOP: u32 = 19;
const SIG_DFL: usize = 0;
const SIG_IGN: usize = 1;
pub const SA_RESTART: u64 = 0x1000_0000;
const SA_NODEFER: u64 = 0x4000_0000;
const SA_RESETHAND: u64 = 0x8000_0000;

#[derive(Clone, Copy, Default)]
pub struct SigAction {
    pub handler: usize,
    pub flags: u64,
    pub restorer: usize,
    pub mask: u64,
}

fn bit(sig: u32) -> u64 {
    1u64 << (sig - 1)
}

const UNBLOCKABLE: u64 = (1 << (SIGKILL - 1)) | (1 << (SIGSTOP - 1));

pub const SIGCONT: u32 = 18;

pub fn default_ignored(sig: u32) -> bool {
    // CHLD CONT URG WINCH
    matches!(sig, 17 | 18 | 23 | 28)
}

/// STOP TSTP TTIN TTOU: by default they stop the process until SIGCONT
/// (a background job-control shell waits instead of taking the terminal).
fn default_stops(sig: u32) -> bool {
    matches!(sig, 19..=22)
}

/// Queues `sig` for `target` unless it would be ignored anyway.
pub fn send(target: &ProcInfo, sig: u32) {
    post(target, sig, None);
}

/// As `send`, for one thread only if `tid` says so.
pub fn post(target: &ProcInfo, sig: u32, tid: Option<u32>) {
    if sig == 0 || sig as usize >= NSIG || target.status.lock().is_some() {
        return;
    }
    if sig == SIGCONT {
        // continues a stopped process, whatever its action; drops stops
        *target.pending.lock() &= !(bit(19) | bit(20) | bit(21) | bit(22));
        *target.continued.lock() = true;
        EVENTS.wake_all();
    }
    let act = target.actions.lock()[sig as usize];
    if sig != SIGKILL && (act.handler == SIG_IGN || (act.handler == SIG_DFL && default_ignored(sig))) {
        return;
    }
    let directed = target.sigs.lock().iter_mut().find(|s| Some(s.tid) == tid).map(|s| s.pending |= bit(sig));
    if directed.is_none() {
        *target.pending.lock() |= bit(sig);
    }
    EVENTS.wake_all();
    target.interrupted.wake_all();
    crate::futex::interrupt();
    crate::eventfd::interrupt();
    #[cfg(target_pointer_width = "64")]
    crate::binder::interrupt();
    tty::wake();
}

/// Signals that are pending and not blocked.
pub fn deliverable(info: &ProcInfo) -> u64 {
    let p = info.waiting();
    if p == 0 { 0 } else { p & (!info.blocked() | UNBLOCKABLE) }
}

/// Should an interrupted system call restart after the handler runs?
pub fn restartable(info: &ProcInfo) -> bool {
    let d = deliverable(info);
    if d == 0 {
        return false;
    }
    let sig = d.trailing_zeros() + 1;
    let a = info.actions.lock()[sig as usize];
    a.handler > SIG_IGN && a.flags & SA_RESTART != 0
}

/// Delivers pending signals before returning to user mode. Returns a wait
/// status if a signal terminates the process.
pub fn deliver(t: &mut Thread) -> Option<i32> {
    loop {
        let d = deliverable(&t.info);
        if d == 0 {
            return None;
        }
        let sig = d.trailing_zeros() + 1;
        t.info.take_signal(bit(sig));
        let act = t.info.actions.lock()[sig as usize];
        match act.handler {
            SIG_IGN if sig != SIGKILL => continue,
            SIG_DFL => {
                if sig != SIGKILL && default_ignored(sig) {
                    continue;
                }
                if default_stops(sig) {
                    stop(&t.info);
                    continue;
                }
                return Some(sig as i32);
            }
            _ if sig == SIGKILL => return Some(sig as i32),
            handler => {
                if setup_frame(t, sig, &act, handler).is_err() {
                    return Some(11); // can't build the frame: SIGSEGV
                }
                if act.flags & SA_RESETHAND != 0 {
                    t.info.actions.lock()[sig as usize] = SigAction::default();
                }
                let mut b = t.info.blocked() | act.mask;
                if act.flags & SA_NODEFER == 0 {
                    b |= bit(sig);
                }
                t.info.set_blocked(b & !UNBLOCKABLE);
                return None; // one handler at a time
            }
        }
    }
}

/// Stopped: until SIGCONT (or SIGKILL).
#[cold]
#[inline(never)]
fn stop(info: &ProcInfo) {
    *info.continued.lock() = false;
    EVENTS.wait_until(|| *info.continued.lock() || *info.pending.lock() & bit(SIGKILL) != 0);
}

fn setup_frame(t: &mut Thread, sig: u32, act: &SigAction, handler: usize) -> Result<(), Errno> {
    let saved_mask = t.restore_mask.take().unwrap_or_else(|| t.info.blocked());
    crate::abi::setup_frame(t, sig, act, handler, saved_mask)
}

/// rt_sigreturn: restore the context saved by `setup_frame`.
pub fn sigreturn(t: &mut Thread) -> Result<(), Errno> {
    let mask = crate::abi::sigreturn(t)?;
    t.info.set_blocked(mask & !UNBLOCKABLE);
    Ok(())
}
