//! RISC-V U-mode support (TRUSTED, RV64): register context, FP state per
//! context, and the trap paths for exceptions and interrupts from U-mode.

use crate::user::{ExceptionKind, Exit};
use core::arch::asm;

/// Must match the offsets used in user.s.
#[repr(C, align(16))]
#[derive(Clone)]
pub(crate) struct UserRegs {
    /// x0..x31 by register number (x0 is always 0).
    pub(crate) x: [u64; 32],
    pub(crate) pc: u64,
    pub(crate) root: u64,
    pub(crate) fpu: [u8; 264], // f0-f31, fcsr
    pub(crate) cause: u64,
    pub(crate) tval: u64,
}

pub(crate) const REASON_SYSCALL: u64 = 1;
pub(crate) const REASON_EXCEPTION: u64 = 2;

const SP: usize = 2;
const TP: usize = 4;
const A0: usize = 10;
const A7: usize = 17;

unsafe extern "C" {
    fn sbf_user_enter(regs: *mut UserRegs) -> u64;
    fn sbf_user_return(reason: u64) -> !;
    fn sbf_fp_save(area: *mut u8);
    fn sbf_fp_restore(area: *const u8);
    static mut sbf_user_resume_sp: u64;
    static mut sbf_user_ctx: *mut UserRegs;
}

impl UserRegs {
    pub(crate) fn new(pc: u64, sp: u64) -> UserRegs {
        let mut x = [0; 32];
        x[SP] = sp;
        UserRegs { x, pc, root: 0, fpu: [0; 264], cause: 0, tval: 0 }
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

/// # Safety
/// `r.root` must be a live root built by `paging::init_root`.
unsafe fn load_state(r: &UserRegs) {
    // SAFETY: forwarded to caller; the FP registers belong to user code only.
    unsafe {
        super::paging::activate(r.root as usize);
        sbf_fp_restore(r.fpu.as_ptr());
    }
}

fn save_state(r: &mut UserRegs) {
    // SAFETY: stores FP state into an owned 264-byte buffer.
    unsafe { sbf_fp_save(r.fpu.as_mut_ptr()) };
}

/// Runs user code until a system call or exception (interrupts disabled
/// by the caller; enabled in U-mode; disabled again on return).
///
/// # Safety
/// `r.root` must be a live root mapping only memory owned by the address
/// space; `r.pc` and the stack pointer must be user addresses.
pub(crate) unsafe fn enter(r: &mut UserRegs) -> u64 {
    r.x[0] = 0;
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
    match r.cause {
        12 | 13 | 15 => Exit::PageFault { addr: r.tval as usize, write: r.cause == 15, exec: r.cause == 12, present: false },
        2 => Exit::Exception { kind: ExceptionKind::IllegalInstruction, pc },
        3 => Exit::Exception { kind: ExceptionKind::Breakpoint, pc },
        0 | 4 | 6 => Exit::Exception { kind: ExceptionKind::Alignment, pc },
        c => Exit::Exception { kind: ExceptionKind::Other(c as u32), pc },
    }
}

/// Copies the trap frame (x0..x31, epc) into the running user context and
/// returns from `enter`. An `ecall` resumes after the instruction.
pub(crate) fn exit_to_kernel(x: &[usize; 32], epc: usize, cause: usize) -> ! {
    let tval: usize;
    // SAFETY: reading stval has no side effects.
    unsafe { asm!("csrr {}, stval", out(reg) tval, options(nomem, nostack)) };
    // SAFETY: sbf_user_ctx points to the UserRegs of the context that was
    // running; its owner is suspended inside `enter`.
    unsafe {
        let r = &mut *sbf_user_ctx;
        for (d, s) in r.x.iter_mut().zip(x) {
            *d = *s as u64;
        }
        r.cause = cause as u64;
        r.tval = tval as u64;
        let reason = if cause == 8 {
            r.pc = epc as u64 + 4;
            REASON_SYSCALL
        } else {
            r.pc = epc as u64;
            REASON_EXCEPTION
        };
        sbf_user_return(reason)
    }
}

/// An interrupt arrived in U-mode and may preempt this task: keep this
/// context's user state across the switch.
pub(crate) fn preempt_from_user() {
    // SAFETY: interrupts are disabled; these globals belong to this CPU and
    // the context they name is suspended in its trap frame.
    unsafe {
        let resume = sbf_user_resume_sp;
        let ctx = sbf_user_ctx;
        save_state(&mut *ctx);
        crate::trap::preempt_point(); // may run other tasks
        sbf_user_resume_sp = resume;
        sbf_user_ctx = ctx;
        load_state(&*ctx);
    }
}
