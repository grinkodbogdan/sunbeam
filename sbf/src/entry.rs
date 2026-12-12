//! Architecture-neutral kernel start (TRUSTED).

use crate::platform::BootData;
use crate::{arch, bootchart, mem, platform, profile, time};

unsafe extern "Rust" {
    /// Defined by the sunbeam-boot link crate; calls the core services.
    fn sunbeam_kernel_main() -> !;
}

/// Called by every arch backend once it has a platform description.
pub(crate) fn start(boot: BootData, entry_cycles: u64) -> ! {
    bootchart::set_entry(entry_cycles);
    let fb = boot.fb;
    if fb.is_some() && !crate::fbcon::present() {
        crate::fbcon::init(fb.unwrap_or_else(|| unreachable!()));
    }
    platform::init(boot);
    arch::init_cpu();
    mem::init();
    time::init(arch::timer::init(time::TICK_HZ));
    // SAFETY: vectors, interrupt controller and timer are set up; every
    // unmasked interrupt has a handler.
    unsafe { arch::cpu::enable_irqs() };
    bootchart::mark("framework init");
    if let Some(fb) = fb {
        crate::kprintln!("[sbf] framebuffer console: {}x{} at {:#x}, {} bytes/pixel{}", fb.width, fb.height, fb.base, fb.bpp,
            if crate::fbcon::present() { "" } else { " (unusable)" });
    }
    crate::kprintln!(
        "[sbf] {} {} on {} ({}): {} KiB RAM, counter {} MHz",
        profile::NAME,
        arch::NAME,
        platform::board(),
        arch::cpu::name(),
        mem::frame::stats().managed * profile::FRAME_SIZE / 1024,
        time::cycle_hz() / 1_000_000
    );
    #[cfg(target_arch = "aarch64")]
    crate::kprintln!("[sbf] CPU clock about {} MHz", arch::cpu::estimate_mhz());
    // SAFETY: sunbeam-boot defines this symbol with exactly this signature.
    unsafe { sunbeam_kernel_main() }
}
