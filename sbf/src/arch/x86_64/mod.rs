//! x86-64 arch backend (TRUSTED). PCs: Multiboot entry, legacy PIC/PIT.
//! (x2APIC/IOAPIC and ACPI device discovery replace PIC and the fixed
//! COM1 entry when the platform layer grows ACPI support.)

pub(crate) mod console;
pub(crate) mod cpu;
mod gdt;
mod idt;
mod multiboot;
pub(crate) mod paging;
mod pic;
mod pit;
pub(crate) mod power;
mod trap;
pub(crate) mod user;

use crate::platform::{DeviceDesc, DeviceKind, RegSpace};

core::arch::global_asm!(include_str!("boot.s"));
core::arch::global_asm!(include_str!("trap.s"));
core::arch::global_asm!(include_str!("switch.s"));
core::arch::global_asm!(include_str!("user.s"));

pub(crate) const NAME: &str = "x86-64";
/// boot.s direct-maps the first 4 GiB of physical memory.
pub(crate) const MAX_PHYS: u64 = 1 << 32;
/// Kernel virtual address of physical address 0 (the direct map).
pub(crate) const PHYS_OFFSET: usize = 0xFFFF_8000_0000_0000;

unsafe extern "C" {
    fn sbf_switch(save_sp: *mut usize, load_sp: usize);
    fn sbf_task_trampoline();
}

// SAFETY: unique symbol name, called once by boot.s with the Multiboot
// registers and the entry TSC.
#[unsafe(no_mangle)]
extern "C" fn sbf_entry(magic: u32, info: usize, entry_tsc: u64) -> ! {
    console::early_init();
    let mut boot = multiboot::parse(magic, info);
    boot.board = "PC (Multiboot)";
    crate::acpi::parse(&mut boot);
    if boot.pci.is_none() {
        // No MCFG (QEMU's i440FX PC): the legacy configuration ports.
        boot.pci = Some(crate::platform::PciHost {
            ecam: None,
            mem32: None,
            imap: [(0, 0, 0); crate::platform::MAX_PCI_IMAP],
            nimap: 0,
            imask: (0, 0),
        });
    }
    // Legacy COM1. ACPI/SPCR discovery replaces this fixed entry later.
    boot.early_console = boot.add_device(DeviceDesc {
        kind: DeviceKind::Uart16550,
        regs: RegSpace::Port { base: 0x3F8, len: 8 },
        irq: Some(4),
        reg_shift: 0,
    });
    crate::entry::start(boot, entry_tsc)
}

unsafe extern "C" {
    /// Boot PML4 (physical address; see boot.s). Becomes the kernel's root.
    static sbf_boot_pml4: u8;
}

/// Physical address of the kernel page-table root.
pub(crate) fn kernel_root() -> usize {
    core::ptr::addr_of!(sbf_boot_pml4) as usize
}

pub(crate) fn init_cpu() {
    gdt::init();
    idt::init();
    pic::init();
    user::init();
    // Drop the boot identity map: the lower half now belongs to user space.
    let pml4 = crate::mem::phys_to_virt(kernel_root()) as *mut u64;
    // SAFETY: we run from the higher half on the boot stack; nothing uses
    // the identity mapping any more. Reloading CR3 flushes the TLB.
    unsafe {
        pml4.write_volatile(0);
        core::arch::asm!("mov {0}, cr3", "mov cr3, {0}", out(reg) _);
    }
}

pub(crate) mod intc {
    /// PIC lines; 0 (timer) and 2 (cascade) belong to SBF.
    pub(crate) fn claimable(irq: u32) -> bool {
        irq < 16 && irq != 0 && irq != 2
    }
    pub(crate) fn enable(irq: u32) {
        super::pic::unmask(irq as u8)
    }
    pub(crate) fn disable(irq: u32) {
        super::pic::mask(irq as u8)
    }
}

pub(crate) mod timer {
    pub(crate) use super::pit::arm;

    /// Calibrates the TSC against the PIT, then starts the timer.
    pub(crate) fn init(tick_hz: u64) -> u64 {
        let hz = super::pit::calibrate_tsc();
        arm(1_000_000 / tick_hz);
        hz
    }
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

/// Builds the initial stack of a new task so that `sbf_switch` into it
/// lands in `sbf_task_trampoline` with `arg` in r15.
///
/// # Safety
/// `[top - 128, top)` must be writable memory owned by the new task.
pub(crate) unsafe fn init_task_stack(top: usize, arg: usize) -> usize {
    let top = top & !0xF;
    // r15 r14 r13 r12 rbx rbp rflags ret  (+1 pad word)
    let sp = top - 9 * 8;
    let words: [u64; 8] = [
        arg as u64,
        0,
        0,
        0,
        0,
        0,
        0x2, // RFLAGS: IF=0; sbf_task_start enables interrupts
        sbf_task_trampoline as unsafe extern "C" fn() as usize as u64,
    ];
    for (i, w) in words.iter().enumerate() {
        // SAFETY: caller guarantees [sp, top) is owned writable stack memory.
        unsafe { (sp as *mut u64).add(i).write(*w) };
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
    (core::ptr::addr_of!(__kernel_start) as usize, core::ptr::addr_of!(__kernel_end) as usize)
}

/// Device memory outside the direct map cannot be reached here.
pub(crate) fn map_device_window(pa: u64, len: u64) -> bool {
    pa.checked_add(len).is_some_and(|e| e <= MAX_PHYS)
}
