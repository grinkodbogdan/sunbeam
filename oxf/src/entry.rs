//! Kernel entry: brings up the framework, then hands over to the core
//! services (TRUSTED).

use crate::{arch, bootchart, mem, platform, time};

unsafe extern "Rust" {
    /// Defined by the oxide-boot link crate; calls the core services.
    fn oxide_kernel_main() -> !;
}

// SAFETY: unique symbol name, called once by boot.s with the Multiboot
// registers and the entry TSC.
#[unsafe(no_mangle)]
extern "C" fn oxf_entry(magic: u32, info: usize, entry_tsc: u64) -> ! {
    bootchart::set_entry(entry_tsc);
    arch::serial::early_init();
    platform::init(arch::multiboot::parse(magic, info));
    arch::gdt::init();
    arch::idt::init();
    mem::init();
    time::init(arch::pit::calibrate_tsc());
    arch::pic::init();
    arch::pit::start_periodic(time::TICK_HZ);
    // SAFETY: GDT/TSS (IST stacks), IDT and PIC are initialized, and every
    // unmasked vector has a handler.
    unsafe { arch::cpu::enable_irqs() };
    bootchart::mark("framework init");
    crate::kprintln!(
        "[oxf] {} framework up: {} KiB usable RAM, TSC {} MHz",
        arch::NAME,
        mem::frame::stats().managed * 4,
        time::tsc_hz() / 1_000_000
    );
    // SAFETY: oxide-boot defines this symbol with exactly this signature.
    unsafe { oxide_kernel_main() }
}
