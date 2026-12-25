//! RISC-V user-mode (U-mode) support (TRUSTED): register context, the trap
//! path from U-mode, and per-context memory protection.
//!
//! * RV64 (S-mode, Sunbeam): the address space is an Sv39 root; FP state
//!   (f0..f31, fcsr) is kept per context.
//! * RV32 (M-mode, Sunbeam-M, no MMU): the address space is a set of
//!   physical regions, programmed into PMP as TOR pairs before every entry.
//!   No PMP entry matches anything else, so U-mode can reach only its own
//!   regions; M-mode (the kernel) is unaffected by unlocked entries. User
//!   programs are soft-float: there is no FP state.
//!
//! TLS is the `tp` register (x4), an ordinary general register here.

use crate::user::{ExceptionKind, Exit};

/// Must match the slot offsets used in user.s (8 bytes each on every
/// width; RV32 uses the low word).
#[repr(C, align(16))]
#[derive(Clone)]
pub(crate) struct UserRegs {
    pub(crate) x: [u64; 32], // x[0] is never loaded
    pub(crate) pc: u64,
    pub(crate) cause: u64,
    pub(crate) tval: u64,
    #[cfg(target_arch = "riscv64")]
    pub(crate) root: u64,
    #[cfg(target_arch = "riscv32")]
    pub(crate) pmp: Pmp,
    /// The shared space being run (`user::run`), for `refresh_regions`.
    #[cfg(target_arch = "riscv32")]
    pub(crate) space: usize,
    pub(crate) fpu: [u8; FPU_BYTES],
}

#[cfg(target_arch = "riscv64")]
const FPU_BYTES: usize = 264;
#[cfg(target_arch = "riscv32")]
const FPU_BYTES: usize = 0;

pub(crate) const REASON_SYSCALL: usize = 1;
pub(crate) const REASON_EXCEPTION: usize = 2;
pub(crate) const REASON_INTERRUPTED: usize = 3;

const SP: usize = 2;
const TP: usize = 4;
const A0: usize = 10;
const A7: usize = 17;
const ECALL_FROM_U: u64 = 8;
const XLEN: u32 = usize::BITS;

unsafe extern "C" {
    fn sbf_user_enter(regs: *mut UserRegs) -> usize;
    #[cfg(target_arch = "riscv64")]
    fn sbf_fp_save(area: *mut u8);
    #[cfg(target_arch = "riscv64")]
    fn sbf_fp_restore(area: *const u8);
    static mut sbf_user_resume_sp: usize;
    static mut sbf_user_ctx: *mut UserRegs;
}

impl UserRegs {
    pub(crate) fn new(pc: u64, sp: u64) -> UserRegs {
        let mut x = [0; 32];
        x[SP] = sp;
        UserRegs {
            x,
            pc,
            cause: 0,
            tval: 0,
            #[cfg(target_arch = "riscv64")]
            root: 0,
            #[cfg(target_arch = "riscv32")]
            pmp: Pmp::default(),
            #[cfg(target_arch = "riscv32")]
            space: 0,
            fpu: [0; FPU_BYTES],
        }
    }

    // Linux RISC-V convention: number in a7, args in a0..a5, result in a0.
    pub(crate) fn syscall_number(&self) -> usize {
        self.x[A7] as usize
    }
    pub(crate) fn arg(&self, i: usize) -> usize {
        self.x[A0 + i] as usize
    }
    pub(crate) fn set_return(&mut self, v: usize) {
        self.x[A0] = v as u64;
    }
    pub(crate) fn pc(&self) -> usize {
        self.pc as usize
    }
    pub(crate) fn set_pc(&mut self, v: usize) {
        self.pc = v as u64;
    }
    pub(crate) fn sp(&self) -> usize {
        self.x[SP] as usize
    }
    pub(crate) fn set_sp(&mut self, v: usize) {
        self.x[SP] = v as u64;
    }
    pub(crate) fn tls(&self) -> usize {
        self.x[TP] as usize
    }
    pub(crate) fn set_tls(&mut self, v: usize) {
        self.x[TP] = v as u64;
    }
    pub(crate) fn gprs(&self) -> &[u64] {
        &self.x
    }
    pub(crate) fn gprs_mut(&mut self) -> &mut [u64] {
        &mut self.x
    }
    /// RISC-V has no user-visible flags register.
    pub(crate) fn flags(&self) -> u64 {
        0
    }
    pub(crate) fn set_flags(&mut self, _f: u64) {}
    pub(crate) fn fpu(&self) -> &[u8] {
        &self.fpu
    }
    pub(crate) fn set_fpu(&mut self, image: &[u8]) {
        let n = image.len().min(self.fpu.len());
        self.fpu[..n].copy_from_slice(&image[..n]);
    }
}

/// PMP image for one RV32 context: up to `MAX_RUNS` TOR pairs.
#[cfg(target_arch = "riscv32")]
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Pmp {
    addr: [usize; 16],
    cfg: [usize; 4],
}

/// PMP entries come in TOR pairs: 16 entries, 8 regions.
#[cfg(target_arch = "riscv32")]
pub(crate) const MAX_RUNS: usize = 8;

#[cfg(target_arch = "riscv32")]
impl Pmp {
    /// Builds the image from (start, end, read, write, exec) runs; regions
    /// beyond `MAX_RUNS` are left out (inaccessible), never widened.
    pub(crate) fn from_runs(runs: impl Iterator<Item = (usize, usize, bool, bool, bool)>) -> Pmp {
        const R: usize = 1;
        const W: usize = 2;
        const X: usize = 4;
        const TOR: usize = 1 << 3;
        let mut p = Pmp::default();
        for (i, (start, end, r, w, x)) in runs.take(MAX_RUNS).enumerate() {
            p.addr[2 * i] = start >> 2;
            p.addr[2 * i + 1] = end >> 2;
            let mut c = TOR;
            if r {
                c |= R;
            }
            if w {
                c |= W;
            }
            if x {
                c |= X;
            }
            // Entry 2i stays OFF: it only supplies the bottom of the range.
            let e = 2 * i + 1;
            p.cfg[e / 4] |= c << (8 * (e % 4));
        }
        p
    }

