//! AArch64 user-mode (EL0) support (TRUSTED): register context, FP/SIMD and
//! TLS state per context, and the trap paths for exceptions and
//! interrupts taken from EL0.

use crate::user::{Exit, ExceptionKind};
use core::arch::asm;

/// Must match the offsets used in user.s.
#[repr(C, align(16))]
#[derive(Clone)]
pub(crate) struct UserRegs {
    pub(crate) x: [u64; 31],
    pub(crate) sp: u64,
    pub(crate) pc: u64,
    pub(crate) pstate: u64,
    pub(crate) tls: u64,
    pub(crate) root: u64,
    pub(crate) fpu: [u8; 528], // q0-q31, fpcr, fpsr
    pub(crate) esr: u64,
    pub(crate) far: u64,
}

pub(crate) const REASON_SYSCALL: u64 = 1;
pub(crate) const REASON_EXCEPTION: u64 = 2;
pub(crate) const REASON_INTERRUPTED: u64 = 3;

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
        UserRegs { x: [0; 31], sp, pc, pstate: 0, tls: 0, root: 0, fpu: [0; 528], esr: 0, far: 0 }
    }

    // Linux AArch64 convention: number in x8, args in x0..x5, result in x0.
    pub(crate) fn syscall_number(&self) -> usize {
        self.x[8] as usize
    }
    pub(crate) fn arg(&self, i: usize) -> usize {
        self.x[i] as usize
    }
    pub(crate) fn set_return(&mut self, v: usize) {
        self.x[0] = v as u64;
    }
    pub(crate) fn pc(&self) -> usize {
        self.pc as usize
    }
    pub(crate) fn set_pc(&mut self, v: usize) {
        self.pc = v as u64;
    }
    pub(crate) fn sp(&self) -> usize {
        self.sp as usize
    }
    pub(crate) fn set_sp(&mut self, v: usize) {
        self.sp = v as u64;
    }
    pub(crate) fn tls(&self) -> usize {
        self.tls as usize
    }
    pub(crate) fn set_tls(&mut self, v: usize) {
        self.tls = v as u64;
    }
    pub(crate) fn gprs(&self) -> &[u64] {
        &self.x
    }
    pub(crate) fn gprs_mut(&mut self) -> &mut [u64] {
        &mut self.x
    }
    pub(crate) fn flags(&self) -> u64 {
        self.pstate
    }
    pub(crate) fn set_flags(&mut self, f: u64) {
        self.pstate = f;
    }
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
    // SAFETY: forwarded to caller; TPIDR_EL0 and FP registers belong to
    // user code only (the kernel is soft-float and does not use TPIDR_EL0).
    unsafe {
        super::paging::activate(r.root as usize);
        asm!("msr tpidr_el0, {}", in(reg) r.tls, options(nostack));
        sbf_fp_restore(r.fpu.as_ptr());
    }
}

fn save_state(r: &mut UserRegs) {
    // SAFETY: reads the user TLS register and stores FP state into an
    // owned 528-byte buffer.
    unsafe {
        asm!("mrs {}, tpidr_el0", out(reg) r.tls, options(nostack, nomem));
        sbf_fp_save(r.fpu.as_mut_ptr());
    }
}

/// Runs user code until a system call or exception (interrupts disabled
/// by the caller; enabled in EL0; disabled again on return).
///
/// # Safety
/// `r.root` must be a live root mapping only memory owned by the address
/// space; `r.pc`/`r.sp` must be user addresses.
pub(crate) unsafe fn enter(r: &mut UserRegs) -> u64 {
    r.pstate = (r.pstate & 0xF000_0000) | (1 << 6); // EL0t, IRQ unmasked, FIQ masked; keep NZCV
    // SAFETY: forwarded to caller.
    unsafe {
        load_state(r);
        let reason = sbf_user_enter(r);
        save_state(r);
        reason
    }
}

pub(crate) fn decode_exception(r: &UserRegs) -> Exit {
    let ec = (r.esr >> 26) & 0x3F;
    let pc = r.pc as usize;
    match ec {
        0x24 | 0x20 => {
            let dfsc = r.esr & 0x3F;
            Exit::PageFault {
                addr: r.far as usize,
                write: ec == 0x24 && r.esr & (1 << 6) != 0,
                exec: ec == 0x20,
                present: dfsc & 0x3C == 0x0C, // permission fault
            }
        }
        0x00 => Exit::Exception { kind: ExceptionKind::IllegalInstruction, pc },
        0x22 | 0x26 => Exit::Exception { kind: ExceptionKind::Alignment, pc },
        0x3C => Exit::Exception { kind: ExceptionKind::Breakpoint, pc },
        _ => Exit::Exception { kind: ExceptionKind::Other(ec as u32), pc },
    }
}

/// Copies the trap frame (x0..x30, elr, spsr, sp_el0) into the running
/// user context and returns from `enter` with `reason`.
pub(crate) fn exit_to_kernel(frame: &[u64; 34], esr: u64, far: u64, reason: u64) -> ! {
    // SAFETY: sbf_user_ctx points to the UserRegs of the context that was
    // running; its owner is suspended inside `enter`.
    unsafe {
        let r = &mut *sbf_user_ctx;
        r.x.copy_from_slice(&frame[..31]);
        r.pc = frame[31];
        r.pstate = frame[32];
        r.sp = frame[33];
        r.esr = esr;
        r.far = far;
        sbf_user_return(reason)
    }
}

/// An interrupt arrived in EL0 and may preempt this task: keep this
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
