//! RISC-V (RV64) Linux ABI: asm-generic system-call table, RV64GC user
//! programs.

use super::{get_u32, get_u64, Out};
use crate::process::Thread;
use crate::signal::SigAction;
use alloc::sync::Arc;
use alloc::vec::Vec;
use sbf::sync::SpinLock;
use sbf::user::UserContext;
use sbf::vm::{Perm, SharedFrames, VmError, VmSpace};
use sunbeam_kernel::vfs::{errno::*, Stat};

pub use super::generic::normalize;

pub const ELF_MACHINE: u16 = 243;
pub const PLATFORM: &str = "riscv64";
pub const UNAME_MACHINE: &str = "riscv64";
/// struct sigaction has no sa_restorer here: handler, flags, mask.
pub const SIGACTION_HAS_RESTORER: bool = false;
const ECALL_LEN: usize = 4;

/// Signal return trampoline (the role of the vDSO's __vdso_rt_sigreturn):
/// glibc on RISC-V never passes SA_RESTORER, so handlers return here. One
/// read-only page shared by every process, mapped just above the stack.
pub const SIGPAGE: usize = crate::mm::STACK_TOP;
const TRAMPOLINE: [u32; 2] = [
    0x08B0_0893, // li a7, 139 (rt_sigreturn)
    0x0000_0073, // ecall
];
static SIGPAGE_FRAMES: SpinLock<Option<Arc<SharedFrames>>> = SpinLock::new(None);

pub fn map_sigpage(space: &mut VmSpace) -> Result<(), VmError> {
    let sf = {
        let mut g = SIGPAGE_FRAMES.lock();
        if g.is_none() {
            let mut code = Vec::new();
            for w in TRAMPOLINE {
                code.extend_from_slice(&w.to_le_bytes());
            }
            *g = Some(SharedFrames::from_bytes(&code)?);
        }
        g.as_ref().map(Arc::clone).ok_or(VmError::OutOfMemory)?
    };
    space.map_shared(SIGPAGE, &sf, 0, 1, Perm::RX)
}

/// One bit per single-letter extension: I, M, A, F, D, C.
pub fn hwcap() -> u64 {
    [b'I', b'M', b'A', b'F', b'D', b'C'].iter().fold(0, |h, &c| h | 1 << (c - b'A'))
}

/// Re-executes the interrupted system call (SA_RESTART): a0 held the first
/// argument before the result overwrote it; a7 still holds the number.
pub fn restart(ctx: &mut UserContext, _native_nr: usize, arg0: usize) {
    ctx.set_return(arg0);
    ctx.set_pc(ctx.pc() - ECALL_LEN);
}

/// asm-generic struct stat (128 bytes).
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
//   uc_flags, uc_link, uc_stack (24), uc_sigmask (8), padding to 176,
//   sigcontext at 176: pc, x1..x31 (256 bytes), then the FP state
//   f0..f31 and fcsr in a 528-byte union (Q-extension size). Its tail
//   doubles as the extension-header list; zeroes there terminate it.
const INFO: usize = 0;
const UC: usize = 128;
const SC: usize = UC + 176;
const FP: usize = SC + 256;
const FRAME: usize = FP + 528;
const SA_SIGINFO: u64 = 4;
const RA: usize = 1;
const A0: usize = 10;

pub fn setup_frame(t: &mut Thread, sig: u32, act: &SigAction, handler: usize, saved_mask: u64) -> Result<(), Errno> {
    let restorer = if act.restorer != 0 { act.restorer } else { SIGPAGE };
    let base = (t.ctx.sp() - FRAME) & !15;
    let mut o = Out::new(FRAME);
    o.u32(INFO, sig).u64(UC + 40, saved_mask);
    if matches!(sig, 4 | 5 | 7 | 8 | 11) {
        // si_code (SEGV_MAPERR and the like), si_addr
        o.u32(INFO + 8, 1).u64(INFO + 16, *t.info.fault_addr.lock() as u64);
    }
    o.u64(SC, t.ctx.pc() as u64);
    let g: Vec<u64> = t.ctx.gprs().to_vec();
    for (i, v) in g.iter().enumerate().skip(1) {
        o.u64(SC + 8 * i, *v);
    }
    let fp = t.ctx.fpu().to_vec();
    o.0[FP..FP + 256].copy_from_slice(&fp[..256]);
    o.u32(FP + 256, get_u64(&fp, 256) as u32);
    t.write_mem(base, &o.0)?;
    let r = t.ctx.gprs_mut();
    r[A0] = sig as u64;
    r[A0 + 1] = if act.flags & SA_SIGINFO != 0 { (base + INFO) as u64 } else { 0 };
    r[A0 + 2] = if act.flags & SA_SIGINFO != 0 { (base + UC) as u64 } else { 0 };
    r[RA] = restorer as u64; // the handler returns into the restorer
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
    fp[..256].copy_from_slice(&f[FP..FP + 256]);
    fp[256..264].copy_from_slice(&(get_u32(&f, FP + 256) as u64).to_le_bytes());
    t.ctx.set_fpu(&fp);
    Ok(get_u64(&f, UC + 40))
}

/// No arch_prctl on RISC-V (TLS is the tp register, set by user code).
pub fn arch_prctl(_t: &mut Thread, _code: usize, _addr: usize) -> Result<isize, Errno> {
    Err(ENOSYS)
}
