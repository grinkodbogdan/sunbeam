//! Architecture-neutral kernel start (TRUSTED).

use crate::platform::BootData;
use crate::{arch, bootchart, mem, platform, profile, time};

unsafe extern "Rust" {
    /// Defined by the oxide-boot link crate; calls the core services.
    fn oxide_kernel_main() -> !;
}

/// Called by every arch backend once it has a platform description.
pub(crate) fn start(boot: BootData, entry_cycles: u64) -> ! {
    bootchart::set_entry(entry_cycles);
    platform::init(boot);
    arch::init_cpu();
    mem::init();
    time::init(arch::timer::init(time::TICK_HZ));
    // SAFETY: vectors, interrupt controller and timer are set up; every
    // unmasked interrupt has a handler.
    unsafe { arch::cpu::enable_irqs() };
    bootchart::mark("framework init");
    crate::kprintln!(
        "[oxf] {} {} on {} ({}): {} KiB RAM, counter {} MHz",
        profile::NAME,
        arch::NAME,
        platform::board(),
        arch::cpu::name(),
        mem::frame::stats().managed * profile::FRAME_SIZE / 1024,
        time::cycle_hz() / 1_000_000
    );
    // SAFETY: oxide-boot defines this symbol with exactly this signature.
    unsafe { oxide_kernel_main() }
}
