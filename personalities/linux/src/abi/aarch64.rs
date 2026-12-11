//! AArch64 Linux ABI (asm-generic system-call table).

use super::{get_u32, get_u64, Out};
use crate::process::Thread;
use crate::signal::SigAction;
use alloc::vec::Vec;
use sunbeam_kernel::vfs::errno::*;

pub const HAS_SA_RESTORER: bool = true;
pub const ELF_MACHINE: u16 = 183;
pub const PLATFORM: &str = "aarch64";
pub const UNAME_MACHINE: &str = "aarch64";

pub use super::generic::{map_sigpage, normalize, restart, stat_bytes, SIGPAGE};

pub const TRAMPOLINE: [u32; 2] = [
    0xD280_1168, // mov x8, #139 (rt_sigreturn)
    0xD400_0001, // svc #0
];

/// HWCAP_FP | HWCAP_ASIMD.
pub fn hwcap() -> u64 {
    0b11
}

// rt_sigframe at the new sp: siginfo (128) then ucontext:
//   uc_flags, uc_link, uc_stack (24), uc_sigmask (8), padding to 176,
//   sigcontext at 176: fault_address, x0..x30, sp, pc, pstate, then
//   __reserved (4096, 16-aligned) holding an fpsimd_context and a
//   terminating null record.
const INFO: usize = 0;
const UC: usize = 128;
const SC: usize = UC + 176;
const RESERVED: usize = SC + 288;
const FRAME: usize = RESERVED + 4096;
const FPSIMD_MAGIC: u32 = 0x4650_8001;
const SA_SIGINFO: u64 = 4;

pub fn setup_frame(t: &mut Thread, sig: u32, act: &SigAction, handler: usize, saved_mask: u64) -> Result<(), Errno> {
    let restorer = if act.restorer != 0 { act.restorer } else { SIGPAGE };
    let old_sp = t.ctx.sp();
    let base = (old_sp - FRAME) & !15;
    let mut o = Out::new(FRAME);
    o.u32(INFO, sig).u64(UC + 40, saved_mask);
    let g: Vec<u64> = t.ctx.gprs().to_vec();
    for (i, v) in g.iter().enumerate().take(31) {
        o.u64(SC + 8 + 8 * i, *v);
    }
    o.u64(SC + 256, old_sp as u64).u64(SC + 264, t.ctx.pc() as u64).u64(SC + 272, t.ctx.flags());
    let fp = t.ctx.fpu().to_vec();
    o.u32(RESERVED, FPSIMD_MAGIC).u32(RESERVED + 4, 528);
    o.u32(RESERVED + 8, get_u64(&fp, 520) as u32).u32(RESERVED + 12, get_u64(&fp, 512) as u32);
    o.0[RESERVED + 16..RESERVED + 16 + 512].copy_from_slice(&fp[..512]);
    t.write_mem(base, &o.0)?;
    let r = t.ctx.gprs_mut();
    r[0] = sig as u64;
    r[1] = if act.flags & SA_SIGINFO != 0 { (base + INFO) as u64 } else { 0 };
    r[2] = if act.flags & SA_SIGINFO != 0 { (base + UC) as u64 } else { 0 };
    r[29] = base as u64;
    r[30] = restorer as u64; // the handler returns into the restorer
    t.ctx.set_sp(base);
    t.ctx.set_pc(handler);
    Ok(())
}

/// Restores the interrupted context; returns the saved signal mask.
pub fn sigreturn(t: &mut Thread) -> Result<u64, Errno> {
    let base = t.ctx.sp(); // the restorer does not move sp
    let f = t.read_mem(base, FRAME)?;
    let r = t.ctx.gprs_mut();
    for (i, reg) in r.iter_mut().enumerate().take(31) {
        *reg = get_u64(&f, SC + 8 + 8 * i);
    }
    t.ctx.set_sp(get_u64(&f, SC + 256) as usize);
    t.ctx.set_pc(get_u64(&f, SC + 264) as usize);
    t.ctx.set_flags(get_u64(&f, SC + 272));
    if get_u32(&f, RESERVED) == FPSIMD_MAGIC {
        let mut fp = alloc::vec![0u8; 528];
        fp[..512].copy_from_slice(&f[RESERVED + 16..RESERVED + 16 + 512]);
        fp[512..520].copy_from_slice(&(get_u32(&f, RESERVED + 12) as u64).to_le_bytes());
        fp[520..528].copy_from_slice(&(get_u32(&f, RESERVED + 8) as u64).to_le_bytes());
        t.ctx.set_fpu(&fp);
    }
    Ok(get_u64(&f, UC + 40))
}

/// No arch_prctl on AArch64 (TLS is TPIDR_EL0, written by user code).
pub fn arch_prctl(_t: &mut Thread, _code: usize, _addr: usize) -> Result<isize, Errno> {
    Err(ENOSYS)
}
