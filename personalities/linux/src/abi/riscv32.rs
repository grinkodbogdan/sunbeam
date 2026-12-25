//! RISC-V RV32 Linux ABI (ILP32, soft-float user programs), for the micro
//! personality on Sunbeam-M (no MMU).
//!
//! The asm-generic table applies, minus every call with a 32-bit
//! `time_t`: RV32 Linux has only the `*_time64` variants, `statx` instead
//! of `stat`, `waitid` instead of `wait4`, `_llseek` and `mmap2`.

use super::{get_u32, get_u64, Out};
use crate::process::Thread;
use crate::signal::SigAction;
use alloc::vec::Vec;
use sbf::user::UserContext;
use sunbeam_kernel::vfs::{errno::*, Stat};

pub const ELF_MACHINE: u16 = 243;
pub const PLATFORM: &str = "riscv32";
pub const UNAME_MACHINE: &str = "riscv32";
/// struct sigaction has no sa_restorer here: handler, flags, mask.
pub const SIGACTION_HAS_RESTORER: bool = false;
const ECALL_LEN: usize = 4;

/// Signal return trampoline. There is no shared vDSO page without an MMU:
/// the loader copies these bytes into every program image.
pub fn sigtramp_code() -> Vec<u8> {
    const CODE: [u32; 2] = [
        0x08B0_0893, // li a7, 139 (rt_sigreturn)
        0x0000_0073, // ecall
    ];
    CODE.iter().flat_map(|w| w.to_le_bytes()).collect()
}

/// One bit per single-letter extension: I, M, A, C.
pub fn hwcap() -> u64 {
    [b'I', b'M', b'A', b'C'].iter().fold(0, |h, &c| h | 1 << (c - b'A'))
}

/// RV32 number -> internal (x86-64) number.
pub fn normalize(nr: usize, mut a: [usize; 6]) -> Option<(usize, [usize; 6])> {
    let x = match nr {
        62 => 1001, // _llseek(fd, offset_high, offset_low, result, whence)
        222 => {
            // mmap2: the offset is in 4096-byte units
            a[5] = a[5].checked_mul(4096)?;
            9
        }
        403 => 228, // clock_gettime64
        406 => 229, // clock_getres_time64
        407 => 230, // clock_nanosleep_time64
        413 => 270, // pselect6_time64
        414 => 271, // ppoll_time64
        422 => 202, // futex_time64
        // Numbers that exist only with a 32-bit time_t are not RV32 calls.
        79 | 80 | 101 | 113 | 114 | 115 | 169 | 260 => return None,
        _ => return super::generic::normalize(nr, a),
    };
    Some((x, a))
}

/// Re-executes the interrupted system call (SA_RESTART): a0 held the first
/// argument before the result overwrote it; a7 still holds the number.
pub fn restart(ctx: &mut UserContext, _native_nr: usize, arg0: usize) {
    ctx.set_return(arg0);
    ctx.set_pc(ctx.pc() - ECALL_LEN);
}

/// RV32 has no stat calls (statx only); the asm-generic layout is kept for
/// the shared code paths.
pub fn stat_bytes(st: &Stat) -> Vec<u8> {
    let mut o = Out::new(128);
    o.u64(0, 1)
        .u64(8, st.ino)
        .u32(16, st.mode)
        .u32(20, st.nlink)
        .u64(32, st.rdev)
        .u64(48, st.size)
        .u32(56, 4096)
        .u64(64, super::blocks(st));
    o.0
}

// rt_sigframe at the new sp: siginfo (128) then ucontext:
//   uc_flags, uc_link (4 each), uc_stack (12), uc_sigmask (8) at 20,
//   padding to 160 (the sigcontext is 16-aligned), sigcontext at 160: pc,
//   x1..x31 (4 bytes each), then the 528-byte FP union, left zero
//   (soft-float programs; zeroes also end the extension-header list).
const INFO: usize = 0;
const UC: usize = 128;
const MASK: usize = UC + 20;
const SC: usize = UC + 160;
const FRAME: usize = SC + 128 + 528;
const SA_SIGINFO: u64 = 4;
const RA: usize = 1;
const A0: usize = 10;

pub fn setup_frame(t: &mut Thread, sig: u32, act: &SigAction, handler: usize, saved_mask: u64) -> Result<(), Errno> {
    let restorer = t.mm.lock().sigtramp;
    let base = (t.ctx.sp() - FRAME) & !15;
    let mut o = Out::new(FRAME);
    o.u32(INFO, sig).u64(MASK, saved_mask);
    if matches!(sig, 4 | 5 | 7 | 8 | 11) {
        // si_code (SEGV_MAPERR and the like), si_addr
        o.u32(INFO + 8, 1).u32(INFO + 12, *t.info.fault_addr.lock() as u32);
    }
    o.u32(SC, t.ctx.pc() as u32);
    let g: Vec<u64> = t.ctx.gprs().to_vec();
    for (i, v) in g.iter().enumerate().skip(1) {
        o.u32(SC + 4 * i, *v as u32);
    }
    t.write_mem(base, &o.0)?;
    let r = t.ctx.gprs_mut();
    r[A0] = sig as u64;
    r[A0 + 1] = if act.flags & SA_SIGINFO != 0 { (base + INFO) as u64 } else { 0 };
    r[A0 + 2] = if act.flags & SA_SIGINFO != 0 { (base + UC) as u64 } else { 0 };
    r[RA] = restorer as u64; // the handler returns into the trampoline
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
        *reg = get_u32(&f, SC + 4 * i) as u64;
    }
    t.ctx.set_pc(get_u32(&f, SC) as usize);
    Ok(get_u64(&f, MASK))
}

/// No arch_prctl on RISC-V (TLS is the tp register, set by user code).
pub fn arch_prctl(_t: &mut Thread, _code: usize, _addr: usize) -> Result<isize, Errno> {
    Err(ENOSYS)
}
