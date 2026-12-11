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
//! RV64 runs in the Sv39 direct map (KERNEL_VMA + physical) and has user
//! mode (U) for VmSpace. RV32 M-mode has no translation: physical
//! addresses are kernel pointers.

pub(crate) mod console;
pub(crate) mod cpu;
#[cfg(target_arch = "riscv64")]
pub(crate) mod paging;
#[cfg(target_arch = "riscv64")]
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
    include_str!("user.s")
));
#[cfg(all(target_arch = "riscv32", not(feature = "esp32c3")))]
core::arch::global_asm!(concat!(
    include_str!("rv32m.inc"), include_str!("boot.s"), include_str!("trap.s"), include_str!("switch.s")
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
    /// The direct map covers 0-4 GiB.
    pub(crate) const MAX_PHYS: u64 = 1 << 32;
    pub(crate) const PHYS_OFFSET: usize = 0xFFFF_FFC0_0000_0000;
    pub(crate) const STATUS_IE: usize = 1 << 1; // SIE
}
#[cfg(target_arch = "riscv32")]
mod mode {
    pub(crate) const NAME: &str = "riscv32";
    pub(crate) const MAX_PHYS: u64 = 1 << 32;
    pub(crate) const STATUS_IE: usize = 1 << 3; // MIE
    /// Physical addresses are kernel pointers here (no direct-map offset).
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
    #[cfg(target_arch = "riscv64")]
    if f.status & 0x100 == 0 {
        // from U-mode (sstatus.SPP = 0)
        if interrupt {
            chip::interrupt(code);
            trap::exit();
            user::preempt_from_user();
            return;
        }
        trap::exit();
        user::exit_to_kernel(&f.x, f.epc, code);
    }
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
        paging::drop_identity(kernel_image().0);
        // SAFETY: FS on (the kernel never uses FP; user state is switched
        // explicitly) and U-mode may read cycle/time/instret.
        unsafe { core::arch::asm!("csrs sstatus, {}", "csrw scounteren, {}", in(reg) 3usize << 13, in(reg) 7usize) };
    }
    chip::init_cpu();
}

#[cfg(target_arch = "riscv64")]
unsafe extern "C" {
    static sbf_rv_root: u8;
}

/// Physical address of the kernel's Sv39 root.
#[cfg(target_arch = "riscv64")]
pub(crate) fn kernel_root() -> usize {
    core::ptr::addr_of!(sbf_rv_root) as usize - PHYS_OFFSET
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

unsafe extern "C" {
    static __kernel_start: u8;
    static __kernel_end: u8;
}

/// Physical range of the kernel image (linker-script symbols; only their
/// addresses are taken).
pub(crate) fn kernel_image() -> (usize, usize) {
    (core::ptr::addr_of!(__kernel_start) as usize - PHYS_OFFSET, core::ptr::addr_of!(__kernel_end) as usize - PHYS_OFFSET)
}