    fn load(&self) {
        macro_rules! w {
            ($($n:literal),*) => {$(
                // SAFETY: unlocked PMP entries restrict only U-mode; this
                // image covers regions the running context owns.
                unsafe { core::arch::asm!(concat!("csrw pmpaddr", $n, ", {}"), in(reg) self.addr[$n], options(nostack)) };
            )*};
        }
        // Clear the configuration first so no half-written entry pairs an
        // old bottom with a new top.
        // SAFETY: as above; all-OFF denies U-mode everything.
        unsafe {
            core::arch::asm!("csrw pmpcfg0, zero", "csrw pmpcfg1, zero", "csrw pmpcfg2, zero", "csrw pmpcfg3, zero",
                             options(nostack))
        };
        w!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
        // SAFETY: as above.
        unsafe {
            core::arch::asm!("csrw pmpcfg0, {}", "csrw pmpcfg1, {}", "csrw pmpcfg2, {}", "csrw pmpcfg3, {}",
                             in(reg) self.cfg[0], in(reg) self.cfg[1], in(reg) self.cfg[2], in(reg) self.cfg[3],
                             options(nostack))
        };
    }
}

/// # Safety
/// RV64: `r.root` must be a live root built by `paging::init_root`.
/// RV32: `r.pmp` must cover only memory owned by the address space.
unsafe fn load_state(r: &UserRegs) {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: forwarded to caller; the FP registers belong to user code
    // only (the kernel is built without F/D).
    unsafe {
        super::paging::activate(r.root as usize);
        sbf_fp_restore(r.fpu.as_ptr());
    }
    #[cfg(target_arch = "riscv32")]
    r.pmp.load();
}

fn save_state(_r: &mut UserRegs) {
    #[cfg(target_arch = "riscv64")]
    // SAFETY: stores FP state into an owned 264-byte buffer.
    unsafe {
        sbf_fp_save(_r.fpu.as_mut_ptr())
    };
}

/// Runs user code until a system call or exception (interrupts disabled
/// by the caller; enabled in U-mode; disabled again on return).
///
/// # Safety
/// See [`load_state`]; `r.pc`/`r.sp` must be user addresses (RV64).
pub(crate) unsafe fn enter(r: &mut UserRegs) -> usize {
    // SAFETY: forwarded to caller.
    unsafe {
        load_state(r);
        let reason = sbf_user_enter(r);
        save_state(r);
        reason
    }
}

pub(crate) fn decode_exception(r: &UserRegs) -> Exit {
    let pc = r.pc as usize;
    let addr = r.tval as usize;
    match r.cause {
        12 | 13 | 15 => Exit::PageFault {
            addr,
            write: r.cause == 15,
            exec: r.cause == 12,
            #[cfg(target_arch = "riscv64")]
            // SAFETY: r.root is the live root this context just ran in.
            present: unsafe { super::paging::mapped(r.root as usize, addr) },
            #[cfg(target_arch = "riscv32")]
            present: false,
        },
        // Access faults: on RV32 these are PMP denials, the no-MMU
        // equivalent of a page fault outside the address space.
        1 | 5 | 7 => Exit::PageFault { addr, write: r.cause == 7, exec: r.cause == 1, present: false },
        2 => Exit::Exception { kind: ExceptionKind::IllegalInstruction, pc },
        3 => Exit::Exception { kind: ExceptionKind::Breakpoint, pc },
        0 | 4 | 6 => Exit::Exception { kind: ExceptionKind::Alignment, pc },
        c => Exit::Exception { kind: ExceptionKind::Other(c as u32), pc },
    }
}

// SAFETY: unique symbol name, called only by sbf_rv_user_trap (user.s) on
// the kernel stack below sbf_user_enter's frame, interrupts off, with the
// UserRegs it just filled. Returns 0 to resume user code, else a reason.
#[unsafe(no_mangle)]
extern "C" fn sbf_rv_user_trap_rust(r: &mut UserRegs) -> usize {
    let cause = r.cause as usize;
    let interrupt = cause >> (XLEN - 1) == 1;
    let code = cause & !(1 << (XLEN - 1));
    crate::trap::enter();
    if interrupt {
        super::chip::interrupt(code);
        crate::trap::exit();
        if crate::trap::leave_user() {
            return REASON_INTERRUPTED;
        }
        preempt_from_user();
        return 0;
    }
    crate::trap::exit();
    if code as u64 == ECALL_FROM_U {
        r.pc += 4; // continue after the ecall
        return REASON_SYSCALL;
    }
    REASON_EXCEPTION
}

/// An interrupt arrived in U-mode and may preempt this task: keep this
/// context's user state across the switch.
fn preempt_from_user() {
    // SAFETY: interrupts are disabled; these globals belong to this CPU and
    // the context they name is suspended in sbf_user_enter.
    unsafe {
        let resume = sbf_user_resume_sp;
        let ctx = sbf_user_ctx;
        save_state(&mut *ctx);
        crate::trap::preempt_point(); // may run other tasks
        sbf_user_resume_sp = resume;
        sbf_user_ctx = ctx;
        // Another thread of this space may have freed regions meanwhile.
        #[cfg(target_arch = "riscv32")]
        if let Some(pmp) = crate::user::refresh_regions((*ctx).space) {
            (*ctx).pmp = pmp;
        }
        load_state(&*ctx);
    }
}
