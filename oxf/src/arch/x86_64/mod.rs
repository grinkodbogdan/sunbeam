//! x86-64 arch backend (TRUSTED).
//!
//! Nothing in here is visible outside OXF: the generic core wraps it in
//! architecture-neutral safe APIs (FW-3).

pub(crate) mod cpu;
pub(crate) mod gdt;
pub(crate) mod idt;
pub(crate) mod multiboot;
pub(crate) mod pic;
pub(crate) mod pit;
pub(crate) mod power;
pub(crate) mod serial;
pub(crate) mod trap;

core::arch::global_asm!(include_str!("boot.s"));
core::arch::global_asm!(include_str!("trap.s"));
core::arch::global_asm!(include_str!("switch.s"));

pub(crate) const NAME: &str = "x86-64";

unsafe extern "C" {
    /// Saves the current context to `*save_sp` and resumes `load_sp`.
    pub(crate) fn oxf_switch(save_sp: *mut usize, load_sp: usize);
    /// First code run by every new task (see switch.s).
    pub(crate) fn oxf_task_trampoline();
}

/// Builds the initial stack of a new task so that `oxf_switch` into it
/// lands in `oxf_task_trampoline` with `arg` in r15.
/// Returns the saved stack pointer.
///
/// # Safety
/// `[bottom, top)` must be writable memory owned exclusively by the new
/// task, at least 128 bytes long.
pub(crate) unsafe fn init_task_stack(top: usize, arg: usize) -> usize {
    let top = top & !0xF;
    // r15 r14 r13 r12 rbx rbp rflags ret  (+1 pad word for alignment)
    let sp = top - 9 * 8;
    let words: [u64; 8] = [
        arg as u64,
        0,
        0,
        0,
        0,
        0,
        0x2, // RFLAGS: IF=0; oxf_task_start enables interrupts
        oxf_task_trampoline as unsafe extern "C" fn() as usize as u64,
    ];
    for (i, w) in words.iter().enumerate() {
        // SAFETY: caller guarantees [sp, top) is owned writable stack memory.
        unsafe { (sp as *mut u64).add(i).write(*w) };
    }
    sp
}
