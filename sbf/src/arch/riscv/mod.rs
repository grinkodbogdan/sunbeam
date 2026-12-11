//! RISC-V arch backend (TRUSTED).
//!
//! Common: boot, vectored traps, context switch, CPU primitives. Chips:
//! * `chip_virt`: QEMU virt. RV64 runs in S-mode under OpenSBI (Sunbeam,
//!   full profile); RV32 runs in M-mode without firmware (Sunbeam-M).
//!   Device tree, PLIC, SBI timer or CLINT.
//! * `chip_esp32c3` (feature `esp32c3`): ESP32-C3, RV32IMC M-mode after
//!   the ESP-IDF bootloader (Sunbeam-M). Static board file, interrupt
//!   matrix, SYSTIMER, ESP UART + USB Serial/JTAG.
//!
//! RV64 runs in the higher half: boot code turns on Sv39 with a direct map
//! of physical 0-4 GiB at `PHYS_OFFSET` (gigapages, see rv64s.inc), and
//! user address spaces use the lower half (`paging`, `user`). RV32 runs
//! with translation off (M-mode): physical addresses are kernel pointers.

pub(crate) mod console;
pub(crate) mod cpu;
#[cfg(target_arch = "riscv64")]
pub(crate) mod paging;
#[cfg(target_has_atomic = "ptr")]
pub(crate) mod user;

#[cfg(not(feature = "esp32c3"))]
#[path = "chip_virt.rs"]
mod chip;
#[cfg(feature = "esp32c3")]
#[path = "chip_esp32c3.rs"]
mod chip;

pub(crate) use chip::{intc, power, timer};

use crate::trap;

// One assembly unit: the mode header defines macros used by all three.
#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(concat!(
    include_str!("rv64s.inc"), include_str!("boot.s"), include_str!("trap.s"), include_str!("switch.s"),
    include_str!("user.s"), include_str!("fp64.s")
));
#[cfg(all(target_arch = "riscv32", not(feature = "esp32c3")))]
core::arch::global_asm!(concat!(
    include_str!("rv32m.inc"), include_str!("boot.s"), include_str!("trap.s"), include_str!("switch.s"),
    include_str!("user.s")
));
#[cfg(all(target_arch = "riscv32", feature = "esp32c3"))]
core::arch::global_asm!(concat!(
    include_str!("rv32esp.inc"), include_str!("boot.s"), include_str!("trap.s"), include_str!("switch.s")
));

/// CSR name for the current privilege mode: `xcsr!("status")` is
/// `sstatus` on RV64 (S-mode) and `mstatus` on RV32 (M-mode).
#[cfg(target_arch = "riscv64")]
macro_rules! xcsr {
    ($n:literal) => {
        concat!("s", $n)
    };
}
#[cfg(target_arch = "riscv32")]
macro_rules! xcsr {
    ($n:literal) => {
        concat!("m", $n)
    };
}
pub(crate) use xcsr;

#[cfg(target_arch = "riscv64")]
mod mode {
    pub(crate) const NAME: &str = "riscv64";
    /// The boot root direct-maps the first 4 GiB.
    pub(crate) const MAX_PHYS: u64 = 1 << 32;
    pub(crate) const STATUS_IE: usize = 1 << 1; // SIE
    /// Kernel virtual address of physical address 0 (Sv39 upper half).
    pub(crate) const PHYS_OFFSET: usize = 0xFFFF_FFC0_0000_0000;
}
#[cfg(target_arch = "riscv32")]
mod mode {
    pub(crate) const NAME: &str = "riscv32";
    pub(crate) const MAX_PHYS: u64 = 1 << 32;
    pub(crate) const STATUS_IE: usize = 1 << 3; // MIE
    /// Physical addresses are kernel pointers here (no translation).
    pub(crate) const PHYS_OFFSET: usize = 0;
}
pub(crate) use mode::{MAX_PHYS, NAME, PHYS_OFFSET};

unsafe extern "C" {
    fn sbf_switch(save_sp: *mut usize, load_sp: usize);
    fn sbf_task_trampoline();
}

// SAFETY: unique symbol name, called once by boot.s with the firmware's
// device tree pointer (0 if none) and the entry timer value (0 if none).
#[unsafe(no_mangle)]
extern "C" fn sbf_rv_entry(dtb: usize, entry_time: usize) -> ! {
    let (boot, entry_cycles) = chip::boot(dtb, entry_time as u64);
    crate::entry::start(boot, entry_cycles)
}

#[repr(C)]
struct Frame {
    x: [usize; 32],
    epc: usize,
    status: usize,
}

