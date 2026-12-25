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
use crate::vm::SharedSpace;
use alloc::boxed::Box;

/// Saved user registers, FPU/SIMD state and TLS base of one thread.
#[derive(Clone)]
pub struct UserContext {
    regs: Box<au::UserRegs>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExceptionKind {
    IllegalInstruction,
    DivideError,
    Breakpoint,
    Alignment,
    /// Architecture-specific code (x86 vector, AArch64 exception class).
    Other(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// The thread made a system call; see `syscall_number` / `arg`.
    Syscall,
    /// Page fault at `addr`.
    PageFault { addr: usize, write: bool, exec: bool, present: bool },
    /// Its time slice ended (it may have been computing for long): others
    /// should get a turn, and whatever ends or signals it looked at.
    Interrupted,
    /// Any other CPU exception.
    Exception { kind: ExceptionKind, pc: usize },
}

impl UserContext {
    pub fn new(pc: usize, sp: usize) -> UserContext {
        UserContext { regs: Box::new(au::UserRegs::new(pc as u64, sp as u64)) }
    }

    pub fn pc(&self) -> usize {
        self.regs.pc()
    }
    pub fn set_pc(&mut self, v: usize) {
        self.regs.set_pc(v)
    }
    pub fn sp(&self) -> usize {
        self.regs.sp()
    }
    pub fn set_sp(&mut self, v: usize) {
        self.regs.set_sp(v)
    }
    /// Thread pointer (x86-64 FS base, AArch64 TPIDR_EL0).
    pub fn tls(&self) -> usize {
        self.regs.tls()
    }
    pub fn set_tls(&mut self, v: usize) {
        self.regs.set_tls(v)
    }
    /// System call number in the architecture's Linux convention.
    /// x86-64: the GS base (where Windows code finds its TEB). It must be
    /// a user address: anything else faults the first time user code
    /// uses GS, in ring 3.
    #[cfg(target_arch = "x86_64")]
    pub fn set_gs_base(&mut self, v: usize) {
        self.regs.set_gs_base(if v < crate::vm::USER_TOP { v } else { 0 })
    }
    pub fn syscall_number(&self) -> usize {
        self.regs.syscall_number()
    }
    pub fn arg(&self, i: usize) -> usize {
        self.regs.arg(i)
    }
    pub fn set_return(&mut self, v: usize) {
        self.regs.set_return(v)
    }
    /// General registers (x86-64: rax rbx rcx rdx rsi rdi rbp r8..r15;
    /// AArch64: x0..x30). For signal frames and debuggers; SBF re-checks
    /// pc/sp and sanitizes flags before entering user mode.
    pub fn gprs(&self) -> &[u64] {
        self.regs.gprs()
    }
    pub fn gprs_mut(&mut self) -> &mut [u64] {
        self.regs.gprs_mut()
    }
    /// RFLAGS / PSTATE.
    pub fn flags(&self) -> u64 {
        self.regs.flags()
    }
    pub fn set_flags(&mut self, f: u64) {
        self.regs.set_flags(f)
    }
    /// FPU/SIMD state (x86-64: FXSAVE image; AArch64: q0-q31, fpcr, fpsr).
    pub fn fpu(&self) -> &[u8] {
        self.regs.fpu()
    }
    pub fn set_fpu(&mut self, image: &[u8]) {
        self.regs.set_fpu(image)
    }
}

/// Runs `ctx` in `space` until a system call or exception.
///
/// Other threads may change `space` while this one is suspended (it is
/// locked only to read the root or regions). That stays sound because:
/// * with an MMU, the root lives as long as the space and is fixed;
///   unmapping invalidates the TLB of the CPU that runs the space
///   (`paging::unmap` when the root is active, `activate` on switching to
///   it), and there is one CPU (SMP will need TLB shootdown);
/// * without one, the protection image is rebuilt from the regions
///   whenever this context resumes after preemption (`refresh_regions`),
///   so a region another thread freed is never reachable again.
pub fn run(space: &SharedSpace, ctx: &mut UserContext) -> Exit {
    assert!(!crate::trap::in_interrupt(), "user::run from interrupt context");
    let r = &mut *ctx.regs;
    #[cfg(not(target_arch = "riscv32"))]
    {
        if r.pc() >= crate::vm::USER_TOP || r.sp() >= crate::vm::USER_TOP {
            return Exit::Exception { kind: ExceptionKind::Other(u32::MAX), pc: r.pc() };
        }
        r.root = space.lock().root_phys() as u64;
    }
    // No MMU: pc and sp are plain addresses; the protection image lets
    // U-mode reach only the regions of `space`, so a bad pc or sp faults
    // in U-mode like any other stray access.
    #[cfg(target_arch = "riscv32")]
    {
        r.pmp = au::Pmp::from_runs(space.lock().runs());
        r.space = alloc::sync::Arc::as_ptr(space) as usize;
    }
    let _irq = IrqGuard::new();
    // SAFETY: the caller's reference keeps `space` (its root or regions,
    // and every frame it maps) alive for the whole call; see above for
    // changes made meanwhile. pc/sp are user addresses (checked above) or
    // confined by protection.
    let reason = unsafe { au::enter(r) };
    #[cfg(target_arch = "riscv32")]
    {
        r.space = 0;
    }
    if reason == au::REASON_SYSCALL {
        return Exit::Syscall;
    }
    if reason == au::REASON_INTERRUPTED {
        return Exit::Interrupted;
    }
    au::decode_exception(r)
}

/// RV32 without an MMU: the protection image of a context resuming after
/// preemption, rebuilt from its space's current regions.
///
/// # Safety
/// `space` must be 0 or the address of the `SpinLock<VmSpace>` that a
/// `run` call still executing (suspended) holds a reference to.
#[cfg(target_arch = "riscv32")]
pub(crate) unsafe fn refresh_regions(space: usize) -> Option<au::Pmp> {
    if space == 0 {
        return None;
    }
    // SAFETY: forwarded to caller. No one holds the lock: lock holders run
    // with interrupts off, so they are never preempted (one CPU).
    let sp = unsafe { &*(space as *const crate::sync::SpinLock<crate::vm::VmSpace>) };
    Some(au::Pmp::from_runs(sp.lock().runs()))
}
