//! RISC-V 64 Linux ABI (asm-generic system-call table, lp64d).

use super::{get_u64, Out};
use crate::process::Thread;
use crate::signal::SigAction;
use sunbeam_kernel::vfs::errno::*;

pub use super::generic::{map_sigpage, normalize, restart, stat_bytes, SIGPAGE};

pub const HAS_SA_RESTORER: bool = false;
pub const ELF_MACHINE: u16 = 243;
pub const PLATFORM: &str = "riscv64";
pub const UNAME_MACHINE: &str = "riscv64";

pub const TRAMPOLINE: [u32; 2] = [
    0x08B0_0893, // li a7, 139 (rt_sigreturn)
    0x0000_0073, // ecall
];

/// One bit per ISA letter: I M A F D C.
pub fn hwcap() -> u64 {
    [b'I', b'M', b'A', b'F', b'D', b'C'].iter().map(|c| 1u64 << (c - b'A')).sum()
}

// rt_sigframe at the new sp: siginfo (128) then ucontext: uc_flags,
// uc_link, uc_stack (24), uc_sigmask (8, padded to 128), uc_mcontext at
// 176: sc_regs (pc, x1..x31), then the FP union (f0-f31, fcsr; 528 bytes).
const INFO: usize = 0;
const UC: usize = 128;
const SC: usize = UC + 176;
const FP: usize = SC + 256;
const FRAME: usize = FP + 528;
const SA_SIGINFO: u64 = 4;

pub fn setup_frame(t: &mut Thread, sig: u32, act: &SigAction, handler: usize, saved_mask: u64) -> Result<(), Errno> {
    let restorer = if act.restorer != 0 { act.restorer } else { SIGPAGE };
    let base = (t.ctx.sp() - FRAME) & !15;
    let mut o = Out::new(FRAME);
    o.u32(INFO, sig).u64(UC + 40, saved_mask).u64(SC, t.ctx.pc() as u64);
    let g = t.ctx.gprs().to_vec();
    for (i, v) in g.iter().enumerate().skip(1) {
        o.u64(SC + 8 * i, *v);
    }
    let fp = t.ctx.fpu();
    o.0[FP..FP + 256].copy_from_slice(&fp[..256]);
    o.0[FP + 256..FP + 260].copy_from_slice(&fp[256..260]);
    t.write_mem(base, &o.0)?;
    let r = t.ctx.gprs_mut();
    r[10] = sig as u64; // a0
    r[11] = if act.flags & SA_SIGINFO != 0 { (base + INFO) as u64 } else { 0 };
    r[12] = if act.flags & SA_SIGINFO != 0 { (base + UC) as u64 } else { 0 };
    r[1] = restorer as u64; // ra: the handler returns into the trampoline
    t.ctx.set_sp(base);
    t.ctx.set_pc(handler);
    Ok(())
}

/// Restores the interrupted context; returns the saved signal mask.
pub fn sigreturn(t: &mut Thread) -> Result<u64, Errno> {
    let base = t.ctx.sp(); // the trampoline does not move sp
    let f = t.read_mem(base, FRAME)?;
    let r = t.ctx.gprs_mut();
    for (i, reg) in r.iter_mut().enumerate().skip(1) {
        *reg = get_u64(&f, SC + 8 * i);
    }
    t.ctx.set_pc(get_u64(&f, SC) as usize);
    let mut fp = alloc::vec![0u8; 264];
    fp[..260].copy_from_slice(&f[FP..FP + 260]);
    t.ctx.set_fpu(&fp);
    Ok(get_u64(&f, UC + 40))
}

/// No arch_prctl on RISC-V (TLS is tp, written by user code).
pub fn arch_prctl(_t: &mut Thread, _code: usize, _addr: usize) -> Result<isize, Errno> {
    Err(ENOSYS)
}
