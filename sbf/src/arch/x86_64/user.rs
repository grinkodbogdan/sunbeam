//! x86-64 user-mode support (TRUSTED): register context, syscall MSRs,
//! per-context FPU/TLS/address-space state, and the exception and
//! preemption paths for traps taken in ring 3.

use super::{cpu, gdt, trap::TrapFrame};
use crate::user::{ExceptionKind, Exit};

/// Must match the offsets used in user.s.
#[repr(C, align(16))]
#[derive(Clone)]
pub(crate) struct UserRegs {
    pub(crate) gpr: [u64; 15], // rax rbx rcx rdx rsi rdi rbp r8..r15
    pub(crate) rip: u64,
    pub(crate) rsp: u64,
    pub(crate) rflags: u64,
    pub(crate) fs_base: u64,
    pub(crate) root: u64,
    pub(crate) fpu: [u8; 512],
    pub(crate) fault_vector: u64,
    pub(crate) fault_error: u64,
    pub(crate) fault_addr: u64,
    /// GS base: Windows keeps its thread block (TEB) there.
    pub(crate) gs_base: u64,
}

const RAX: usize = 0;
const RDX: usize = 3;
const RSI: usize = 4;
const RDI: usize = 5;
const R8: usize = 7;
const R9: usize = 8;
const R10: usize = 9;

const MSR_STAR: u32 = 0xC000_0081;
const MSR_LSTAR: u32 = 0xC000_0082;
const MSR_FMASK: u32 = 0xC000_0084;
const MSR_FS_BASE: u32 = 0xC000_0100;
/// The kernel never uses GS (no swapgs, no per-CPU GS data), so the user
/// value can sit in GS_BASE itself; ring 3 cannot change it (FSGSBASE is
/// off), so it needs no saving.
const MSR_GS_BASE: u32 = 0xC000_0101;

pub(crate) const REASON_SYSCALL: u64 = 1;
pub(crate) const REASON_EXCEPTION: u64 = 2;
pub(crate) const REASON_INTERRUPTED: u64 = 3;

unsafe extern "C" {
    fn sbf_user_enter(regs: *mut UserRegs) -> u64;
    fn sbf_user_return(reason: u64) -> !;
    fn sbf_syscall_entry();
    static mut sbf_user_resume_sp: u64;
    static mut sbf_user_ctx: *mut UserRegs;
}

impl UserRegs {
    pub(crate) fn new(pc: u64, sp: u64) -> UserRegs {
        let mut r = UserRegs {
            gpr: [0; 15],
            rip: pc,
            rsp: sp,
            rflags: 0x202,
            fs_base: 0,
            root: 0,
            fpu: [0; 512],
            fault_vector: 0,
            fault_error: 0,
            fault_addr: 0,
            gs_base: 0,
        };
        // Default x87/SSE state: FCW 0x037F, MXCSR 0x1F80 (all exceptions masked).
        r.fpu[0..2].copy_from_slice(&0x037Fu16.to_le_bytes());
        r.fpu[24..28].copy_from_slice(&0x1F80u32.to_le_bytes());
        r
    }

    // Linux x86-64 convention: number in rax, args in rdi rsi rdx r10 r8 r9.
    pub(crate) fn syscall_number(&self) -> usize {
        self.gpr[RAX] as usize
    }
    pub(crate) fn arg(&self, i: usize) -> usize {
        self.gpr[[RDI, RSI, RDX, R10, R8, R9][i]] as usize
    }
    pub(crate) fn set_return(&mut self, v: usize) {
        self.gpr[RAX] = v as u64;
    }
    pub(crate) fn pc(&self) -> usize {
        self.rip as usize
    }
    pub(crate) fn set_pc(&mut self, v: usize) {
        self.rip = v as u64;
    }
    pub(crate) fn sp(&self) -> usize {
        self.rsp as usize
    }
    pub(crate) fn set_sp(&mut self, v: usize) {
        self.rsp = v as u64;
    }
    pub(crate) fn tls(&self) -> usize {
        self.fs_base as usize
    }
    pub(crate) fn set_gs_base(&mut self, v: usize) {
        self.gs_base = v as u64;
    }
    pub(crate) fn set_tls(&mut self, v: usize) {
        self.fs_base = v as u64;
    }
    pub(crate) fn gprs(&self) -> &[u64] {
        &self.gpr
    }
    pub(crate) fn gprs_mut(&mut self) -> &mut [u64] {
        &mut self.gpr
    }
    pub(crate) fn flags(&self) -> u64 {
        self.rflags
    }
    pub(crate) fn set_flags(&mut self, f: u64) {
        self.rflags = f;
    }
    pub(crate) fn fpu(&self) -> &[u8] {
        &self.fpu
    }
    /// Reserved MXCSR bits are cleared so FXRSTOR cannot fault in the kernel.
    pub(crate) fn set_fpu(&mut self, image: &[u8]) {
        let n = image.len().min(512);
        self.fpu[..n].copy_from_slice(&image[..n]);
        let mut mxcsr = u32::from_le_bytes(self.fpu[24..28].try_into().unwrap_or([0; 4]));
        mxcsr &= 0xFFBF;
        self.fpu[24..28].copy_from_slice(&mxcsr.to_le_bytes());
        self.fpu[28..32].copy_from_slice(&0u32.to_le_bytes());
    }
}