// SAFETY: unique symbol name, called only by sbf_rv_trap_entry with the
// frame it just pushed.
#[unsafe(no_mangle)]
extern "C" fn sbf_rv_trap(f: &mut Frame) {
    let cause: usize;
    // SAFETY: reading the trap cause CSR has no side effects.
    unsafe { core::arch::asm!(concat!("csrr {0}, ", xcsr!("cause")), out(reg) cause) };
    let interrupt = cause >> (usize::BITS - 1) == 1;
    let code = cause & !(1 << (usize::BITS - 1));
    trap::enter();
    if interrupt {
        chip::interrupt(code);
        trap::exit();
        trap::preempt_point(); // may switch tasks; we resume here later
        return;
    }
    if code == 3 {
        crate::kprintln!("[sbf] breakpoint at pc={:#x}, resuming", f.epc);
        // SAFETY: epc is the address of the ebreak we just executed.
        let low = unsafe { (f.epc as *const u16).read_volatile() };
        f.epc += if low & 3 == 3 { 4 } else { 2 };
        trap::exit();
        return;
    }
    let tval: usize;
    // SAFETY: reading the trap value CSR has no side effects.
    unsafe { core::arch::asm!(concat!("csrr {0}, ", xcsr!("tval")), out(reg) tval) };
    panic!("CPU exception {} at pc={:#x} tval={:#x} sp={:#x}", code, f.epc, tval, f.x[2]);
}

pub(crate) fn init_cpu() {
    #[cfg(target_arch = "riscv64")]
    {
        // Drop the boot identity map: the lower half now belongs to user
        // space. Enable the FP unit for user code (sstatus.FS = Initial);
        // the kernel is built without F/D and never touches it.
        // SAFETY: we run in the higher half, which the entries cleared here
        // do not cover; the boot root is never freed.
        unsafe {
            let root = &mut *(crate::mem::phys_to_virt(kernel_root()) as *mut [u64; 512]);
            root[..256].fill(0);
            core::arch::asm!("sfence.vma", "csrs sstatus, {}", in(reg) 1usize << 13);
        }
    }
    chip::init_cpu();
}

/// # Safety
/// See `crate::task::reschedule`.
pub(crate) unsafe fn switch(save: *mut usize, load: usize) {
    // SAFETY: forwarded to caller.
    unsafe { sbf_switch(save, load) }
}

/// Trap frames live on task stacks, so we can switch right here.
pub(crate) fn request_switch() {
    crate::trap::preempt_now();
}

/// # Safety
/// `[top - 16 words, top)` must be writable memory owned by the new task.
pub(crate) unsafe fn init_task_stack(top: usize, arg: usize) -> usize {
    let sp = (top & !0xF) - 16 * core::mem::size_of::<usize>();
    let p = sp as *mut usize;
    // SAFETY: caller guarantees the 16 words below top are ours.
    unsafe {
        for i in 0..16 {
            p.add(i).write(0);
        }
        p.write(sbf_task_trampoline as unsafe extern "C" fn() as usize); // ra
        p.add(1).write(arg); // s0
    }
    sp
}

#[cfg(target_arch = "riscv32")]
unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Physical range of the kernel image (linker-script symbols; only their
/// addresses are taken).
#[cfg(target_arch = "riscv32")]
pub(crate) fn kernel_image() -> (usize, usize) {
    (core::ptr::addr_of!(__kernel_start) as usize, core::ptr::addr_of!(__kernel_end) as usize)
}

// Physical addresses of low (boot) symbols. Higher-half code cannot reach
// them PC-relative (+-2 GiB), so they are stored as absolute data words.
#[cfg(target_arch = "riscv64")]
core::arch::global_asm!(
    ".section .rodata",
    ".balign 8",
    ".global sbf_phys_symbols",
    "sbf_phys_symbols:",
    ".quad __kernel_start, __kernel_end, sbf_rv_boot_root",
);

#[cfg(target_arch = "riscv64")]
unsafe extern "C" {
    static sbf_phys_symbols: [u64; 3];
}

#[cfg(target_arch = "riscv64")]
fn phys_symbol(i: usize) -> usize {
    // SAFETY: a read-only table emitted above and filled in by the linker.
    unsafe { core::ptr::addr_of!(sbf_phys_symbols).read()[i] as usize }
}

#[cfg(target_arch = "riscv64")]
pub(crate) fn kernel_image() -> (usize, usize) {
    (phys_symbol(0), phys_symbol(1))
}

/// Physical address of the boot root: the kernel half every user root
/// copies, and the active root when no user address space is.
#[cfg(target_arch = "riscv64")]
pub(crate) fn kernel_root() -> usize {
    phys_symbol(2)
}

/// Device memory outside the direct map cannot be reached here.
pub(crate) fn map_device_window(pa: u64, len: u64) -> bool {
    pa.checked_add(len).is_some_and(|e| e <= MAX_PHYS)
}
