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
const SA_SIGINFO: u64 = 4;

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

pub fn default_ignored(sig: u32) -> bool {
    // CHLD CONT STOP TSTP TTIN TTOU URG WINCH (no job-control stops yet)
    matches!(sig, 17 | 18 | 19 | 20 | 21 | 22 | 23 | 28)
}

/// Queues `sig` for `target` unless it would be ignored anyway.
pub fn send(target: &ProcInfo, sig: u32) {
    if sig == 0 || sig as usize >= NSIG || target.status.lock().is_some() {
        return;
    }
    let act = target.actions.lock()[sig as usize];
    if sig != SIGKILL && (act.handler == SIG_IGN || (act.handler == SIG_DFL && default_ignored(sig))) {
        return;
    }
    *target.pending.lock() |= bit(sig);
    EVENTS.wake_all();
    tty::wake();
}

/// Signals that are pending and not blocked.
pub fn deliverable(info: &ProcInfo) -> u64 {
    *info.pending.lock() & (!*info.blocked.lock() | UNBLOCKABLE)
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
        *t.info.pending.lock() &= !bit(sig);
        let act = t.info.actions.lock()[sig as usize];
        match act.handler {
            SIG_IGN if sig != SIGKILL => continue,
            SIG_DFL => {
                if sig != SIGKILL && default_ignored(sig) {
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
                let mut b = t.info.blocked.lock();
                *b |= act.mask;
                if act.flags & SA_NODEFER == 0 {
                    *b |= bit(sig);
                }
                *b &= !UNBLOCKABLE;
                return None; // one handler at a time
            }
        }
    }
}

// Layout below the interrupted stack pointer (red zone skipped):
//   sp:          return address (sa_restorer)
//   base +   0:  FPU state (FXSAVE, 512 bytes, 64-aligned)
//   base + 512:  ucontext (uc_flags, uc_link, uc_stack, sigcontext, sigmask)
//   base + 816:  siginfo (128 bytes)
const FRAME: usize = 944;
const UC: usize = 512;
const INFO: usize = 816;

fn setup_frame(t: &mut Thread, sig: u32, act: &SigAction, handler: usize) -> Result<(), Errno> {
    if act.restorer == 0 {
        return Err(EFAULT);
    }
    let old_sp = t.ctx.sp();
    let base = (old_sp - 128 - FRAME) & !63;
    let sp = base - 8;
    let g = t.ctx.gprs(); // rax rbx rcx rdx rsi rdi rbp r8..r15
    let mut frame = [0u8; FRAME];
    frame[..512].copy_from_slice(&t.ctx.fpu());
    let mut put = |off: usize, v: u64| frame[off..off + 8].copy_from_slice(&v.to_le_bytes());
    // sigcontext: r8..r15, rdi, rsi, rbp, rbx, rdx, rax, rcx, rsp, rip, eflags, ...
    let sc = UC + 40;
    let order = [g[7], g[8], g[9], g[10], g[11], g[12], g[13], g[14], g[5], g[4], g[6], g[1], g[3], g[0], g[2]];
    for (i, v) in order.iter().enumerate() {
        put(sc + 8 * i, *v);
    }
    put(sc + 15 * 8, old_sp as u64);
    put(sc + 16 * 8, t.ctx.pc() as u64);
    put(sc + 17 * 8, t.ctx.flags());
    put(sc + 18 * 8, 0x33 | (0x2B << 48)); // cs, ss (cosmetic)
    put(sc + 23 * 8, base as u64); // fpstate pointer
    let saved_mask = t.restore_mask.take().unwrap_or(*t.info.blocked.lock());
    put(UC + 296, saved_mask);
    frame[INFO..INFO + 4].copy_from_slice(&(sig as i32).to_le_bytes());
    frame[INFO + 8..INFO + 12].copy_from_slice(&0i32.to_le_bytes()); // SI_USER
    t.write_mem(base, &frame)?;
    t.write_u64(sp, act.restorer as u64)?;

    let mut regs = g;
    regs[5] = sig as u64; // rdi
    regs[4] = if act.flags & SA_SIGINFO != 0 { (base + INFO) as u64 } else { 0 }; // rsi
    regs[3] = if act.flags & SA_SIGINFO != 0 { (base + UC) as u64 } else { 0 }; // rdx
    regs[0] = 0;
    t.ctx.set_gprs(regs);
    t.ctx.set_sp(sp);
    t.ctx.set_pc(handler);
    t.ctx.set_flags(t.ctx.flags() & !0x400); // DF clear for the handler
    Ok(())
}

/// rt_sigreturn: restore the context saved by `setup_frame`.
pub fn sigreturn(t: &mut Thread) -> Result<(), Errno> {
    let base = t.ctx.sp(); // the restorer's `ret` popped the return address
    let frame = t.read_mem(base, FRAME)?;
    let get = |off: usize| u64::from_le_bytes(frame[off..off + 8].try_into().unwrap_or([0; 8]));
    let sc = UC + 40;
    let r: [u64; 15] = core::array::from_fn(|i| get(sc + 8 * i));
    // back to rax rbx rcx rdx rsi rdi rbp r8..r15
    let g = [r[13], r[11], r[14], r[12], r[9], r[8], r[10], r[0], r[1], r[2], r[3], r[4], r[5], r[6], r[7]];
    t.ctx.set_gprs(g);
    t.ctx.set_sp(get(sc + 15 * 8) as usize);
    t.ctx.set_pc(get(sc + 16 * 8) as usize);
    t.ctx.set_flags(get(sc + 17 * 8));
    let mut fpu = [0u8; 512];
    fpu.copy_from_slice(&frame[..512]);
    t.ctx.set_fpu(&fpu);
    *t.info.blocked.lock() = get(UC + 296) & !UNBLOCKABLE;
    Ok(())
}