pub(crate) fn decode_exception(r: &UserRegs) -> Exit {
    let pc = r.rip as usize;
    match r.fault_vector {
        14 => {
            let e = r.fault_error;
            Exit::PageFault { addr: r.fault_addr as usize, write: e & 2 != 0, exec: e & 16 != 0, present: e & 1 != 0 }
        }
        0 => Exit::Exception { kind: ExceptionKind::DivideError, pc },
        3 => Exit::Exception { kind: ExceptionKind::Breakpoint, pc },
        6 => Exit::Exception { kind: ExceptionKind::IllegalInstruction, pc },
        17 => Exit::Exception { kind: ExceptionKind::Alignment, pc },
        v => Exit::Exception { kind: ExceptionKind::Other(v as u32), pc },
    }
}

pub(crate) fn init() {
    let fn_addr = sbf_syscall_entry as unsafe extern "C" fn() as usize as u64;
    // SAFETY: SYSCALL setup on the boot CPU: kernel CS 0x08 / SS 0x10, entry
    // point, and RFLAGS bits cleared on entry (TF, IF, DF, IOPL, NT, AC).
    unsafe {
        cpu::wrmsr(MSR_STAR, (0x10u64 << 48) | (0x08u64 << 32));
        cpu::wrmsr(MSR_LSTAR, fn_addr);
        cpu::wrmsr(MSR_FMASK, 0x4_7700);
    }
    let leaf7 = core::arch::x86_64::__cpuid_count(7, 0);
    let mut cr4: u64;
    // SAFETY: reading CR4 has no side effects.
    unsafe { core::arch::asm!("mov {}, cr4", out(reg) cr4) };
    if leaf7.ebx & (1 << 7) != 0 {
        cr4 |= 1 << 20; // SMEP: kernel never executes user pages
    }
    if leaf7.ebx & (1 << 20) != 0 {
        cr4 |= 1 << 21; // SMAP: kernel never touches user pages (it copies via the direct map)
    }
    // SAFETY: SMEP/SMAP only restrict the kernel, which never relies on
    // user mappings.
    unsafe { core::arch::asm!("mov cr4, {}", in(reg) cr4) };
}

/// Loads the address space, TLS base and FPU state of `r`.
///
/// # Safety
/// `r.root` must be a live root built by `paging::init_root`.
unsafe fn load_state(r: &UserRegs) {
    // SAFETY: forwarded to caller; FS_BASE only affects user code; the FPU
    // image is 16-byte aligned (repr(align(16)) + offset 160).
    unsafe {
        super::paging::activate(r.root as usize);
        cpu::wrmsr(MSR_FS_BASE, r.fs_base);
        cpu::wrmsr(MSR_GS_BASE, r.gs_base);
        core::arch::asm!("fxrstor64 [{}]", in(reg) r.fpu.as_ptr(), options(nostack, readonly));
    }
}

fn save_fpu(r: &mut UserRegs) {
    // SAFETY: stores the current x87/SSE state into an aligned 512-byte buffer.
    unsafe { core::arch::asm!("fxsave64 [{}]", in(reg) r.fpu.as_mut_ptr(), options(nostack)) };
}

/// Runs user code until a system call or exception. Interrupts must be
/// disabled by the caller; they are enabled in user mode and disabled again
/// on return.
///
/// # Safety
/// `r.root` must be a live root that maps only memory owned by the address
/// space; `r.rip`/`r.rsp` must be lower-half addresses.
pub(crate) unsafe fn enter(r: &mut UserRegs) -> u64 {
    r.rflags = (r.rflags & 0xCD5) | 0x202; // keep arithmetic flags, force IF, clear IOPL/TF/NT
    // SAFETY: forwarded to caller.
    unsafe {
        load_state(r);
        let reason = sbf_user_enter(r);
        save_fpu(r);
        reason
    }
}

/// An exception in ring 3: copy the trap frame into the user context and
/// return from `enter` with `reason`.
pub(crate) fn exception(f: &TrapFrame, reason: u64) -> ! {
    // SAFETY: sbf_user_ctx points to the UserRegs of the context that was
    // running (set by sbf_user_enter, restored after preemption); the
    // caller of `enter` holds it borrowed mutably and is suspended.
    unsafe {
        let r = &mut *sbf_user_ctx;
        f.copy_to_user_regs(r);
        r.fault_vector = f.vector;
        r.fault_error = f.error;
        r.fault_addr = cpu::read_cr2();
        sbf_user_return(reason)
    }
}

/// An interrupt arrived in ring 3 and may preempt this task. Another task
/// may enter user mode meanwhile, so save and restore the per-CPU user
/// state around the switch.
pub(crate) fn preempt_from_user() {
    // SAFETY: interrupts are disabled; these globals belong to this CPU and
    // the context they name is suspended in its trap frame.
    unsafe {
        let resume = sbf_user_resume_sp;
        let ctx = sbf_user_ctx;
        let rsp0 = gdt::rsp0();
        save_fpu(&mut *ctx);
        crate::trap::preempt_point(); // may run other tasks
        sbf_user_resume_sp = resume;
        sbf_user_ctx = ctx;
        gdt::set_rsp0(rsp0);
        load_state(&*ctx);
    }
}
