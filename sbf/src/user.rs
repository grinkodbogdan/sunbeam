//! Running code in user mode.
//!
//! In a framekernel, user mode is something a service *calls*:
//! [`run`] executes the user context in its address space until it makes
//! a system call or takes an exception, and returns which one happened.
//! Personalities (Linux, NT) are loops around `run`. Timer and device
//! interrupts that arrive meanwhile are handled inside SBF (including
//! preemption) and are invisible to the caller.

use crate::arch::user as au;
use crate::sync::IrqGuard;
use crate::vm::{VmSpace, USER_TOP};
use alloc::boxed::Box;

/// Saved user registers, FPU state and TLS base of one thread.
#[derive(Clone)]
pub struct UserContext {
    regs: Box<au::UserRegs>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The thread made a system call; see `syscall_number` / `arg`.
    Syscall,
    /// Page fault at `addr`.
    PageFault { addr: usize, write: bool, exec: bool, present: bool },
    /// Any other CPU exception (vector number, faulting pc).
    Exception { vector: u8, pc: usize },
}

impl UserContext {
    pub fn new(pc: usize, sp: usize) -> UserContext {
        UserContext { regs: Box::new(au::UserRegs::new(pc as u64, sp as u64)) }
    }

    pub fn pc(&self) -> usize {
        self.regs.rip as usize
    }
    pub fn set_pc(&mut self, v: usize) {
        self.regs.rip = v as u64;
    }
    pub fn sp(&self) -> usize {
        self.regs.rsp as usize
    }
    pub fn set_sp(&mut self, v: usize) {
        self.regs.rsp = v as u64;
    }
    /// Thread pointer (x86-64: FS base, set by arch_prctl).
    pub fn tls(&self) -> usize {
        self.regs.fs_base as usize
    }
    pub fn set_tls(&mut self, v: usize) {
        self.regs.fs_base = v as u64;
    }

    /// x86-64 Linux convention: number in rax, args in rdi rsi rdx r10 r8 r9.
    pub fn syscall_number(&self) -> usize {
        self.regs.gpr[au::RAX] as usize
    }
    pub fn arg(&self, i: usize) -> usize {
        let r = [au::RDI, au::RSI, au::RDX, au::R10, au::R8, au::R9];
        self.regs.gpr[r[i]] as usize
    }
    pub fn set_return(&mut self, v: usize) {
        self.regs.gpr[au::RAX] = v as u64;
    }

    /// x86-64 general registers: rax rbx rcx rdx rsi rdi rbp r8..r15.
    /// (For signal frames and debuggers; a personality may set any value:
    /// SBF re-checks pc/sp and sanitizes flags before entering user mode.)
    pub fn gprs(&self) -> [u64; 15] {
        self.regs.gpr
    }
    pub fn set_gprs(&mut self, g: [u64; 15]) {
        self.regs.gpr = g;
    }
    pub fn flags(&self) -> u64 {
        self.regs.rflags
    }
    pub fn set_flags(&mut self, f: u64) {
        self.regs.rflags = f;
    }
    /// x87/SSE state in FXSAVE format.
    pub fn fpu(&self) -> [u8; 512] {
        self.regs.fpu
    }
    /// Sets the FXSAVE image; reserved MXCSR bits are cleared so the
    /// restore cannot fault in the kernel.
    pub fn set_fpu(&mut self, image: &[u8; 512]) {
        self.regs.fpu = *image;
        let mut mxcsr = u32::from_le_bytes(self.regs.fpu[24..28].try_into().unwrap_or([0; 4]));
        mxcsr &= 0xFFBF;
        self.regs.fpu[24..28].copy_from_slice(&mxcsr.to_le_bytes());
        self.regs.fpu[28..32].copy_from_slice(&0u32.to_le_bytes());
    }
}

/// Runs `ctx` in `space` until a system call or exception.
pub fn run(space: &VmSpace, ctx: &mut UserContext) -> Exit {
    assert!(!crate::trap::in_interrupt(), "user::run from interrupt context");
    let r = &mut *ctx.regs;
    if r.rip as usize >= USER_TOP || r.rsp as usize >= USER_TOP {
        return Exit::Exception { vector: 13, pc: r.rip as usize };
    }
    r.root = space.root_phys() as u64;
    let _irq = IrqGuard::new();
    // SAFETY: `space` is borrowed for the whole call, so its root and every
    // frame it maps stay alive while user code runs; rip/rsp are lower-half
    // (checked above).
    let reason = unsafe { au::enter(r) };
    if reason == au::REASON_SYSCALL {
        return Exit::Syscall;
    }
    let v = r.fault_vector as u8;
    if v == 14 {
        let e = r.fault_error;
        Exit::PageFault { addr: r.fault_addr as usize, write: e & 2 != 0, exec: e & 16 != 0, present: e & 1 != 0 }
    } else {
        Exit::Exception { vector: v, pc: r.rip as usize }
    }
}
