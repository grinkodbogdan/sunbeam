//! x86-64 Linux ABI.

use super::{get_u64, Out};
use crate::process::Thread;
use crate::signal::SigAction;
use alloc::vec::Vec;
use sbf::user::UserContext;
use sunbeam_kernel::vfs::{errno::*, Stat};

pub const ELF_MACHINE: u16 = 62;
pub const PLATFORM: &str = "x86_64";
pub const UNAME_MACHINE: &str = "x86_64";
/// struct sigaction has sa_restorer (between sa_flags and sa_mask).
pub const SIGACTION_HAS_RESTORER: bool = true;
/// Length of the `syscall` instruction (for restarts).
const SYSCALL_LEN: usize = 2;

/// glibc and musl always pass SA_RESTORER on x86-64: no signal page.
pub fn map_sigpage(_space: &mut sbf::vm::VmSpace) -> Result<(), sbf::vm::VmError> {
    Ok(())
}

pub fn hwcap() -> u64 {
    core::arch::x86_64::__cpuid(1).edx as u64
}

/// x86-64 numbers are the internal numbering.
pub fn normalize(nr: usize, a: [usize; 6]) -> Option<(usize, [usize; 6])> {
    Some((nr, a))
}

/// Re-executes the interrupted system call (SA_RESTART).
pub fn restart(ctx: &mut UserContext, native_nr: usize, _arg0: usize) {
    ctx.set_return(native_nr); // rax held the number before the call
    ctx.set_pc(ctx.pc() - SYSCALL_LEN);
}

pub fn stat_bytes(st: &Stat) -> Vec<u8> {
    let mut o = Out::new(144);
    o.u64(0, 1)
        .u64(8, st.ino)
        .u64(16, st.nlink as u64)
        .u32(24, st.mode)
        .u64(40, st.rdev)
        .u64(48, st.size)
        .u64(56, 4096)
        .u64(64, super::blocks(st));
    o.0
}

// rt_sigframe below the interrupted sp (red zone skipped):
//   sp:          return address (sa_restorer)
//   base +   0:  FXSAVE image (512 bytes, 64-aligned)
//   base + 512:  ucontext (uc_flags, uc_link, uc_stack, sigcontext, sigmask)
//   base + 816:  siginfo (128 bytes)
const FRAME: usize = 944;
const UC: usize = 512;
const INFO: usize = 816;
const SC: usize = UC + 40;
const SA_SIGINFO: u64 = 4;

/// sigcontext register order: r8..r15, rdi, rsi, rbp, rbx, rdx, rax, rcx
/// (indices into rax rbx rcx rdx rsi rdi rbp r8..r15).
const SC_ORDER: [usize; 15] = [7, 8, 9, 10, 11, 12, 13, 14, 5, 4, 6, 1, 3, 0, 2];

pub fn setup_frame(t: &mut Thread, sig: u32, act: &SigAction, handler: usize, saved_mask: u64) -> Result<(), Errno> {
    if act.restorer == 0 {
        return Err(EFAULT);
    }
    let old_sp = t.ctx.sp();
    let base = (old_sp - 128 - FRAME) & !63;
    let sp = base - 8;
    let g: Vec<u64> = t.ctx.gprs().to_vec();
    let mut o = Out::new(FRAME);
    o.0[..512].copy_from_slice(&t.ctx.fpu()[..512]);
    for (i, &r) in SC_ORDER.iter().enumerate() {
        o.u64(SC + 8 * i, g[r]);
    }
    o.u64(SC + 15 * 8, old_sp as u64)
        .u64(SC + 16 * 8, t.ctx.pc() as u64)
        .u64(SC + 17 * 8, t.ctx.flags())
        .u64(SC + 18 * 8, 0x33 | (0x2B << 48))
        .u64(SC + 23 * 8, base as u64)
        .u64(UC + 296, saved_mask)
        .u32(INFO, sig);
    if matches!(sig, 4 | 5 | 7 | 8 | 11) {
        // si_code (SEGV_MAPERR and the like), si_addr
        o.u32(INFO + 8, 1).u64(INFO + 16, *t.info.fault_addr.lock() as u64);
    }
    t.write_mem(base, &o.0)?;
    t.write_u64(sp, act.restorer as u64)?;
    let r = t.ctx.gprs_mut();
    r[5] = sig as u64; // rdi
    r[4] = if act.flags & SA_SIGINFO != 0 { (base + INFO) as u64 } else { 0 }; // rsi
    r[3] = if act.flags & SA_SIGINFO != 0 { (base + UC) as u64 } else { 0 }; // rdx
    r[0] = 0;
    t.ctx.set_sp(sp);
    t.ctx.set_pc(handler);
    t.ctx.set_flags(t.ctx.flags() & !0x400); // DF clear
    Ok(())
}

/// Restores the interrupted context; returns the saved signal mask.
pub fn sigreturn(t: &mut Thread) -> Result<u64, Errno> {
    let base = t.ctx.sp(); // the restorer's `ret` popped the return address
    let f = t.read_mem(base, FRAME)?;
    let r = t.ctx.gprs_mut();
    for (i, &reg) in SC_ORDER.iter().enumerate() {
        r[reg] = get_u64(&f, SC + 8 * i);
    }
    t.ctx.set_sp(get_u64(&f, SC + 15 * 8) as usize);
    t.ctx.set_pc(get_u64(&f, SC + 16 * 8) as usize);
    t.ctx.set_flags(get_u64(&f, SC + 17 * 8));
    t.ctx.set_fpu(&f[..512]);
    Ok(get_u64(&f, UC + 296))
}

/// arch_prctl (x86-64 only).
pub fn arch_prctl(t: &mut Thread, code: usize, addr: usize) -> Result<isize, Errno> {
    match code {
        0x1002 => {
            t.ctx.set_tls(addr);
            Ok(0)
        }
        0x1003 => {
            let v = t.ctx.tls() as u64;
            t.write_u64(addr, v).map(|_| 0)
        }
        _ => Err(EINVAL),
    }
}
